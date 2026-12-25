//! The full-screen chat: `oscar-tui`'s state and renderer wired to the agent.
//!
//! The agent runs one turn at a time in its own task and hands itself back
//! when the turn ends, so the screen stays live (streaming, approvals,
//! scrolling, typing) while it works. What is typed meanwhile redirects,
//! queues or steers the turn (`busy_input_mode`, through the agent's
//! [`oscar_core::TurnControl`]); a turn never runs twice at once. Ctrl-C
//! stops the turn through the same control (and, should it not end within
//! a few seconds, aborts the task and rebuilds the agent from the stored
//! transcript, repaired at load like any interrupted session).
//!
//! Approvals in `ask` mode come to the screen through a channel and are
//! answered by the modal, one at a time (a background prompt may ask too).
//! A closed channel, Esc, or quitting denies.

use super::*;
use futures_util::StreamExt;
use oscar_tui::ratatui::crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, EventStream, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use oscar_tui::ratatui::crossterm::execute;
use oscar_tui::{
    Action, App, ApprovalView, Completer, Depth, PickerItem, PickerView, Status, Theme,
};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// The full-screen interface is used when both ends are a terminal and
/// `--line` was not given.
pub fn wanted(line: bool) -> bool {
    use std::io::IsTerminal;
    !line
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && std::env::var("TERM").map(|t| t != "dumb").unwrap_or(true)
}

// ---- logging while the screen is ours ----

static LOG: OnceLock<std::sync::Mutex<Option<std::fs::File>>> = OnceLock::new();

/// `tracing` writer: stderr normally, the TUI log file while the TUI runs.
pub fn log_writer() -> Box<dyn std::io::Write> {
    if let Some(slot) = LOG.get()
        && let Ok(guard) = slot.lock()
        && let Some(file) = guard.as_ref()
        && let Ok(file) = file.try_clone()
    {
        return Box::new(file);
    }
    Box::new(std::io::stderr())
}

fn redirect_log(home: &std::path::Path) -> Option<std::path::PathBuf> {
    let dir = home.join("logs");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("tui.log");
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path).ok()?;
    *LOG.get_or_init(Default::default).lock().ok()? = Some(file);
    Some(path)
}

fn restore_log() {
    if let Some(slot) = LOG.get()
        && let Ok(mut guard) = slot.lock()
    {
        *guard = None;
    }
}

// ---- the terminal: taking it, giving it back ----

/// The extended keyboard is on (pushed): popped on every way out.
static KEYBOARD_PUSHED: AtomicBool = AtomicBool::new(false);

/// The extended keyboard (the kitty protocol): Shift+Enter and other
/// modified keys arrive told apart from plain ones. Escape codes are
/// disambiguated, with the shifted key reported, so typing a shifted
/// character still gives that character; every key as an escape code is
/// not asked for (some terminals then lose shifted characters). Pushed
/// only where the terminal answered that it has it.
fn push_keyboard() {
    let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
        | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS;
    if execute!(std::io::stdout(), PushKeyboardEnhancementFlags(flags)).is_ok() {
        KEYBOARD_PUSHED.store(true, Ordering::SeqCst);
    }
}

fn pop_keyboard() {
    if KEYBOARD_PUSHED.swap(false, Ordering::SeqCst) {
        let _ = execute!(std::io::stdout(), PopKeyboardEnhancementFlags);
    }
}

/// Give the terminal back (leaving, Ctrl+Z, `$EDITOR`): the keyboard
/// modes, the mouse, bracketed paste, raw mode and the alternate screen.
fn release_terminal() {
    pop_keyboard();
    let _ = execute!(
        std::io::stdout(),
        DisableMouseCapture,
        DisableBracketedPaste,
        DisableFocusChange
    );
    oscar_tui::ratatui::restore();
}

/// Take the terminal again after [`release_terminal`], and draw afresh.
fn retake_terminal(
    terminal: &mut oscar_tui::ratatui::DefaultTerminal,
    mouse: bool,
    keyboard: bool,
) {
    use oscar_tui::ratatui::crossterm::terminal::{EnterAlternateScreen, enable_raw_mode};
    let _ = enable_raw_mode();
    let _ = execute!(
        std::io::stdout(),
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableFocusChange
    );
    if mouse {
        let _ = execute!(std::io::stdout(), EnableMouseCapture);
    }
    if keyboard {
        push_keyboard();
    }
    let _ = terminal.clear();
}

/// Stop reading keys before another program gets the terminal: the event
/// stream's reader would otherwise take its first keystrokes. A fresh,
/// idle stream takes its place.
fn pause_input(input: &mut EventStream) {
    drop(std::mem::replace(input, EventStream::new()));
}

/// Ctrl+Z: give the terminal back and stop (SIGTSTP) until the shell's
/// `fg`; then take it again.
fn suspend(
    terminal: &mut oscar_tui::ratatui::DefaultTerminal,
    input: &mut EventStream,
    mouse: bool,
    keyboard: bool,
) {
    pause_input(input);
    release_terminal();
    println!("Oscar is suspended: `fg` brings it back.");
    let _ = rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::TSTP);
    // Running again (SIGCONT).
    retake_terminal(terminal, mouse, keyboard);
}

/// Ctrl+G, Ctrl+X Ctrl+E, `/prompt`: `draft` in `$VISUAL`/`$EDITOR`, the
/// terminal handed over while it runs; the saved text, or why not.
async fn edit_draft(
    home: &std::path::Path,
    terminal: &mut oscar_tui::ratatui::DefaultTerminal,
    input: &mut EventStream,
    mouse: bool,
    keyboard: bool,
    draft: String,
) -> std::result::Result<String, String> {
    pause_input(input);
    release_terminal();
    let editor = crate::ext_editor::from_env();
    let dir = home.join("tmp");
    let result =
        tokio::task::spawn_blocking(move || crate::ext_editor::edit(&draft, &dir, &editor)).await;
    retake_terminal(terminal, mouse, keyboard);
    result.unwrap_or_else(|e| Err(format!("the editor did not finish: {e}")))
}

// ---- approvals ----

/// The answer to an approval box: the choice, and with a denial, what the
/// user typed for Oscar to do instead (`i`).
type Answer = (oscar_gateway::Choice, Option<String>);

/// Told when an approval box is put on the screen: its time to be answered
/// starts then, not when it was asked (it may have waited behind another).
type Shown = tokio::sync::oneshot::Sender<()>;

enum UiRequest {
    Ask(ApprovalView, tokio::sync::oneshot::Sender<Answer>, Shown),
    Notice(String),
    /// A note from the learning loop (memory or skills), in the learning colour.
    Learned(String),
    /// Questions from `clarify`; `None` back means dismissed.
    Clarify(
        Vec<oscar_tui::ClarifyQuestion>,
        tokio::sync::oneshot::Sender<Option<Vec<Option<String>>>>,
    ),
    /// A secret prompt (a login to save); `None` back means cancelled.
    Secret(
        oscar_tui::SecretView,
        tokio::sync::oneshot::Sender<Option<Vec<oscar_tui::Masked>>>,
    ),
    /// A session got its title: (session, title).
    Titled(String, String),
    /// The next message a model proposes: (the reply it follows, text;
    /// `None`: no clear one).
    NextMessage(String, Option<String>),
    /// An answer beside the conversation (`/btw`, a background prompt's
    /// result): label and Markdown text.
    Aside(String, String),
    /// A background prompt ended.
    BgDone,
    /// Voice mode: a transcript, or a failure, came back.
    Voice(crate::voice_mode::Event),
    /// `/browser connect` attached a new browser tool: the chat keeps it
    /// and the agent offers it (with what to tell the user).
    BrowserAttached(Arc<oscar_browser::BrowserTool>, String),
    /// A `!command` ended; `true`: shared with Oscar (`!!`).
    Shell(crate::shell_mode::Outcome, bool),
    /// A quick command ended: its output, and whether it succeeded.
    Quick(String, bool),
    /// A `/rollback` restore ended: what it said, and how many exchanges
    /// to take out of the conversation now that the files are back (0 when
    /// none, or when nothing was restored).
    RolledBack(String, usize),
}

/// `browser_vault`'s "save this login" in the full-screen chat: a modal
/// with masked input. What is typed goes straight back to the tool.
struct TuiSecretPrompt {
    tx: tokio::sync::mpsc::UnboundedSender<UiRequest>,
}

#[async_trait::async_trait]
impl oscar_core::SecretPrompt for TuiSecretPrompt {
    async fn ask_secret(&self, request: &oscar_core::SecretRequest) -> oscar_core::SecretReply {
        use oscar_core::SecretReply;
        let view = oscar_tui::SecretView::new(
            request.title.clone(),
            request.detail.clone(),
            request
                .fields
                .iter()
                .map(|f| oscar_tui::SecretFieldView {
                    label: f.label.clone(),
                    masked: f.masked,
                })
                .collect(),
        );
        let (reply, answer) = tokio::sync::oneshot::channel();
        if self.tx.send(UiRequest::Secret(view, reply)).is_err() {
            return SecretReply::Unavailable("the screen is gone".into());
        }
        match answer.await {
            Ok(Some(values)) => SecretReply::Submitted(
                values
                    .iter()
                    .map(|v| oscar_core::Secret::new(v.expose()))
                    .collect(),
            ),
            _ => SecretReply::Cancelled,
        }
    }
}

/// `clarify` in the full-screen chat: a modal, one question at a time.
struct TuiClarifier {
    tx: tokio::sync::mpsc::UnboundedSender<UiRequest>,
}

#[async_trait::async_trait]
impl oscar_core::Clarifier for TuiClarifier {
    async fn ask(
        &self,
        questions: &[oscar_core::Question],
    ) -> (Vec<oscar_core::Answer>, oscar_core::ClarifyOutcome) {
        use oscar_core::{Answer, ClarifyOutcome};
        let view: Vec<oscar_tui::ClarifyQuestion> = questions
            .iter()
            .map(|q| oscar_tui::ClarifyQuestion {
                question: q.question.clone(),
                choices: q.choices.clone(),
                multi_select: q.multi_select,
            })
            .collect();
        let (reply, answer) = tokio::sync::oneshot::channel();
        if self.tx.send(UiRequest::Clarify(view, reply)).is_err() {
            return (
                vec![Answer::Unanswered; questions.len()],
                ClarifyOutcome::Undelivered,
            );
        }
        match answer.await {
            Ok(Some(answers)) => {
                let mut out: Vec<Answer> = answers
                    .into_iter()
                    .zip(questions)
                    .map(|(a, q)| match a {
                        Some(text) => oscar_core::clarify::parse_reply(q, &text),
                        None => Answer::Skipped,
                    })
                    .collect();
                out.resize(questions.len(), Answer::Unanswered);
                (out, ClarifyOutcome::Submitted)
            }
            _ => (
                vec![Answer::Unanswered; questions.len()],
                ClarifyOutcome::Cancelled,
            ),
        }
    }
}

/// Where an approver's lines go. The conversation's go on its own event
/// channel, as [`AgentEvent::Note`]: a line sent just before a call's card
/// is then drawn just before it (on the UI channel it fell above or below
/// the card at random, the screen taking whichever channel it picked). A
/// background prompt's calls are not drawn in the conversation, so its
/// lines go on the UI channel.
#[derive(Clone)]
enum Notes {
    Turn(tokio::sync::mpsc::UnboundedSender<AgentEvent>),
    Ui(tokio::sync::mpsc::UnboundedSender<UiRequest>),
}

impl Notes {
    fn say(&self, text: String) {
        match self {
            Self::Turn(tx) => {
                let _ = tx.send(AgentEvent::Note { text });
            }
            Self::Ui(tx) => {
                let _ = tx.send(UiRequest::Notice(text));
            }
        }
    }
}

/// `ask` → the modal; `auto` → audited approval with a notice; `never` →
/// refused. The same decisions as the line chat, shown on the screen.
struct TuiApprover {
    allows: Arc<oscar_approval::SessionAllows>,
    /// Read on every request: `/approvals` changes it for running turns too.
    mode: crate::live::LiveMode,
    audit: std::path::PathBuf,
    session: String,
    tx: tokio::sync::mpsc::UnboundedSender<UiRequest>,
    /// Its lines (`[approve:auto] …`).
    notes: Notes,
    /// Who is asking, when it is not the conversation itself (`bg #2`).
    label: Option<String>,
    /// Where "allow always" saves its rule.
    rules: Arc<crate::approvals::RuleBook>,
    /// The conversation's turn, for an instruction typed with a denial (it
    /// joins the turn as the user's message); `None` for a background
    /// prompt, whose denial carries the instruction itself.
    steer: Option<oscar_core::TurnControl>,
    /// How long a box may stay unanswered once it is on the screen; then
    /// the call is refused. `None`: as long as it takes.
    timeout: Option<std::time::Duration>,
}

/// `answer`, waiting at most `limit` from the moment `shown` fires (the
/// box is on the screen). `None`: it was shown and nobody answered in
/// time. While the box waits behind another one there is no limit: that
/// wait is not the user's time to answer this one.
async fn answered_within<T>(
    limit: std::time::Duration,
    shown: tokio::sync::oneshot::Receiver<()>,
    answer: tokio::sync::oneshot::Receiver<T>,
) -> Option<Result<T, tokio::sync::oneshot::error::RecvError>> {
    tokio::pin!(answer);
    tokio::select! {
        biased;
        got = &mut answer => return Some(got),
        // Shown, or dropped with the request (then `answer` ends at once).
        _ = shown => {}
    }
    tokio::time::timeout(limit, answer).await.ok()
}

impl TuiApprover {
    /// A denial with the user's instruction: it joins the running turn as
    /// their message when it can; the denial says so (or carries it).
    fn deny_with(&self, text: &str) -> Decision {
        if let Some(control) = &self.steer
            && control.steer(text) == oscar_core::Taken::Yes
        {
            return Decision::Deny(
                "the user said no and sent an instruction instead; it follows as their message"
                    .into(),
            );
        }
        Decision::Deny(format!("the user said no, and instead: {text}"))
    }
}

#[async_trait::async_trait]
impl Approver for TuiApprover {
    /// [`Approver::ask`], except that a call the tool would refuse
    /// whatever the answer is refused instead of put before the person
    /// (see `crate::approvals::refused_ahead`).
    async fn ask_in(
        &self,
        prompt: &oscar_core::ApprovalPrompt,
        ctx: &oscar_core::ToolContext,
    ) -> Decision {
        if let Some(refused) = crate::approvals::refused_ahead(
            !self.allows.covers(prompt)
                && crate::approvals::before_a_person(self.mode.get(), prompt),
            ctx,
        ) {
            return refused;
        }
        self.ask(prompt).await
    }

    async fn ask(&self, prompt: &oscar_core::ApprovalPrompt) -> Decision {
        if self.allows.covers(prompt) {
            return Decision::Allow;
        }
        match self.mode.get() {
            ApproveMode::Never => {
                self.notes.say(format!(
                    "[approve:never] refused {}: {}",
                    prompt.tool,
                    visible_inline(&prompt.phrase)
                ));
                Decision::Deny("approval mode is 'never'".into())
            }
            // Dangerous commands always go to the modal, even in auto mode
            // (in yolo: the ones the guard in front left to a person).
            mode @ (ApproveMode::Auto | ApproveMode::Yolo) if !prompt.dangerous => {
                let tag = format!("[approve:{}]", crate::live::mode_name(mode));
                match audit_auto(&self.audit, &self.session, prompt) {
                    Ok(()) => {
                        // One line: the whole call (a skill's text, a long
                        // script) is in the audit log, and on its card.
                        self.notes.say(format!(
                            "{tag} {}: {}",
                            prompt.tool,
                            crate::clip_inline(&prompt.detail, crate::AUTO_NOTE_CHARS)
                        ));
                        Decision::Allow
                    }
                    Err(e) => {
                        self.notes
                            .say(format!("{tag} audit write failed: {e}; refusing to run"));
                        Decision::Deny(format!("audit log unavailable: {e}"))
                    }
                }
            }
            ApproveMode::Ask | ApproveMode::Auto | ApproveMode::Smart | ApproveMode::Yolo => {
                let (reply, answer) = tokio::sync::oneshot::channel();
                // "Allow always" shows the exact rule; never for dangerous
                // commands.
                let always = oscar_approval::rules::proposed(prompt);
                let view = ApprovalView {
                    tool: prompt.tool.clone(),
                    reason: match &self.label {
                        Some(label) => format!("[{label}] {}", prompt.phrase),
                        None => prompt.phrase.clone(),
                    },
                    detail: visible(&prompt.detail),
                    session_scope: self.allows.offer(prompt).map(|offer| offer.to_string()),
                    always: always.as_deref().map(visible_inline),
                };
                let (shown, on_screen) = tokio::sync::oneshot::channel();
                if self.tx.send(UiRequest::Ask(view, reply, shown)).is_err() {
                    return Decision::Deny("no terminal to ask".into());
                }
                // The time to answer runs from when the box is shown: one
                // asked while another is open keeps all of its time.
                let answered = match self.timeout {
                    Some(limit) => answered_within(limit, on_screen, answer).await,
                    None => Some(answer.await),
                };
                match answered {
                    Some(Ok((oscar_gateway::Choice::Deny, Some(text)))) => self.deny_with(&text),
                    Some(Ok((choice, _))) => self.decide(prompt, choice, always),
                    Some(Err(_)) => Decision::Deny("not approved in terminal".into()),
                    // Dropping `answer` closes the box (the screen sees
                    // its reply channel closed) and opens the next one.
                    None => {
                        self.notes.say(crate::approvals::expired_line(
                            self.timeout.unwrap_or_default(),
                            &prompt.tool,
                        ));
                        Decision::Deny("approval timed out".into())
                    }
                }
            }
        }
    }
}

impl TuiApprover {
    /// What a choice in the box means.
    fn decide(
        &self,
        prompt: &oscar_core::ApprovalPrompt,
        choice: oscar_gateway::Choice,
        always: Option<String>,
    ) -> Decision {
        match choice {
            oscar_gateway::Choice::Once => Decision::Allow,
            oscar_gateway::Choice::Session => {
                self.allows.remember(prompt);
                Decision::Allow
            }
            oscar_gateway::Choice::Always => {
                let note = match always.map(|rule| self.rules.add(&rule, false)) {
                    Some(Ok(added)) => format!(
                        "[approve] allow `{}` added; `oscar approvals remove` takes it back",
                        visible_inline(&added)
                    ),
                    Some(Err(e)) => format!(
                        "[approve] the rule was not saved ({}); allowed this once",
                        visible_inline(&e)
                    ),
                    None => "[approve] allowed once".to_string(),
                };
                self.notes.say(note);
                Decision::Allow
            }
            _ => Decision::Deny("not approved in terminal".into()),
        }
    }
}

// ---- the chat ----

struct Chat<'a> {
    cfg: &'a Cfg,
    /// The approval mode, changed at runtime with `/approvals`.
    approve: crate::live::LiveMode,
    store: Arc<Mutex<Store>>,
    session: String,
    provider: Arc<dyn Provider>,
    model: String,
    ui: tokio::sync::mpsc::UnboundedSender<UiRequest>,
    /// The conversation's own event channel (its approver's lines go
    /// there, in order with the turn's events).
    events: tokio::sync::mpsc::UnboundedSender<AgentEvent>,
    /// Session grants; replaced when the session changes.
    allows: Arc<oscar_approval::SessionAllows>,
    /// Colour theme; `/theme` switches it.
    theme: oscar_tui::ThemeName,
    /// Images attached with `/image`, sent with the next message.
    images: Vec<oscar_core::ImagePart>,
    /// Show the model's reasoning (`/reasoning show|hide`).
    show_reasoning: bool,
    /// The effort `/reasoning <level>` chose for this chat; rebuilt agents
    /// keep it.
    effort: Option<Option<oscar_core::ReasoningEffort>>,
    /// A turn ran in this session: leaving, `/new` or `/resume` ends it
    /// (the `session_end` hooks).
    talked: bool,
    /// The mouse wheel scrolls the transcript (`/mouse` toggles it).
    mouse: bool,
    /// Redirect, steer and stop for every agent this chat builds.
    control: oscar_core::TurnControl,
    /// What Enter does while a turn runs (`/busy`).
    busy: oscar_core::BusyMode,
    /// Messages for after the running turn.
    queue: crate::live::Queue,
    /// Set by a stop: the queue waits for `/queue run`.
    queue_paused: bool,
    /// Background prompts (`/bg`).
    bg: crate::live::BgJobs,
    /// The standing goal (`/goal`).
    goal: Option<crate::live::Goal>,
    /// Skills usable as commands.
    skills: Vec<(String, String)>,
    /// Skills loaded for the whole session (`--skill`), for the system
    /// prompt.
    session_skills: String,
    /// The settings after a `/model` switch to another provider (limits and
    /// defaults follow it); `None`: `cfg`'s.
    switched: Option<Box<Cfg>>,
    /// `/fast` for this chat (kept when the agent is rebuilt).
    fast: Option<bool>,
    /// Voice mode: push-to-talk (Ctrl+B) and spoken replies (`/voice`).
    voice: crate::voice_mode::VoiceMode,
    /// The running turn answers a message that was spoken.
    spoken_turn: bool,
    /// The chat's browser tool, kept across agent rebuilds (`/browser`).
    browser: Option<Arc<oscar_browser::BrowserTool>>,
    /// The agent must be rebuilt before the next turn (a new browser tool
    /// arrived while a turn ran).
    rebuild_agent: bool,
    /// The running `!command` (or quick command), if any.
    shell: Option<tokio::task::JoinHandle<()>>,
    /// What `!!command`s shared, for the next message.
    shell_context: Vec<String>,
    /// The footer, notifications, status fields, times (config.toml).
    prefs: crate::chat_prefs::ChatPrefs,
    /// What the running (or last) turn did with files and commands.
    stats: crate::turn_footer::TurnStats,
    /// The session's `/loop` and `/heartbeat`.
    repeats: crate::repeat::Repeats,
    /// The running turn was started by the loop or the heartbeat.
    repeat_turn: Option<crate::repeat::Kind>,
    /// Keeps the goal and the repeats in the database (`standing.rs`).
    standing: crate::standing::Tracker,
    /// A `/model --once` or `/moa` turn: what the chat goes back to after it.
    model_back: Option<ModelBack>,
    /// A `/plan` turn runs: when it ends, ask whether to carry it out.
    plan_pending: bool,
    /// The user's next message, being proposed (`suggest_next_message`).
    proposing: Option<tokio::task::JoinHandle<()>>,
    /// A `/rollback` waiting for its confirmation.
    rollback_pending: Option<PendingRollback>,
}

