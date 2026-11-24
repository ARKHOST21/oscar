//! Standing work kept across restarts: a session's goal, `/loop` and
//! `/heartbeat`, and a chat room's `!loop` and `!heartbeat`, in the state
//! database's `standing` table (schema 10).
//!
//! The terminal chats keep a [`Tracker`]: each time it is synced it writes
//! what changed for the session in front of the user, and when the chat
//! moved to another session (`/resume`, `/new`, a branch) it keeps the old
//! session's work under that session and brings back the new one's. The
//! chat gateway saves a room's repeats after each change, and on start
//! brings back only those of rooms it still knows, set by someone who is
//! still an admin (setting one is an admin's), see [`restore_rooms`].
//!
//! What comes back runs exactly as before: as a turn of that session or
//! conversation, through the same approval gate. Session grants are never
//! kept, and no approval mode lets a dangerous command run without a person
//! answering, so a resumed loop cannot run one unattended.

use crate::live::Goal;
use crate::repeat::{Kind, Repeat, Repeats};
use oscar_state::Store;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SESSION: &str = "session";
const ROOM: &str = "room";

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A repeat as stored: its next run as a wall-clock time.
pub fn repeat_to_json(r: &Repeat, now: Instant) -> Value {
    let wait = r.next.saturating_duration_since(now).as_secs();
    json!({
        "prompt": r.prompt,
        "every": r.every.as_secs(),
        "next_at": unix_now() + wait,
        "runs": r.runs,
        "times": r.times,
        "paused": r.paused,
        "until": r.until,
        "paced": r.paced,
    })
}

/// A stored repeat, marked as restored; a run missed while Oscar was not
/// running comes once, at once (missed runs fold into one).
pub fn repeat_from_json(v: &Value, now: Instant) -> Option<Repeat> {
    let prompt = v.get("prompt")?.as_str()?.to_string();
    let every = Duration::from_secs(v.get("every")?.as_u64()?.max(1));
    let next_at = v.get("next_at").and_then(Value::as_u64).unwrap_or(0);
    let wait = Duration::from_secs(next_at.saturating_sub(unix_now()));
    Some(Repeat {
        prompt,
        every,
        next: now + wait.min(every),
        runs: v.get("runs").and_then(Value::as_u64).unwrap_or(0) as u32,
        times: v.get("times").and_then(Value::as_u64).map(|t| t as u32),
        paused: v.get("paused").and_then(Value::as_bool).unwrap_or(false),
        until: v
            .get("until")
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty())
            .map(str::to_string),
        paced: v.get("paced").and_then(Value::as_bool).unwrap_or(false),
        restored: true,
    })
}

/// A goal as stored: the time its budget used so far.
pub fn goal_to_json(g: &Goal) -> Value {
    json!({
        "text": g.text,
        "paused": g.paused,
        "turns": g.turns,
        "used": g.started.elapsed().as_secs(),
        "max_turns": g.max_turns,
        "max_time": g.max_time.as_secs(),
        "subgoals": g.subgoals,
    })
}

