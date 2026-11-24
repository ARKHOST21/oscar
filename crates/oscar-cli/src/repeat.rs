//! Prompts that come back on their own in this session: `/loop <interval>
//! <prompt>` repeats a prompt until `/loop stop`, and `/heartbeat every
//! <interval> [prompt]` sends a check-in whenever the session is idle and
//! the interval has passed. Both run as normal turns of the session (the
//! same tools and approvals), only while the chat is open, never two at
//! once; missed ticks fold into one. `!loop` and `!heartbeat` do the same
//! in a chat room (see [`room_command`] and [`room_due`]).
//!
//! A loop given no interval paces itself: each run may end with a line
//! `next: <interval>` saying when to look again (kept between
//! [`PACED_MIN`] and [`PACED_MAX`]; without one the wait doubles). `--until
//! <text>` ends a loop once a reply contains that text. Loops, heartbeats
//! and goals are kept in the state database (see `standing.rs`), so they
//! come back after a restart.
//!
//! Scheduled jobs that run on their own, with or without a chat open, are
//! `oscar cron` / the `cronjob` tool: a loop is for the session in front of
//! you.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The shortest interval a loop takes.
pub const MIN_LOOP: Duration = Duration::from_secs(30);
/// The shortest interval a heartbeat takes.
pub const MIN_HEARTBEAT: Duration = Duration::from_secs(60);
/// Runs a loop makes at most unless `--times` says otherwise.
pub const DEFAULT_TIMES: u32 = 100;
/// The shortest wait a self-paced loop takes (and its first).
pub const PACED_MIN: Duration = Duration::from_secs(60);
/// The longest wait a self-paced loop takes.
pub const PACED_MAX: Duration = Duration::from_secs(3600);

/// The check-in a heartbeat sends when given no prompt of its own.
pub const HEARTBEAT_PROMPT: &str = "[Heartbeat: a check-in the user scheduled for this session, \
     not a new request.] Look at what is in progress here — background work, a standing goal, \
     anything you said you would come back to — and report briefly what changed or what needs \
     the user. If nothing needs attention, say so in one short line.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Loop,
    Heartbeat,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Self::Loop => "loop",
            Self::Heartbeat => "heartbeat",
        }
    }
}

/// One repeating prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repeat {
    pub prompt: String,
    pub every: Duration,
    pub next: Instant,
    pub runs: u32,
    /// Runs it makes at most (loops).
    pub times: Option<u32>,
    pub paused: bool,
    /// `--until <text>`: the loop ends once a reply contains this.
    pub until: Option<String>,
    /// No interval was given: each run says when the next comes, within
    /// [`PACED_MIN`]..=[`PACED_MAX`].
    pub paced: bool,
    /// Brought back from the state database after a restart: the first run
    /// says so.
    pub restored: bool,
}

impl Repeat {
    /// The text a run sends: the prompt, and what the model should know
    /// about how the loop ends or paces itself.
    pub fn turn_text(&self) -> String {
        let mut text = self.prompt.clone();
        if let Some(until) = &self.until {
            text.push_str(&format!(
                "\n\n[Loop: it stops once your reply contains \"{until}\"; write that only when it is true.]"
            ));
        }
        if self.paced {
            text.push_str(&format!(
                "\n\n[Self-paced loop: end your reply with a line `next: <interval>` (from {} to \
                 {}, like 2m or 30m) saying when to look again.]",
                spoken(PACED_MIN),
                spoken(PACED_MAX)
            ));
        }
        text
    }
}

/// The wait a reply asks for (`next: 10m` on a line of its own near the
/// end), within the self-paced bounds.
pub fn suggested_wait(reply: &str) -> Option<Duration> {
    reply.lines().rev().take(6).find_map(|line| {
        let line = line
            .trim()
            .trim_matches(|c| c == '*' || c == '_' || c == '`')
            .to_ascii_lowercase();
        let rest = line.strip_prefix("next")?.trim_start();
        let rest = rest.strip_prefix(':').or_else(|| rest.strip_prefix('='))?;
        let compact: String = rest
            .trim()
            .trim_end_matches('.')
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        parse_interval(&compact).map(|d| d.clamp(PACED_MIN, PACED_MAX))
    })
}