/// A rollback the user is asked to confirm: the restore call's arguments,
/// and how many exchanges it takes out of the conversation.
struct PendingRollback {
    args: serde_json::Value,
    rewind: usize,
}

impl Chat<'_> {
    /// The settings the chat runs on now.
    fn now(&self) -> &Cfg {
        self.switched.as_deref().unwrap_or(self.cfg)
    }
    /// The conversation is being left: tell the `session_end` hooks, in the
    /// background when the caller cannot wait.
    fn end_session(&mut self) {
        if std::mem::take(&mut self.talked) {
            let (cfg, session) = (self.cfg.clone(), self.session.clone());
            tokio::spawn(async move { crate::hooks::session_end(&cfg, &session).await });
        }
    }

    /// The conversation's helpers stop with it (`/new`, `/resume`,
    /// `/branch`): they belong to it.
    fn leave_conversation(&self) {
        oscar_core::background::global().close_now(&self.session);
    }
}

impl Chat<'_> {
    /// The effort label for the status line.
    fn effort_label(&self, agent: Option<&ChatAgent>) -> Option<String> {
        let effort = match self.effort {
            Some(effort) => effort,
            None => agent
                .map(|a| a.call_settings().reasoning)
                .unwrap_or_else(|| crate::tuning::Tuning::load(self.cfg, &self.model).reasoning),
        };
        effort.map(|e| e.to_string())
    }

    fn approver(&self) -> Arc<dyn Approver> {
        self.approver_steering(&self.session, self.allows.clone(), None, true)
    }

    /// An approver for `session` (a background prompt's own), asking on
    /// this screen with the same mode: the rules and (in smart mode) the
    /// reviewer first, as everywhere; `approval_timeout` bounds how long
    /// the box may stay unanswered, counted from when it is shown.
    fn approver_for(
        &self,
        session: &str,
        allows: Arc<oscar_approval::SessionAllows>,
        label: Option<String>,
    ) -> Arc<dyn Approver> {
        self.approver_steering(session, allows, label, false)
    }

    /// [`Chat::approver_for`]; `steer`: an instruction typed with a denial
    /// joins this chat's running turn.
    fn approver_steering(
        &self,
        session: &str,
        allows: Arc<oscar_approval::SessionAllows>,
        label: Option<String>,
        steer: bool,
    ) -> Arc<dyn Approver> {
        // The conversation's lines go in order with its turn; a background
        // prompt's are not part of it.
        let notes = if steer {
            Notes::Turn(self.events.clone())
        } else {
            Notes::Ui(self.ui.clone())
        };
        let inner = Arc::new(TuiApprover {
            allows: allows.clone(),
            mode: self.approve.clone(),
            audit: self.cfg.home.join("audit").join("approvals.jsonl"),
            session: session.to_string(),
            tx: self.ui.clone(),
            notes: notes.clone(),
            label,
            rules: crate::approvals::RuleBook::shared(&self.cfg.home),
            steer: steer.then(|| self.control.clone()),
            // The box keeps the time itself, from when it is shown (the
            // guard's own limit would run from when it was asked, and a
            // box waiting behind another would lose that wait).
            timeout: Some(crate::approvals::terminal_wait(&self.cfg.home)),
        });
        crate::approvals::Guard::new(self.cfg, inner, self.approve.get(), session)
            .with_live(self.approve.clone())
            .with_allows(allows)
            .with_notice(Arc::new(move |text: &str| notes.say(text.to_string())))
            .arc()
    }

    fn clarifier_ask(&self) -> Ask {
        Ask {
            clarifier: Arc::new(TuiClarifier {
                tx: self.ui.clone(),
            }),
            secrets: Arc::new(TuiSecretPrompt {
                tx: self.ui.clone(),
            }),
            surface: crate::toolsets::Surface::Tui,
            browser: self.browser.clone(),
        }
    }

    /// A fresh agent on the stored transcript (repaired at load).
    fn agent(&self, app: &mut App) -> Result<ChatAgent> {
        let mut agent = chat_agent(
            self.now(),
            self.approver(),
            self.provider.clone(),
            &self.model,
            &self.store,
            &self.session,
            self.clarifier_ask(),
        )
        .with_control(self.control.clone())
        .with_extra_system(&self.session_skills);
        let (history, note) = load_history_noted(&self.store, &self.session)?;
        if let Some(note) = note {
            app.notice(&note);
        }
        agent.set_history(history.unwrap_or_default());
        crate::idle_compact::arm(&mut agent, self.now(), &self.store, &self.session);
        if let Some(effort) = self.effort {
            agent.set_reasoning(effort);
        }
        if let Some(on) = self.fast {
            agent.set_fast(on);
        }
        app.status.fast = agent.call_settings().fast;
        let (estimate, window) = agent.context_estimate();
        app.status.context = crate::tuning::context_label(estimate, window);
        app.status.context_window = window;
        app.status.reasoning = self.effort_label(Some(&agent));
        app.completer.tools = agent.tool_names();
        Ok(agent)
    }

    /// Esc Esc: the session's earlier messages in the transcript browser.
    fn open_transcript(&self, app: &mut App) {
        let prompts = self
            .store
            .lock()
            .ok()
            .and_then(|s| s.prompt_index(&self.session).ok())
            .unwrap_or_default();
        let entries = prompts
            .into_iter()
            .map(|p| oscar_tui::PromptEntry {
                id: p.seq.to_string(),
                text: crate::learning::strip_memory_context(&p.text),
                reply: p
                    .reply
                    .map(|r| crate::live::preview(&r, 120))
                    .unwrap_or_default(),
                at: chrono::DateTime::parse_from_rfc3339(&p.at)
                    .map(|t| t.with_timezone(&chrono::Local).format("%H:%M").to_string())
                    .unwrap_or_default(),
            })
            .collect();
        app.open_transcript(entries);
    }

    /// Fork this session just before message `seq` and continue in the
    /// fork (the original stays as it is).
    fn fork_before(
        &mut self,
        app: &mut App,
        agent: &mut Option<ChatAgent>,
        seq: u64,
    ) -> Result<String> {
        let (id, copied) = {
            let store = self
                .store
                .lock()
                .map_err(|_| anyhow!("session store poisoned"))?;
            let id = crate::sessions_cmd::fresh_id(&store, "s-");
            let title = store
                .session_title(&self.session)
                .ok()
                .flatten()
                .map(|t| format!("{t} (fork)"));
            let copied = store.branch_session_before(&self.session, &id, title.as_deref(), seq)?;
            (id, copied)
        };
        if copied.is_none() {
            return Err(anyhow!("this session is not stored yet"));
        }
        let from = self.session.clone();
        self.switch_to(
            app,
            agent,
            id.clone(),
            &format!(
                "Forked {from} just before that message into {id}; the original is unchanged (/resume {from} goes back)."
            ),
        )?;
        Ok(id)
    }

    fn history(&self) -> Vec<oscar_core::Message> {
        self.store
            .lock()
            .ok()
            .and_then(|s| s.messages(&self.session).ok())
            .unwrap_or_default()
    }

    /// Redraw the transcript from the store (after undo, resume, new).
    fn redraw(&self, app: &mut App) {
        app.clear();
        replay(app, &self.history());
        if let Ok(store) = self.store.lock()
            && let Ok((p, c, _, cost, _)) = store.usage_totals(&self.session)
        {
            app.status.tokens = p + c;
            app.status.cost = (cost > 0.0).then(|| oscar_core::format_usd(cost));
        }
        app.status.session = self.session.clone();
        app.status.title = self
            .store
            .lock()
            .ok()
            .and_then(|s| s.session_title(&self.session).ok().flatten());
    }

    /// `/resume <Tab>`: recent session ids, with their titles beside them.
    fn refresh_sessions(&self, completer: &mut Completer) {
        let list = self
            .store
            .lock()
            .ok()
            .and_then(|s| crate::sessions_cmd::terminal_list(&s, 50).ok())
            .unwrap_or_default();
        completer.session_titles = list.iter().map(|s| (s.id.clone(), s.label(60))).collect();
        completer.sessions = list.into_iter().map(|s| s.id).collect();
    }

    /// Continue in session `id`: the old one ends (hooks), grants reset,
    /// the transcript and the agent come from the store.
    fn switch_to(
        &mut self,
        app: &mut App,
        agent: &mut Option<ChatAgent>,
        id: String,
        note: &str,
    ) -> Result<()> {
        self.end_session();
        self.leave_conversation();
        self.session = id;
        oscar_core::background::global().open(&self.session);
        self.allows = Arc::default();
        self.redraw(app);
        *agent = Some(self.agent(app)?);
        self.refresh_sessions(&mut app.completer);
        app.notice(note);
        Ok(())
    }

    /// The picker over `found` (`/sessions`, `/resume` without a name).
    fn session_picker(&self, title: &str, found: &[oscar_state::SessionInfo]) -> PickerView {
        let items = found
            .iter()
            .map(|s| PickerItem {
                id: s.id.clone(),
                label: s.label(80),
                detail: format!(
                    "{} · {} msg · {}{}",
                    crate::sessions_cmd::ago(&s.updated_at),
                    s.messages,
                    s.origin(),
                    if s.id == self.session {
                        " · current"
                    } else {
                        ""
                    }
                ),
            })
            .collect();
        let mut view = PickerView::new(title, "resume", items);
        view.allow_delete = true;
        view.delete_prompt = "Delete? - Y / N".into();
        view
    }
}

/// Past messages as transcript entries.
fn replay(app: &mut App, messages: &[oscar_core::Message]) {
    use oscar_core::Role;
    for m in messages {
        match m.role {
            Role::User if m.images.is_empty() => app.user(&m.content),
            Role::User => app.user(&format!("{} [{} image(s)]", m.content, m.images.len())),
            Role::Assistant => {
                if !m.content.is_empty() {
                    app.delta(&m.content);
                }
                for call in &m.tool_calls {
                    // The card the call had live, where Oscar knows the tool.
                    let summary = match oscar_core::agent::summarize(call) {
                        known if known != call.name => known,
                        _ => call_summary(&call.arguments),
                    };
                    if changes_what_oscar_knows(&call.name, &call.arguments) {
                        app.learning_call(&call.name, &summary);
                    } else {
                        app.tool_call(&call.name, &summary);
                    }
                    app.tool_result(&call.name, true);
                }
            }
            Role::Tool | Role::System => {}
        }
    }
}

/// A call that changes what Oscar knows: any `memory` action but `list`,
/// and every `skill_manage` action (create, edit, patch, delete, files,
/// notes). Reading a skill is `skill_view`, another tool.
fn changes_what_oscar_knows(name: &str, args: &serde_json::Value) -> bool {
    match name {
        "memory" => args.get("action").and_then(|v| v.as_str()) != Some("list"),
        "skill_manage" => true,
        _ => false,
    }
}

fn call_summary(args: &serde_json::Value) -> String {
    let text = ["command", "path", "url", "query", "pattern"]
        .iter()
        .find_map(|k| args.get(*k).and_then(|v| v.as_str()).map(str::to_string))
        .unwrap_or_else(|| args.to_string());
    let short: String = text.chars().take(80).collect();
    if short.len() < text.len() {
        format!("{short}…")
    } else {
        short
    }
}

/// What a file tool changed, from its arguments, for the card.
pub(crate) fn tool_diff(name: &str, args: &serde_json::Value) -> Vec<oscar_tui::DiffLine> {
    let text = |v: Option<&serde_json::Value>| {
        v.and_then(|v| v.as_str())
            .map(oscar_core::redact)
            .unwrap_or_default()
    };
    let pair = |v: &serde_json::Value| {
        oscar_tui::diff::line_diff(&text(v.get("old")), &text(v.get("new")))
    };
    match name {
        "write_file" => oscar_tui::diff::added_lines(&text(args.get("content"))),
        "edit_file" => pair(args),
        "patch" => {
            if let Some(patch) = args.get("patch").and_then(|v| v.as_str()) {
                oscar_tui::diff::patch_lines(&oscar_core::redact(patch))
            } else if let Some(edits) = args.get("edits").and_then(|v| v.as_array()) {
                edits.iter().flat_map(pair).collect()
            } else {
                pair(args)
            }
        }
        _ => Vec::new(),
    }
}

fn apply(app: &mut App, event: AgentEvent, show_reasoning: bool) {
    match event {
        AgentEvent::Delta { text } => app.delta(&text),
        AgentEvent::ToolOutput {
            name,
            arguments,
            output,
            ..
        } => {
            let diff = tool_diff(&name, &arguments);
            app.tool_output(&name, diff, &output);
        }
        AgentEvent::Redirected { cut, .. } => {
            app.end_reply();
            app.notice(if cut {
                "↪ redirected: the reply was cut off for your message"
            } else {
                "↪ redirected: Oscar is reading your message"
            });
        }
        AgentEvent::Steered { .. } => app.notice("↪ your message joined the running turn"),
        AgentEvent::Reasoning { text } => {
            if show_reasoning {
                app.reasoning(&text)
            }
        }
        AgentEvent::ToolCall {
            name,
            summary,
            arguments,
        } => {
            if changes_what_oscar_knows(&name, &arguments) {
                app.learning_call(&name, &summary)
            } else {
                app.tool_call(&name, &summary)
            }
        }
        AgentEvent::ToolResult { name, ok } => app.tool_result(&name, ok),
        AgentEvent::ToolRejected { name, code } => {
            app.tool_not_run(&name, oscar_core::not_run(&code))
        }
        event @ (AgentEvent::ContextCompressed { .. }
        | AgentEvent::OutputTruncated { .. }
        | AgentEvent::TurnBudget { .. }) => {
            if matches!(event, AgentEvent::ContextCompressed { .. }) {
                app.status.compressions += 1;
            }
            if let Some(note) = crate::tuning::event_note(&event) {
                app.notice(&note);
            }
        }
        AgentEvent::MemoryRecalled { provider, items } => app.notice(&match items {
            0 => format!("{provider}: recalled context"),
            1 => format!("{provider}: recalled 1 memory"),
            n => format!("{provider}: recalled {n} memories"),
        }),
        AgentEvent::MemoryError { provider, error } => {
            app.notice(&format!("{provider} memory skipped this turn: {error}"))
        }
        AgentEvent::ImagesRefused { error } => {
            app.notice(&crate::media::images_refused_note(&error))
        }
        AgentEvent::Attachment { path, mime, .. } => {
            app.notice(&format!(
                "{} saved to {}",
                match mime.split('/').next() {
                    Some("image") => "image",
                    Some("audio") => "audio",
                    _ => "file",
                },
                path.display()
            ));
            // An image a tool made: shown in the conversation too.
            if mime.starts_with("image/") {
                crate::tui_images::show_file(app, &path);
            }
        }
        AgentEvent::ProviderNotice { message } => app.notice(&message),
        AgentEvent::Note { text } => app.notice(&text),
        // Each model call says how large its prompt was (cached input
        // included, on every provider): the context share follows it
        // through a long turn instead of keeping the turn's first value.
        AgentEvent::Usage(usage) => {
            app.call_tokens(usage.prompt_tokens + usage.completion_tokens);
            if usage.prompt_tokens > 0
                && let Some(label) =
                    crate::tuning::context_label(usage.prompt_tokens, app.status.context_window)
            {
                app.status.context = Some(label);
            }
        }
        AgentEvent::ApprovalRequested { .. } => {}
    }
}

type Turn = tokio::task::JoinHandle<(
    ChatAgent,
    Result<oscar_core::RunOutcome, oscar_core::AgentError>,
)>;

/// The TUI's word for a busy mode.
fn tui_mode(mode: oscar_core::BusyMode) -> oscar_tui::BusyMode {
    match mode {
        oscar_core::BusyMode::Interrupt => oscar_tui::BusyMode::Interrupt,
        oscar_core::BusyMode::Queue => oscar_tui::BusyMode::Queue,
        oscar_core::BusyMode::Steer => oscar_tui::BusyMode::Steer,
    }
}

/// Questions waiting for the screen while another is open: approvals and
/// `clarify` from the conversation and its background prompts, one at a
/// time.
#[derive(Default)]
struct Waiting {
    asks: std::collections::VecDeque<(ApprovalView, ApprovalReply, Shown)>,
    clarify: std::collections::VecDeque<(Vec<oscar_tui::ClarifyQuestion>, ClarifyReply)>,
}

type ApprovalReply = tokio::sync::oneshot::Sender<Answer>;
type ClarifyReply = tokio::sync::oneshot::Sender<Option<Vec<Option<String>>>>;

