//! Prompt-cache keep-warm for the terminal chats (`cache_keep_warm = off |
//! <minutes>`, off by default; Anthropic's API only).
//!
//! Anthropic keeps a cached prompt for its TTL (five minutes, or an hour)
//! after it was last read. A person who thinks longer than that between
//! two messages makes the next request pay the full input price again.
//! With keep-warm on, while the chat is idle, Oscar re-reads the
//! conversation through the cache shortly before it would expire: one
//! request with the same prefix (system prompt, tools, history) and a
//! one-token answer, priced as a cache read. It stops when the next turn
//! starts, after `cache_keep_warm` minutes of idleness, or after
//! [`MAX_PINGS`] pings in the session; each ping's cost is recorded with
//! the session and shown.

use crate::Cfg;
use oscar_core::{CacheTtl, CompletionRequest, Provider};
use oscar_state::Store;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Pings one session may make in all.
pub const MAX_PINGS: u32 = 10;
/// The longest idle stretch kept warm, in minutes.
pub const MAX_MINUTES: u64 = 240;
/// How long before the cache would expire a ping is sent.
const MARGIN: Duration = Duration::from_secs(30);

/// `cache_keep_warm`: `None` when off, else the minutes of idleness to keep
/// the cache warm for (`30`, `30m`, `30 minutes`).
pub fn parse(value: &str) -> Result<Option<u64>, String> {
    let v = value.trim().to_ascii_lowercase();
    if matches!(v.as_str(), "" | "off" | "no" | "false" | "0") {
        return Ok(None);
    }
    let number = v
        .trim_end_matches("minutes")
        .trim_end_matches("minute")
        .trim_end_matches("min")
        .trim_end_matches('m')
        .trim();
    match number.parse::<u64>() {
        Ok(n) if (1..=MAX_MINUTES).contains(&n) => Ok(Some(n)),
        _ => Err(format!(
            "must be off or a number of minutes from 1 to {MAX_MINUTES}"
        )),
    }
}

/// The minutes to keep a chat's cache warm, when keep-warm is on and the
/// chat's provider is Anthropic's API (with prompt caching on).
pub fn minutes(cfg: &Cfg) -> Option<u64> {
    if cfg.settings.provider_id() != Some(oscar_providers::ProviderId::Anthropic) {
        return None;
    }
    let lookup = crate::connectors::Lookup::load(&cfg.home);
    let raw = lookup.get("OSCAR_CACHE_KEEP_WARM")?;
    match parse(&raw) {
        Ok(minutes) => minutes,
        Err(e) => {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| tracing::warn!("cache_keep_warm {e}; keep-warm is off"));
            None
        }
    }
}

/// When the pings go out: shortly before each expiry, while the idle
/// stretch lasts. Offsets from the end of the turn.
pub fn plan(ttl: CacheTtl, minutes: u64, left: u32) -> Vec<Duration> {
    let ttl = match ttl {
        CacheTtl::Short => Duration::from_secs(5 * 60),
        CacheTtl::Long => Duration::from_secs(60 * 60),
    };
    let every = ttl.saturating_sub(MARGIN).max(Duration::from_secs(30));
    let until = Duration::from_secs(minutes * 60);
    let mut out = Vec::new();
    let mut at = every;
    // A ping keeps the cache for one more TTL: none is needed once what is
    // left of the stretch is covered.
    while at + MARGIN < until && (out.len() as u32) < left {
        out.push(at);
        at += every;
    }
    out
}

/// What a ping is told to say: a line for the person.
pub type Note = Arc<dyn Fn(String) + Send + Sync>;

/// The keep-warm of one chat session.
#[derive(Default)]
pub struct KeepWarm {
    task: Mutex<Option<tokio::task::AbortHandle>>,
    /// Pings made in the session last kept warm.
    used: Arc<AtomicU32>,
    /// That session: another one starts the count again.
    session: Mutex<String>,
    /// Time runs this many times faster (tests); 0 is 1.
    speed: u32,
}

impl KeepWarm {
    /// Stop pinging (a turn starts, the chat ends).
    pub fn disarm(&self) {
        if let Some(task) = self.task.lock().ok().and_then(|mut t| t.take()) {
            task.abort();
        }
    }

    /// After a turn: keep `request`'s prefix warm for `minutes` of
    /// idleness. Each ping's usage is recorded with `session`, and `note`
    /// says what it cost.
    #[allow(clippy::too_many_arguments)]
    pub fn arm(
        &self,
        minutes: u64,
        provider: Arc<dyn Provider>,
        request: CompletionRequest,
        model: String,
        store: Arc<Mutex<Store>>,
        session: String,
        note: Note,
    ) {
        self.disarm();
        if let Ok(mut last) = self.session.lock()
            && *last != session
        {
            *last = session.clone();
            self.used.store(0, Ordering::SeqCst);
        }
        let left = MAX_PINGS.saturating_sub(self.used.load(Ordering::SeqCst));
        let speed = self.speed.max(1);
        let plan: Vec<Duration> = plan(request.cache_ttl, minutes, left)
            .into_iter()
            .map(|at| at / speed)
            .collect();
        if plan.is_empty() {
            return;
        }
        let used = self.used.clone();
        let task = tokio::spawn(async move {
            let started = tokio::time::Instant::now();
            for at in plan {
                tokio::time::sleep_until(started + at).await;
                let n = used.fetch_add(1, Ordering::SeqCst) + 1;
                if n > MAX_PINGS {
                    return;
                }
                let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
                match provider.complete(request.clone(), tx).await {
                    Ok(done) => {
                        let cost = oscar_core::cost_usd(&model, done.usage);
                        if let Ok(store) = store.lock() {
                            let _ =
                                store.record_model_usage(&session, Some(&model), done.usage, cost);
                        }
                        note(format!(
                            "kept the prompt cache warm ({n}/{MAX_PINGS}): {} cached tokens read, {}",
                            done.usage.cached_tokens,
                            cost.map(oscar_core::format_usd)
                                .unwrap_or_else(|| "cost unknown".into())
                        ));
                    }
                    Err(e) => {
                        note(format!(
                            "keeping the prompt cache warm failed ({}); stopped",
                            oscar_core::redact(&e.to_string())
                        ));
                        return;
                    }
                }
            }
        });
        if let Ok(mut slot) = self.task.lock() {
            *slot = Some(task.abort_handle());
        }
    }
}

