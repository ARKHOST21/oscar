//! Steering a running turn from the outside: what a surface does when the
//! user types while Oscar works.
//!
//! A [`TurnControl`] is shared between an [`crate::Agent`] and the surface
//! that drives it (the full-screen chat, the line chat, a chat gateway). The
//! surface keeps a clone and calls:
//!
//! - [`TurnControl::redirect`]: the user's message replaces what the turn was
//!   doing. A model request in flight is cancelled and asked again with the
//!   message added; a running tool finishes first, except a foreground shell
//!   command, which steps aside into the background (see
//!   [`TurnControl::detach_requested`]). Messages that arrive close together
//!   are folded into one redirect.
//! - [`TurnControl::steer`]: the message joins the running turn after the
//!   next batch of tool results, without a restart. Only once the turn has
//!   run tools; otherwise the caller queues it instead.
//! - [`TurnControl::stop`]: the turn ends now; a running tool is cut off.
//!
//! A tool that only waits (on a background process, on a helper) ends its
//! wait when a redirect or a steer arrives (see
//! [`TurnControl::message_arrived`]): the message is read at once, and the
//! work waited on goes on.
//!
//! What the turn did not take (a steer that never found a tool result, a
//! redirect that arrived as the final answer was written) is handed back by
//! [`TurnControl::take_leftover`], for the surface to run as the next turn,
//! so nothing the user typed is lost and no two turns ever overlap.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// What Enter does while a turn runs (`busy_input_mode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BusyMode {
    /// The message redirects the running turn (the default).
    #[default]
    Interrupt,
    /// The message waits and becomes the next turn.
    Queue,
    /// The message joins the running turn after the next tool result.
    Steer,
}

impl BusyMode {
    /// `interrupt` (also `redirect`), `queue` or `steer`; anything else is
    /// `None`.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "interrupt" | "redirect" => Some(Self::Interrupt),
            "queue" => Some(Self::Queue),
            "steer" => Some(Self::Steer),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Interrupt => "interrupt",
            Self::Queue => "queue",
            Self::Steer => "steer",
        }
    }

    /// The verb a status line shows for Enter (`redirect`, `queue`, `steer`).
    pub fn verb(self) -> &'static str {
        match self {
            Self::Interrupt => "redirect",
            Self::Queue => "queue",
            Self::Steer => "steer",
        }
    }
}

/// Whether the running turn took a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// The running turn has it.
    Yes,
    /// No turn is running, or this one cannot take it now (a steer before
    /// any tool ran): the caller queues it or starts a turn with it.
    No,
}

/// Messages that arrive within this long of each other are folded into one
/// redirect instead of restarting the request once per message.
pub const DEFAULT_BURST_WINDOW: Duration = Duration::from_millis(700);

#[derive(Default)]
struct State {
    running: bool,
    /// The running turn has run a batch of tools: a steer can land.
    tool_loop: bool,
    /// Folded redirect text, and when the newest part arrived.
    redirect: Option<(String, Instant)>,
    steers: Vec<String>,
    /// The model went on without answering a question the user sent during
    /// this turn: it is reminded at the next tool boundary, and a tool that
    /// only waits ends its wait for it.
    owed: bool,
    stop: bool,
    /// Notes for the model that did not come from the user (a background
    /// process finished): given to the running turn at its next tool
    /// boundary, or with the next turn.
    notes: Vec<String>,
}

struct Inner {
    state: Mutex<State>,
    /// Woken when a redirect or a stop arrives.
    wake: tokio::sync::Notify,
    /// Bumped on every redirect and steer: a foreground command listening
    /// steps aside on a redirect; a tool that only waits ends its wait on
    /// either.
    arrived: tokio::sync::watch::Sender<u64>,
    burst: Mutex<Duration>,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            wake: tokio::sync::Notify::new(),
            arrived: tokio::sync::watch::channel(0).0,
            burst: Mutex::new(DEFAULT_BURST_WINDOW),
        }
    }
}

/// A handle on the turns of one agent. Cheap to clone; every clone controls
/// the same agent.
#[derive(Clone, Default)]
pub struct TurnControl {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for TurnControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.state();
        f.debug_struct("TurnControl")
            .field("running", &state.running)
            .field("redirect", &state.redirect.is_some())
            .field("steers", &state.steers.len())
            .field("stop", &state.stop)
            .finish()
    }
}

/// One turn's hold on the control: the turn is running while it lives.
pub struct Running {
    control: TurnControl,
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut state = self.control.state();
        state.running = false;
        state.tool_loop = false;
        state.owed = false;
        state.stop = false;
    }
}