pub async fn run(cfg: &Cfg, approve: ApproveMode, opening: crate::ChatStart) -> Result<()> {
    let crate::ChatStart {
        session,
        skills,
        first,
        images,
    } = opening;
    let skills = skills.as_slice();
    let (provider, model) = cfg.provider()?;
    let session_skills = crate::live::session_skills(cfg, skills)?;
    let store = Arc::new(Mutex::new(Store::open(&cfg.db)?));
    // A new session (not `-c`/`-r`): told about one a dropped terminal cut off.
    let fresh = session.is_none();
    let session = session.unwrap_or_else(|| crate::fresh_session(&store));
    ensure_session(&store, &session, &model, cfg)?;
    // A session a chat holds comes back here (see `handoff`).
    let (back, approve) = crate::handoff::resumed(cfg, &store, &session, approve);
    let (ui_tx, mut ui_rx) = tokio::sync::mpsc::unbounded_channel::<UiRequest>();
    // The conversation's turns report here, and so does its approver, so
    // its lines keep their place among the tool cards (`Notes`).
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel::<AgentEvent>();
    // Images drawn in the conversation (`inline_images`).
    crate::tui_images::configure(cfg);
    let mut chat = Chat {
        cfg,
        approve: crate::live::LiveMode::new(approve),
        store,
        session,
        provider,
        model,
        ui: ui_tx,
        events: events_tx.clone(),
        allows: Arc::default(),
        theme: crate::theme_name(cfg),
        // `--image`: attached to the first message.
        images,
        show_reasoning: false,
        effort: None,
        talked: false,
        mouse: mouse_setting(cfg),
        control: oscar_core::TurnControl::new(),
        busy: crate::live::busy_mode(cfg),
        queue: Default::default(),
        queue_paused: false,
        bg: Default::default(),
        goal: None,
        skills: crate::live::skill_commands(cfg, Some(crate::toolsets::Surface::Tui)),
        session_skills,
        switched: None,
        fast: None,
        voice: crate::voice_mode::VoiceMode::load(&cfg.home),
        spoken_turn: false,
        browser: crate::connectors::browser(&crate::connectors::Lookup::load(&cfg.home))
            .map(Arc::new),
        rebuild_agent: false,
        shell: None,
        shell_context: Vec::new(),
        prefs: crate::chat_prefs::ChatPrefs::load(&cfg.home),
        stats: crate::turn_footer::TurnStats::start(),
        repeats: Default::default(),
        repeat_turn: None,
        standing: Default::default(),
        model_back: None,
        plan_pending: false,
        proposing: None,
        rollback_pending: None,
    };
    // What voice work done beside the screen sends back.
    let voice_send: Arc<dyn Fn(crate::voice_mode::Event) + Send + Sync> = {
        let ui = chat.ui.clone();
        Arc::new(move |event| {
            let _ = ui.send(UiRequest::Voice(event));
        })
    };
    chat.show_reasoning = crate::tuning::Tuning::load(cfg, &chat.model).show_reasoning_tui;
    // MCP servers' questions are asked here, as forms (see `mcp_elicit`).
    crate::mcp_elicit::attend(Arc::new(TuiClarifier {
        tx: chat.ui.clone(),
    }));
    // This conversation takes background helpers while the chat is open.
    oscar_core::background::global().open(&chat.session);

    let provider_id = cfg.settings.provider_label().unwrap_or_else(|| "?".into());
    let mut app = App::new(
        Status {
            version: env!("CARGO_PKG_VERSION").into(),
            provider: provider_id.clone(),
            model: chat.model.clone(),
            workspace: cfg.workspace.display().to_string(),
            approve: format!("{approve:?}").to_lowercase(),
            sandbox: format!("{:?}", cfg.sandbox).to_lowercase(),
            session: chat.session.clone(),
            ..Default::default()
        },
        Completer {
            models: vec![chat.model.clone()],
            paths: Some(Arc::new(crate::file_refs::Paths::new(cfg))),
            skills: chat.skills.clone(),
            proposals: Some(Arc::new(crate::learning::WaitingProposals(
                cfg.home.join("skills").join(".proposals"),
            ))),
            ..Default::default()
        },
    );
    chat.refresh_sessions(&mut app.completer);
    app.busy_mode = tui_mode(chat.busy);
    // The status line's fields, times beside messages, quick commands.
    apply_prefs(&chat.prefs, &mut app);
    app.status.session_started = Some(std::time::Instant::now());
    app.status.branch = crate::slash_cmds::git_branch(&cfg.workspace);
    // The inbox: unread job results on the status line, new ones announced.
    let inbox_tz = crate::inbox_cmd::zone(cfg);
    let (mut inbox, inbox_note) = InboxWatch::start(&chat.store, &mut app);
    app.clock = Some(crate::chat_prefs::local_clock);
    app.completer.quick = crate::quick_cmds::listing(cfg);
    // The input history both chats share, and how the input box edits.
    let history = crate::input_history::History::of(&cfg.home);
    app.set_history(history.load());
    app.editor_mode = crate::connectors::Lookup::load(&cfg.home)
        .get("OSCAR_EDITOR_MODE")
        .map(|v| oscar_tui::EditorMode::parse(&v))
        .unwrap_or_default();
    // The transcript from the store (a resumed session's conversation);
    // the notes come after it, or the redraw would wipe them.
    chat.redraw(&mut app);
    if let Some(note) = crate::model_switch::auto_note(&cfg.settings) {
        app.notice(&note);
    }
    // Claude Code signing in with a key from the environment, not the
    // subscription: said once, so nobody is billed by surprise.
    if let Some(note) = crate::claude_code_notes::attended_note(&cfg.settings) {
        app.notice(&note);
    }
    if let Some(note) = crate::hangup::notice(cfg, &chat.session, fresh) {
        app.notice(&note);
    }
    if let Some(note) = back {
        app.notice(&note);
    }
    if let Some(note) = inbox_note {
        app.notice(&note);
    }
    if !skills.is_empty() {
        app.notice(&format!(
            "Skills loaded for this session: {}",
            skills.join(", ")
        ));
    }
    let mut agent = Some(chat.agent(&mut app)?);

    // Models for `/model <Tab>`: the chat's provider's (cached or live
    // catalogue), then every other provider with a key or sign-in here
    // (`provider:model`, from caches only), each with the provider it runs
    // on beside it, so with several connected you see which you pick.
    let mut models_rx = {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let provider = cfg.settings.provider_id();
        let base = cfg.settings.base.as_ref().map(|(b, _)| b.clone());
        let key = cfg.settings.key().map(str::to_string);
        let home = cfg.home.clone();
        let current = cfg.settings.clone();
        tokio::spawn(async move {
            let mut ids: Vec<String> = Vec::new();
            let mut notes: std::collections::HashMap<String, String> = Default::default();
            let mut authoritative = false;
            if let Some(provider) = provider {
                let catalog = oscar_providers::catalog(
                    provider,
                    base.as_deref(),
                    key.as_deref(),
                    Some(&home.join("cache")),
                    false,
                )
                .await;
                authoritative = catalog.source != oscar_providers::CatalogSource::Static;
                let name = provider.spec().display;
                for entry in catalog.entries.iter().filter(|e| e.usable()) {
                    let detail =
                        crate::catalogue::model_note(&home, provider, base.as_deref(), entry);
                    let note = if detail.is_empty() {
                        name.to_string()
                    } else {
                        format!("{name} · {detail}")
                    };
                    notes.insert(entry.id.clone(), note);
                    ids.push(entry.id.clone());
                }
            }
            if let (Ok(file), Ok(credentials)) = (
                crate::config::FileConfig::load(&home),
                crate::config::Credentials::load(&home),
            ) {
                let env = |name: &str| crate::secret_refs::env_var(&home, name);
                for (spec, note) in crate::model_switch::other_provider_choices(
                    &home,
                    &env,
                    file.as_ref(),
                    &credentials,
                    &current,
                ) {
                    // `provider · lab · window`: the provider by its name.
                    let named = spec
                        .split_once(':')
                        .and_then(|(p, _)| oscar_providers::ProviderId::parse(p))
                        .map(|p| {
                            let rest = note.split_once(" · ").map(|(_, r)| r).unwrap_or("");
                            if rest.is_empty() {
                                p.spec().display.to_string()
                            } else {
                                format!("{} · {rest}", p.spec().display)
                            }
                        })
                        .unwrap_or(note);
                    if !ids.contains(&spec) {
                        notes.insert(spec.clone(), named);
                        ids.push(spec);
                    }
                }
            }
            let _ = tx.send((ids, notes, authoritative));
        });
        Some(rx)
    };

    let log_path = redirect_log(&cfg.home);
    let depth = Depth::detect();
    let mut terminal = oscar_tui::ratatui::init();
    // A panic gives the terminal back whole: the keyboard modes, the mouse
    // and pastes too (ratatui's own hook leaves raw mode and the screen).
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        pop_keyboard();
        let _ = execute!(
            std::io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste,
            DisableFocusChange
        );
        previous(info);
    }));
    // A status-aware terminal (Herdr) is told what Oscar is doing (see
    // `term_status`); SIGTERM clears it and gives the terminal back.
    let _status = crate::term_status::start(
        cfg,
        crate::term_status::Place::Screen,
        Some(release_terminal),
    );
    // A terminal that hangs up (SSH dropped): note the session for the next
    // chat here (see `hangup`).
    crate::hangup::watch(cfg);
    // What the terminal shows when no turn runs and nothing waits for you:
    // idle, done after a turn, error after a failed one.
    let mut after = crate::term_status::State::Idle;
    // Focus changes tell notifications whether you are looking.
    let _ = execute!(std::io::stdout(), EnableBracketedPaste, EnableFocusChange);
    // Shift+Enter as a new line, where the terminal can tell it apart.
    let keyboard = matches!(
        oscar_tui::ratatui::crossterm::terminal::supports_keyboard_enhancement(),
        Ok(true)
    );
    if keyboard {
        push_keyboard();
    }
    // The mouse wheel scrolls the transcript (`mouse = off` keeps the
    // terminal's own selection; Shift+drag selects text either way in most
    // terminals).
    if chat.mouse {
        let _ = execute!(std::io::stdout(), EnableMouseCapture);
    }
    if let Some(path) = &log_path {
        tracing::info!(log = %path.display(), "tui started");
    }

    let mut turn: Option<Turn> = None;
    let mut pending: Option<tokio::sync::oneshot::Sender<Answer>> = None;
    let mut pending_clarify: Option<tokio::sync::oneshot::Sender<Option<Vec<Option<String>>>>> =
        None;
    let mut pending_secret: Option<tokio::sync::oneshot::Sender<Option<Vec<oscar_tui::Masked>>>> =
        None;
    let mut waiting = Waiting::default();
    // Every approval box says how long there is to answer.
    app.approval_wait = Some(format!(
        "{}.",
        crate::approvals::wait_line(crate::approvals::terminal_wait(&cfg.home))
    ));
    // After a stop, the turn gets a few seconds to end before it is
    // aborted the hard way.
    let mut stop_deadline: Option<tokio::time::Instant> = None;
    // The goal check after a turn, in flight.
    type Verdict =
        Result<(oscar_core::side::Verdict, oscar_core::Usage), oscar_core::ProviderError>;
    let mut judging: Option<tokio::task::JoinHandle<Verdict>> = None;
    let mut input = EventStream::new();
    // Ctrl+C twice: leave without waiting for reviews and titles.
    let mut forced = false;
    // Background-process reports: a notice as they happen, and a short turn
    // for the model when nothing is running (`process_notify_wake`).
    let mut reports = oscar_tools::process::global().subscribe();
    let wake = crate::process_notify::wake_on(cfg, crate::toolsets::Surface::Tui);
    let mut recheck = tokio::time::interval(crate::process_notify::RECHECK);
    // Results a job filed in the inbox meanwhile (the gateway runs jobs).
    let mut inbox_tick = tokio::time::interval(INBOX_RECHECK);
    inbox_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Background helpers: a notice when one starts or ends, and (above) a
    // short turn for its report when nothing runs.
    let mut helper_events = oscar_core::background::global().subscribe();
    // The dock and the monitor follow running work every second.
    let mut work_tick = tokio::time::interval(std::time::Duration::from_secs(1));
    // The pet moves a few times a second while it is animated.
    let mut pet_tick = tokio::time::interval(oscar_tui::pet::FRAME);
    pet_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // The status line's spinner turns while Oscar works.
    let mut spin_tick = tokio::time::interval(oscar_tui::app::SPIN_FRAME);
    spin_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // `oscar chat -q`: the first message, sent exactly as given (never read
    // as a command), with any `--image` attached.
    if let Some(text) = first {
        chat.talked = true;
        app.user(&text);
        let images = std::mem::take(&mut chat.images);
        let refs = Refs::of(&chat);
        turn = start(
            &mut app,
            &mut agent,
            Prompt {
                text,
                images,
                skills: Vec::new(),
                shared: None,
            },
            &events_tx,
            refs,
        );
    }

    // Set when `/handoff` moved the session to a chat: said as the chat ends.
    let mut handed: Option<String> = None;
    // A turn was running at the last look (a new one starts its footer's
    // count and its clock).
    let mut was_running = false;
    // The last full frame while the spinner turns: a tick that only moves
    // the spinner on draws the status line over it, not the whole screen.
    let mut last_frame: Option<oscar_tui::ratatui::buffer::Buffer> = None;
    let mut spin_only = false;
    let outcome: Result<()> = loop {
        if turn.is_none()
            && agent.is_some()
            && app.approval.is_none()
            && app.clarify.is_none()
            && app.secret.is_none()
            && let Some(text) = crate::process_notify::due(&chat.session, wake)
        {
            chat.talked = true;
            turn = start_wake(&mut app, &mut agent, &text, &events_tx);
        }
        if turn.is_some() && !was_running {
            chat.stats = crate::turn_footer::TurnStats::start();
            app.status.turn_started = Some(std::time::Instant::now());
            app.start_turn_tokens();
        }
        was_running = turn.is_some();
        app.set_work(crate::work::items(&chat.session));
        app.set_queued(chat.queue.previews(80));
        crate::tui_extras::refresh_tasks(&chat.store, &chat.session, &mut app);
        crate::tui_extras::poll(&mut app);
        app.tick_pet(std::time::Instant::now());
        for line in app.take_history_added() {
            history.add(&line);
        }
        // Between frames: what Oscar does now (sent only when it changed).
        crate::term_status::show(screen_status(
            &app,
            turn.is_some() || judging.is_some(),
            after,
        ));
        let theme = Theme::named(depth, chat.theme);
        let tick = if std::mem::take(&mut spin_only) {
            last_frame.as_ref()
        } else {
            None
        };
        let mut full = true;
        match terminal.draw(|f| {
            if tick.is_some_and(|last| oscar_tui::view::render_spinner_tick(f, &app, &theme, last))
            {
                full = false;
            } else {
                oscar_tui::render(f, &app, &theme);
            }
        }) {
            Ok(drawn) if full => {
                last_frame = app.spinner_animating().then(|| drawn.buffer.clone());
            }
            Ok(_) => {}
            Err(e) => break Err(e.into()),
        }
        tokio::select! {
            event = input.next() => {
                let Some(Ok(event)) = event else {
                    // The terminal is gone (quitting is an action, not
                    // this): the next chat here says how to get back.
                    crate::hangup::lost(chat.cfg);
                    break Ok(());
                };
                match app.on_event(event) {
                    Action::None => {}
                    Action::Quit => break Ok(()),
                    Action::ForceQuit => {
                        chat.control.stop();
                        forced = true;
                        break Ok(());
                    }
                    Action::Suspend => {
                        // The shell has the terminal until `fg`.
                        crate::term_status::pause();
                        suspend(&mut terminal, &mut input, chat.mouse, keyboard)
                    }
                    Action::OpenEditor(draft) => {
                        match edit_draft(&cfg.home, &mut terminal, &mut input, chat.mouse, keyboard, draft).await {
                            Ok(text) => app.set_draft(&text),
                            Err(e) => app.error(&e),
                        }
                    }
                    Action::PasteImage => paste_image(&mut chat, &mut app).await,
                    Action::Copy(text) => copy_selection(&mut app, &text),
                    Action::Shell { command, share } => start_shell(&mut chat, &mut app, command, share),
                    Action::Approve(ok) => {
                        if let Some(reply) = pending.take() {
                            let _ = reply.send((if ok { oscar_gateway::Choice::Once } else { oscar_gateway::Choice::Deny }, None));
                        }
                        next_modal(&mut app, &mut waiting, &mut pending, &mut pending_clarify);
                    }
                    Action::ApproveSession => {
                        if let Some(reply) = pending.take() {
                            let _ = reply.send((oscar_gateway::Choice::Session, None));
                        }
                        next_modal(&mut app, &mut waiting, &mut pending, &mut pending_clarify);
                    }
                    Action::ApproveAlways => {
                        if let Some(reply) = pending.take() {
                            let _ = reply.send((oscar_gateway::Choice::Always, None));
                        }
                        next_modal(&mut app, &mut waiting, &mut pending, &mut pending_clarify);
                    }
                    // Denied, with what to do instead: it joins the turn as
                    // the user's message (shown as one).
                    Action::DenyWithInstruction(text) => {
                        if let Some(reply) = pending.take() {
                            app.user(&text);
                            let _ = reply.send((oscar_gateway::Choice::Deny, Some(text)));
                        }
                        next_modal(&mut app, &mut waiting, &mut pending, &mut pending_clarify);
                    }
                    Action::EditFrom { .. } => {}
                    Action::ForkFrom { id, text } => {
                        match id.parse::<u64>() {
                            Ok(seq) if agent.is_some() => match chat.fork_before(&mut app, &mut agent, seq) {
                                Ok(_) => app.set_draft(&text),
                                Err(e) => app.error(&e.to_string()),
                            },
                            _ => app.notice("Wait for the current turn to finish, or stop it with Ctrl-C."),
                        }
                    }
                    Action::Picked { purpose, id } if crate::tui_extras::is_pet_purpose(&purpose) => {
                        crate::tui_extras::picked(&mut app, &purpose, &id, &pet_ctx(&chat));
                    }
                    Action::Picked { purpose, id } if purpose == "plan" => {
                        if id == "run" {
                            if agent.is_none() {
                                app.notice("Wait for the current turn to finish, or stop it with Ctrl-C.");
                            } else {
                                chat.talked = true;
                                turn = begin(&mut chat, &mut app, &mut agent, crate::slash_cmds::PLAN_GO, true, &events_tx);
                            }
                        } else {
                            app.notice("Not carried out. The plan stays in the conversation: ask for changes, or say go when you want it done.");
                        }
                    }
                    Action::Picked { purpose, id } if purpose == "rollback" => {
                        match chat.rollback_pending.take() {
                            Some(pending_rollback) if id != "cancel" => {
                                let rewind = if id == "rewind" { pending_rollback.rewind } else { 0 };
                                let (cfg, approver, ui) = (chat.cfg.clone(), chat.approver(), chat.ui.clone());
                                app.notice("Restoring…");
                                tokio::spawn(async move {
                                    let (text, rewind) = match crate::rollback::restore_with(&cfg, approver.as_ref(), pending_rollback.args).await {
                                        Ok(text) => (text, rewind),
                                        Err(text) => (text, 0),
                                    };
                                    let _ = ui.send(UiRequest::RolledBack(text, rewind));
                                });
                            }
                            _ => app.notice("Nothing was put back."),
                        }
                    }
                    Action::Clarified(answers) => {
                        if let Some(reply) = pending_clarify.take() {
                            let _ = reply.send(Some(answers));
                        }
                        next_modal(&mut app, &mut waiting, &mut pending, &mut pending_clarify);
                    }
                    Action::ClarifyCancelled => {
                        if let Some(reply) = pending_clarify.take() {
                            let _ = reply.send(None);
                        }
                        next_modal(&mut app, &mut waiting, &mut pending, &mut pending_clarify);
                    }
                    Action::SecretSubmitted(values) => {
                        if let Some(reply) = pending_secret.take() {
                            let _ = reply.send(Some(values));
                        }
                    }
                    Action::SecretCancelled => {
                        if let Some(reply) = pending_secret.take() {
                            let _ = reply.send(None);
                        }
                    }
                    Action::Picked { purpose, id } if purpose == "inbox" => {
                        if agent.is_none() {
                            app.notice("Wait for the current turn to finish, or stop it with Ctrl-C.");
                        } else if let Err(e) = open_inbox(&mut chat, &mut app, &mut agent, &id, inbox_tz) {
                            app.error(&e.to_string());
                        }
                    }
                    Action::Picked { purpose, id } if purpose == "resume" => {
                        if agent.is_none() {
                            app.notice("Wait for the current turn to finish, or stop it with Ctrl-C.");
                        } else if id == chat.session {
                            app.notice("That is the session you are in.");
                        } else if let Err(e) = resume(&mut chat, &mut app, &mut agent, id) {
                            app.error(&e.to_string());
                        }
                    }
                    Action::DeletePicked { purpose, id } if purpose == "resume" => {
                        let deleted = chat
                            .store
                            .lock()
                            .map_err(|_| anyhow!("session store poisoned"))
                            .and_then(|store| {
                                crate::sessions_cmd::delete_from_picker(&store, &id, &chat.session)
                            });
                        match deleted {
                            Ok(summary) => {
                                app.picker = None;
                                chat.refresh_sessions(&mut app.completer);
                                app.notice(&format!("Deleted {summary}"));
                            }
                            // The picker stays open, so another can be
                            // picked, and says why itself.
                            Err(e) => match app.picker.as_mut() {
                                Some(picker) => picker.refused = e.to_string(),
                                None => app.error(&e.to_string()),
                            },
                        }
                    }
                    Action::DeletePicked { .. } => {}
                    Action::Picked { purpose, id } if purpose == "model" => {
                        if agent.is_none() {
                            app.notice("Wait for the current turn to finish, or stop it with Ctrl-C.");
                        } else {
                            switch_model(&mut chat, &mut app, &mut agent, &id).await;
                        }
                    }
                    Action::Picked { .. } => {}
                    Action::VoiceToggle => {
                        chat.voice.toggle(&mut app, &cfg.home, &cfg.workspace, voice_send.clone())
                    }
                    Action::VoiceCancel => chat.voice.cancel(&mut app),
                    Action::StopWork(id) => app.notice(&crate::work::stop(&chat.session, &id)),
                    Action::SteerWork { id, text } => {
                        app.notice(&crate::work::steer(&chat.session, &id, &text))
                    }
                    // Esc Esc: the transcript browser (nothing is taken
                    // back by looking).
                    Action::RewindEdit => {
                        if agent.is_none() {
                            app.notice("Wait for the current turn to finish, or stop it with Ctrl-C.");
                        } else {
                            chat.open_transcript(&mut app);
                        }
                    }
                    Action::Cancel => {
                        if turn.is_some() {
                            if let Some(reply) = pending.take() {
                                let _ = reply.send((oscar_gateway::Choice::Deny, None));
                            }
                            if let Some(reply) = pending_secret.take() {
                                let _ = reply.send(None);
                            }
                            app.secret = None;
                            app.approval = None;
                            pause_goal(&mut chat, &mut app, "the turn was stopped");
                            if chat.control.stop() {
                                app.notice("Stopping… (Ctrl-C again within 2 s leaves Oscar)");
                                stop_deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_secs(3));
                            } else if let Some(handle) = turn.take() {
                                // Not a turn the control knows (a compression,
                                // or one still starting): the hard way.
                                handle.abort();
                                after = crate::term_status::State::Idle;
                                app.status.busy = false;
                                app.notice("Stopped.");
                                match chat.agent(&mut app) {
                                    Ok(a) => agent = Some(a),
                                    Err(e) => app.error(&e.to_string()),
                                }
                            }
                        } else if let Some(handle) = chat.shell.take() {
                            handle.abort();
                            app.shell_finished(false, "(stopped)", "stopped");
                        }
                    }
                    action @ (Action::Redirect(_) | Action::Queue(_) | Action::Steer(_)) => {
                        let (text, mode) = match action {
                            Action::Redirect(t) => (t, oscar_core::BusyMode::Interrupt),
                            Action::Steer(t) => (t, oscar_core::BusyMode::Steer),
                            Action::Queue(t) => (t, oscar_core::BusyMode::Queue),
                            _ => unreachable!("matched above"),
                        };
                        if let Some(text) = typed_while_busy(&mut chat, &mut app, turn.is_some(), text, mode) {
                            chat.talked = true;
                            turn = begin(&mut chat, &mut app, &mut agent, &text, true, &events_tx);
                        }
                    }
                    // An earlier message, edited: the session forks just
                    // before it and the edit runs there.
                    Action::Submit(text) if app.editing_from.is_some() => {
                        let from = app.editing_from.take().and_then(|id| id.parse::<u64>().ok());
                        match from {
                            Some(seq) if agent.is_some() => match chat.fork_before(&mut app, &mut agent, seq) {
                                Ok(_) => {
                                    chat.talked = true;
                                    turn = begin(&mut chat, &mut app, &mut agent, text.trim(), true, &events_tx);
                                }
                                Err(e) => app.error(&e.to_string()),
                            },
                            _ => app.notice("Wait for the current turn to finish, or stop it with Ctrl-C."),
                        }
                    }
                    Action::Submit(text) => {
                        let text = text.trim().to_string();
                        // A pasted image path starts with `/` too: it is a
                        // message with that picture, not a command.
                        if text.starts_with('/') && !crate::media::starts_with_image(&text) {
                            match command(&mut chat, &mut app, &mut agent, &text, turn.is_some()) {
                                Ok(Next::Quit) => break Ok(()),
                                Ok(Next::Ask(retry)) => {
                                    chat.talked = true;
                                    turn = begin(&mut chat, &mut app, &mut agent, &retry, true, &events_tx);
                                }
                                Ok(Next::Quiet(text)) => {
                                    chat.talked = true;
                                    turn = begin(&mut chat, &mut app, &mut agent, &text, false, &events_tx);
                                }
                                Ok(Next::Compress(focus, keep)) => {
                                    turn = compress(&mut app, &mut agent, focus, keep, &events_tx, &chat);
                                }
                                Ok(Next::Plan(task)) => {
                                    chat.talked = true;
                                    turn = plan(&mut chat, &mut app, &mut agent, &task, &events_tx);
                                }
                                Ok(Next::Typed(text, mode)) => {
                                    if let Some(text) = typed_while_busy(&mut chat, &mut app, turn.is_some(), text, mode) {
                                        chat.talked = true;
                                        turn = begin(&mut chat, &mut app, &mut agent, &text, true, &events_tx);
                                    }
                                }
                                Ok(Next::Stop) => {
                                    if turn.is_some() && chat.control.stop() {
                                        pause_goal(&mut chat, &mut app, "the turn was stopped");
                                        app.notice("Stopping…");
                                        stop_deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_secs(3));
                                    } else if turn.is_none() {
                                        app.notice("Nothing is running.");
                                    }
                                }
                                Ok(Next::RunQueue) => {
                                    chat.queue_paused = false;
                                    if turn.is_none() && let Some(next) = chat.queue.pop() {
                                        turn = begin(&mut chat, &mut app, &mut agent, &next, true, &events_tx);
                                    }
                                    app.status.queued = chat.queue.len();
                                }
                                Ok(Next::Paste) => paste_image(&mut chat, &mut app).await,
                                Ok(Next::Editor(draft)) => {
                                    match edit_draft(&cfg.home, &mut terminal, &mut input, chat.mouse, keyboard, draft).await {
                                        Ok(text) => app.set_draft(&text),
                                        Err(e) => app.error(&e),
                                    }
                                }
                                Ok(Next::Model(args)) => {
                                    switch_model(&mut chat, &mut app, &mut agent, &args).await;
                                }
                                Ok(Next::Once(spec, prompt)) => {
                                    let back = ModelBack {
                                        provider: chat.provider.clone(),
                                        model: chat.model.clone(),
                                        switched: chat.switched.clone(),
                                        label: app.status.provider.clone(),
                                    };
                                    switch_model(&mut chat, &mut app, &mut agent, &spec).await;
                                    // Switched (a new provider): back after one turn.
                                    if !Arc::ptr_eq(&chat.provider, &back.provider) {
                                        app.notice(&format!("For one turn only: then back on {}.", back.model));
                                        chat.model_back = Some(back);
                                        if let Some(prompt) = prompt {
                                            chat.talked = true;
                                            turn = begin(&mut chat, &mut app, &mut agent, &prompt, true, &events_tx);
                                        }
                                    }
                                }
                                Ok(Next::ModelPicker) => {
                                    let current = chat.now().settings.clone();
                                    let items: Vec<oscar_tui::PickerItem> =
                                        crate::model_switch::choices(chat.cfg, &current, 200)
                                            .await
                                            .into_iter()
                                            .map(|(spec, note)| oscar_tui::PickerItem {
                                                id: spec.clone(),
                                                label: spec,
                                                detail: note,
                                            })
                                            .collect();
                                    app.open_picker(oscar_tui::PickerView::new(
                                        "Model — type to filter, Enter switches this chat (/model <id> --global saves)",
                                        "model",
                                        items,
                                    ));
                                }
                                Ok(Next::Usage) => {
                                    let context = agent.as_ref().map(|a| a.context_estimate());
                                    let text = crate::usage_cmd::chat_report(
                                        &chat.cfg.home,
                                        &chat.now().settings,
                                        &chat.store,
                                        &chat.session,
                                        context,
                                    )
                                    .await;
                                    app.notice(&text);
                                }
                                Ok(Next::Handoff(args)) => {
                                    app.notice("Handing the session over…");
                                    let mode = chat.approve.get();
                                    match crate::handoff::hand_off(chat.cfg, &chat.store, &chat.session, mode, "tui", &args).await {
                                        Ok(done) => {
                                            handed = Some(done.message(&chat.session));
                                            break Ok(());
                                        }
                                        Err(why) => app.error(&format!("Not handed over: {why}")),
                                    }
                                }
                                Ok(Next::Stay) => {}
                                Err(e) => app.error(&e.to_string()),
                            }
                        } else {
                            // While a turn runs only a pasted image path
                            // comes here (the screen sends what starts with
                            // `/` as it is): it waits like any message.
                            let mode = chat.busy;
                            if let Some(text) = typed_while_busy(&mut chat, &mut app, turn.is_some(), text, mode) {
                                chat.talked = true;
                                chat.spoken_turn = app.last_submit_voice;
                                turn = begin(&mut chat, &mut app, &mut agent, &text, true, &events_tx);
                            }
                        }
                    }
                }
            }
            Some(event) = events_rx.recv() => {
                chat.stats.observe(&event);
                apply(&mut app, event, chat.show_reasoning);
            }
            report = reports.recv() => {
                if let Ok(report) = report && report.owner == chat.session {
                    app.notice(&report.notice());
                }
            }
            event = helper_events.recv() => {
                if let Ok(event) = event && event.owner == chat.session {
                    app.notice(&event.notice());
                }
            }
            _ = inbox_tick.tick() => inbox.check(&chat.store, &mut app, inbox_tz),
            _ = recheck.tick() => {
                // A question that went unanswered in time: its modal closes
                // (the model was told to decide).
                if pending_clarify.as_ref().is_some_and(|reply| reply.is_closed()) {
                    pending_clarify = None;
                    app.clarify = None;
                    app.notice("No answer in time: Oscar decides and says what it assumed.");
                    next_modal(&mut app, &mut waiting, &mut pending, &mut pending_clarify);
                }
                waiting.clarify.retain(|(_, reply)| !reply.is_closed());
            }
            // Only a redraw: the pet moved on (see `tick_pet` above).
            _ = pet_tick.tick(), if app.pet_animating() => {}
            // Only the status line's spinner moved on.
            _ = spin_tick.tick(), if app.spinner_animating() => spin_only = true,
            _ = work_tick.tick() => {
                // An approval nobody answered in time was refused (the
                // notice says so): its box closes, the next one opens.
                waiting.asks.retain(|(_, reply, _)| !reply.is_closed());
                if pending.as_ref().is_some_and(|reply| reply.is_closed()) {
                    pending = None;
                    app.approval = None;
                    next_modal(&mut app, &mut waiting, &mut pending, &mut pending_clarify);
                }
                chat.voice.tick(&mut app, &cfg.home, &cfg.workspace, voice_send.clone());
                // The goal and the repeats kept in the database; those of a
                // session just opened come back.
                if let Some(note) = chat.standing.sync(&chat.store, &chat.session, &mut chat.goal, &mut chat.repeats, "/") {
                    app.notice(&note);
                    app.status.goal = chat.goal.as_ref().map(|g| g.status());
                }
                // A `/loop` or `/heartbeat` due, when the chat is idle.
                if turn.is_none()
                    && agent.is_some()
                    && app.approval.is_none()
                    && app.clarify.is_none()
                    && app.secret.is_none()
                    && app.picker.is_none()
                    && app.transcript.is_none()
                    && app.editing_from.is_none()
                    && app.editor.is_empty()
                    && judging.is_none()
                    && let Some((kind, prompt, note)) = chat.repeats.due(std::time::Instant::now())
                {
                    chat.talked = true;
                    chat.repeat_turn = Some(kind);
                    turn = begin(&mut chat, &mut app, &mut agent, &prompt, true, &events_tx);
                    if let Some(note) = note {
                        app.notice(&note);
                    }
                }
                app.status.repeating = chat.repeats.badge();
            }
            Some(request) = ui_rx.recv() => match request {
                UiRequest::Ask(view, reply, shown) => {
                    signal(&chat, &app, crate::chat_prefs::Event::Waiting, &format!("Oscar asks to run {}", view.tool));
                    if app.approval.is_some() || app.clarify.is_some() || app.secret.is_some() {
                        waiting.asks.push_back((view, reply, shown));
                    } else {
                        show_approval(&mut app, &mut pending, view, reply, shown);
                    }
                }
                UiRequest::Quick(output, ok) => {
                    chat.shell = None;
                    app.shell_finished(ok, &output, if ok { "done" } else { "failed" });
                }
                UiRequest::RolledBack(text, rewind) => {
                    app.notice(&text);
                    if rewind > 0 {
                        if agent.is_none() {
                            app.notice("The conversation was not rewound: a turn is running (/rewind does it after).");
                        } else {
                            let removed = chat
                                .store
                                .lock()
                                .ok()
                                .and_then(|s| s.rewind(&chat.session, rewind).ok())
                                .unwrap_or_default();
                            match chat.agent(&mut app) {
                                Ok(a) => agent = Some(a),
                                Err(e) => app.error(&e.to_string()),
                            }
                            chat.redraw(&mut app);
                            app.notice(&crate::sessions_cmd::rewind_note(&removed));
                        }
                    }
                }
                UiRequest::Notice(text) => app.notice(&text),
                UiRequest::Learned(text) => app.learned(&text),
                UiRequest::Clarify(questions, reply) => {
                    signal(&chat, &app, crate::chat_prefs::Event::Waiting, "Oscar has a question for you");
                    if app.approval.is_some() || app.clarify.is_some() || app.secret.is_some() {
                        waiting.clarify.push_back((questions, reply));
                    } else {
                        app.ask_questions(questions);
                        pending_clarify = Some(reply);
                    }
                }
                UiRequest::Secret(view, reply) => {
                    signal(&chat, &app, crate::chat_prefs::Event::Waiting, "Oscar waits for you");
                    if app.secret.is_some() {
                        // One secret prompt at a time; a second is refused.
                        let _ = reply.send(None);
                    } else {
                        app.ask_secret(view);
                        pending_secret = Some(reply);
                    }
                }
                UiRequest::Titled(session, title) => {
                    if session == chat.session {
                        app.status.title = Some(title);
                    }
                }
                UiRequest::NextMessage(reply, text) => app.propose_next(&reply, text.as_deref()),
                UiRequest::Aside(label, text) => app.aside(&label, &text),
                UiRequest::BgDone => app.status.background = chat.bg.running(),
                UiRequest::Voice(event) => {
                    // Hands-free: what was said is sent at once.
                    if let Some(text) = chat.voice.event(&mut app, event, turn.is_some()) {
                        chat.talked = true;
                        chat.spoken_turn = true;
                        turn = begin(&mut chat, &mut app, &mut agent, &text, true, &events_tx);
                    }
                }
                UiRequest::Shell(outcome, share) => {
                    chat.shell = None;
                    let mut shown = outcome.shown();
                    if !outcome.ok() && outcome.status.is_ok() {
                        shown.push_str(&format!("\n[{}]", outcome.summary()));
                    }
                    app.shell_finished(outcome.ok(), &shown, &outcome.summary());
                    if share {
                        chat.shell_context.push(outcome.context());
                        app.notice("Shared: the command and its output go to Oscar with your next message.");
                    }
                }
                UiRequest::BrowserAttached(tool, text) => {
                    chat.browser = Some(tool);
                    app.notice(&text);
                    // The agent offers the browser from now on.
                    if agent.is_some() {
                        match chat.agent(&mut app) {
                            Ok(a) => agent = Some(a),
                            Err(e) => app.error(&e.to_string()),
                        }
                    } else {
                        chat.rebuild_agent = true;
                    }
                }
            },
            () = async {
                tokio::time::sleep_until(stop_deadline.expect("guarded")).await
            }, if stop_deadline.is_some() => {
                stop_deadline = None;
                if let Some(handle) = turn.take() {
                    handle.abort();
                    after = crate::term_status::State::Idle;
                    app.status.busy = false;
                    app.notice("Stopped (the turn did not end by itself in time).");
                    match chat.agent(&mut app) {
                        Ok(a) => agent = Some(a),
                        Err(e) => app.error(&e.to_string()),
                    }
                }
            }
            verdict = async { judging.as_mut().expect("guarded").await }, if judging.is_some() => {
                judging = None;
                if let Some(text) = goal_verdict(&mut chat, &mut app, verdict, turn.is_some()) {
                    turn = begin(&mut chat, &mut app, &mut agent, &text, false, &events_tx);
                }
                app.status.goal = chat.goal.as_ref().map(|g| g.status());
            }
            ids = async { models_rx.as_mut().expect("guarded").await }, if models_rx.is_some() => {
                models_rx = None;
                if let Ok((ids, notes, authoritative)) = ids && !ids.is_empty() {
                    app.completer.models = ids.clone();
                    app.completer.model_notes = notes;
                    if authoritative {
                        // What `/model` checks: the chat's provider's models
                        // (the others are written `provider:model`).
                        app.completer.models_from_catalog =
                            ids.into_iter().filter(|id| !id.contains(':')).collect();
                    }
                }
            }
            joined = async { turn.as_mut().expect("guarded").await }, if turn.is_some() => {
                turn = None;
                // Events still in flight belong before the footer.
                while let Ok(event) = events_rx.try_recv() {
                    chat.stats.observe(&event);
                    apply(&mut app, event, chat.show_reasoning);
                }
                let joined = joined.map(|(mut a, result)| {
                    if let Some(effort) = chat.effort {
                        a.set_reasoning(effort);
                    }
                    (a, result)
                });
                stop_deadline = None;
                app.status.turn_started = None;
                let plan_ended = chat.plan_pending && !matches!(joined, Ok((_, Ok(_))));
                if plan_ended {
                    chat.plan_pending = false;
                }
                let mut stopped = false;
                let mut finished = false;
                let repeat_turn = chat.repeat_turn.take();
                let repeated = repeat_turn.is_some();
                // Done after a turn (a compression is no turn: idle), error
                // after a failed one, idle after a stop; shown once nothing
                // more runs by itself.
                after = match &joined {
                    Ok((_, Ok(out))) if out.turns > 0 => crate::term_status::State::Done,
                    Ok((_, Ok(_) | Err(oscar_core::AgentError::Stopped))) => crate::term_status::State::Idle,
                    Ok((_, Err(_))) => crate::term_status::State::Error,
                    Err(e) if e.is_cancelled() => crate::term_status::State::Idle,
                    Err(_) => crate::term_status::State::Error,
                };
                match joined {
                    Ok((a, Err(oscar_core::AgentError::Stopped))) => {
                        agent = Some(a);
                        app.status.busy = false;
                        app.notice("Stopped.");
                        stopped = true;
                    }
                    Ok((a, Ok(out))) => {
                        finished = out.turns > 0;
                        // A loop's run: `--until` and self-pacing read its reply.
                        if let Some(kind) = repeat_turn
                            && let Some(note) = chat.repeats.after_run(kind, &out.text, std::time::Instant::now())
                        {
                            app.notice(&note);
                        }
                        let (estimate, window) = a.context_estimate();
                        app.status.context = crate::tuning::context_label(estimate, window);
                        app.status.context_window = window;
                        // `cache_keep_warm`: pings while the chat is idle.
                        if out.turns > 0
                            && let Some(minutes) = crate::keep_warm::minutes(chat.now())
                            && let Some(request) = a.warm_request()
                        {
                            let ui = chat.ui.clone();
                            crate::keep_warm::screen().arm(
                                minutes,
                                chat.provider.clone(),
                                request,
                                chat.model.clone(),
                                chat.store.clone(),
                                chat.session.clone(),
                                Arc::new(move |text: String| {
                                    let _ = ui.send(UiRequest::Notice(text));
                                }),
                            );
                        }
                        agent = Some(a);
                        // The learning loop: reviews run in the background when
                        // due; what they produce shows up as a notice. A
                        // `/compress` made no turn to review.
                        let notify: crate::learning::Notify = {
                            let ui = chat.ui.clone();
                            Arc::new(move |note: crate::learning::Note| {
                                let _ = ui.send(UiRequest::Learned(note.with_typed_choice("/")));
                            })
                        };
                        if out.turns > 0 {
                            crate::reviewer(chat.cfg, chat.provider.clone(), &chat.model)
                                .after_turn(
                                    &chat.session,
                                    out.messages.clone(),
                                    crate::toolsets::offers(
                                        chat.cfg,
                                        crate::toolsets::Surface::Tui,
                                        crate::learning::SKILL_TOOL,
                                    ),
                                    Some(notify),
                                );
                            // The first exchange gets a title, in the background.
                            let titled: crate::titles::Notify = {
                                let (ui, session) = (chat.ui.clone(), chat.session.clone());
                                Arc::new(move |title: String| {
                                    let _ = ui.send(UiRequest::Titled(session.clone(), title));
                                })
                            };
                            crate::titles::after_turn(
                                chat.cfg,
                                chat.provider.clone(),
                                &chat.model,
                                &chat.store,
                                &chat.session,
                                Some(titled),
                            );
                        }
                        let tokens = out.usage.prompt_tokens + out.usage.completion_tokens;
                        let cost = record_turn(&chat.store, &chat.session, &chat.model, out.usage);
                        // The footer: time, files, commands (`footer =
                        // off`: the tokens only).
                        let footer = if chat.prefs.footer && out.turns > 0 {
                            chat.stats.footer(tokens, cost)
                        } else {
                            match cost {
                                Some(c) if c > 0.0 => format!("[{tokens} tokens, {}]", oscar_core::format_usd(c)),
                                _ => format!("[{tokens} tokens]"),
                            }
                        };
                        if out.turns > 0 && chat.stats.unverified_edit(&out.text) {
                            app.notice(crate::turn_footer::NO_CHANGE_NOTE);
                        }
                        app.finish_turn(tokens, &footer);
                        app.status.tokens_per_sec = chat.stats.tokens_per_sec(out.usage.completion_tokens);
                        app.status.cache_hit = (out.usage.prompt_tokens > 0).then(|| {
                            (out.usage.cached_tokens.saturating_mul(100) / out.usage.prompt_tokens).min(100) as u8
                        });
                        if out.turns > 0 {
                            signal(&chat, &app, crate::chat_prefs::Event::TurnDone(chat.stats.elapsed()), "Oscar finished");
                            let spoken = std::mem::take(&mut chat.spoken_turn);
                            chat.voice.after_turn(&cfg.home, &out.text, spoken, voice_send.clone());
                        }
                        // A plan: carry it out now?
                        if std::mem::take(&mut chat.plan_pending) {
                            app.open_picker(oscar_tui::PickerView::new(
                                "Carry out this plan now?",
                                "plan",
                                vec![
                                    oscar_tui::PickerItem {
                                        id: "run".into(),
                                        label: "Yes, carry it out".into(),
                                        detail: "a normal turn: changes ask as usual".into(),
                                    },
                                    oscar_tui::PickerItem {
                                        id: "no".into(),
                                        label: "Not now".into(),
                                        detail: "the plan stays in the conversation".into(),
                                    },
                                ],
                            ));
                        }
                        if let Ok(store) = chat.store.lock()
                            && let Ok((_, _, _, total, _)) = store.usage_totals(&chat.session)
                            && total > 0.0
                        {
                            app.status.cost = Some(oscar_core::format_usd(total));
                        }
                    }
                    Ok((a, Err(e))) => {
                        agent = Some(a);
                        app.status.busy = false;
                        app.error(&e.to_string());
                    }
                    Err(e) => {
                        app.status.busy = false;
                        stopped = e.is_cancelled();
                        if !e.is_cancelled() {
                            app.error(&format!("the turn stopped unexpectedly: {e}"));
                        }
                        match chat.agent(&mut app) {
                            Ok(a) => agent = Some(a),
                            Err(e) => app.error(&e.to_string()),
                        }
                    }
                }
                // A `/model --once` or `/moa` turn ended: back on the model.
                if let Some(back) = chat.model_back.take() {
                    model_back(&mut chat, &mut app, &mut agent, back);
                }
                // What comes next: what the turn did not take, then the
                // queue, then the standing goal. After a stop nothing runs
                // by itself.
                let leftover = chat.control.take_leftover();
                if stopped {
                    if let Some(text) = leftover {
                        chat.queue.push(&text);
                    }
                    if !chat.queue.is_empty() {
                        chat.queue_paused = true;
                        app.notice(&format!(
                            "{} queued message(s) wait: /queue run sends them, /queue clear drops them.",
                            chat.queue.len()
                        ));
                    }
                } else if let Some(text) = leftover {
                    turn = begin(&mut chat, &mut app, &mut agent, &text, false, &events_tx);
                } else if !chat.queue_paused && let Some(next) = chat.queue.pop() {
                    turn = begin(&mut chat, &mut app, &mut agent, &next, true, &events_tx);
                } else if finished
                    && let Some(goal) = chat.goal.as_ref().filter(|g| !g.paused)
                    && let Some(a) = agent.as_ref()
                {
                    app.notice("Checking the goal…");
                    let (provider, model, text) = (chat.provider.clone(), chat.model.clone(), goal.judged_text());
                    let history = a.history().to_vec();
                    judging = Some(tokio::spawn(async move {
                        oscar_core::side::judge_goal(provider.as_ref(), &model, &text, &history).await
                    }));
                }
                // Nothing runs by itself and nobody types yet: what might
                // the user send next (`suggest_next_message`)?
                if finished && !repeated && turn.is_none() && judging.is_none() {
                    propose_next(&mut chat, &app);
                }
                app.status.queued = chat.queue.len();
                app.status.goal = chat.goal.as_ref().map(|g| g.status());
            }
        }
    };

    // Leaving: the terminal shows a plain program again, before the
    // reviews and the title are waited for.
    crate::term_status::clear();
    // The last lines sent (`/exit` itself) are history too.
    for line in app.take_history_added() {
        history.add(&line);
    }
    // The goal and the repeats stay with the session for next time.
    chat.standing.sync(
        &chat.store,
        &chat.session,
        &mut chat.goal,
        &mut chat.repeats,
        "/",
    );
    chat.standing
        .flush(&chat.store, chat.goal.as_ref(), &chat.repeats);
    // Anything still waiting for an answer is refused on the way out.
    if let Some(reply) = pending.take() {
        let _ = reply.send((oscar_gateway::Choice::Deny, None));
    }
    if let Some(reply) = pending_clarify.take() {
        let _ = reply.send(None);
    }
    if let Some(reply) = pending_secret.take() {
        let _ = reply.send(None);
    }
    if let Some(handle) = turn.take() {
        handle.abort();
    }
    if let Some(judge) = judging.take() {
        judge.abort();
    }
    if let Some(proposing) = chat.proposing.take() {
        proposing.abort();
    }
    if let Some(shell) = chat.shell.take() {
        shell.abort();
    }
    chat.bg.stop_all();
    chat.voice.stop_all();
    for (_, reply, _) in waiting.asks.drain(..) {
        let _ = reply.send((oscar_gateway::Choice::Deny, None));
    }
    for (_, reply) in waiting.clarify.drain(..) {
        let _ = reply.send(None);
    }
    if std::mem::take(&mut chat.talked) {
        crate::hooks::session_end(chat.cfg, &chat.session).await;
    }
    // Let a running review, the title and the memory provider finish
    // before exiting (a forced exit waits only a moment).
    let wait = |secs: u64| std::time::Duration::from_secs(if forced { 1 } else { secs });
    crate::titles::settle(wait(15)).await;
    crate::learning::settle(wait(60)).await;
    if let Some(agent) = agent.as_mut() {
        agent.settle_memory(wait(10)).await;
    }
    // Background helpers and processes stop with the chat.
    oscar_core::background::global().close(&chat.session).await;
    crate::backends::shutdown().await;
    release_terminal();
    restore_log();
    // The last exchanges stay in the normal scrollback (`exit_transcript`).
    if chat.prefs.exit_transcript > 0 {
        let width = oscar_tui::ratatui::crossterm::terminal::size()
            .map(|(w, _)| w as usize)
            .unwrap_or(100)
            .clamp(40, 200);
        let theme = Theme::named(depth, chat.theme);
        let text = oscar_tui::transcript_text(
            &app,
            &theme,
            width.saturating_sub(1),
            chat.prefs.exit_transcript,
            depth != Depth::None,
        );
        if !text.trim().is_empty() {
            println!("{}", text.trim_end());
        }
    }
    match handed {
        Some(text) => eprintln!("{}", crate::visible(&text)),
        None => eprintln!(
            "session {}: `oscar chat --session {}` continues it.",
            chat.session, chat.session
        ),
    }
    outcome
}