/// A session's loop and heartbeat.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Repeats {
    pub looped: Option<Repeat>,
    pub heartbeat: Option<Repeat>,
}

/// `30s`, `5m`, `2h`, `1d`, or plain seconds.
pub fn parse_interval(text: &str) -> Option<Duration> {
    let text = text.trim().to_ascii_lowercase();
    let (number, unit) = match text.find(|c: char| !c.is_ascii_digit()) {
        Some(at) => text.split_at(at),
        None => (text.as_str(), "s"),
    };
    let n: u64 = number.parse().ok()?;
    let secs = match unit {
        "s" | "sec" | "secs" | "second" | "seconds" => n,
        "m" | "min" | "mins" | "minute" | "minutes" => n.checked_mul(60)?,
        "h" | "hr" | "hour" | "hours" => n.checked_mul(3600)?,
        "d" | "day" | "days" => n.checked_mul(86_400)?,
        _ => return None,
    };
    (secs > 0).then(|| Duration::from_secs(secs))
}

/// `90` → `1m 30s`.
fn spoken(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 if s.is_multiple_of(60) => format!("{}m", s / 60),
        60..=3599 => format!("{}m {}s", s / 60, s % 60),
        _ if s.is_multiple_of(3600) => format!("{}h", s / 3600),
        _ => format!("{}h {}m", s / 3600, (s % 3600) / 60),
    }
}

impl Repeats {
    fn slot(&mut self, kind: Kind) -> &mut Option<Repeat> {
        match kind {
            Kind::Loop => &mut self.looped,
            Kind::Heartbeat => &mut self.heartbeat,
        }
    }

    /// `/loop …` or `/heartbeat …`: what was done, in words. `prefix` is how
    /// the surface writes commands (`/` or `!`).
    pub fn command(&mut self, kind: Kind, args: &str, prefix: &str, now: Instant) -> String {
        let word = kind.word();
        let args = args.trim();
        let (first, rest) = args
            .split_once(char::is_whitespace)
            .map(|(a, b)| (a, b.trim()))
            .unwrap_or((args, ""));
        match first.to_ascii_lowercase().as_str() {
            "" | "status" | "show" => self.describe(kind, prefix, now),
            "stop" | "clear" | "off" | "cancel" => match self.slot(kind).take() {
                Some(r) => format!(
                    "{} stopped after {} run{}.",
                    capital(word),
                    r.runs,
                    if r.runs == 1 { "" } else { "s" }
                ),
                None => format!("No {word} is set."),
            },
            "pause" => match self.slot(kind).as_mut() {
                Some(r) => {
                    r.paused = true;
                    format!(
                        "{} paused; {prefix}{word} resume carries on.",
                        capital(word)
                    )
                }
                None => format!("No {word} is set."),
            },
            "resume" => match self.slot(kind).as_mut() {
                Some(r) => {
                    r.paused = false;
                    r.next = now + r.every;
                    format!(
                        "{} resumed: next run in {}.",
                        capital(word),
                        spoken(r.every)
                    )
                }
                None => format!("No {word} is set."),
            },
            // `/heartbeat every 30m [prompt]`; `every` is optional.
            "every" if kind == Kind::Heartbeat => self.set(kind, rest, prefix, now),
            _ => self.set(kind, args, prefix, now),
        }
    }