/// The full-screen chat's keep-warm (there is one such chat per process).
pub fn screen() -> &'static KeepWarm {
    static ONE: std::sync::OnceLock<KeepWarm> = std::sync::OnceLock::new();
    ONE.get_or_init(KeepWarm::default)
}

impl Drop for KeepWarm {
    fn drop(&mut self) {
        self.disarm();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_parse() {
        assert_eq!(parse("off"), Ok(None));
        assert_eq!(parse(""), Ok(None));
        assert_eq!(parse("0"), Ok(None));
        assert_eq!(parse("30"), Ok(Some(30)));
        assert_eq!(parse("15m"), Ok(Some(15)));
        assert_eq!(parse("20 minutes"), Ok(Some(20)));
        assert!(parse("forever").is_err());
        assert!(parse("1000").is_err());
    }

    #[test]
    fn pings_go_out_before_each_expiry_and_are_capped() {
        let m = |secs: u64| Duration::from_secs(secs);
        // Five minutes of cache, 20 minutes idle: at 4:30, 9:00, 13:30 and
        // 18:00 (which covers the rest of the stretch).
        assert_eq!(
            plan(CacheTtl::Short, 20, 10),
            vec![m(270), m(540), m(810), m(1080)]
        );
        assert_eq!(plan(CacheTtl::Short, 20, 2).len(), 2);
        assert!(plan(CacheTtl::Short, 20, 0).is_empty());
        // An hour of cache covers 30 idle minutes on its own.
        assert!(plan(CacheTtl::Long, 30, 10).is_empty());
        assert_eq!(plan(CacheTtl::Long, 90, 10), vec![m(3570)]);
        assert!(plan(CacheTtl::Short, 4, 10).is_empty());
    }

    struct Counting(Arc<AtomicU32>);

    #[async_trait::async_trait]
    impl Provider for Counting {
        fn name(&self) -> &str {
            "counting"
        }

        async fn complete(
            &self,
            request: CompletionRequest,
            _tx: tokio::sync::mpsc::UnboundedSender<oscar_core::Delta>,
        ) -> Result<oscar_core::Completion, oscar_core::ProviderError> {
            assert_eq!(request.max_tokens, 1);
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(oscar_core::Completion {
                message: oscar_core::Message::assistant("ok", Vec::new()),
                usage: oscar_core::Usage {
                    prompt_tokens: 10,
                    completion_tokens: 1,
                    cached_tokens: 9000,
                    cache_write_tokens: 0,
                    cache_write_1h_tokens: 0,
                },
                stop: oscar_core::StopReason::EndTurn,
            })
        }
    }

    async fn until(calls: &AtomicU32, n: u32) {
        for _ in 0..500 {
            if calls.load(Ordering::SeqCst) >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("only {} pings", calls.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn pings_are_recorded_shown_and_stop_with_the_next_turn() {
        let calls = Arc::new(AtomicU32::new(0));
        let store = Arc::new(Mutex::new(Store::in_memory().unwrap()));
        let session = store.lock().unwrap().create_session("m", "/w").unwrap();
        let notes: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = notes.clone();
        // A second is a millisecond here.
        let mut warm = KeepWarm::default();
        warm.speed = 1000;
        let mut request = CompletionRequest::new("claude-x", vec![]);
        request.max_tokens = 1;
        let provider: Arc<dyn Provider> = Arc::new(Counting(calls.clone()));
        // Ten idle minutes of a five-minute cache: two pings, no more.
        warm.arm(
            10,
            provider.clone(),
            request.clone(),
            "claude-x".into(),
            store.clone(),
            session.clone(),
            Arc::new(move |n| seen.lock().unwrap().push(n)),
        );
        until(&calls, 2).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(
            notes.lock().unwrap()[0].contains("9000 cached tokens"),
            "{notes:?}"
        );
        let (prompt, completion, cached, _, _) =
            store.lock().unwrap().usage_totals(&session).unwrap();
        assert_eq!((prompt, completion, cached), (20, 2, 18000));

        // The next turn starts: no more pings.
        warm.arm(
            60,
            provider.clone(),
            request.clone(),
            "claude-x".into(),
            store.clone(),
            session.clone(),
            Arc::new(|_| {}),
        );
        until(&calls, 3).await;
        warm.disarm();
        let at_stop = calls.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(calls.load(Ordering::SeqCst), at_stop);

        // The session's cap holds across idle stretches.
        warm.used.store(MAX_PINGS, Ordering::SeqCst);
        warm.arm(
            60,
            provider.clone(),
            request.clone(),
            "claude-x".into(),
            store.clone(),
            session,
            Arc::new(|_| {}),
        );
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(calls.load(Ordering::SeqCst), at_stop);
        // Another session starts the count again.
        let other = store.lock().unwrap().create_session("m", "/w").unwrap();
        warm.arm(
            6,
            provider,
            request,
            "claude-x".into(),
            store,
            other,
            Arc::new(|_| {}),
        );
        until(&calls, at_stop + 1).await;
    }
}