/// What a turn needs to attach `@path` references: the configuration (for
/// the reach rules) and the screen (for the notes).
struct Refs {
    cfg: Cfg,
    ui: tokio::sync::mpsc::UnboundedSender<UiRequest>,
    session: String,
}

impl Refs {
    fn of(chat: &Chat) -> Self {
        Self {
            cfg: chat.cfg.clone(),
            ui: chat.ui.clone(),
            session: chat.session.clone(),
        }
    }
}

/// Put an approval box on the screen. Its time to be answered runs from
/// now: whoever asked is told it is shown (see `answered_within`).
fn show_approval(
    app: &mut App,
    pending: &mut Option<ApprovalReply>,
    view: ApprovalView,
    reply: ApprovalReply,
    shown: Shown,
) {
    app.ask(view);
    *pending = Some(reply);
    let _ = shown.send(());
}

/// The next modal waiting for the screen, once one was answered.
fn next_modal(
    app: &mut App,
    waiting: &mut Waiting,
    pending: &mut Option<ApprovalReply>,
    pending_clarify: &mut Option<tokio::sync::oneshot::Sender<Option<Vec<Option<String>>>>>,
) {
    if app.approval.is_some() || app.clarify.is_some() || app.secret.is_some() {
        return;
    }
    if let Some((view, reply, shown)) = waiting.asks.pop_front() {
        show_approval(app, pending, view, reply, shown);
    } else if let Some((questions, reply)) = waiting.clarify.pop_front() {
        app.ask_questions(questions);
        *pending_clarify = Some(reply);
    }
}