    fn set(&mut self, kind: Kind, args: &str, prefix: &str, now: Instant) -> String {
        let word = kind.word();
        let usage = match kind {
            Kind::Loop => format!(
                "usage: {prefix}loop <interval> <prompt> [--times n] (interval like 30s, 5m, 2h); \
                 {prefix}loop status|pause|resume|stop"
            ),
            Kind::Heartbeat => format!(
                "usage: {prefix}heartbeat every <interval> [prompt] (interval like 15m, 1h); \
                 {prefix}heartbeat status|pause|resume|clear"
            ),
        };
        let (interval, rest) = args
            .split_once(char::is_whitespace)
            .map(|(a, b)| (a, b.trim()))
            .unwrap_or((args, ""));
        // A loop given no interval paces itself.
        let (every, paced, rest) = match parse_interval(interval) {
            Some(every) => (every, false, rest),
            None if kind == Kind::Loop && !args.is_empty() => (PACED_MIN, true, args),
            None => return usage,
        };
        let floor = match kind {
            Kind::Loop => MIN_LOOP,
            Kind::Heartbeat => MIN_HEARTBEAT,
        };
        if every < floor {
            return format!("A {word} runs at most every {}.", spoken(floor));
        }
        // `--times n` and (loops) `--until <text>` anywhere after the
        // interval; `--until` takes the words up to the next flag.
        let mut times = None;
        let mut until: Option<Vec<&str>> = None;
        let mut in_until = false;
        let mut words: Vec<&str> = Vec::new();
        let mut parts = rest.split_whitespace();
        while let Some(w) = parts.next() {
            if w == "--times" {
                in_until = false;
                match parts.next().and_then(|n| n.parse::<u32>().ok()) {
                    Some(n) if n > 0 => times = Some(n),
                    _ => return usage,
                }
            } else if w == "--until" && kind == Kind::Loop {
                in_until = true;
                until.get_or_insert_with(Vec::new);
            } else if in_until {
                until.get_or_insert_with(Vec::new).push(w);
            } else {
                words.push(w);
            }
        }
        let until = match until {
            Some(u) if u.is_empty() => return usage,
            Some(u) => Some(u.join(" ")),
            None => None,
        };
        let prompt = words.join(" ");
        let prompt = match kind {
            Kind::Loop if prompt.is_empty() => return usage,
            Kind::Heartbeat if prompt.is_empty() => HEARTBEAT_PROMPT.to_string(),
            _ => prompt,
        };
        // Built-in commands are not repeated (a skill command is a prompt).
        if prompt.starts_with('/') && oscar_tui::complete::is_command(&prompt) {
            return format!(
                "A {word} repeats a message, not a command like {}.",
                prompt.split_whitespace().next().unwrap_or("")
            );
        }
        let times = match kind {
            Kind::Loop => Some(times.unwrap_or(DEFAULT_TIMES)),
            Kind::Heartbeat => times,
        };
        let replaced = self.slot(kind).is_some();
        let until_note = until
            .as_ref()
            .map(|u| format!(", until a reply contains \"{u}\""))
            .unwrap_or_default();
        *self.slot(kind) = Some(Repeat {
            prompt,
            every,
            next: now + every,
            runs: 0,
            times,
            paused: false,
            until,
            paced,
            restored: false,
        });
        let cap = times
            .map(|t| format!(", at most {t} runs"))
            .unwrap_or_default();
        let cadence = if paced {
            format!(
                "self-paced (each run says when the next comes, {} to {})",
                spoken(PACED_MIN),
                spoken(PACED_MAX)
            )
        } else {
            format!("every {}", spoken(every))
        };
        format!(
            "{}{} set: {cadence}{cap}{until_note}, while this chat is open and idle. First run \
             in {}. {prefix}{word} stop ends it.",
            capital(word),
            if replaced { " replaced and" } else { "" },
            spoken(every)
        )
    }

    fn describe(&self, kind: Kind, prefix: &str, now: Instant) -> String {
        let word = kind.word();
        let slot = match kind {
            Kind::Loop => &self.looped,
            Kind::Heartbeat => &self.heartbeat,
        };
        match slot {
            None => match kind {
                Kind::Loop => format!(
                    "No loop is set. {prefix}loop 10m check the deploy repeats a prompt every \
                     ten minutes."
                ),
                Kind::Heartbeat => format!(
                    "No heartbeat is set. {prefix}heartbeat every 30m sends a check-in whenever \
                     this session is idle for that long."
                ),
            },
            Some(r) => {
                let next = r.next.saturating_duration_since(now);
                let shown: String = r.prompt.chars().take(80).collect();
                let shown = match &r.until {
                    Some(u) => format!("{shown} (until \"{u}\")"),
                    None => shown,
                };
                format!(
                    "{}: {}{} · {} run{}{} · {} · {}",
                    capital(word),
                    if r.paced {
                        "self-paced, now every "
                    } else {
                        "every "
                    },
                    spoken(r.every),
                    r.runs,
                    if r.runs == 1 { "" } else { "s" },
                    r.times.map(|t| format!(" of {t}")).unwrap_or_default(),
                    if r.paused {
                        "paused".to_string()
                    } else {
                        format!("next in {}", spoken(next))
                    },
                    shown
                )
            }
        }
    }

