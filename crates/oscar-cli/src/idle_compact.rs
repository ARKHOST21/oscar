//! Idle compaction (`idle_compact_after_seconds`, default 0 = off): a
//! session picked up again after at least that long without activity is
//! compacted before the first reply, so a conversation you come back to
//! hours later does not re-send its whole stale history on every turn.
//!
//! The surfaces arm the agent when they load a stored session (the chats
//! on resume, `oscar run --session`/`--continue`, each chat-gateway
//! message); the loop does the rest with the guards of automatic
//! compaction, and leaves a conversation alone that is already as small as
//! compaction would make it (see `oscar_core::Agent::compact_before_next_turn`).

use crate::Cfg;
use oscar_core::{Agent, Approver, Provider, Toolbox};
use oscar_state::Store;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// `idle_compact_after_seconds` as configured; `None` when off.
pub fn after(cfg: &Cfg) -> Option<Duration> {
    crate::connectors::Lookup::load(&cfg.home)
        .get("OSCAR_IDLE_COMPACT_AFTER_SECONDS")
        .and_then(|raw| raw.trim().replace('_', "").parse::<u64>().ok())
        .filter(|n| *n > 0)
        .map(|n| Duration::from_secs(n.min(30 * 86_400)))
}

/// Whether a session last active at `updated_at` (RFC 3339) has been idle
/// for at least `after` at `now`.
pub fn idle_since(updated_at: &str, now: chrono::DateTime<chrono::Utc>, after: Duration) -> bool {
    let Ok(at) = chrono::DateTime::parse_from_rfc3339(updated_at) else {
        return false;
    };
    (now - at.with_timezone(&chrono::Utc))
        .to_std()
        .is_ok_and(|idle| idle >= after)
}

/// Arm `agent` (whose history was just loaded from `session`) to compact
/// before its next turn when the session has been idle long enough.
/// Returns whether it was armed.
pub fn arm<P: Provider, B: Toolbox, A: Approver>(
    agent: &mut Agent<P, B, A>,
    cfg: &Cfg,
    store: &Arc<Mutex<Store>>,
    session: &str,
) -> bool {
    let Some(after) = after(cfg) else {
        return false;
    };
    if agent.history().is_empty() {
        return false;
    }
    let updated = store
        .lock()
        .ok()
        .and_then(|s| s.session_info(session).ok().flatten())
        .map(|info| info.updated_at);
    let due = updated.is_some_and(|at| idle_since(&at, chrono::Utc::now(), after));
    if due {
        tracing::debug!(
            session,
            "idle for {}s or more: compacting first",
            after.as_secs()
        );
        agent.compact_before_next_turn();
    }
    due
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idleness_is_measured_from_the_last_activity() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-23T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let hour = Duration::from_secs(3600);
        assert!(idle_since("2026-11-23T10:59:59Z", now, hour));
        assert!(idle_since("2026-11-23T11:00:00+00:00", now, hour));
        assert!(!idle_since("2026-11-23T11:30:00Z", now, hour));
        assert!(!idle_since("2026-11-23T13:00:00Z", now, hour), "the future");
        assert!(!idle_since("not a time", now, hour));
    }
}