/// A message typed while a turn may be running, as `mode` says: the turn
/// takes it (redirect, steer), or it waits in the queue. `Some` when no
/// turn runs: the caller starts one with it.
fn typed_while_busy(
    chat: &mut Chat,
    app: &mut App,
    running: bool,
    text: String,
    mode: oscar_core::BusyMode,
) -> Option<String> {
    use oscar_core::{BusyMode, Taken};
    let text = text.trim().to_string();
    if text.is_empty() {
        return None;
    }
    if !running {
        return Some(text);
    }
    // Pictures cannot join a running turn: they wait for the next one.
    let has_images =
        !chat.images.is_empty() || !crate::media::pasted_images(&text, chat.cfg).is_empty();
    let skill = text.starts_with('/');
    let taken = match mode {
        _ if has_images || skill => Taken::No,
        BusyMode::Interrupt => chat.control.redirect(text.clone()),
        BusyMode::Steer => chat.control.steer(text.clone()),
        BusyMode::Queue => Taken::No,
    };
    if taken == Taken::Yes {
        app.user(&text);
        if mode == BusyMode::Steer {
            app.notice("This joins the running turn after its next tool result.");
        }
        return None;
    }
    let n = chat.queue.push(&text);
    app.status.queued = chat.queue.len();
    let why = match mode {
        _ if has_images => " (pictures wait for the next turn)",
        BusyMode::Steer => " (no tool has run yet, so it waits for the next turn)",
        _ => "",
    };
    app.notice(&format!(
        "queued for after this turn{why}: {} · {n} waiting · /queue lists them",
        crate::live::preview(&text, 60)
    ));
    None
}

/// Start a turn on `text` the way a typed message starts one: a skill
/// command loads its skills, `/image` attachments and pasted image paths go
/// with it. `show`: put the message in the transcript (not when it is there
/// already, or is Oscar's own continuation).
/// Have the user's next message proposed for the empty prompt, when that
/// is on and the prompt would show it.
fn propose_next(chat: &mut Chat, app: &App) {
    if !app.prompt_is_free() || !crate::next_message::enabled(chat.cfg) {
        return;
    }
    let exchanges = app.last_exchanges(crate::next_message::EXCHANGES);
    let Some((_, reply)) = exchanges.last().cloned() else {
        return;
    };
    let ui = chat.ui.clone();
    let task = crate::next_message::propose(
        chat.cfg,
        chat.provider.clone(),
        &chat.model,
        &chat.store,
        &chat.session,
        exchanges,
        Box::new(move |text| {
            let _ = ui.send(UiRequest::NextMessage(reply, text));
        }),
    );
    chat.proposing = Some(task);
}

fn begin(
    chat: &mut Chat,
    app: &mut App,
    agent: &mut Option<ChatAgent>,
    text: &str,
    show: bool,
    events: &tokio::sync::mpsc::UnboundedSender<AgentEvent>,
) -> Option<Turn> {
    // A proposal still being written would come too late.
    if let Some(proposing) = chat.proposing.take() {
        proposing.abort();
    }
    let mut skills = Vec::new();
    let mut prompt = text.to_string();
    if let Some((names, rest)) = crate::live::split_skills(text, '/', &chat.skills, |n| {
        oscar_tui::complete::is_command(&format!("/{n}"))
    }) {
        prompt = crate::live::skill_prompt(&names, &rest);
        skills = names;
    }
    if std::mem::take(&mut chat.rebuild_agent) && agent.is_some() {
        match chat.agent(app) {
            Ok(a) => *agent = Some(a),
            Err(e) => app.error(&e.to_string()),
        }
    }
    let mut images = std::mem::take(&mut chat.images);
    for (image, label) in crate::media::pasted_images(&prompt, chat.cfg) {
        app.notice(&format!("attached {label}"));
        crate::tui_images::show_part(app, &image);
        images.push(image);
    }
    // `!!command` output goes with the user's next message.
    let shared = if show && !chat.shell_context.is_empty() {
        Some(std::mem::take(&mut chat.shell_context).join("\n\n"))
    } else {
        None
    };
    if show {
        app.user(text);
    }
    let kept = shared.clone();
    let turn = start(
        app,
        agent,
        Prompt {
            text: prompt,
            images,
            skills,
            shared,
        },
        events,
        Refs::of(chat),
    );
    // No turn started: what was shared waits for the next one.
    if turn.is_none()
        && let Some(kept) = kept
    {
        chat.shell_context.push(kept);
    }
    turn
}

/// What a turn starts with.
struct Prompt {
    text: String,
    images: Vec<oscar_core::ImagePart>,
    /// Skills loaded for this turn (a skill command).
    skills: Vec<String>,
    /// What `!!command`s shared since the last message.
    shared: Option<String>,
}

fn start(
    app: &mut App,
    agent: &mut Option<ChatAgent>,
    prompt: Prompt,
    events: &tokio::sync::mpsc::UnboundedSender<AgentEvent>,
    refs: Refs,
) -> Option<Turn> {
    let Some(mut a) = agent.take() else {
        app.notice("Still working on the last message (Ctrl-C stops it).");
        return None;
    };
    crate::keep_warm::screen().disarm();
    app.status.busy = true;
    let tx = events.clone();
    Some(tokio::spawn(async move {
        // `@path` references and skills are read here, beside the screen;
        // the transcript keeps the message as typed.
        let attached = crate::file_refs::expand(&refs.cfg, &prompt.text).await;
        for note in attached.notes {
            let _ = refs.ui.send(UiRequest::Notice(note));
        }
        let mut context = attached.context.unwrap_or_default();
        if !prompt.skills.is_empty() {
            match crate::live::skill_context(
                &refs.cfg,
                &prompt.skills,
                crate::toolsets::Surface::Tui,
            )
            .await
            {
                Ok(text) => {
                    crate::skill_setup::record_env(
                        &refs.session,
                        &crate::library(&refs.cfg),
                        &prompt.skills,
                    );
                    let _ = refs.ui.send(UiRequest::Notice(format!(
                        "skill loaded for this turn: {}",
                        prompt.skills.join(", ")
                    )));
                    context = format!("{text}\n\n{context}");
                }
                Err(e) => {
                    let _ = refs.ui.send(UiRequest::Notice(e));
                }
            }
        }
        // Background-process reports not yet handed over ride along.
        if let Some(reports) = crate::process_notify::pending_context(&refs.session) {
            context = format!("{context}\n\n{reports}");
        }
        // And what the user shared with `!!command`.
        if let Some(shared) = prompt.shared {
            context = format!("{shared}\n\n{context}");
        }
        let context = (!context.trim().is_empty()).then(|| context.trim().to_string());
        let result = a
            .run_with_context(&prompt.text, context.as_deref(), prompt.images, Some(tx))
            .await;
        (a, result)
    }))
}

/// Pause the standing goal (a stop, a failure), saying why.
fn pause_goal(chat: &mut Chat, app: &mut App, why: &str) {
    pause_goal_saying(
        chat,
        app,
        &format!("Goal paused: {why}. /goal resume carries on."),
    );
}

/// Pause the goal with `notice`.
fn pause_goal_saying(chat: &mut Chat, app: &mut App, notice: &str) {
    if let Some(goal) = chat.goal.as_mut()
        && !goal.paused
    {
        goal.paused = true;
        app.notice(notice);
        app.status.goal = Some(goal.status());
    }
}

/// The judge's verdict on the goal: the text of the next turn toward it,
/// when Oscar carries on.
fn goal_verdict(
    chat: &mut Chat,
    app: &mut App,
    verdict: std::result::Result<
        std::result::Result<
            (oscar_core::side::Verdict, oscar_core::Usage),
            oscar_core::ProviderError,
        >,
        tokio::task::JoinError,
    >,
    busy: bool,
) -> Option<String> {
    let verdict = match verdict {
        Ok(Ok((verdict, usage))) => {
            record_turn(&chat.store, &chat.session, &chat.model, usage);
            verdict
        }
        Ok(Err(e)) => {
            pause_goal(chat, app, &format!("the goal check failed ({e})"));
            return None;
        }
        Err(_) => return None,
    };
    let goal = chat.goal.as_mut()?;
    if goal.paused {
        return None;
    }
    let reason = if verdict.reason.is_empty() {
        String::new()
    } else {
        format!(": {}", verdict.reason)
    };
    if verdict.done {
        app.notice(&format!("✓ Goal reached{reason}"));
        chat.goal = None;
        return None;
    }
    if verdict.unclear {
        pause_goal(chat, app, "the check could not tell whether it is reached");
        return None;
    }
    if let Some(why) = goal.over_budget() {
        let why = format!("not reached yet{reason}, and {why}");
        pause_goal(chat, app, &why);
        return None;
    }
    if busy {
        // The user started something meanwhile (perhaps the answer a
        // blocked goal waits for); the goal is checked again after it.
        return None;
    }
    if verdict.blocked {
        let notice = format!(
            "Goal paused: it cannot go on without you{reason}. Answer, then /goal resume carries on."
        );
        pause_goal_saying(chat, app, &notice);
        return None;
    }
    goal.turns += 1;
    app.notice(&format!(
        "↻ goal not reached yet{reason}; carrying on ({}/{})",
        goal.turns, goal.max_turns
    ));
    Some(oscar_core::side::goal_prompt(&goal.judged_text(), &verdict))
}

/// A turn for background reports (a helper finished, a process ended): no
/// user message on screen, a notice instead.
fn start_wake(
    app: &mut App,
    agent: &mut Option<ChatAgent>,
    text: &str,
    events: &tokio::sync::mpsc::UnboundedSender<AgentEvent>,
) -> Option<Turn> {
    let mut a = agent.take()?;
    app.notice("background report: Oscar is looking at it");
    app.status.busy = true;
    let (text, tx) = (text.to_string(), events.clone());
    Some(tokio::spawn(async move {
        let result = a.run(&text, Some(tx)).await;
        (a, result)
    }))
}

/// `/compress [focus]`: like a turn, beside the screen. Its outcome carries
/// the summary's tokens (for the footer and the cost) and no turns.
fn compress(
    app: &mut App,
    agent: &mut Option<ChatAgent>,
    focus: Option<String>,
    keep: Option<usize>,
    events: &tokio::sync::mpsc::UnboundedSender<AgentEvent>,
    chat: &Chat,
) -> Option<Turn> {
    let Some(mut a) = agent.take() else {
        app.notice("Wait for the current turn to finish, or stop it with Ctrl-C.");
        return None;
    };
    app.notice("Compressing the conversation…");
    app.status.busy = true;
    let (tx, ui) = (events.clone(), chat.ui.clone());
    Some(tokio::spawn(async move {
        let report = a.compress_keeping(focus.as_deref(), keep, Some(tx)).await;
        if !report.compressed || !report.summarized {
            let _ = ui.send(UiRequest::Notice(crate::tuning::compress_note(&report)));
        }
        let outcome = oscar_core::RunOutcome {
            text: String::new(),
            messages: a.history().to_vec(),
            usage: report.usage,
            turns: 0,
            attachments: Vec::new(),
            stopped_at_limit: false,
        };
        (a, Ok(outcome))
    }))
}

/// `/plan <task>`: a plan-only turn beside the screen, with read-only tools
/// and nothing approved (see `slash_cmds::run_plan`); the conversation's
/// agent waits and takes the stored exchange back. When it ends, the
/// picker asks whether to carry the plan out.
fn plan(
    chat: &mut Chat,
    app: &mut App,
    agent: &mut Option<ChatAgent>,
    task: &str,
    events: &tokio::sync::mpsc::UnboundedSender<AgentEvent>,
) -> Option<Turn> {
    let Some(mut a) = agent.take() else {
        app.notice("Wait for the current turn to finish, or stop it with Ctrl-C.");
        return None;
    };
    app.user(&format!("/plan {task}"));
    app.notice("Planning with read-only tools: nothing is changed or run.");
    app.status.busy = true;
    chat.plan_pending = true;
    let (cfg, provider, model) = (chat.cfg.clone(), chat.provider.clone(), chat.model.clone());
    let (store, session, task, tx) = (
        chat.store.clone(),
        chat.session.clone(),
        task.to_string(),
        events.clone(),
    );
    let control = chat.control.clone();
    Some(tokio::spawn(async move {
        let history = a.history().to_vec();
        let result = crate::slash_cmds::run_plan(
            &cfg,
            provider,
            &model,
            &store,
            &session,
            history,
            &task,
            crate::toolsets::Surface::Tui,
            Some(tx),
            Some(control),
        )
        .await;
        // The plan exchange is in the session now: the agent takes it.
        if let Ok((Some(messages), _)) = crate::load_history_noted(&store, &session) {
            a.set_history(messages);
        }
        let result = result.map(|(text, usage)| oscar_core::RunOutcome {
            text,
            messages: a.history().to_vec(),
            usage,
            turns: 1,
            attachments: Vec::new(),
            stopped_at_limit: false,
        });
        (a, result)
    }))
}

/// Continue in session `id` (from `/resume` or the picker).
/// How often the chat looks for results filed in the inbox.
const INBOX_RECHECK: std::time::Duration = std::time::Duration::from_secs(30);

/// The inbox as the chat follows it: the unread count on the status line,
/// and a notice for each result filed while the chat is open.
struct InboxWatch {
    /// The newest result already announced (or there when the chat began).
    seen: i64,
}

impl InboxWatch {
    /// The watch, the count on the status line, and a note to show once
    /// the transcript is drawn (unread results waiting).
    fn start(store: &Mutex<Store>, app: &mut App) -> (Self, Option<String>) {
        let Ok(store) = store.lock() else {
            return (Self { seen: 0 }, None);
        };
        let seen = store
            .inbox(1, false)
            .ok()
            .and_then(|items| items.first().map(|i| i.run.id))
            .unwrap_or(0);
        let unread = store.inbox_unread().unwrap_or(0);
        app.status.inbox = unread;
        let note = (unread > 0).then(|| {
            format!(
                "✉ {unread} unread result{} in your inbox: /inbox lists them.",
                if unread == 1 { "" } else { "s" }
            )
        });
        (Self { seen }, note)
    }

    fn check(&mut self, store: &Mutex<Store>, app: &mut App, tz: oscar_cron::Tz) {
        let Ok(store) = store.lock() else {
            return;
        };
        let Ok(mut fresh) = store.inbox(20, true) else {
            return;
        };
        fresh.retain(|i| i.run.id > self.seen);
        fresh.reverse();
        for item in &fresh {
            app.notice(&format!(
                "✉ #{} {} ({}, {}): {} · /inbox {} opens it",
                item.run.id,
                crate::visible_inline(&crate::inbox_cmd::title(item)),
                crate::inbox_cmd::status_word(&item.run.status),
                crate::inbox_cmd::when(item.run.finished_at.unwrap_or(item.run.started_at), tz),
                crate::inbox_cmd::preview(&item.run.output, 70),
                item.run.id
            ));
            self.seen = self.seen.max(item.run.id);
        }
        app.status.inbox = store.inbox_unread().unwrap_or(app.status.inbox);
    }
}

/// The picker over the inbox (`/inbox`): unread ones marked `●`.
fn inbox_picker(items: &[oscar_state::InboxItem], unread: usize, tz: oscar_cron::Tz) -> PickerView {
    let items = items
        .iter()
        .map(|i| PickerItem {
            id: i.run.id.to_string(),
            label: format!(
                "{} {}",
                if i.unread() { "●" } else { " " },
                crate::visible_inline(&crate::inbox_cmd::title(i))
            ),
            detail: format!(
                "#{} · {} · {} · {}",
                i.run.id,
                crate::inbox_cmd::when(i.run.finished_at.unwrap_or(i.run.started_at), tz),
                crate::inbox_cmd::status_word(&i.run.status),
                crate::inbox_cmd::preview(&i.run.output, 60)
            ),
        })
        .collect();
    PickerView::new(format!("Inbox · {unread} unread"), "inbox", items)
}

/// Open an inbox result (`/inbox 412`, the picker): marked read, its
/// run's own conversation resumed here, so the next message continues
/// it with everything the run did. A result that kept no conversation is
/// shown in full instead.
fn open_inbox(
    chat: &mut Chat,
    app: &mut App,
    agent: &mut Option<ChatAgent>,
    raw: &str,
    tz: oscar_cron::Tz,
) -> Result<()> {
    let (item, stored) = {
        let store = chat
            .store
            .lock()
            .map_err(|_| anyhow!("session store poisoned"))?;
        let item = match crate::inbox_cmd::open(&store, raw) {
            Ok(item) => item,
            Err(e) => {
                app.error(&e);
                return Ok(());
            }
        };
        app.status.inbox = store.inbox_unread().unwrap_or(app.status.inbox);
        let stored = item
            .run
            .session_id
            .as_deref()
            .is_some_and(|s| store.session_exists(s).unwrap_or(false));
        (item, stored)
    };
    match item.run.session_id.clone() {
        Some(session) if session == chat.session => {
            app.notice("That result's conversation is the one you are in.")
        }
        Some(session) if stored => {
            let note = format!(
                "Opened #{} {} ({}): the run's own conversation. What you write next continues it.",
                item.run.id,
                crate::visible_inline(&crate::inbox_cmd::title(&item)),
                crate::inbox_cmd::status_word(&item.run.status)
            );
            chat.switch_to(app, agent, session, &note)?;
        }
        _ => app.notice(&crate::inbox_cmd::show_text(&item, tz)),
    }
    Ok(())
}

fn resume(chat: &mut Chat, app: &mut App, agent: &mut Option<ChatAgent>, id: String) -> Result<()> {
    let label = chat
        .store
        .lock()
        .ok()
        .and_then(|s| s.session_info(&id).ok().flatten())
        .map(|s| s.label(60))
        .unwrap_or_default();
    let note = format!("Resumed {id}: {label}");
    chat.switch_to(app, agent, id, &note)
}

enum Next {
    Stay,
    Quit,
    /// Send this text as a message (`/retry`).
    Ask(String),
    /// Start a turn on this text without showing it (a goal's first turn).
    Quiet(String),
    /// `/compress [focus|here N]`: the focus, and the exchanges to keep.
    Compress(Option<String>, Option<usize>),
    /// `/plan <task>`: a plan-only turn.
    Plan(String),
    /// A message for the running turn (`/queue <text>`, `/steer <text>`,
    /// a skill command typed while busy), handled like typing in `mode`.
    Typed(String, oscar_core::BusyMode),
    /// `/stop`.
    Stop,
    /// `/queue run`.
    RunQueue,
    /// `/paste`: the clipboard's image for the next message.
    Paste,
    /// `/prompt [text]`: write the message in `$EDITOR`.
    Editor(String),
    /// `/model <args>`: resolve and switch (async).
    Model(String),
    /// Bare `/model`: the picker.
    ModelPicker,
    /// `/usage`, `/cost`: the session and the account (async).
    Usage,
    /// `/handoff <platform> [chat]`: move the session to a chat (async;
    /// the chat ends when it worked).
    Handoff(String),
    /// `/model --once <model>` and `/moa <preset> <prompt>`: switch for
    /// one turn (async), then back; the prompt, when given, runs at once.
    Once(String, Option<String>),
}

/// What the chat ran on before a `/model --once` or `/moa` turn.
struct ModelBack {
    provider: Arc<dyn Provider>,
    model: String,
    switched: Option<Box<Cfg>>,
    label: String,
}

/// After the one turn: back on the model the chat ran on.
fn model_back(chat: &mut Chat, app: &mut App, agent: &mut Option<ChatAgent>, back: ModelBack) {
    chat.provider = back.provider;
    chat.model = back.model.clone();
    chat.switched = back.switched;
    match chat.agent(app) {
        Ok(built) => *agent = Some(built),
        Err(e) => app.error(&format!("could not switch back: {e}")),
    }
    app.status.provider = back.label;
    app.status.model = back.model;
    app.notice(&format!("Back on {}.", chat.model));
}