impl TurnControl {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold messages arriving within `window` of each other into one
    /// redirect (default [`DEFAULT_BURST_WINDOW`]).
    pub fn with_burst_window(self, window: Duration) -> Self {
        *self.inner.burst.lock().unwrap_or_else(|e| e.into_inner()) = window;
        self
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Nothing here is left half-written by a panic.
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn burst(&self) -> Duration {
        *self.inner.burst.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a turn is running now.
    pub fn is_running(&self) -> bool {
        self.state().running
    }

    /// Whether the running turn has run tools, so a steer would land.
    pub fn accepts_steer(&self) -> bool {
        let state = self.state();
        state.running && state.tool_loop
    }

    /// The user's message redirects the running turn. [`Taken::No`] when
    /// no turn is running: the caller starts one with the message.
    pub fn redirect(&self, text: impl Into<String>) -> Taken {
        let text = text.into();
        {
            let mut state = self.state();
            if !state.running || state.stop {
                return Taken::No;
            }
            let now = Instant::now();
            state.redirect = Some(match state.redirect.take() {
                Some((earlier, _)) => (format!("{earlier}\n\n{text}"), now),
                None => (text, now),
            });
        }
        self.inner.arrived.send_modify(|n| *n += 1);
        self.inner.wake.notify_waiters();
        Taken::Yes
    }

    /// The user's message joins the running turn after its next batch of
    /// tool results. [`Taken::No`] when no turn runs or it has not run a
    /// tool yet: the caller queues the message instead.
    pub fn steer(&self, text: impl Into<String>) -> Taken {
        {
            let mut state = self.state();
            if !state.running || !state.tool_loop || state.stop {
                return Taken::No;
            }
            state.steers.push(text.into());
        }
        self.inner.arrived.send_modify(|n| *n += 1);
        Taken::Yes
    }

    /// A message that joins the running turn after its next batch of tool
    /// results, even when no tool has run yet; one the turn never takes
    /// comes back from [`TurnControl::take_leftover`]. For helpers, steered
    /// by the user from outside their turn. [`Taken::No`] when no turn runs.
    pub fn steer_soon(&self, text: impl Into<String>) -> Taken {
        {
            let mut state = self.state();
            if !state.running || state.stop {
                return Taken::No;
            }
            state.steers.push(text.into());
        }
        self.inner.arrived.send_modify(|n| *n += 1);
        Taken::Yes
    }

    /// End the running turn now. False when nothing runs.
    pub fn stop(&self) -> bool {
        {
            let mut state = self.state();
            if !state.running {
                return false;
            }
            state.stop = true;
        }
        self.inner.wake.notify_waiters();
        true
    }

    /// What the last turn did not take, joined: a redirect that came too
    /// late, steers that never met a tool result. The caller runs it as the
    /// next turn. `None` while a turn runs (it may still take them).
    pub fn take_leftover(&self) -> Option<String> {
        let mut state = self.state();
        if state.running {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        if let Some((text, _)) = state.redirect.take() {
            parts.push(text);
        }
        parts.append(&mut state.steers);
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    /// A note for the model that is not the user's words: the running turn
    /// gets it at its next tool boundary, an idle agent with its next turn.
    /// (Background-process reports have their own path, through the
    /// process registry.)
    pub fn note_for_model(&self, text: impl Into<String>) {
        self.state().notes.push(text.into());
    }

    /// For tools: resolves when the user redirects the running turn, so a
    /// long foreground command can step aside into the background instead
    /// of holding the redirect up. Never resolves on a stop (the tool is
    /// cut off then).
    pub fn detach_requested(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let mut rx = self.inner.arrived.subscribe();
        let control = self.clone();
        async move {
            loop {
                if control.state().redirect.is_some() {
                    return;
                }
                if rx.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        }
    }

    /// For tools that only wait (on a background process, on a helper):
    /// resolves when a message from the user waits for the turn, a
    /// redirect or a steer (at once if one does) or a question of theirs
    /// the model has not answered, so the wait ends and the model reads it
    /// now instead of after the wait. What was waited on
    /// goes on; nothing is lost. Never resolves on a stop (the tool is cut
    /// off then).
    pub fn message_arrived(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let mut rx = self.inner.arrived.subscribe();
        let control = self.clone();
        async move {
            loop {
                if control.message_waiting() {
                    return;
                }
                if rx.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        }
    }

    fn message_waiting(&self) -> bool {
        let state = self.state();
        state.redirect.is_some() || !state.steers.is_empty() || state.owed
    }

    // ---- the loop's side ----

    /// A turn starts; it runs until the returned guard is dropped. The agent
    /// calls this for each turn; a custom loop (or a test) may too.
    pub fn begin(&self) -> Running {
        let mut state = self.state();
        state.running = true;
        state.tool_loop = false;
        state.owed = false;
        state.stop = false;
        Running {
            control: self.clone(),
        }
    }

    pub(crate) fn set_tool_loop(&self) {
        self.state().tool_loop = true;
    }

    /// Whether the user waits for an answer the model has not given (see
    /// [`Unanswered`]).
    pub(crate) fn owe(&self, owed: bool) {
        let before = std::mem::replace(&mut self.state().owed, owed);
        if owed && !before {
            self.inner.arrived.send_modify(|n| *n += 1);
        }
    }

    pub(crate) fn stop_requested(&self) -> bool {
        self.state().stop
    }

    /// A redirect or a stop is waiting.
    pub(crate) fn interrupt_pending(&self) -> bool {
        let state = self.state();
        state.stop || state.redirect.is_some()
    }

    /// Resolves when a redirect or a stop is waiting (at once if one is).
    pub(crate) async fn interrupted(&self) {
        loop {
            let notified = self.inner.wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.interrupt_pending() {
                return;
            }
            notified.await;
        }
    }

    /// Resolves when a stop is waiting (at once if one is); a redirect does
    /// not count.
    pub(crate) async fn stopped(&self) {
        loop {
            let notified = self.inner.wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.stop_requested() {
                return;
            }
            notified.await;
        }
    }

    /// The waiting redirect, once no more of it arrived for the burst
    /// window. `None` when there is none, or a stop came meanwhile.
    pub(crate) async fn settled_redirect(&self) -> Option<String> {
        let window = self.burst();
        loop {
            let wait = {
                let mut state = self.state();
                if state.stop {
                    return None;
                }
                let (_, at) = state.redirect.as_ref()?;
                let quiet = at.elapsed();
                if quiet >= window {
                    return state.redirect.take().map(|(text, _)| text);
                }
                window - quiet
            };
            let notified = self.inner.wake.notified();
            let _ = tokio::time::timeout(wait, notified).await;
        }
    }

    pub(crate) fn take_steers(&self) -> Vec<String> {
        std::mem::take(&mut self.state().steers)
    }

    pub(crate) fn take_notes(&self) -> Vec<String> {
        std::mem::take(&mut self.state().notes)
    }
}

/// What the model is told with a redirect: the user interrupted, and their
/// message comes first. `asks`: what it is told about a question in it.
pub fn redirect_message(text: &str, cut_reply: bool, asks: Option<&str>) -> String {
    let cut = if cut_reply {
        " while you were replying (your unfinished reply was discarded)"
    } else {
        ""
    };
    let asks = asks.map(|a| format!(" {a}")).unwrap_or_default();
    format!(
        "[The user interrupted you{cut}. Their message below takes priority over what you were \
         doing: follow it. Tool results above are real and still stand; calls marked as not \
         run did not run.{asks}]\n\n{text}"
    )
}

/// What the model is told with a steer: a message that arrived while it
/// worked, to take into account without dropping the task.
pub fn steer_message(text: &str) -> String {
    steer_message_with(text, None)
}

/// [`steer_message`], with what it is told about a question in it.
pub(crate) fn steer_message_with(text: &str, asks: Option<&str>) -> String {
    let asks = asks.map(|a| format!(" {a}")).unwrap_or_default();
    format!(
        "[A message from the user arrived while you were working. Take it into account and \
         carry on with the task; it changes the task only where it says so.{asks}]\n\n{text}"
    )
}

/// Whether the user's message asks something: a question mark that ends a
/// word, outside quoted messages (`> …`), code and links. A question
/// written without one is left to the model's own reading.
pub fn asks(text: &str) -> bool {
    let mut fenced = false;
    text.lines().any(|line| {
        let line = line.trim();
        if line.starts_with("```") {
            fenced = !fenced;
            return false;
        }
        // The message a reply answers comes quoted before it.
        if fenced || line.starts_with('>') {
            return false;
        }
        // Outside `code`; a lone backtick opens none.
        let parts: Vec<&str> = line.split('`').collect();
        let last = parts.len() - 1;
        parts
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 2 == 0 || (*i == last && last % 2 == 1))
            .any(|(_, part)| part.split_whitespace().any(asking_word))
    })
}

fn asking_word(word: &str) -> bool {
    // Armenian puts its mark inside the word that asks.
    if word.contains('\u{55e}') {
        return true;
    }
    let end = word.trim_end_matches(|c: char| {
        matches!(
            c,
            '!' | '.' | '…' | ',' | ')' | ']' | '"' | '\'' | '*' | '_' | '~' | '”' | '’' | '»'
        ) || (!c.is_alphanumeric() && !c.is_ascii() && !matches!(c, '？' | '؟'))
    });
    // A link may end in one (`https://example.com/?`).
    end.ends_with(['?', '？', '؟']) && !end.contains("://")
        // Written without spaces around it, as Chinese and Japanese are.
        || word.contains('？')
}

/// How often the model is reminded of a question it went on without
/// answering, before it is left at that.
const REMINDERS: u8 = 2;

/// The questions the user sent while a turn ran, until the model writes
/// something back. Models tend to take such a question into account and
/// carry on without a word, so the user waits for an answer that never
/// comes: the question is marked as one when it is handed over, and a step
/// that only calls tools is followed by a reminder.
#[derive(Debug, Default)]
pub(crate) struct Unanswered {
    questions: Vec<String>,
    reminded: u8,
}

impl Unanswered {
    /// A message of the user joined the turn; what the model is told with
    /// it, when a question waits (this one, or an earlier one).
    pub(crate) fn heard(&mut self, text: &str) -> Option<String> {
        let earlier = self.quoted();
        let asks = asks(text);
        if asks {
            self.questions.push(own_words(text));
            self.reminded = 0;
        }
        let mut note = String::new();
        if asks {
            note.push_str("They ask something. ");
        }
        if !earlier.is_empty() {
            note.push_str(&format!(
                "They also still wait for an answer to {earlier}. "
            ));
        }
        (!note.is_empty()).then(|| format!("{note}{ANSWER_FIRST}"))
    }

    pub(crate) fn waiting(&self) -> bool {
        !self.questions.is_empty()
    }

    /// The model's reply is in: any text to the user (`said`) settles what
    /// was asked. Whether an answer is still owed.
    pub(crate) fn replied(&mut self, said: bool) -> bool {
        if said {
            *self = Self::default();
        }
        self.waiting()
    }

    /// After a step that only called tools: the reminder, a few times at
    /// most.
    pub(crate) fn reminder(&mut self) -> Option<String> {
        if self.questions.is_empty() {
            return None;
        }
        if self.reminded >= REMINDERS {
            tracing::warn!("the model did not answer a question sent during its turn");
            *self = Self::default();
            return None;
        }
        self.reminded += 1;
        Some(format!(
            "{REMINDER} {}. Nothing you wrote since has reached them. {ANSWER_FIRST}]",
            self.quoted()
        ))
    }

    fn quoted(&self) -> String {
        let quoted: Vec<String> = self.questions.iter().map(|q| format!("\"{q}\"")).collect();
        quoted.join(" and ")
    }
}

/// How the reminder of an open question starts.
const REMINDER: &str = "[Oscar: the user is still waiting for an answer to what they asked while \
                        you were working:";

const ANSWER_FIRST: &str = "Write them the answer now, in one or two plain sentences, before your \
                            next tool call: they see neither your tool calls nor your thinking. \
                            If you cannot tell yet, say so and what it depends on. The answer does \
                            not end the task: unless they ask you to stop, go on with it in the \
                            same message.";

/// The longest a question is quoted in a reminder.
const QUESTION_CHARS: usize = 400;

/// `text` on one line without the message it replies to, shortened.
fn own_words(text: &str) -> String {
    let words: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('>') && !l.starts_with("[The user is replying to") && *l != "]")
        .flat_map(str::split_whitespace)
        .collect();
    let line = words.join(" ");
    if line.chars().count() <= QUESTION_CHARS {
        return line;
    }
    // The end: a long message asks there more often than not.
    let skip = line.chars().count() - QUESTION_CHARS;
    format!("…{}", line.chars().skip(skip).collect::<String>())
}

/// Whether `text` is a user message that joins a turn already running (a
/// steer or a redirect, worded as above) rather than starting a new one.
pub fn joins_running_turn(text: &str) -> bool {
    text.starts_with("[The user interrupted you")
        || text.starts_with("[A message from the user arrived while you were working")
        || text.starts_with(REMINDER)
}

/// Notes for the model that are not the user's words.
pub fn notes_message(notes: &[String]) -> String {
    let mut out = String::from("[Oscar:");
    for note in notes {
        out.push(' ');
        out.push_str(note.trim());
    }
    out.push(']');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_parse_and_name_themselves() {
        assert_eq!(BusyMode::parse("Interrupt"), Some(BusyMode::Interrupt));
        assert_eq!(BusyMode::parse("redirect"), Some(BusyMode::Interrupt));
        assert_eq!(BusyMode::parse(" queue "), Some(BusyMode::Queue));
        assert_eq!(BusyMode::parse("steer"), Some(BusyMode::Steer));
        assert_eq!(BusyMode::parse("shout"), None);
        assert_eq!(BusyMode::default(), BusyMode::Interrupt);
        assert_eq!(BusyMode::Interrupt.verb(), "redirect");
    }

    #[test]
    fn a_question_is_told_from_other_messages() {
        for asked in [
            "but does it need a restart? Or how does that work",
            "what about this?",
            "really?!",
            "is that done?)",
            "ok (and the rest?) go on",
            "ça va ?",
            "is it ready? 🙂",
            "ready?🙂",
            "**which one?**",
            "这样可以吗？然后继续",
            "هل انتهيت؟",
            "Ինչպե՞ս է աշխատում",
            "does `a?b` work?",
            "it's `odd, no?",
            "[The user is replying to your earlier message, quoted — context, not the user's \
             words:\n> Done.\n]\n\nWhat about this?",
        ] {
            assert!(asks(asked), "{asked}");
        }
        for told in [
            "",
            "keep the old name please!",
            "use https://example.com/list?page=1",
            "open https://example.com/?",
            "the call is `a ? b : c`",
            "run this:\n```\nls file?\n```",
            "[The user is replying to your earlier message, quoted — context, not the user's \
             words:\n> Shall I go on?\n]\n\nyes",
        ] {
            assert!(!asks(told), "{told}");
        }
    }

    #[test]
    fn a_question_stays_open_until_something_is_written_back() {
        let mut open = Unanswered::default();
        assert_eq!(open.heard("use the other file"), None);
        assert!(!open.replied(false));
        assert_eq!(open.reminder(), None);

        let told = open.heard("does it need a restart?").unwrap();
        assert!(told.contains("They ask something"), "{told}");
        assert!(open.replied(false), "a step without a word answers nothing");
        let reminder = open.reminder().unwrap();
        assert!(
            reminder.contains("\"does it need a restart?\""),
            "{reminder}"
        );

        // A message that asks nothing does not hide the open question.
        let told = open.heard("keep the old name").unwrap();
        assert!(
            told.contains("wait for an answer to \"does it need a restart?\""),
            "{told}"
        );
        assert!(!told.contains("They ask something"), "{told}");
        assert!(!open.replied(true));
        assert_eq!(open.reminder(), None);

        // Reminded a few times, then left alone; a new question counts anew.
        open.heard("and the tests?");
        assert!(open.reminder().is_some());
        open.heard("hello?");
        assert!(open.reminder().is_some());
        assert!(open.reminder().is_some());
        assert_eq!(open.reminder(), None);
        assert!(!open.replied(false));
    }

    #[test]
    fn a_reminder_quotes_the_users_own_words_shortened() {
        let reply = "[The user is replying to their own earlier message, quoted — context, not \
                     the user's words:\n> /steer is it done?\n]\n\nWhat about this?";
        assert_eq!(own_words(reply), "What about this?");
        let long = own_words(&format!("{} is that ok?", "word ".repeat(300)));
        assert_eq!(long.chars().count(), QUESTION_CHARS + 1);
        assert!(long.starts_with('…') && long.ends_with("is that ok?"));
    }

    #[tokio::test]
    async fn an_owed_answer_ends_a_wait_but_moves_no_command_aside() {
        let control = TurnControl::new();
        let turn = control.begin();
        let soon = Duration::from_millis(50);
        assert!(
            tokio::time::timeout(soon, control.message_arrived())
                .await
                .is_err()
        );
        control.owe(true);
        assert!(
            tokio::time::timeout(soon, control.message_arrived())
                .await
                .is_ok()
        );
        assert!(
            tokio::time::timeout(soon, control.detach_requested())
                .await
                .is_err()
        );
        assert!(!control.interrupt_pending());
        control.owe(false);
        assert!(
            tokio::time::timeout(soon, control.message_arrived())
                .await
                .is_err()
        );
        // Never carried into the next turn.
        control.owe(true);
        drop(turn);
        let _turn = control.begin();
        assert!(
            tokio::time::timeout(soon, control.message_arrived())
                .await
                .is_err()
        );
        assert_eq!(control.take_leftover(), None);
    }

    #[test]
    fn nothing_is_taken_while_idle() {
        let control = TurnControl::new();
        assert_eq!(control.redirect("x"), Taken::No);
        assert_eq!(control.steer("x"), Taken::No);
        assert!(!control.stop());
        assert_eq!(control.take_leftover(), None);
    }

    #[test]
    fn steers_wait_for_a_tool_loop_and_leftovers_come_back_once() {
        let control = TurnControl::new();
        let running = control.begin();
        assert_eq!(control.steer("too early"), Taken::No);
        control.set_tool_loop();
        assert_eq!(control.steer("one"), Taken::Yes);
        assert_eq!(control.redirect("two"), Taken::Yes);
        assert_eq!(control.redirect("three"), Taken::Yes);
        assert_eq!(control.take_leftover(), None, "still running");
        drop(running);
        assert!(!control.is_running());
        assert_eq!(
            control.take_leftover().as_deref(),
            Some("two\n\nthree\n\none")
        );
        assert_eq!(control.take_leftover(), None);
    }

    #[test]
    fn a_soon_steer_lands_before_any_tool_ran_and_comes_back_if_unused() {
        let control = TurnControl::new();
        assert_eq!(control.steer_soon("idle"), Taken::No);
        let running = control.begin();
        assert_eq!(control.steer_soon("early"), Taken::Yes);
        assert_eq!(control.take_steers(), vec!["early".to_string()]);
        assert_eq!(control.steer_soon("late"), Taken::Yes);
        drop(running);
        assert_eq!(control.take_leftover().as_deref(), Some("late"));
    }

    #[tokio::test]
    async fn a_burst_is_folded_into_one_redirect() {
        let control = TurnControl::new().with_burst_window(Duration::from_millis(80));
        let _running = control.begin();
        control.redirect("first");
        let later = control.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            later.redirect("second");
        });
        let started = Instant::now();
        let text = control.settled_redirect().await;
        assert_eq!(text.as_deref(), Some("first\n\nsecond"));
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert!(!control.interrupt_pending());
    }

    #[tokio::test]
    async fn a_redirect_asks_listening_tools_to_step_aside_and_a_stop_does_not() {
        let control = TurnControl::new();
        let _running = control.begin();
        let detach = control.detach_requested();
        control.stop();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), control.detach_requested())
                .await
                .is_err(),
            "a stop cuts the tool off instead"
        );
        drop(detach);
        let control = TurnControl::new();
        let _running = control.begin();
        let detach = tokio::spawn(control.detach_requested());
        tokio::time::sleep(Duration::from_millis(10)).await;
        control.redirect("now");
        tokio::time::timeout(Duration::from_secs(2), detach)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_steer_or_a_redirect_ends_a_wait_and_a_steer_moves_no_command_aside() {
        async fn quiet(f: impl std::future::Future<Output = ()>) -> bool {
            tokio::time::timeout(Duration::from_millis(50), f)
                .await
                .is_err()
        }
        // A steer: a wait ends, a foreground command stays.
        let control = TurnControl::new();
        let _running = control.begin();
        control.set_tool_loop();
        let waiting = tokio::spawn(control.message_arrived());
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(!waiting.is_finished(), "nothing typed yet");
        assert_eq!(control.steer("look here"), Taken::Yes);
        tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .unwrap()
            .unwrap();
        assert!(quiet(control.detach_requested()).await);
        // One already waiting ends the next wait at once; taken, it does not.
        assert!(!quiet(control.message_arrived()).await);
        assert_eq!(control.take_steers(), vec!["look here".to_string()]);
        assert!(quiet(control.message_arrived()).await);
        // A steer before any tool ran (`!steer`) and a redirect end it too.
        let control = TurnControl::new();
        let _running = control.begin();
        let waiting = tokio::spawn(control.message_arrived());
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(control.steer_soon("early"), Taken::Yes);
        tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .unwrap()
            .unwrap();
        let control = TurnControl::new();
        let _running = control.begin();
        let waiting = tokio::spawn(control.message_arrived());
        tokio::time::sleep(Duration::from_millis(10)).await;
        control.redirect("now");
        tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .unwrap()
            .unwrap();
        // A stop does not: the tool is cut off instead.
        let control = TurnControl::new();
        let _running = control.begin();
        control.stop();
        assert!(quiet(control.message_arrived()).await);
    }
}