    /// The prompt due now, if any (the loop first): counted as a run and
    /// scheduled again a full interval from now, so missed ticks fold into
    /// one. A loop that made its last run is removed, with a note.
    pub fn due(&mut self, now: Instant) -> Option<(Kind, String, Option<String>)> {
        for kind in [Kind::Loop, Kind::Heartbeat] {
            let slot = self.slot(kind);
            let Some(r) = slot.as_mut() else {
                continue;
            };
            if r.paused || now < r.next {
                continue;
            }
            r.runs += 1;
            r.next = now + r.every;
            let prompt = r.turn_text();
            let restored = std::mem::take(&mut r.restored).then(|| {
                format!(
                    "{} resumed after a restart: {}",
                    capital(kind.word()),
                    crate::live::preview(&r.prompt, 60)
                )
            });
            let last = r.times.is_some_and(|t| r.runs >= t);
            let finished = if last {
                let runs = r.runs;
                *slot = None;
                Some(format!(
                    "{} finished: it made its {runs} runs.",
                    capital(kind.word())
                ))
            } else {
                None
            };
            let note = match (restored, finished) {
                (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
                (a, b) => a.or(b),
            };
            return Some((kind, prompt, note));
        }
        None
    }

    /// After a run's reply: a loop with `--until` ends when the reply
    /// contains its text; a self-paced loop takes the wait the reply asks
    /// for (double the last when it asks for none). What to tell the user,
    /// if anything.
    pub fn after_run(&mut self, kind: Kind, reply: &str, now: Instant) -> Option<String> {
        let slot = self.slot(kind);
        let r = slot.as_mut()?;
        if let Some(until) = &r.until
            && reply.to_lowercase().contains(&until.to_lowercase())
        {
            let note = format!(
                "{} finished: the reply contained \"{until}\" (after {} run{}).",
                capital(kind.word()),
                r.runs,
                if r.runs == 1 { "" } else { "s" }
            );
            *slot = None;
            return Some(note);
        }
        if r.paced {
            r.every =
                suggested_wait(reply).unwrap_or_else(|| (r.every * 2).clamp(PACED_MIN, PACED_MAX));
            r.next = now + r.every;
        }
        None
    }

    /// When the next prompt is due (`None`: nothing stands, or all paused).
    pub fn next_due(&self) -> Option<Instant> {
        [&self.looped, &self.heartbeat]
            .into_iter()
            .flatten()
            .filter(|r| !r.paused)
            .map(|r| r.next)
            .min()
    }

    /// For the status line and the dock: `↻ 5m` / `♥ 30m`.
    pub fn badge(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(r) = self.looped.as_ref().filter(|r| !r.paused) {
            parts.push(format!("↻ loop {}", spoken(r.every)));
        }
        if let Some(r) = self.heartbeat.as_ref().filter(|r| !r.paused) {
            parts.push(format!("♥ {}", spoken(r.every)));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

fn capital(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

// ---- chat rooms ----

/// Where a room's repeating prompts belong: platform, room, the person who
/// set them (their turns run as theirs).
type RoomKey = (String, String, String);

static ROOMS: Mutex<Option<HashMap<RoomKey, Repeats>>> = Mutex::new(None);

/// `!loop …` / `!heartbeat …` in a chat room.
pub fn room_command(
    platform: &str,
    room: &str,
    sender: &str,
    kind: Kind,
    args: &str,
    prefix: &str,
) -> String {
    let mut rooms = ROOMS.lock().unwrap_or_else(|e| e.into_inner());
    let map = rooms.get_or_insert_with(HashMap::new);
    let key = (platform.to_string(), room.to_string(), sender.to_string());
    let repeats = map.entry(key.clone()).or_default();
    let before = repeats.clone();
    let mut reply = repeats.command(kind, args, prefix, Instant::now());
    // A chat command is never repeated (`!new` every ten minutes).
    let prompt = match kind {
        Kind::Loop => repeats.looped.as_ref(),
        Kind::Heartbeat => repeats.heartbeat.as_ref(),
    }
    .map(|r| r.prompt.clone());
    if let Some(prompt) = prompt
        && oscar_gateway::commands::parse(&prompt).is_some()
    {
        *repeats = before;
        reply = format!(
            "A {} repeats a message, not a command like {}.",
            kind.word(),
            prompt.split_whitespace().next().unwrap_or("")
        );
    }
    if repeats.looped.is_none() && repeats.heartbeat.is_none() {
        map.remove(&key);
    }
    reply
}

/// A room's repeats as they are now (for keeping them, see `standing.rs`).
pub fn room_snapshot(platform: &str, room: &str, sender: &str) -> Option<Repeats> {
    let rooms = ROOMS.lock().unwrap_or_else(|e| e.into_inner());
    rooms
        .as_ref()?
        .get(&(platform.to_string(), room.to_string(), sender.to_string()))
        .cloned()
}

/// Put back a room's kept repeats after a restart (what was set since
/// stays).
pub fn room_restore(platform: &str, room: &str, sender: &str, repeats: Repeats) {
    if repeats.looped.is_none() && repeats.heartbeat.is_none() {
        return;
    }
    let mut rooms = ROOMS.lock().unwrap_or_else(|e| e.into_inner());
    rooms
        .get_or_insert_with(HashMap::new)
        .entry((platform.to_string(), room.to_string(), sender.to_string()))
        .or_insert(repeats);
}

/// After a room's run replied: see [`Repeats::after_run`].
pub fn room_after(
    platform: &str,
    room: &str,
    sender: &str,
    kind: Kind,
    reply: &str,
) -> Option<String> {
    let mut rooms = ROOMS.lock().unwrap_or_else(|e| e.into_inner());
    let map = rooms.as_mut()?;
    let key = (platform.to_string(), room.to_string(), sender.to_string());
    let repeats = map.get_mut(&key)?;
    let note = repeats.after_run(kind, reply, Instant::now());
    if repeats.looped.is_none() && repeats.heartbeat.is_none() {
        map.remove(&key);
    }
    note
}

/// The prompts due now on `platform`: (room, sender, prompt, a note to post
/// first, which of the two it is). The caller runs each as a turn of that
/// person's conversation when it is idle (and skips it otherwise: it comes
/// again a full interval later).
pub fn room_due(platform: &str) -> Vec<(String, String, String, Option<String>, Kind)> {
    let mut rooms = ROOMS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(map) = rooms.as_mut() else {
        return Vec::new();
    };
    let now = Instant::now();
    let mut out = Vec::new();
    for ((p, room, sender), repeats) in map.iter_mut() {
        if p != platform {
            continue;
        }
        if let Some((kind, prompt, note)) = repeats.due(now) {
            out.push((room.clone(), sender.clone(), prompt, note, kind));
        }
    }
    map.retain(|_, r| r.looped.is_some() || r.heartbeat.is_some());
    out
}

/// How often a gateway looks for due prompts.
pub const ROOM_TICK: Duration = Duration::from_secs(10);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals_read_like_people_write_them() {
        assert_eq!(parse_interval("30s"), Some(Duration::from_secs(30)));
        assert_eq!(parse_interval("5m"), Some(Duration::from_secs(300)));
        assert_eq!(parse_interval("2H"), Some(Duration::from_secs(7200)));
        assert_eq!(parse_interval("90"), Some(Duration::from_secs(90)));
        assert_eq!(parse_interval("1d"), Some(Duration::from_secs(86_400)));
        assert_eq!(parse_interval("0m"), None);
        assert_eq!(parse_interval("soon"), None);
        assert_eq!(parse_interval("5w"), None);
        assert_eq!(spoken(Duration::from_secs(90)), "1m 30s");
        assert_eq!(spoken(Duration::from_secs(3600)), "1h");
    }

    #[test]
    fn a_loop_repeats_until_stopped_or_out_of_runs_and_folds_missed_ticks() {
        let t0 = Instant::now();
        let mut r = Repeats::default();
        assert!(
            r.command(Kind::Loop, "", "/", t0)
                .contains("No loop is set")
        );
        assert!(
            r.command(Kind::Loop, "10s ping", "/", t0)
                .contains("at most every 30s")
        );
        assert!(r.command(Kind::Loop, "5m", "/", t0).starts_with("usage"));
        assert!(
            r.command(Kind::Loop, "5m /compress", "/", t0)
                .contains("not a command")
        );
        let set = r.command(Kind::Loop, "5m check the deploy --times 2", "/", t0);
        assert!(set.contains("every 5m, at most 2 runs"), "{set}");
        assert!(r.due(t0).is_none(), "not yet");
        // Fifteen minutes later: one run, not three.
        let late = t0 + Duration::from_secs(900);
        let (kind, prompt, note) = r.due(late).unwrap();
        assert_eq!(
            (kind, prompt.as_str(), note),
            (Kind::Loop, "check the deploy", None)
        );
        assert!(r.due(late).is_none(), "missed ticks fold into one");
        assert!(r.badge().unwrap().contains("loop 5m"));
        let status = r.command(Kind::Loop, "status", "/", late);
        assert!(
            status.contains("1 run of 2") && status.contains("next in 5m"),
            "{status}"
        );
        // Paused: nothing comes; resumed: a full interval later.
        r.command(Kind::Loop, "pause", "/", late);
        assert!(r.due(late + Duration::from_secs(600)).is_none());
        let later = late + Duration::from_secs(600);
        assert!(
            r.command(Kind::Loop, "resume", "/", later)
                .contains("next run in 5m")
        );
        let (_, _, note) = r.due(later + Duration::from_secs(300)).unwrap();
        assert!(note.unwrap().contains("made its 2 runs"));
        assert!(r.looped.is_none(), "done");
        // Stop ends one at once.
        r.command(Kind::Loop, "1m tick", "!", t0);
        assert!(
            r.command(Kind::Loop, "stop", "!", t0)
                .contains("stopped after 0 runs")
        );
        assert!(r.command(Kind::Loop, "stop", "!", t0).contains("No loop"));
    }

    #[test]
    fn a_heartbeat_has_a_default_check_in_and_its_own_floor() {
        let t0 = Instant::now();
        let mut r = Repeats::default();
        assert!(
            r.command(Kind::Heartbeat, "every 30s", "/", t0)
                .contains("every 1m")
        );
        let set = r.command(Kind::Heartbeat, "every 30m", "/", t0);
        assert!(set.contains("Heartbeat set: every 30m"), "{set}");
        let (kind, prompt, _) = r.due(t0 + Duration::from_secs(1800)).unwrap();
        assert_eq!(kind, Kind::Heartbeat);
        assert!(prompt.starts_with("[Heartbeat"));
        assert!(r.heartbeat.is_some(), "a heartbeat has no run limit");
        r.command(Kind::Heartbeat, "15m look at the build", "/", t0);
        assert_eq!(r.heartbeat.as_ref().unwrap().prompt, "look at the build");
        assert!(
            r.command(Kind::Heartbeat, "clear", "/", t0)
                .contains("stopped")
        );
    }

    #[test]
    fn a_loop_ends_when_a_reply_contains_its_until_text() {
        let t0 = Instant::now();
        let mut r = Repeats::default();
        let set = r.command(
            Kind::Loop,
            "5m check the build --until build is green --times 9",
            "/",
            t0,
        );
        assert!(
            set.contains("every 5m, at most 9 runs, until a reply contains \"build is green\""),
            "{set}"
        );
        let looped = r.looped.as_ref().unwrap();
        assert_eq!(looped.prompt, "check the build");
        let (_, text, _) = r.due(t0 + Duration::from_secs(300)).unwrap();
        assert!(text.starts_with(
            "check the build\n\n[Loop: it stops once your reply contains \"build is green\""
        ));
        assert!(
            r.command(Kind::Loop, "", "/", t0)
                .contains("(until \"build is green\")")
        );
        assert_eq!(r.after_run(Kind::Loop, "still red", t0), None);
        assert!(r.looped.is_some());
        let note = r
            .after_run(Kind::Loop, "The Build Is Green now.", t0)
            .unwrap();
        assert!(note.contains("finished: the reply contained"), "{note}");
        assert!(r.looped.is_none());
        assert!(
            r.command(Kind::Loop, "5m x --until", "/", t0)
                .starts_with("usage")
        );
        // Heartbeats have no `--until`: the words stay in the prompt.
        r.command(Kind::Heartbeat, "every 1h look --until x", "/", t0);
        assert_eq!(r.heartbeat.as_ref().unwrap().prompt, "look --until x");
    }

    #[test]
    fn a_loop_with_no_interval_paces_itself_within_bounds() {
        let t0 = Instant::now();
        let mut r = Repeats::default();
        let set = r.command(Kind::Loop, "watch the migration", "/", t0);
        assert!(set.contains("self-paced"), "{set}");
        assert!(set.contains("First run in 1m"), "{set}");
        let (_, text, _) = r.due(t0 + PACED_MIN).unwrap();
        assert!(text.contains("next: <interval>"), "{text}");
        // The reply asks for ten minutes.
        let t1 = t0 + PACED_MIN;
        r.after_run(Kind::Loop, "Half done.\n\nnext: 10m", t1);
        let looped = r.looped.as_ref().unwrap();
        assert_eq!(looped.every, Duration::from_secs(600));
        assert_eq!(looped.next, t1 + Duration::from_secs(600));
        assert!(
            r.command(Kind::Loop, "status", "/", t1)
                .contains("self-paced, now every 10m")
        );
        // Out of bounds is clamped; no suggestion doubles the wait.
        r.after_run(Kind::Loop, "**Next: 5 hours**", t1);
        assert_eq!(r.looped.as_ref().unwrap().every, PACED_MAX);
        r.after_run(Kind::Loop, "next: 5s", t1);
        assert_eq!(r.looped.as_ref().unwrap().every, PACED_MIN);
        r.after_run(Kind::Loop, "nothing new", t1);
        assert_eq!(r.looped.as_ref().unwrap().every, PACED_MIN * 2);
        assert_eq!(suggested_wait("next: soon"), None);
        assert_eq!(suggested_wait("the next step: 2m"), None);
        // A fixed loop keeps its interval whatever the reply says.
        r.command(Kind::Loop, "5m fixed", "/", t0);
        r.after_run(Kind::Loop, "next: 30m", t0);
        assert_eq!(r.looped.as_ref().unwrap().every, Duration::from_secs(300));
    }

    #[test]
    fn rooms_keep_their_own_and_the_ticker_finds_what_is_due() {
        let reply = room_command("telegram", "42", "u1", Kind::Loop, "1m ping", "!");
        assert!(reply.contains("Loop set"), "{reply}");
        assert!(room_due("telegram").is_empty(), "not yet");
        assert!(room_due("matrix").is_empty());
        {
            let mut rooms = ROOMS.lock().unwrap();
            let r = rooms
                .as_mut()
                .unwrap()
                .get_mut(&("telegram".into(), "42".into(), "u1".into()))
                .unwrap();
            r.looped.as_mut().unwrap().next = Instant::now();
        }
        let due = room_due("telegram");
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].0, "42");
        assert_eq!(due[0].2, "ping");
        assert!(room_command("telegram", "42", "u1", Kind::Loop, "stop", "!").contains("stopped"));
        assert!(room_command("telegram", "42", "u2", Kind::Loop, "", "!").contains("No loop"));
    }
}