/// `/model <args>` (or a pick from the picker): resolve, build, and run
/// this chat on it from the next turn; `--global` writes it to config.toml.
async fn switch_model(
    chat: &mut Chat<'_>,
    app: &mut App,
    agent: &mut Option<ChatAgent>,
    args: &str,
) {
    let args = match crate::model_switch::parse_args(args) {
        Ok(args) => args,
        Err(why) => return app.error(&format!("model not switched: {why}")),
    };
    let current = chat.now().settings.clone();
    let switch = match crate::model_switch::resolve(chat.cfg, &current, &args, &[]).await {
        Ok(switch) => switch,
        Err(why) => return app.error(&format!("model not switched: {why}")),
    };
    let (next, model) = match switch.settings.build() {
        Ok(built) => built,
        Err(why) => return app.error(&format!("model not switched: {why}")),
    };
    let saved = switch
        .global
        .then(|| crate::model_switch::save_global(&chat.cfg.home, &switch));
    // `--global` makes it the main model; otherwise the main one stays
    // what side tasks and helpers are named relative to.
    let next_cfg = if switch.global {
        chat.now().with_main(switch.settings.clone())
    } else {
        chat.now().on_model(switch.settings.clone())
    };
    chat.switched = Some(Box::new(next_cfg));
    chat.provider = Arc::from(next);
    chat.model = model.clone();
    if let Some(e) = switch.reasoning {
        chat.effort = Some(Some(e));
    }
    match chat.agent(app) {
        Ok(built) => *agent = Some(built),
        Err(e) => return app.error(&format!("model not switched: {e}")),
    }
    app.status.provider = switch
        .settings
        .provider_label()
        .unwrap_or_else(|| app.status.provider.clone());
    app.status.model = model;
    app.notice(&crate::model_switch::switched_note(
        &switch,
        saved.as_ref(),
        "for this chat",
    ));
    // Onto Claude Code: how it signs in (a key, not the subscription), as
    // a chat that starts on it says.
    if let Some(note) = crate::claude_code_notes::switch_note(&current, &switch.settings) {
        app.notice(&note);
    }
}

fn command(
    chat: &mut Chat,
    app: &mut App,
    agent: &mut Option<ChatAgent>,
    line: &str,
    busy: bool,
) -> Result<Next> {
    // Any case; aliases stand for their command (`/q` is `/queue`).
    let normalized = oscar_tui::normalize(line);
    let line = normalized.as_str();
    // The `pre_command` hooks hear it (in the background).
    crate::hooks::pre_command(
        &chat.cfg.home,
        &chat.cfg.workspace,
        Some(&chat.session),
        "tui",
        line,
    );
    let mut parts = line.split_whitespace();
    let name = parts.next().unwrap_or("");
    let arg = parts.next().map(str::to_string);
    let rest = line
        .trim_start()
        .split_once(char::is_whitespace)
        .map(|(_, rest)| rest.trim())
        .unwrap_or("")
        .to_string();
    let needs_idle = matches!(
        name,
        "/model"
            | "/undo"
            | "/retry"
            | "/new"
            | "/clear"
            | "/resume"
            | "/rollback"
            | "/branch"
            | "/rewind"
            | "/plan"
            | "/reload"
            | "/context"
            | "/tools"
    ) && !(matches!(name, "/model" | "/rollback" | "/resume" | "/tools")
        && arg.is_none());
    if needs_idle && agent.is_none() {
        app.notice("Wait for the current turn to finish, or stop it with Ctrl-C.");
        return Ok(Next::Stay);
    }
    // `/handoff`: alone, where it can go; with a platform, once idle.
    if name == "/handoff" {
        if rest.is_empty() {
            app.notice(&crate::handoff::status(chat.cfg, &chat.store));
            return Ok(Next::Stay);
        }
        if agent.is_none() {
            app.notice("Wait for the current turn to finish before handing the session over.");
            return Ok(Next::Stay);
        }
        return Ok(Next::Handoff(rest));
    }
    // Settings, versions, the skill hub, the screen's chrome (see
    // `term_cmds`), and one turn on another model.
    // `/pet` and `/todo` (see `tui_extras`).
    if crate::tui_extras::command(app, name, &rest, &pet_ctx(chat)) {
        return Ok(Next::Stay);
    }
    if let Some(next) = term_command(chat, app, agent, name, &rest, line)? {
        return Ok(next);
    }
    // `/personality` and `/worktree` (see `session_cmds`).
    if let Some(change) = crate::session_cmds::command(
        line,
        chat.now(),
        &chat.store,
        &chat.session,
        agent.is_none(),
    ) {
        if let Some(next) = change.cfg {
            app.status.workspace = next.workspace.display().to_string();
            chat.switched = Some(Box::new(next));
            // Another folder: what was allowed "for this session" was
            // allowed for commands in the one before.
            chat.allows = Arc::default();
        }
        if change.rebuild {
            if agent.is_some() {
                *agent = Some(chat.agent(app)?);
            } else {
                chat.rebuild_agent = true;
            }
        }
        app.notice(&change.text);
        return Ok(Next::Stay);
    }
    if let Some(next) = chat_tool_command(chat, app, agent, name, &rest, busy)? {
        return Ok(next);
    }
    match (name, arg) {
        ("/exit", _) | ("/quit", _) => return Ok(Next::Quit),
        ("/paste", _) => return Ok(Next::Paste),
        ("/prompt", _) => return Ok(Next::Editor(rest)),
        ("/stop", _) => return Ok(Next::Stop),
        ("/steer", None) => app.notice("usage: /steer <text> adds it to the running turn after its next tool result."),
        ("/steer", Some(_)) => return Ok(Next::Typed(rest, oscar_core::BusyMode::Steer)),
        ("/busy", None) => app.notice(&format!(
            "busy input: {} · /busy interrupt|queue|steer changes it for this chat (`busy_input_mode` in config.toml sets the default).",
            chat.busy.id()
        )),
        ("/busy", Some(mode)) => match oscar_core::BusyMode::parse(&mode) {
            Some(mode) => {
                chat.busy = mode;
                app.busy_mode = tui_mode(mode);
                app.notice(&format!("While Oscar works, Enter now does: {}.", mode.verb()));
            }
            None => app.error("busy input is interrupt, queue or steer"),
        },
        ("/approvals", _) => {
            let reply = crate::live::approvals_command(chat.cfg, &chat.approve, &rest);
            app.status.approve = crate::live::mode_name(chat.approve.get()).to_string();
            app.notice(&reply);
        }
        ("/yolo", _) => {
            let reply = crate::live::yolo_command(chat.cfg, &chat.approve, &rest);
            app.status.approve = crate::live::mode_name(chat.approve.get()).to_string();
            app.notice(&reply);
        }
        ("/btw", None) => app.notice("usage: /btw <question> asks aside; the turn keeps running."),
        ("/btw", Some(_)) => {
            app.aside("btw (you) › ", &rest);
            let history = chat.history();
            let (provider, model, ui) = (chat.provider.clone(), chat.model.clone(), chat.ui.clone());
            let (store, session) = (chat.store.clone(), chat.session.clone());
            tokio::spawn(async move {
                let answer = match oscar_core::side::side_question(provider.as_ref(), &model, &history, &rest, 2_048).await {
                    Ok((answer, usage)) => {
                        record_turn(&store, &session, &model, usage);
                        answer
                    }
                    Err(e) => format!("(the side question failed: {e})"),
                };
                let _ = ui.send(UiRequest::Aside("btw › ".into(), answer));
            });
        }
        ("/agents", _) => app.notice(&crate::work::command(&chat.session, &rest, "/")),
        ("/bg", _) => match crate::live::parse_bg(&rest) {
            crate::live::BgCommand::List => app.notice(&chat.bg.listing("/")),
            crate::live::BgCommand::Stop(id) => {
                let reply = chat.bg.stop(&id);
                app.status.background = chat.bg.running();
                app.notice(&reply);
            }
            crate::live::BgCommand::Run(prompt) => start_bg(chat, app, prompt)?,
        },
        ("/goal", _) => match crate::live::parse_goal(&rest) {
            crate::live::GoalCommand::Status => app.notice(&match &chat.goal {
                Some(goal) => goal.describe(),
                None => "No goal is set. /goal <text> sets one: after each turn I check whether it is reached and, if not, carry on (within goal_max_turns and goal_max_minutes).".into(),
            }),
            crate::live::GoalCommand::Pause => pause_goal(chat, app, "you paused it"),
            crate::live::GoalCommand::Resume => match chat.goal.as_mut() {
                Some(goal) => {
                    goal.renew();
                    app.status.goal = Some(goal.status());
                    let text = goal.text.clone();
                    app.notice("Goal resumed with a fresh budget.");
                    if !busy {
                        return Ok(Next::Quiet(format!(
                            "[Standing goal, resumed by the user: {text}]\nCarry on toward it."
                        )));
                    }
                }
                None => app.notice("No goal is set."),
            },
            crate::live::GoalCommand::Clear => {
                app.notice(if chat.goal.take().is_some() { "Goal cleared." } else { "No goal is set." });
                app.status.goal = None;
            }
            crate::live::GoalCommand::Set(text) => {
                let goal = crate::live::Goal::new(&text, crate::live::goal_limits(chat.cfg));
                app.notice(&format!(
                    "Goal set: {text}\nAfter each turn I check whether it is reached and carry on if not (at most {} turns, {} minutes). /goal pause or Ctrl-C stops.",
                    goal.max_turns,
                    goal.max_time.as_secs() / 60
                ));
                app.status.goal = Some(goal.status());
                chat.goal = Some(goal);
                if !busy {
                    return Ok(Next::Quiet(crate::live::goal_start_prompt(&text)));
                }
            }
        },
        ("/theme", None) => app.notice(&format!(
            "theme {} · available: {}\n/theme <name> switches and saves it (Tab completes).",
            chat.theme.id(),
            oscar_tui::ThemeName::ids().join(", ")
        )),
        // `auto`: light or dark from the terminal's background, saved as
        // `auto` so the next start looks again.
        ("/theme", Some(wanted)) if wanted.eq_ignore_ascii_case("auto") => {
            chat.theme = crate::term_bg::auto_theme();
            let saved = crate::config_cmd::set_key(&chat.cfg.home, "theme", "auto");
            app.notice(&format!(
                "theme auto: {} for this terminal ({})",
                chat.theme.id(),
                if saved.is_ok() { "saved" } else { "not saved" }
            ));
        }
        ("/theme", Some(wanted)) => match oscar_tui::ThemeName::parse(&wanted) {
            Some(next) => {
                chat.theme = next;
                match crate::save_theme(chat.cfg, next) {
                    Ok(()) => app.notice(&format!("theme {} (saved)", next.id())),
                    Err(e) => app.notice(&format!("theme {} (not saved: {e})", next.id())),
                }
            }
            None => app.error(&format!(
                "unknown theme '{wanted}'; available: {}",
                oscar_tui::ThemeName::ids().join(", ")
            )),
        },
        ("/voice", _) => {
            let reply = chat.voice.command(&chat.cfg.home, &rest);
            app.notice(&reply);
        }
        ("/browser", _) => {
            let command = crate::browser_cmd::parse(&rest);
            let ui = chat.ui.clone();
            if matches!(command, crate::browser_cmd::BrowserCommand::Connect(_))
                && chat.browser.is_none()
            {
                // A tool of the chat's own, kept only once it is attached.
                let tool = Arc::new(oscar_browser::BrowserTool::new(
                    crate::connectors::browser_config(&crate::connectors::Lookup::load(
                        &chat.cfg.home,
                    )),
                ));
                tokio::spawn(async move {
                    let text = crate::browser_cmd::run(Some(tool.clone()), command).await;
                    let _ = ui.send(if tool.attached().is_some() {
                        UiRequest::BrowserAttached(tool, text)
                    } else {
                        UiRequest::Notice(text)
                    });
                });
                return Ok(Next::Stay);
            }
            let tool = chat.browser.clone();
            tokio::spawn(async move {
                let text = crate::browser_cmd::run(tool, command).await;
                let _ = ui.send(UiRequest::Notice(text));
            });
        }
        ("/mouse", arg) => {
            let on = match arg.as_deref().map(str::trim) {
                Some("on") => true,
                Some("off") => false,
                _ => !chat.mouse,
            };
            chat.mouse = on;
            let _ = if on {
                execute!(std::io::stdout(), EnableMouseCapture)
            } else {
                execute!(std::io::stdout(), DisableMouseCapture)
            };
            app.notice(match (on, app.copy_on_select) {
                (true, true) => {
                    "mouse on: the wheel scrolls the transcript, dragging over it copies the \
                     text (Shift+drag: the terminal's own selection)"
                }
                (true, false) => {
                    "mouse on: the wheel scrolls the transcript (Shift+drag selects text)"
                }
                (false, _) => {
                    "mouse off: the terminal selects text; PgUp/PgDn scroll the transcript"
                }
            });
        }
        ("/refine", _) => {
            // The learning loop's reviews, now, beside the screen.
            let history = load_history_noted(&chat.store, &chat.session)?
                .0
                .unwrap_or_default();
            let reviewer = crate::reviewer(chat.cfg, chat.provider.clone(), &chat.model);
            let (ui, session) = (chat.ui.clone(), chat.session.clone());
            app.notice("Reviewing this conversation for memories and skills…");
            tokio::spawn(async move {
                let text = reviewer.refine(&session, &history, "/").await;
                let _ = ui.send(UiRequest::Notice(text));
            });
        }
        ("/learn", _) => {
            // A source becomes a skill proposal, beside the screen.
            let (cfg, provider, model) = (chat.cfg.clone(), chat.provider.clone(), chat.model.clone());
            let (ui, store, session) = (chat.ui.clone(), chat.store.clone(), chat.session.clone());
            app.notice("Learning from it… (this takes a few model calls)");
            tokio::spawn(async move {
                let outcome = crate::learn_cmd::learn(
                    &cfg,
                    provider,
                    &model,
                    &rest,
                    crate::learn_cmd::Place::Terminal,
                    "/",
                    false,
                )
                .await;
                record_turn(&store, &session, &model, outcome.usage);
                let _ = ui.send(UiRequest::Notice(outcome.text));
            });
        }
        ("/review", _) => {
            let history = load_history_noted(&chat.store, &chat.session)?
                .0
                .unwrap_or_default();
            let created = chat
                .store
                .lock()
                .ok()
                .and_then(|s| s.session_info(&chat.session).ok().flatten())
                .map(|i| i.created_at);
            let focus = (!rest.is_empty()).then_some(rest.as_str());
            app.notice(&crate::review_cmd::start(
                chat.cfg,
                chat.provider.clone(),
                &chat.model,
                &chat.session,
                &history,
                created.as_deref(),
                focus,
                crate::toolsets::Surface::Tui,
                "/",
            ));
        }
        ("/bundle", Some(_)) => {
            match crate::skill_bundles::expand(&chat.cfg.home, &crate::library(chat.cfg), line, '/') {
                Some(Ok((expanded, notes))) => {
                    for note in notes {
                        app.notice(&note);
                    }
                    return Ok(if busy {
                        Next::Typed(expanded, oscar_core::BusyMode::Queue)
                    } else {
                        Next::Ask(expanded)
                    });
                }
                Some(Err(text)) => app.notice(&text),
                None => {}
            }
        }
        ("/reasoning", arg) => match crate::tuning::parse_reasoning(arg.as_deref()) {
            Err(why) => app.error(&why),
            Ok(crate::tuning::ReasoningCommand::Status) => app.notice(
                &crate::tuning::reasoning_status(
                    agent
                        .as_ref()
                        .map(|a| a.call_settings().reasoning)
                        .unwrap_or(chat.effort.flatten()),
                    chat.show_reasoning,
                ),
            ),
            Ok(crate::tuning::ReasoningCommand::Show(show)) => {
                chat.show_reasoning = show;
                app.notice(if show {
                    "The model's reasoning is shown, dimmed, from the next reply."
                } else {
                    "The model's reasoning is hidden."
                });
            }
            Ok(change) => {
                let saved = match change {
                    crate::tuning::ReasoningCommand::Save(e) => {
                        Some(crate::tuning::save_reasoning(&chat.cfg.home, e))
                    }
                    _ => None,
                };
                let effort = match change {
                    crate::tuning::ReasoningCommand::Effort(effort) => effort,
                    crate::tuning::ReasoningCommand::Save(effort) => Some(effort),
                    _ => crate::tuning::Tuning::load(chat.now(), &chat.model).reasoning,
                };
                chat.effort = Some(effort);
                // A running turn keeps its effort; the next one uses this
                // (it is applied when the turn hands the agent back).
                if let Some(a) = agent.as_mut() {
                    a.set_reasoning(effort);
                }
                app.status.reasoning = effort.map(|e| e.to_string());
                match (saved, effort) {
                    (Some(saved), Some(e)) => {
                        app.notice(&crate::tuning::saved_note(e, chat.show_reasoning, saved))
                    }
                    _ => app.notice(&crate::tuning::reasoning_status(effort, chat.show_reasoning)),
                }
            }
        },
        ("/fast", arg) => {
            let target = chat.now().settings.target().ok();
            let on = agent
                .as_ref()
                .map(|a| a.call_settings().fast)
                .unwrap_or(chat.fast.unwrap_or(false));
            let (on, text) = crate::tuning::fast_command(arg.as_deref(), on, target.as_ref());
            chat.fast = Some(on);
            if let Some(a) = agent.as_mut() {
                a.set_fast(on);
            }
            app.status.fast = on;
            app.notice(&text);
        }
        ("/usage", _) | ("/cost", _) => return Ok(Next::Usage),
        ("/model", _) => {
            let parsed = crate::model_switch::parse_args(&rest);
            match parsed {
                Err(why) => app.error(&format!("model not switched: {why}")),
                Ok(args) if args.is_bare() => {
                    if let Some(e) = args.reasoning {
                        chat.effort = Some(Some(e));
                        if let Some(a) = agent.as_mut() {
                            a.set_reasoning(Some(e));
                        }
                        app.status.reasoning = Some(e.to_string());
                    }
                    return Ok(Next::ModelPicker);
                }
                Ok(_) => return Ok(Next::Model(rest.clone())),
            }
        }
        ("/undo", _) | ("/retry", _) => {
            let removed = chat
                .store
                .lock()
                .map_err(|_| anyhow!("session store poisoned"))?
                .undo_last_turn(&chat.session)?;
            let Some(text) = removed else {
                app.notice("Nothing to undo in this session.");
                return Ok(Next::Stay);
            };
            *agent = Some(chat.agent(app)?);
            chat.redraw(app);
            if name == "/retry" {
                return Ok(Next::Ask(text));
            }
            app.notice("Removed your last message and its reply.");
        }
        ("/new", _) => {
            chat.end_session();
            chat.leave_conversation();
            chat.allows = Arc::default();
            chat.session = crate::fresh_session(&chat.store);
            oscar_core::background::global().open(&chat.session);
            ensure_session(&chat.store, &chat.session, &chat.model, chat.cfg)?;
            *agent = Some(chat.agent(app)?);
            chat.redraw(app);
            chat.refresh_sessions(&mut app.completer);
            app.notice(&format!("New session {}.", chat.session));
        }
        ("/image", None) => app.notice(&match chat.images.len() {
            0 => "usage: /image <path> attaches a picture to your next message; you can also paste a path.".to_string(),
            n => format!("{n} image(s) wait for your next message; /image clear drops them."),
        }),
        ("/image", Some(arg)) if arg == "clear" => {
            chat.images.clear();
            app.notice("Attached images dropped.");
        }
        ("/image", Some(_)) => {
            let raw = line.trim_start().trim_start_matches("/image").trim();
            match crate::media::load_image(raw, chat.cfg) {
                Ok((image, label)) => {
                    crate::tui_images::show_part(app, &image);
                    chat.images.push(image);
                    let blind = crate::media::vision(chat.cfg, &chat.model) == oscar_core::Vision::No;
                    app.notice(&format!(
                        "attached {label}; it goes with your next message{}",
                        if blind {
                            " (the current model cannot see images: it will get the path only)"
                        } else {
                            ""
                        }
                    ));
                }
                Err(e) => app.error(&format!("image not attached: {e}")),
            }
        }
        ("/inbox", _) => {
            let tz = crate::inbox_cmd::zone(chat.cfg);
            let words: Vec<&str> = rest.split_whitespace().collect();
            match words.as_slice() {
                // A number: that result's conversation, opened here.
                [one] if crate::inbox_cmd::parse_id(one).is_ok() => {
                    if agent.is_none() {
                        app.notice("Wait for the current turn to finish, or stop it with Ctrl-C.");
                    } else {
                        open_inbox(chat, app, agent, one, tz)?;
                    }
                }
                // Alone: the picker.
                [] => {
                    let store = chat
                        .store
                        .lock()
                        .map_err(|_| anyhow!("session store poisoned"))?;
                    let items = store.inbox(crate::inbox_cmd::LISTED * 2, false)?;
                    let unread = store.inbox_unread()?;
                    drop(store);
                    if items.is_empty() {
                        app.notice(
                            "The inbox is empty. Jobs made here or in the dashboard deliver to it \
                             (`deliver: inbox` for others).",
                        );
                    } else {
                        app.open_picker(inbox_picker(&items, unread, tz));
                    }
                }
                _ => {
                    let store = chat
                        .store
                        .lock()
                        .map_err(|_| anyhow!("session store poisoned"))?;
                    match crate::inbox_cmd::chat_command(&store, tz, &rest) {
                        Ok(text) => app.notice(&text),
                        Err(e) => app.error(&e),
                    }
                    app.status.inbox = store.inbox_unread().unwrap_or(app.status.inbox);
                }
            }
        }
        ("/resume", None) | ("/sessions", _) => {
            let found = crate::sessions_cmd::terminal_list(
                &*chat.store.lock().map_err(|_| anyhow!("session store poisoned"))?,
                200,
            )?;
            if found.is_empty() {
                app.notice("No sessions yet.");
            } else {
                app.open_picker(chat.session_picker("Continue a session", &found));
            }
        }
        ("/resume", Some(_)) => {
            let resolved = chat
                .store
                .lock()
                .map_err(|_| anyhow!("session store poisoned"))?
                .resolve_session(&rest, &oscar_state::SessionQuery::default())?;
            match resolved {
                oscar_state::Resolved::One(info) if info.id == chat.session => {
                    app.notice("That is the session you are in.")
                }
                oscar_state::Resolved::One(info) => resume(chat, app, agent, info.id)?,
                oscar_state::Resolved::Many(found) => {
                    let title = format!("Sessions matching \"{rest}\"");
                    app.open_picker(chat.session_picker(&title, &found));
                }
                oscar_state::Resolved::None => {
                    app.error(&format!("No session matches \"{rest}\"; /sessions lists them."))
                }
            }
        }
        ("/branch", _) => {
            let (id, copied) = {
                let store = chat
                    .store
                    .lock()
                    .map_err(|_| anyhow!("session store poisoned"))?;
                let id = crate::sessions_cmd::fresh_id(&store, "s-");
                let title = crate::sessions_cmd::clean_title(&rest).or_else(|| {
                    store
                        .session_title(&chat.session)
                        .ok()
                        .flatten()
                        .map(|t| format!("{t} (branch)"))
                });
                let copied = store.branch_session(&chat.session, &id, title.as_deref())?;
                (id, copied)
            };
            let Some(copied) = copied else {
                app.error("This session is not stored yet.");
                return Ok(Next::Stay);
            };
            let from = chat.session.clone();
            chat.switch_to(
                app,
                agent,
                id.clone(),
                &format!(
                    "Branched {from} into {id} ({copied} messages copied). You are in the branch; /resume {from} goes back."
                ),
            )?;
        }
        ("/rewind", _) => {
            let n = match crate::sessions_cmd::rewind_count(Some(&rest)) {
                Ok(n) => n,
                Err(why) => {
                    app.error(&why);
                    return Ok(Next::Stay);
                }
            };
            let removed = chat
                .store
                .lock()
                .map_err(|_| anyhow!("session store poisoned"))?
                .rewind(&chat.session, n)?;
            if !removed.is_empty() {
                *agent = Some(chat.agent(app)?);
                chat.redraw(app);
            }
            app.notice(&crate::sessions_cmd::rewind_note(&removed));
        }
        ("/title", _) => {
            let text = crate::sessions_cmd::title_command(
                &*chat.store.lock().map_err(|_| anyhow!("session store poisoned"))?,
                &chat.session,
                &rest,
                "/",
            )?;
            app.status.title = chat
                .store
                .lock()
                .ok()
                .and_then(|s| s.session_title(&chat.session).ok().flatten());
            app.notice(&text);
        }
        _ => match slash_command(line, chat.cfg, &chat.store, &chat.session)? {
            Some(output) => app.notice(&output),
            None => {
                // A skill as a command: it runs like a message (queued
                // while a turn runs).
                let is_skill = crate::live::split_skills(line, '/', &chat.skills, |n| {
                    oscar_tui::complete::is_command(&format!("/{n}"))
                })
                .is_some();
                if is_skill {
                    return Ok(if busy {
                        Next::Typed(line.to_string(), oscar_core::BusyMode::Queue)
                    } else {
                        Next::Ask(line.to_string())
                    });
                }
                // A plugin's exec command runs its declared program through
                // the gate, beside the screen (the approval modal stays
                // live), and reports as a notice.
                if let Some(exec) = crate::plugins::exec_for(&chat.cfg.home, line) {
                    let workspace = chat.cfg.workspace.clone();
                    let approver = chat.approver();
                    let ui = chat.ui.clone();
                    app.notice(&format!("Running /{} (plugin {})…", exec.name, exec.plugin));
                    tokio::spawn(async move {
                        let text =
                            crate::plugins::run_exec(&workspace, approver.as_ref(), exec).await;
                        let _ = ui.send(UiRequest::Notice(text));
                    });
                    return Ok(Next::Stay);
                }
                // A plugin's alias becomes the message it stands for.
                match crate::plugins::expand_command(&chat.cfg.home, line) {
                    Some(message) => return Ok(Next::Ask(message)),
                    None => app.error(&unknown_command(name, &chat.skills, &app.completer.quick)),
                }
            }
        },
    }
    Ok(Next::Stay)
}