pub fn goal_from_json(v: &Value) -> Option<Goal> {
    let text = v.get("text")?.as_str()?.to_string();
    let used = Duration::from_secs(v.get("used").and_then(Value::as_u64).unwrap_or(0));
    Some(Goal {
        text,
        paused: v.get("paused").and_then(Value::as_bool).unwrap_or(false),
        turns: v.get("turns").and_then(Value::as_u64).unwrap_or(0) as usize,
        started: Instant::now()
            .checked_sub(used)
            .unwrap_or_else(Instant::now),
        max_turns: v.get("max_turns").and_then(Value::as_u64).unwrap_or(20) as usize,
        max_time: Duration::from_secs(v.get("max_time").and_then(Value::as_u64).unwrap_or(3600)),
        subgoals: v
            .get("subgoals")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// What one owner's work looks like stored (kind, JSON), to tell whether
/// anything changed. The next run is left out: it moves with the clock.
fn fingerprint(goal: Option<&Goal>, repeats: &Repeats) -> String {
    let strip = |r: &Repeat| {
        let mut v = repeat_to_json(r, Instant::now());
        v["next_at"] = Value::Null;
        v
    };
    json!({
        "goal": goal.map(|g| {
            let mut v = goal_to_json(g);
            v["used"] = Value::Null;
            v
        }),
        "loop": repeats.looped.as_ref().map(strip),
        "heartbeat": repeats.heartbeat.as_ref().map(strip),
    })
    .to_string()
}

fn write(store: &Store, scope: &str, owner: &str, kind: &str, value: Option<Value>) {
    let text = value.map(|v| v.to_string());
    if let Err(e) = store.set_standing(scope, owner, kind, text.as_deref()) {
        tracing::warn!("could not keep the {kind} of {owner}: {e}");
    }
}

fn read(store: &Store, scope: &str, owner: &str, kind: &str) -> Option<Value> {
    let text = store.standing(scope, owner, kind).ok().flatten()?;
    serde_json::from_str(&text).ok()
}

/// Keep a session's goal and repeats (each `None` drops its row).
pub fn save_session(store: &Store, session: &str, goal: Option<&Goal>, repeats: &Repeats) {
    let now = Instant::now();
    write(store, SESSION, session, "goal", goal.map(goal_to_json));
    write(
        store,
        SESSION,
        session,
        "loop",
        repeats.looped.as_ref().map(|r| repeat_to_json(r, now)),
    );
    write(
        store,
        SESSION,
        session,
        "heartbeat",
        repeats.heartbeat.as_ref().map(|r| repeat_to_json(r, now)),
    );
}

/// A session's goal and repeats as last kept.
pub fn load_session(store: &Store, session: &str) -> (Option<Goal>, Repeats) {
    let now = Instant::now();
    let goal = read(store, SESSION, session, "goal").and_then(|v| goal_from_json(&v));
    let repeats = Repeats {
        looped: read(store, SESSION, session, "loop").and_then(|v| repeat_from_json(&v, now)),
        heartbeat: read(store, SESSION, session, "heartbeat")
            .and_then(|v| repeat_from_json(&v, now)),
    };
    (goal, repeats)
}

/// What a restored session's work is, for a notice (`None`: nothing).
pub fn restored_note(goal: Option<&Goal>, repeats: &Repeats, prefix: &str) -> Option<String> {
    let mut lines = Vec::new();
    if let Some(g) = goal {
        lines.push(format!(
            "Goal kept from before: {} ({}; {prefix}goal resume carries on now, {prefix}goal clear drops it).",
            crate::live::preview(&g.text, 60),
            if g.paused {
                "paused"
            } else {
                "it carries on after the next turn"
            }
        ));
    }
    for (kind, r) in [
        (Kind::Loop, repeats.looped.as_ref()),
        (Kind::Heartbeat, repeats.heartbeat.as_ref()),
    ] {
        let Some(r) = r else { continue };
        let word = match kind {
            Kind::Loop => "loop",
            Kind::Heartbeat => "heartbeat",
        };
        lines.push(format!(
            "{} kept from before{}: {} ({prefix}{word} stop ends it).",
            if word == "loop" { "Loop" } else { "Heartbeat" },
            if r.paused { " (paused)" } else { "" },
            crate::live::preview(&r.prompt, 60)
        ));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Keeps a terminal chat's goal and repeats in step with the database.
#[derive(Debug, Default)]
pub struct Tracker {
    /// The session the chat's goal and repeats belong to.
    session: Option<String>,
    /// What was last written (or read) for it.
    written: String,
}

impl Tracker {
    /// Write what changed for `session`; when the chat moved to another
    /// session, keep the old one's work under it first and bring back the
    /// new one's (the notice to show, if anything came back). The first
    /// sync of a chat only reads.
    pub fn sync(
        &mut self,
        store: &Arc<Mutex<Store>>,
        session: &str,
        goal: &mut Option<Goal>,
        repeats: &mut Repeats,
        prefix: &str,
    ) -> Option<String> {
        let Ok(store) = store.lock() else {
            return None;
        };
        if self.session.as_deref() != Some(session) {
            if let Some(old) = self.session.take() {
                let now = fingerprint(goal.as_ref(), repeats);
                if now != self.written {
                    save_session(&store, &old, goal.as_ref(), repeats);
                }
            }
            let (g, r) = load_session(&store, session);
            *goal = g;
            *repeats = r;
            self.session = Some(session.to_string());
            self.written = fingerprint(goal.as_ref(), repeats);
            return restored_note(goal.as_ref(), repeats, prefix);
        }
        let now = fingerprint(goal.as_ref(), repeats);
        if now != self.written {
            save_session(&store, session, goal.as_ref(), repeats);
            self.written = now;
        }
        None
    }

    /// Write the current state whatever changed (on the way out: the goal's
    /// time and the next run are current).
    pub fn flush(&mut self, store: &Arc<Mutex<Store>>, goal: Option<&Goal>, repeats: &Repeats) {
        if let (Some(session), Ok(store)) = (self.session.as_deref(), store.lock()) {
            save_session(&store, session, goal, repeats);
        }
    }
}

// ---- chat rooms ----

fn room_owner(platform: &str, room: &str, sender: &str) -> String {
    format!("{platform}\n{room}\n{sender}")
}

/// Keep a room's repeats as they are now (after `!loop`, a run, a stop).
pub fn save_room(store: &Arc<Mutex<Store>>, platform: &str, room: &str, sender: &str) {
    let repeats = crate::repeat::room_snapshot(platform, room, sender).unwrap_or_default();
    let owner = room_owner(platform, room, sender);
    let now = Instant::now();
    if let Ok(store) = store.lock() {
        write(
            &store,
            ROOM,
            &owner,
            "loop",
            repeats.looped.as_ref().map(|r| repeat_to_json(r, now)),
        );
        write(
            &store,
            ROOM,
            &owner,
            "heartbeat",
            repeats.heartbeat.as_ref().map(|r| repeat_to_json(r, now)),
        );
    }
}

/// A room and the person who set its repeats.
pub type RoomOwner = (String, String);

/// Bring back the kept repeats of `platform`'s rooms after a restart, when
/// `keep(room, sender)` says the room still exists and its setter may
/// still set one (the admin rule); the others are dropped. What came back
/// and what was dropped, as (room, sender) pairs.
pub fn restore_rooms(
    store: &Arc<Mutex<Store>>,
    platform: &str,
    keep: &dyn Fn(&str, &str) -> bool,
) -> (Vec<RoomOwner>, Vec<RoomOwner>) {
    let rows = match store.lock() {
        Ok(s) => s.standing_in(ROOM).unwrap_or_default(),
        Err(_) => return (Vec::new(), Vec::new()),
    };
    let now = Instant::now();
    let mut found: std::collections::BTreeMap<(String, String), Repeats> = Default::default();
    for (owner, kind, state) in rows {
        let mut parts = owner.splitn(3, '\n');
        let (Some(p), Some(room), Some(sender)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if p != platform {
            continue;
        }
        let Some(r) = serde_json::from_str::<Value>(&state)
            .ok()
            .and_then(|v| repeat_from_json(&v, now))
        else {
            continue;
        };
        let entry = found
            .entry((room.to_string(), sender.to_string()))
            .or_default();
        match kind.as_str() {
            "loop" => entry.looped = Some(r),
            "heartbeat" => entry.heartbeat = Some(r),
            _ => {}
        }
    }
    let (mut kept, mut dropped) = (Vec::new(), Vec::new());
    for ((room, sender), repeats) in found {
        if keep(&room, &sender) {
            crate::repeat::room_restore(platform, &room, &sender, repeats);
            kept.push((room, sender));
        } else {
            if let Ok(store) = store.lock() {
                let owner = room_owner(platform, &room, &sender);
                write(&store, ROOM, &owner, "loop", None);
                write(&store, ROOM, &owner, "heartbeat", None);
            }
            dropped.push((room, sender));
        }
    }
    (kept, dropped)
}

/// Keep (or drop) a gateway conversation's goal.
pub fn save_goal(store: &Arc<Mutex<Store>>, session: &str, goal: Option<&Goal>) {
    if let Ok(store) = store.lock() {
        write(&store, SESSION, session, "goal", goal.map(goal_to_json));
    }
}

/// The goals kept for conversations that still exist (a gateway restart
/// brings them back; each carries on after that conversation's next
/// turn, or at once with `goal resume`).
pub fn load_goals(store: &Arc<Mutex<Store>>) -> Vec<(String, Goal)> {
    let Ok(store) = store.lock() else {
        return Vec::new();
    };
    store
        .standing_in(SESSION)
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, kind, _)| kind == "goal")
        .filter(|(session, _, _)| store.session_info(session).ok().flatten().is_some())
        .filter_map(|(session, _, state)| {
            let goal = serde_json::from_str::<Value>(&state)
                .ok()
                .and_then(|v| goal_from_json(&v))?;
            Some((session, goal))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Arc<Mutex<Store>> {
        Arc::new(Mutex::new(Store::in_memory().unwrap()))
    }

    #[test]
    fn a_session_keeps_its_goal_and_repeats_across_a_restart() {
        let store = store();
        let (a, b) = {
            let s = store.lock().unwrap();
            (
                s.create_session("m", "/w").unwrap(),
                s.create_session("m", "/w").unwrap(),
            )
        };
        let t0 = Instant::now();
        let mut goal = Some(Goal::new("ship v2", (10, Duration::from_secs(600))));
        let mut repeats = Repeats::default();
        let mut tracker = Tracker::default();
        // The first sync reads (nothing there yet).
        assert!(
            tracker
                .sync(&store, &a, &mut goal, &mut repeats, "/")
                .is_none()
        );
        assert!(goal.is_none(), "a fresh session has no goal");
        goal = Some(Goal::new("ship v2", (10, Duration::from_secs(600))));
        goal.as_mut().unwrap().subgoals.push("tests pass".into());
        repeats.command(Kind::Loop, "5m check the deploy --until deployed", "/", t0);
        repeats.command(Kind::Heartbeat, "every 30m", "/", t0);
        tracker.sync(&store, &a, &mut goal, &mut repeats, "/");
        // Another session: the first one's work stays with it.
        let note = tracker.sync(&store, &b, &mut goal, &mut repeats, "/");
        assert!(note.is_none());
        assert!(goal.is_none() && repeats.looped.is_none());
        // A new chat (a restart) on session a: everything comes back.
        let mut tracker = Tracker::default();
        let note = tracker
            .sync(&store, &a, &mut goal, &mut repeats, "/")
            .unwrap();
        assert!(note.contains("Goal kept from before: ship v2"), "{note}");
        assert!(note.contains("Loop kept from before"), "{note}");
        let g = goal.as_ref().unwrap();
        assert_eq!((g.text.as_str(), g.max_turns), ("ship v2", 10));
        assert_eq!(g.subgoals, ["tests pass"]);
        let r = repeats.looped.as_ref().unwrap();
        assert_eq!(r.prompt, "check the deploy");
        assert_eq!(r.until.as_deref(), Some("deployed"));
        assert_eq!(r.every, Duration::from_secs(300));
        assert!(r.restored);
        assert!(repeats.heartbeat.is_some());
        // The first run after it says it resumed.
        let (_, prompt, note) = repeats
            .due(Instant::now() + Duration::from_secs(301))
            .unwrap();
        assert!(prompt.starts_with("check the deploy"));
        assert!(note.unwrap().contains("resumed after a restart"));
        // Stopped: the row goes.
        repeats.command(Kind::Loop, "stop", "/", Instant::now());
        goal = None;
        tracker.sync(&store, &a, &mut goal, &mut repeats, "/");
        let (g, r) = load_session(&store.lock().unwrap(), &a);
        assert!(g.is_none() && r.looped.is_none() && r.heartbeat.is_some());
    }

    #[test]
    fn a_missed_run_comes_once_and_at_once() {
        let r = Repeat {
            prompt: "p".into(),
            every: Duration::from_secs(600),
            next: Instant::now(),
            runs: 3,
            times: Some(10),
            paused: false,
            until: None,
            paced: true,
            restored: false,
        };
        let mut v = repeat_to_json(&r, Instant::now());
        v["next_at"] = json!(1);
        let now = Instant::now();
        let back = repeat_from_json(&v, now).unwrap();
        assert!(back.next <= now + Duration::from_secs(1));
        assert_eq!((back.runs, back.times, back.paced), (3, Some(10), true));
        // A next run far away is never later than one interval.
        v["next_at"] = json!(unix_now() + 999_999);
        let back = repeat_from_json(&v, now).unwrap();
        assert!(back.next <= now + Duration::from_secs(600));
    }

    #[test]
    fn rooms_come_back_only_where_the_room_and_the_admin_rule_still_hold() {
        let store = store();
        let platform = "test-standing";
        crate::repeat::room_command(platform, "r1", "admin", Kind::Loop, "5m ping", "!");
        crate::repeat::room_command(platform, "r2", "former", Kind::Heartbeat, "every 1h", "!");
        save_room(&store, platform, "r1", "admin");
        save_room(&store, platform, "r2", "former");
        // The process stops: what was in memory is gone.
        crate::repeat::room_command(platform, "r1", "admin", Kind::Loop, "stop", "!");
        crate::repeat::room_command(platform, "r2", "former", Kind::Heartbeat, "stop", "!");
        assert!(crate::repeat::room_snapshot(platform, "r1", "admin").is_none());
        let (kept, dropped) = restore_rooms(&store, platform, &|room, sender| {
            room == "r1" && sender == "admin"
        });
        assert_eq!(kept, [("r1".to_string(), "admin".to_string())]);
        assert_eq!(dropped, [("r2".to_string(), "former".to_string())]);
        let back = crate::repeat::room_snapshot(platform, "r1", "admin").unwrap();
        assert_eq!(back.looped.unwrap().prompt, "ping");
        // The dropped one is gone from the database too.
        assert_eq!(store.lock().unwrap().standing_in("room").unwrap().len(), 1);
        crate::repeat::room_command(platform, "r1", "admin", Kind::Loop, "stop", "!");
        save_room(&store, platform, "r1", "admin");
        assert!(
            store
                .lock()
                .unwrap()
                .standing_in("room")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn gateway_goals_come_back_for_conversations_that_still_exist() {
        let store = store();
        let live = store.lock().unwrap().create_session("m", "/w").unwrap();
        let mut goal = Goal::new("tidy the inbox", (5, Duration::from_secs(600)));
        goal.turns = 2;
        save_goal(&store, &live, Some(&goal));
        save_goal(&store, "gone-session", Some(&goal));
        let back = load_goals(&store);
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].0, live);
        assert_eq!(
            (back[0].1.text.as_str(), back[0].1.turns),
            ("tidy the inbox", 2)
        );
        save_goal(&store, &live, None);
        assert!(load_goals(&store).is_empty());
    }
}