/// `/history`, `/version`, `/debug`, `/plugins`, `/toolsets`, `/config`,
/// `/skills`, `/update` (see `term_cmds`), `/focus`, `/statusbar`, and
/// `/model --once` / `/moa` (one turn on another model). `None`: not one
/// of them.
fn term_command(
    chat: &mut Chat,
    app: &mut App,
    agent: &mut Option<ChatAgent>,
    name: &str,
    rest: &str,
    line: &str,
) -> Result<Option<Next>> {
    use crate::term_cmds;
    if name == "/skills" {
        let surface = crate::toolsets::Surface::Tui;
        if let Some(lines) = term_cmds::skills_listing(chat.cfg, rest, surface) {
            app.styled_notice(lines);
            return Ok(Some(Next::Stay));
        }
        // Skills turned off or on: this chat's skill commands follow.
        if let Some(text) = term_cmds::skills_switch(chat.cfg, rest) {
            chat.skills = crate::live::skill_commands(chat.cfg, Some(surface));
            app.completer.skills = chat.skills.clone();
            app.notice(&text);
            return Ok(Some(Next::Stay));
        }
    }
    match name {
        "/focus" => {
            let text = term_cmds::focus(app, rest);
            app.notice(&text);
        }
        "/statusbar" => {
            let text = term_cmds::statusbar(app, rest);
            app.notice(&text);
        }
        "/model" if rest.starts_with("--once") => match term_cmds::parse_once(rest) {
            Err(why) => app.error(&why),
            Ok(_) if agent.is_none() => {
                app.notice("Wait for the current turn to finish, or stop it with Ctrl-C.")
            }
            Ok(model) => return Ok(Some(Next::Once(model, None))),
        },
        "/moa" => match term_cmds::parse_moa(rest) {
            Err(why) => app.error(&why),
            Ok(_) if agent.is_none() => {
                app.notice("Wait for the current turn to finish, or stop it with Ctrl-C.")
            }
            Ok((spec, prompt)) => return Ok(Some(Next::Once(spec, Some(prompt)))),
        },
        // A secret is typed into a masked prompt, never into the chat.
        "/config" if term_cmds::wants_secret(rest).is_some() => {
            let key = term_cmds::wants_secret(rest).unwrap_or_default();
            let (home, ui) = (chat.cfg.home.clone(), chat.ui.clone());
            let prompt = TuiSecretPrompt { tx: ui.clone() };
            tokio::spawn(async move {
                use oscar_core::SecretPrompt;
                let request = oscar_core::SecretRequest {
                    title: format!("Set {key}"),
                    detail: "Saved to credentials.env (mode 600); never shown.".into(),
                    fields: vec![oscar_core::SecretField::masked(key.clone())],
                };
                let text = match prompt.ask_secret(&request).await {
                    oscar_core::SecretReply::Submitted(values) => {
                        let value = values.first().map(|v| v.expose().to_string());
                        match value.filter(|v| !v.trim().is_empty()) {
                            Some(v) => crate::config_cmd::set_credential(&home, &key, &v)
                                .unwrap_or_else(|e| format!("not set: {e}")),
                            None => format!("{key} not changed (nothing was typed)."),
                        }
                    }
                    _ => format!("{key} not changed."),
                };
                let _ = ui.send(UiRequest::Notice(text));
            });
        }
        _ if term_cmds::is_async(line) => {
            let (cfg, ui, line) = (chat.cfg.clone(), chat.ui.clone(), line.to_string());
            app.notice(&format!("{name}: working on it…"));
            tokio::spawn(async move {
                if let Some(text) =
                    term_cmds::command_async(&line, &cfg, crate::toolsets::Surface::Tui).await
                {
                    let _ = ui.send(UiRequest::Notice(text));
                }
            });
        }
        _ => match term_cmds::command(
            line,
            chat.cfg,
            &chat.store,
            &chat.session,
            crate::toolsets::Surface::Tui,
        ) {
            Some(text) => app.notice(&text),
            None => return Ok(None),
        },
    }
    Ok(Some(Next::Stay))
}

/// The commands of the chat's tools (`/status`, `/context`, `/queue`,
/// `/rollback`, `/loop`…, quick commands), sharing their logic with the
/// line chat through `slash_cmds`, `repeat` and `quick_cmds`. `None`: not
/// one of them.
fn chat_tool_command(
    chat: &mut Chat,
    app: &mut App,
    agent: &mut Option<ChatAgent>,
    name: &str,
    rest: &str,
    busy: bool,
) -> Result<Option<Next>> {
    use crate::slash_cmds as sc;
    let next = match name {
        // A new session; the screen starts empty and the old one stays.
        "/clear" => {
            let old = chat.session.clone();
            chat.end_session();
            chat.leave_conversation();
            chat.allows = Arc::default();
            chat.session = crate::fresh_session(&chat.store);
            oscar_core::background::global().open(&chat.session);
            ensure_session(&chat.store, &chat.session, &chat.model, chat.cfg)?;
            *agent = Some(chat.agent(app)?);
            chat.redraw(app);
            chat.refresh_sessions(&mut app.completer);
            app.notice(&format!(
                "New session {}. The last one is kept: /resume {old} goes back.",
                chat.session
            ));
            Next::Stay
        }
        "/queue" => match sc::parse_queue(rest) {
            Err(why) => {
                app.error(&why);
                Next::Stay
            }
            Ok(sc::QueueCommand::List) => {
                app.notice(&chat.queue.listing());
                Next::Stay
            }
            Ok(sc::QueueCommand::Run) => Next::RunQueue,
            Ok(sc::QueueCommand::Add(text)) => Next::Typed(text, oscar_core::BusyMode::Queue),
            Ok(edit) => {
                if edit == sc::QueueCommand::Clear {
                    chat.queue_paused = false;
                }
                app.notice(&sc::edit_queue(&mut chat.queue, &edit));
                app.status.queued = chat.queue.len();
                Next::Stay
            }
        },
        "/compress" => match sc::parse_compress(rest) {
            Err(why) => {
                app.error(&why);
                Next::Stay
            }
            Ok(args) if args.preview => {
                match agent.as_mut() {
                    Some(a) => app.notice(&sc::preview_text(
                        a.compress_preview(args.keep).as_ref(),
                        args.keep,
                    )),
                    None => {
                        app.notice("Wait for the current turn to finish, or stop it with Ctrl-C.")
                    }
                }
                Next::Stay
            }
            Ok(args) => Next::Compress(args.focus, args.keep),
        },
        "/rollback" => match sc::parse_rollback(rest) {
            Err(why) => {
                app.error(&why);
                Next::Stay
            }
            Ok(sc::RollbackCommand::List) => {
                app.notice(&crate::rollback::list_text(chat.cfg, "/"));
                Next::Stay
            }
            Ok(sc::RollbackCommand::Diff(which)) => {
                app.aside(
                    "rollback › ",
                    &format!("```diff\n{}\n```", sc::rollback_diff(chat.cfg, &which)),
                );
                Next::Stay
            }
            Ok(command) => {
                ask_rollback(chat, app, command);
                Next::Stay
            }
        },
        "/status" => {
            let (p, c, cached, cost) = chat
                .store
                .lock()
                .ok()
                .and_then(|s| s.usage_totals(&chat.session).ok())
                .map(|(p, c, cached, cost, _)| (p, c, cached, cost))
                .unwrap_or_default();
            let messages = chat
                .store
                .lock()
                .ok()
                .and_then(|s| s.message_count(&chat.session).ok())
                .unwrap_or(0) as usize;
            app.status.branch = sc::git_branch(&chat.cfg.workspace);
            app.notice(&sc::status_text(&sc::StatusFacts {
                provider: app.status.provider.clone(),
                model: chat.model.clone(),
                session: chat.session.clone(),
                title: app.status.title.clone(),
                approvals: crate::live::mode_name(chat.approve.get()).to_string(),
                sandbox: app.status.sandbox.clone(),
                busy_mode: chat.busy.id().to_string(),
                context: app.status.context.clone(),
                tokens: (p, c, cached),
                cost,
                workspace: chat.cfg.workspace.display().to_string(),
                branch: app.status.branch.clone(),
                messages,
                goal: chat.goal.as_ref().map(|g| g.status()),
                repeats: chat.repeats.badge(),
                reasoning: app.status.reasoning.clone(),
            }));
            Next::Stay
        }
        "/context" => {
            if let Some(a) = agent.as_ref() {
                let parts = a.context_parts();
                app.notice(&sc::context_text(
                    chat.cfg,
                    &chat.model,
                    &parts,
                    a.history(),
                ));
            }
            Next::Stay
        }
        "/tools" => {
            let offered = match agent.as_ref() {
                Some(a) => a.tool_names(),
                None => app.completer.tools.clone(),
            };
            let (text, rebuild) = sc::tools_command(&chat.session, rest, &offered, "/");
            app.notice(&text);
            if rebuild {
                *agent = Some(chat.agent(app)?);
            }
            Next::Stay
        }
        "/copy" => {
            let replies = sc::replies(&chat.history());
            let n = match rest {
                "" => 1,
                n => match n.parse::<usize>() {
                    Ok(n) if n > 0 => n,
                    _ => {
                        app.error("usage: /copy [n] (1: the last reply)");
                        return Ok(Some(Next::Stay));
                    }
                },
            };
            match replies.iter().rev().nth(n - 1) {
                None => app.notice("No reply to copy yet."),
                Some(text) => match sc::copy_text(text) {
                    Ok(sc::Copied::Tool(tool)) => {
                        app.notice(&format!("Copied the reply to the clipboard ({tool})."))
                    }
                    Ok(sc::Copied::Osc52(sequence)) => {
                        use std::io::Write;
                        let mut out = std::io::stdout();
                        let _ = out.write_all(sequence.as_bytes());
                        let _ = out.flush();
                        app.notice(
                            "Sent the reply to the terminal's clipboard (OSC 52; terminals that \
                             allow it put it on the clipboard).",
                        );
                    }
                    Err(e) => app.error(&format!("not copied: {e}")),
                },
            }
            Next::Stay
        }
        "/diff" => {
            let (cfg, ui, rest) = (chat.cfg.clone(), chat.ui.clone(), rest.to_string());
            let since = chat
                .store
                .lock()
                .ok()
                .and_then(|s| s.session_info(&chat.session).ok().flatten())
                .map(|i| i.created_at);
            tokio::spawn(async move {
                let text = sc::diff_text(&cfg, since.as_deref(), &rest).await;
                let _ = ui.send(UiRequest::Aside("diff › ".into(), text));
            });
            Next::Stay
        }
        "/init" => {
            app.user(format!("/init {rest}").trim_end());
            app.notice("Oscar reads the repository, then writes AGENTS.md (the write asks like any write).");
            if busy {
                Next::Typed(sc::init_prompt(chat.cfg, rest), oscar_core::BusyMode::Queue)
            } else {
                Next::Quiet(sc::init_prompt(chat.cfg, rest))
            }
        }
        "/plan" if rest.is_empty() => {
            app.error("usage: /plan <task>: a plan only, with read-only tools; then it asks whether to carry it out.");
            Next::Stay
        }
        "/plan" => Next::Plan(rest.to_string()),
        "/reload" => {
            chat.prefs = crate::chat_prefs::ChatPrefs::load(&chat.cfg.home);
            apply_prefs(&chat.prefs, app);
            chat.skills =
                crate::live::skill_commands(chat.cfg, Some(crate::toolsets::Surface::Tui));
            app.completer.skills = chat.skills.clone();
            app.completer.quick = crate::quick_cmds::listing(chat.cfg);
            chat.busy = crate::live::busy_mode(chat.cfg);
            app.busy_mode = tui_mode(chat.busy);
            let (skins, problems) = crate::chat_prefs::load_skins(&chat.cfg.home);
            *agent = Some(chat.agent(app)?);
            let mut text = format!(
                "Reloaded config.toml, skills ({}), quick commands ({}) and the context files; \
                 the next turn uses them.",
                chat.skills.len(),
                app.completer.quick.len()
            );
            if !skins.is_empty() {
                text.push_str(&format!(" Skins: {}.", skins.join(", ")));
            }
            for problem in problems {
                text.push_str(&format!("\n{problem}"));
            }
            text.push_str(
                "\nThe provider, model, workspace and sandbox stay as they were (/model switches; \
                 restart for the rest). /reload-mcp reconnects MCP servers.",
            );
            app.notice(&text);
            Next::Stay
        }
        "/verbose" => {
            let level = if rest.is_empty() {
                Some(app.tool_detail.next())
            } else {
                oscar_tui::ToolDetail::parse(rest)
            };
            match level {
                Some(level) => {
                    app.tool_detail = level;
                    app.notice(&format!(
                        "Tool activity: {} ({}).",
                        level.id(),
                        match level {
                            oscar_tui::ToolDetail::Off =>
                                "no tool cards; the footer still counts them",
                            oscar_tui::ToolDetail::Brief => "one line a call",
                            oscar_tui::ToolDetail::Normal =>
                                "one line a call and the start of each change",
                            oscar_tui::ToolDetail::Full =>
                                "every card open: whole changes and outputs",
                        }
                    ));
                }
                None => app.error("usage: /verbose [off|brief|normal|full]"),
            }
            Next::Stay
        }
        "/timestamps" => {
            let mode = if rest.is_empty() {
                Some(match app.timestamps {
                    oscar_tui::Timestamps::Off => oscar_tui::Timestamps::Time,
                    _ => oscar_tui::Timestamps::Off,
                })
            } else {
                oscar_tui::Timestamps::parse(rest)
            };
            match mode {
                Some(mode) => {
                    app.timestamps = mode;
                    app.notice(&format!(
                        "Times beside messages: {} (for this chat; `timestamps` in config.toml sets the default).",
                        mode.id()
                    ));
                }
                None => app.error("usage: /timestamps [off|time|full]"),
            }
            Next::Stay
        }
        "/loop" | "/heartbeat" => {
            let kind = if name == "/loop" {
                crate::repeat::Kind::Loop
            } else {
                crate::repeat::Kind::Heartbeat
            };
            let text = chat
                .repeats
                .command(kind, rest, "/", std::time::Instant::now());
            app.status.repeating = chat.repeats.badge();
            app.notice(&text);
            Next::Stay
        }
        "/subgoal" => {
            app.notice(&sc::subgoal_command(chat.goal.as_mut(), rest, "/"));
            app.status.goal = chat.goal.as_ref().map(|g| g.status());
            Next::Stay
        }
        "/commands" => {
            app.open_palette();
            Next::Stay
        }
        _ => {
            match crate::quick_cmds::find(chat.cfg, name) {
                Some(quick) if rest.is_empty() => {
                    if chat.shell.is_some() {
                        app.notice("Your last command is still running (Ctrl-C on an empty prompt stops it).");
                        return Ok(Some(Next::Stay));
                    }
                    app.shell_started(&format!("/{}", quick.name), &quick.command);
                    let (cfg, approver, ui) = (chat.cfg.clone(), chat.approver(), chat.ui.clone());
                    chat.shell = Some(tokio::spawn(async move {
                        let (output, ok) =
                            crate::quick_cmds::run(&cfg, approver.as_ref(), &quick).await;
                        let _ = ui.send(UiRequest::Quick(output, ok));
                    }));
                    Next::Stay
                }
                Some(quick) => {
                    app.error(&format!("/{} takes nothing after its name.", quick.name));
                    Next::Stay
                }
                None => return Ok(None),
            }
        }
    };
    Ok(Some(next))
}

/// `/rollback N [file…]` or `--all`: what would be put back, asked first
/// (the restore itself also goes through the approval gate).
fn ask_rollback(chat: &mut Chat, app: &mut App, command: crate::slash_cmds::RollbackCommand) {
    use crate::slash_cmds as sc;
    let (args, rewind, question) = match command {
        sc::RollbackCommand::Restore { which, files } => {
            match sc::checkpoint_time(chat.cfg, &which) {
                Err(why) => {
                    app.error(&format!("Nothing restored: {why}."));
                    return;
                }
                Ok((id, at)) => {
                    let rewind = sc::exchanges_since(&chat.store, &chat.session, &at);
                    let question = sc::rollback_question(&files, &which, rewind, false);
                    let mut args = serde_json::json!({"action": "restore", "id": id});
                    if !files.is_empty() {
                        args["files"] = serde_json::json!(files);
                    }
                    (args, rewind, question)
                }
            }
        }
        _ => {
            let since = chat
                .store
                .lock()
                .ok()
                .and_then(|s| s.session_info(&chat.session).ok().flatten())
                .map(|i| i.created_at)
                .unwrap_or_default();
            let found = sc::checkpoints_since(chat.cfg, &since);
            let Some(oldest) = found.last() else {
                app.notice("No automatic checkpoint was made since this session started: nothing to put back.");
                return;
            };
            let rewind = sc::exchanges_since(&chat.store, &chat.session, &oldest.created_at);
            let ids: Vec<String> = found.iter().map(|c| c.id.clone()).collect();
            let question = sc::rollback_question(&[], "", rewind, true);
            (
                serde_json::json!({"action": "restore", "ids": ids}),
                rewind,
                question,
            )
        }
    };
    let mut items = Vec::new();
    if rewind > 0 {
        items.push(PickerItem {
            id: "rewind".into(),
            label: "Put the files back and rewind the conversation".into(),
            detail: format!("{rewind} exchange(s) taken out"),
        });
    }
    items.push(PickerItem {
        id: "files".into(),
        label: if rewind > 0 {
            "Put the files back only".into()
        } else {
            "Put the files back".into()
        },
        detail: "the conversation stays".into(),
    });
    items.push(PickerItem {
        id: "cancel".into(),
        label: "Cancel".into(),
        detail: "nothing changes".into(),
    });
    chat.rollback_pending = Some(PendingRollback { args, rewind });
    app.open_picker(PickerView::new(question, "rollback", items));
}

/// `/bg <prompt>`: the prompt runs as a session of its own, with the same
/// tools and approval mode (asking on this screen); the result comes back
/// here when it is done.
fn start_bg(chat: &mut Chat, app: &mut App, prompt: String) -> Result<()> {
    let id = chat.bg.next_id();
    let session = format!("{}-bg{id}", chat.session);
    ensure_session(&chat.store, &session, &chat.model, chat.cfg)?;
    let control = oscar_core::TurnControl::new();
    let label = format!("bg #{id}");
    let mut agent = chat_agent(
        chat.cfg,
        chat.approver_for(&session, Arc::default(), Some(label)),
        chat.provider.clone(),
        &chat.model,
        &chat.store,
        &session,
        Ask {
            clarifier: Arc::new(TuiClarifier {
                tx: chat.ui.clone(),
            }),
            // A login is never asked for in the background.
            secrets: Arc::new(oscar_core::NoSecretPrompt),
            surface: crate::toolsets::Surface::Tui,
            browser: None,
        },
    )
    .with_control(control.clone())
    .with_extra_system(&chat.session_skills);
    let (ui, store, model) = (chat.ui.clone(), chat.store.clone(), chat.model.clone());
    let (job_prompt, job_session) = (prompt.clone(), session.clone());
    let task = tokio::spawn(async move {
        let result = match agent.run(&job_prompt, None).await {
            Ok(out) => {
                record_turn(&store, &job_session, &model, out.usage);
                Ok(out.text)
            }
            Err(e) => Err(e.to_string()),
        };
        let _ = ui.send(UiRequest::Aside(
            format!("bg #{id} › "),
            crate::live::bg_report(id, &job_prompt, &result),
        ));
        let _ = ui.send(UiRequest::BgDone);
    });
    chat.bg.add(crate::live::BgJob {
        id,
        prompt,
        session: session.clone(),
        started: std::time::Instant::now(),
        control,
        task,
    });
    app.status.background = chat.bg.running();
    app.notice(&format!(
        "Background prompt #{id} started (session {session}); its result comes here when it is done. /bg lists them."
    ));
    Ok(())
}

/// Ctrl+V, Alt+V, `/paste`: the clipboard's image goes with the next
/// message, like `/image`.
async fn paste_image(chat: &mut Chat<'_>, app: &mut App) {
    match crate::clipboard::attach(chat.cfg).await {
        Ok((image, label)) => {
            crate::tui_images::show_part(app, &image);
            chat.images.push(image);
            let blind = crate::media::vision(chat.cfg, &chat.model) == oscar_core::Vision::No;
            app.notice(&format!(
                "attached {label}; it goes with your next message{}",
                if blind {
                    " (the current model cannot see images: it will get a note only)"
                } else {
                    ""
                }
            ));
        }
        Err(e) => app.notice(&format!("Nothing attached: {e}.")),
    }
}

/// `!command` / `!!command`: run it beside the screen; the output comes
/// back as [`UiRequest::Shell`].
fn start_shell(chat: &mut Chat<'_>, app: &mut App, command: String, share: bool) {
    if command.is_empty() {
        app.notice(crate::shell_mode::USAGE);
        return;
    }
    // `!steer …` as the chat gateways write it: the command, ready to send.
    if let Some(meant) = crate::shell_mode::meant_command(&command) {
        app.notice(&format!(
            "{} It is in the input: Enter sends it.",
            crate::shell_mode::meant_note(&meant)
        ));
        app.set_draft(&meant);
        return;
    }
    if chat.shell.is_some() {
        app.notice("Your last command is still running (Ctrl-C on an empty prompt stops it).");
        return;
    }
    app.shell_started(
        &format!("{}{command}", if share { "!!" } else { "!" }),
        &command,
    );
    let (cfg, ui) = (chat.cfg.clone(), chat.ui.clone());
    chat.shell = Some(tokio::spawn(async move {
        let outcome = crate::shell_mode::run(&cfg, &command).await;
        let _ = ui.send(UiRequest::Shell(outcome, share));
    }));
}

/// An unknown command, with the closest one when there is one.
pub(crate) fn unknown_command(
    name: &str,
    skills: &[(String, String)],
    quick: &[(String, String)],
) -> String {
    let extra: Vec<String> = skills
        .iter()
        .chain(quick.iter())
        .map(|(n, _)| n.clone())
        .collect();
    let name = crate::visible_inline(name.split_whitespace().next().unwrap_or(name));
    match oscar_tui::closest(&name, &extra) {
        Some(close) => {
            format!("unknown command {name}; did you mean {close}? (Tab or /help lists them)")
        }
        None => format!("unknown command {name}; Tab or /help lists them"),
    }
}

/// What the preferences change on the screen.
/// What `/pet new` needs: the chat's model, and where pets are kept.
fn pet_ctx(chat: &Chat) -> crate::tui_extras::Ctx {
    crate::tui_extras::Ctx {
        provider: chat.provider.clone(),
        model: chat.model.clone(),
        home: chat.cfg.home.clone(),
    }
}

fn apply_prefs(prefs: &crate::chat_prefs::ChatPrefs, app: &mut App) {
    app.status.fields = prefs.status_fields.clone();
    app.timestamps = prefs.timestamps;
    app.copy_on_select = prefs.copy_on_select;
    crate::tui_extras::apply(&prefs.extras, app);
}

/// Text selected with the mouse goes to the clipboard: a clipboard program
/// on a desktop, else the terminal (OSC 52, which works over SSH where the
/// terminal allows it), cut to what terminals take; the input box's title
/// says how many characters went.
fn copy_selection(app: &mut App, text: &str) {
    use crate::slash_cmds as sc;
    let chars = text.chars().count();
    let (how, sent) = sc::copy_selection(text);
    if let sc::Copied::Osc52(sequence) = &how {
        use std::io::Write;
        let mut out = std::io::stdout();
        let _ = out.write_all(sequence.as_bytes());
        let _ = out.flush();
    }
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    app.flash(&if sent < chars {
        format!(
            "copied the first {sent} of {chars} characters (the terminal takes about {} KB)",
            sc::OSC52_MAX / 1000
        )
    } else {
        format!("copied {chars} character{}", plural(chars))
    });
}

/// What the terminal is told (`term_status`): a modal question waiting for
/// you (an approval, a `clarify` question, a secret prompt, "carry out this
/// plan?"), else working while a turn (or a goal check) runs, else `after`.
fn screen_status(
    app: &App,
    running: bool,
    after: crate::term_status::State,
) -> crate::term_status::Report {
    use crate::term_status::{Kind, Report, State};
    if app.approval.is_some() {
        Report::Blocked(Kind::Permission)
    } else if app.secret.is_some() {
        Report::Blocked(Kind::Auth)
    } else if app.clarify.is_some() || app.picker.as_ref().is_some_and(|p| p.purpose == "plan") {
        Report::Blocked(Kind::Question)
    } else if running {
        Report::Is(State::Working)
    } else {
        Report::Is(after)
    }
}

/// Signal `event` to the terminal, when the preferences and the focus say
/// so (a bell, a desktop notification).
fn signal(chat: &Chat, app: &App, event: crate::chat_prefs::Event, text: &str) {
    if crate::chat_prefs::should_notify(&chat.prefs, event, app.focused) {
        use std::io::Write;
        let mut out = std::io::stdout();
        let _ = out.write_all(crate::chat_prefs::notification(chat.prefs.notify, text).as_bytes());
        let _ = out.flush();
    }
}

/// `mouse` in config.toml / `OSCAR_MOUSE`: on unless set to off.
fn mouse_setting(cfg: &Cfg) -> bool {
    !matches!(
        crate::connectors::Lookup::load(&cfg.home)
            .get("OSCAR_MOUSE")
            .map(|v| v.to_ascii_lowercase())
            .as_deref(),
        Some("off" | "false" | "no" | "0")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(detail: &str, dangerous: bool) -> oscar_core::ApprovalPrompt {
        oscar_core::ApprovalPrompt {
            tool: "bash".into(),
            phrase: "shell command requires approval".into(),
            detail: detail.into(),
            depth: 0,
            dangerous,
            workspace: None,
        }
    }

    #[test]
    fn the_context_share_follows_each_model_call_during_a_turn() {
        let mut app = App::new(Status::default(), oscar_tui::Completer::default());
        app.status.context_window = Some(200_000);
        app.status.context = Some("1%".into());
        let usage = |prompt_tokens| {
            AgentEvent::Usage(oscar_core::Usage {
                prompt_tokens,
                completion_tokens: 300,
                cached_tokens: prompt_tokens / 2,
                ..Default::default()
            })
        };
        apply(&mut app, usage(84_000), false);
        assert_eq!(app.status.context.as_deref(), Some("84k · 42%"));
        // A call that reports nothing leaves the share as it is.
        apply(&mut app, usage(0), false);
        assert_eq!(app.status.context.as_deref(), Some("84k · 42%"));
        // Each call's tokens count on the status line as they come.
        assert_eq!(app.status.turn_tokens, 84_300 + 300);
        // With no known window there is no share to show.
        app.status.context_window = None;
        app.status.context = None;
        apply(&mut app, usage(84_000), false);
        assert_eq!(app.status.context, None);
    }

    #[test]
    fn only_changes_to_memory_and_skills_get_learning_cards() {
        use oscar_tui::Entry;
        use serde_json::json;
        let learning = |name: &str, arguments: serde_json::Value| {
            let mut app = App::new(Status::default(), oscar_tui::Completer::default());
            apply(
                &mut app,
                AgentEvent::ToolCall {
                    name: name.into(),
                    summary: "x".into(),
                    arguments,
                },
                false,
            );
            match app.entries.last() {
                Some(Entry::Tool { learning, .. }) => *learning,
                other => panic!("no card: {other:?}"),
            }
        };
        assert!(learning("memory", json!({"action": "add", "text": "x"})));
        assert!(learning("memory", json!({"action": "remove", "index": 1})));
        assert!(learning(
            "memory",
            json!({"action": "batch", "operations": []})
        ));
        assert!(learning(
            "skill_manage",
            json!({"action": "patch", "name": "x"})
        ));
        // Reading is no change.
        assert!(!learning("memory", json!({"action": "list"})));
        assert!(!learning("skill_view", json!({"name": "x"})));
        assert!(!learning("read_file", json!({"path": "MEMORY.md"})));
    }

    #[test]
    fn a_resumed_conversation_gets_the_cards_it_had_live() {
        use oscar_core::{Message, Role, ToolCall};
        use oscar_tui::Entry;
        use serde_json::json;
        let mut app = App::new(Status::default(), oscar_tui::Completer::default());
        let mut said = Message::text(Role::Assistant, "");
        said.tool_calls = vec![
            ToolCall {
                id: "1".into(),
                name: "memory".into(),
                arguments: json!({"action": "add", "scope": "user", "text": "Deploys with rsync."}),
            },
            ToolCall {
                id: "2".into(),
                name: "web_search".into(),
                arguments: json!({"query": "rsync flags"}),
            },
        ];
        replay(&mut app, &[said]);
        let cards: Vec<(String, bool)> = app
            .entries
            .iter()
            .filter_map(|e| match e {
                Entry::Tool {
                    summary, learning, ..
                } => Some((summary.clone(), *learning)),
                _ => None,
            })
            .collect();
        assert_eq!(
            cards,
            vec![
                ("add user: Deploys with rsync.".to_string(), true),
                ("rsync flags".to_string(), false),
            ]
        );
    }

    #[test]
    fn file_tools_become_diffs_on_their_cards() {
        use oscar_tui::DiffLine;
        use serde_json::json;
        assert_eq!(
            tool_diff(
                "edit_file",
                &json!({"path": "a.rs", "old": "x = 1\n", "new": "x = 2\n"})
            ),
            vec![
                DiffLine::Removed("x = 1".into()),
                DiffLine::Added("x = 2".into())
            ]
        );
        assert_eq!(
            tool_diff("write_file", &json!({"path": "b", "content": "one\ntwo"})).len(),
            2
        );
        let patch = tool_diff(
            "patch",
            &json!({"patch": "*** Begin Patch\n*** Update File: a\n-x\n+y\n*** End Patch"}),
        );
        assert!(patch.contains(&DiffLine::Added("y".into())), "{patch:?}");
        let edits = tool_diff(
            "patch",
            &json!({"path": "a", "edits": [{"old": "a", "new": "b"}, {"old": "c", "new": "d"}]}),
        );
        assert_eq!(edits.len(), 4, "{edits:?}");
        assert!(tool_diff("bash", &json!({"command": "ls"})).is_empty());
        // A secret written into a file is not shown on the card.
        let secret = tool_diff(
            "edit_file",
            &json!({"old": "", "new": "key = sk-or-v1-SECRETSECRETSECRET0123"}),
        );
        assert!(
            !format!("{secret:?}").contains("SECRETSECRET"),
            "{secret:?}"
        );
    }

    #[tokio::test]
    async fn the_secret_prompt_goes_to_the_masked_modal() {
        use oscar_core::{SecretField, SecretPrompt, SecretReply, SecretRequest};
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let prompt = TuiSecretPrompt { tx };
        let request = SecretRequest {
            title: "Save a login for https://github.com".into(),
            detail: "detail".into(),
            fields: vec![
                SecretField::shown("Username"),
                SecretField::masked("Password"),
            ],
        };
        let ask = tokio::spawn(async move { prompt.ask_secret(&request).await });
        match rx.recv().await {
            Some(UiRequest::Secret(view, reply)) => {
                assert_eq!(view.title, "Save a login for https://github.com");
                assert!(view.fields[1].masked && !view.fields[0].masked);
                reply
                    .send(Some(vec![
                        oscar_tui::Masked::new("alice"),
                        oscar_tui::Masked::new("pw-from-modal"),
                    ]))
                    .unwrap();
            }
            _ => panic!("the prompt must reach the modal"),
        }
        match ask.await.unwrap() {
            SecretReply::Submitted(values) => {
                assert_eq!(values[0].expose(), "alice");
                assert_eq!(values[1].expose(), "pw-from-modal");
            }
            other => panic!("{other:?}"),
        }

        // Cancelled (Esc, or the chat closing) comes back as Cancelled.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let prompt = TuiSecretPrompt { tx };
        let ask = tokio::spawn(async move {
            prompt
                .ask_secret(&SecretRequest {
                    title: "t".into(),
                    detail: "d".into(),
                    fields: vec![SecretField::masked("Password")],
                })
                .await
        });
        if let Some(UiRequest::Secret(_, reply)) = rx.recv().await {
            reply.send(None).unwrap();
        }
        assert!(matches!(ask.await.unwrap(), SecretReply::Cancelled));
    }

    #[tokio::test]
    async fn auto_mode_sends_dangerous_commands_to_the_modal() {
        let dir = oscar_testkit::TempPath::new("tui-approver", "dir");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (events, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
        let approver = TuiApprover {
            allows: Arc::default(),
            mode: crate::live::LiveMode::new(ApproveMode::Auto),
            audit: dir.join("approvals.jsonl"),
            session: "s".into(),
            tx,
            notes: Notes::Turn(events),
            label: None,
            rules: crate::approvals::RuleBook::shared(&dir),
            steer: None,
            timeout: None,
        };

        // Ordinary ask-tier: auto-approved, audited, a notice for the screen.
        assert_eq!(
            approver.ask(&prompt("touch a.txt", false)).await,
            Decision::Allow
        );
        assert!(
            std::fs::read_to_string(dir.join("approvals.jsonl"))
                .unwrap()
                .contains("touch a.txt")
        );
        // The line goes on the conversation's event channel, so it is drawn
        // in order with the call's card; none on the UI channel.
        match events_rx.recv().await {
            Some(AgentEvent::Note { text }) => assert!(
                text.starts_with("[approve:auto] ") && text.contains("touch a.txt"),
                "{text}"
            ),
            other => panic!("no approval line: {other:?}"),
        }
        assert!(rx.try_recv().is_err());

        // Dangerous: the modal is asked; a "no" denies and nothing is audited.
        let ask = tokio::spawn(async move { approver.ask(&prompt("rm -rf build", true)).await });
        match rx.recv().await {
            Some(UiRequest::Ask(view, reply, _shown)) => {
                assert_eq!(view.detail, "rm -rf build");
                reply.send((oscar_gateway::Choice::Deny, None)).unwrap();
            }
            _ => panic!("a dangerous command must reach the modal in auto mode"),
        }
        assert!(matches!(ask.await.unwrap(), Decision::Deny(_)));
        assert!(
            !std::fs::read_to_string(dir.join("approvals.jsonl"))
                .unwrap()
                .contains("rm -rf")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_denial_with_an_instruction_carries_it_to_the_model() {
        let dir = oscar_testkit::TempPath::new("tui-instruct", "dir");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        // No turn to steer (a background prompt): the denial carries it.
        let approver = TuiApprover {
            allows: Arc::default(),
            mode: crate::live::LiveMode::new(ApproveMode::Ask),
            audit: dir.join("approvals.jsonl"),
            session: "s".into(),
            notes: Notes::Ui(tx.clone()),
            tx,
            label: Some("bg #1".into()),
            rules: crate::approvals::RuleBook::shared(&dir),
            steer: Some(oscar_core::TurnControl::new()),
            timeout: None,
        };
        let ask = tokio::spawn(async move { approver.ask(&prompt("rm -rf build", false)).await });
        match rx.recv().await {
            Some(UiRequest::Ask(_, reply, _shown)) => reply
                .send((
                    oscar_gateway::Choice::Deny,
                    Some("clean with cargo clean instead".into()),
                ))
                .unwrap(),
            _ => panic!("the modal is asked"),
        }
        match ask.await.unwrap() {
            Decision::Deny(why) => {
                assert!(why.contains("cargo clean instead"), "{why}");
            }
            other => panic!("denied, not {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two approvals asked at once: one box at a time. The second waits
    /// behind the first, and its time to be answered starts when it is
    /// shown: the first one's whole limit passing does not use it up, and
    /// its refusal comes a full limit after it reached the screen.
    #[tokio::test]
    async fn a_queued_approval_keeps_its_whole_time_once_it_is_shown() {
        use std::time::{Duration, Instant};
        const LIMIT: Duration = Duration::from_secs(4);
        let dir = oscar_testkit::TempPath::new("tui-queued", "dir");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let approver = Arc::new(TuiApprover {
            allows: Arc::default(),
            mode: crate::live::LiveMode::new(ApproveMode::Ask),
            audit: dir.join("approvals.jsonl"),
            session: "s".into(),
            notes: Notes::Ui(tx.clone()),
            tx,
            label: None,
            rules: crate::approvals::RuleBook::shared(&dir),
            steer: None,
            timeout: Some(LIMIT),
        });
        let asked = Instant::now();
        let ask = |detail: &'static str| {
            let approver = approver.clone();
            tokio::spawn(async move { approver.ask(&prompt(detail, false)).await })
        };
        let first = ask("touch first.txt");
        // The screen, as `run` drives it: the first box opens, the second
        // waits for it.
        let mut app = App::new(Status::default(), Completer::default());
        let mut waiting = Waiting::default();
        let (mut pending, mut pending_clarify) = (None, None);
        let mut take =
            |app: &mut App, waiting: &mut Waiting, pending: &mut Option<_>| match rx.try_recv() {
                Ok(UiRequest::Ask(view, reply, shown)) => {
                    if app.approval.is_some() {
                        waiting.asks.push_back((view, reply, shown));
                    } else {
                        show_approval(app, pending, view, reply, shown);
                    }
                    None
                }
                Ok(UiRequest::Notice(text)) => Some(text),
                Ok(_) => panic!("only approvals and notices are expected"),
                Err(_) => None,
            };
        while app.approval.is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
            take(&mut app, &mut waiting, &mut pending);
        }
        assert_eq!(app.approval.as_ref().unwrap().detail, "touch first.txt");
        let second = ask("touch second.txt");
        while waiting.asks.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
            take(&mut app, &mut waiting, &mut pending);
        }

        // Nobody answers the first: it runs out after its limit, and says so.
        assert_eq!(
            first.await.unwrap(),
            Decision::Deny("approval timed out".into())
        );
        assert!(asked.elapsed() >= LIMIT - Duration::from_millis(100));
        // The second was asked as long ago, but never shown: it still
        // waits, with all of its time ahead.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !second.is_finished(),
            "a box behind another must not run out before it is shown"
        );
        let mut notices = Vec::new();
        notices.extend(take(&mut app, &mut waiting, &mut pending));
        // The screen's tick: the answered-or-expired box closes, the next
        // one opens (what `run` does on `work_tick`).
        waiting.asks.retain(|(_, reply, _)| !reply.is_closed());
        assert!(pending.as_ref().is_some_and(|reply| reply.is_closed()));
        pending = None;
        app.approval = None;
        next_modal(&mut app, &mut waiting, &mut pending, &mut pending_clarify);
        let shown = Instant::now();
        assert_eq!(
            app.approval.as_ref().map(|view| view.detail.as_str()),
            Some("touch second.txt"),
            "the second box is on the screen now"
        );

        // Its limit runs from here.
        tokio::time::sleep(LIMIT / 4).await;
        assert!(!second.is_finished(), "most of its time is left");
        assert_eq!(
            second.await.unwrap(),
            Decision::Deny("approval timed out".into())
        );
        assert!(
            shown.elapsed() >= LIMIT - Duration::from_millis(100),
            "refused {:?} after it was shown, not a full {LIMIT:?}",
            shown.elapsed()
        );
        while let Some(text) = take(&mut app, &mut waiting, &mut pending) {
            notices.push(text);
        }
        assert_eq!(
            notices,
            vec!["⌛ No answer within 4 s: bash was not run."; 2],
            "each refusal is said once"
        );
        assert!(pending.as_ref().is_some_and(|reply| reply.is_closed()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A box answered in time is answered, with or without a limit, and a
    /// box whose asker went away closes without waiting for any limit.
    #[tokio::test]
    async fn an_answer_in_time_counts_and_a_dropped_box_ends_at_once() {
        use std::time::Duration;
        let limit = Duration::from_secs(30);
        // Answered before it was even shown (the box was skipped).
        let (reply, answer) = tokio::sync::oneshot::channel::<u8>();
        let (_shown, on_screen) = tokio::sync::oneshot::channel();
        reply.send(7).unwrap();
        assert_eq!(answered_within(limit, on_screen, answer).await, Some(Ok(7)));
        // Shown, then answered.
        let (reply, answer) = tokio::sync::oneshot::channel::<u8>();
        let (shown, on_screen) = tokio::sync::oneshot::channel();
        shown.send(()).unwrap();
        let waiting = tokio::spawn(answered_within(limit, on_screen, answer));
        tokio::time::sleep(Duration::from_millis(50)).await;
        reply.send(9).unwrap();
        assert_eq!(waiting.await.unwrap(), Some(Ok(9)));
        // The screen dropped the request (the chat is closing): over at
        // once, as "not answered" rather than "ran out".
        let (reply, answer) = tokio::sync::oneshot::channel::<u8>();
        let (shown, on_screen) = tokio::sync::oneshot::channel();
        drop((reply, shown));
        let got = tokio::time::timeout(
            Duration::from_secs(5),
            answered_within(limit, on_screen, answer),
        )
        .await
        .expect("no waiting for the limit");
        assert!(matches!(got, Some(Err(_))), "{got:?}");
    }
}
