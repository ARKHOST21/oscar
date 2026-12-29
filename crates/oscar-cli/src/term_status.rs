//! Terminal status: the terminal chats (and `oscar run` on a terminal) tell
//! a status-aware terminal what Oscar is doing, with OSC 7501, the Program
//! Status Protocol. Herdr shows a terminal as an agent only when the program
//! in it reports this way (Claude Code and Codex do too); other terminals
//! ignore the sequence.
//!
//! `ESC ] 7501 ; state=<state>[:kind=<kind>]:app=oscar ESC \`, where the
//! state is `idle` (waiting for a message), `working` (a turn runs),
//! `blocked` with the kind `permission` (an approval waits), `question`
//! (a `clarify` question waits) or `auth` (a sign-in or secret prompt
//! waits), `done` (the last turn ended; until the next one starts), `error`
//! (the last turn failed), or `clear` on leaving, so the terminal shows a
//! plain program again.
//!
//! `terminal_status` (`OSCAR_TERMINAL_STATUS`): `auto` (the default) reports
//! in a Herdr terminal (`HC_TERMINAL_ID` is set), `on` in any terminal, `off`
//! never. Reports go to the terminal the chat draws on, never into a pipe or
//! a file. One reporter per process: a report the terminal already has is
//! not sent again, a failed write is ignored, and helpers never report.

use crate::Cfg;
use std::io::Write;
use std::sync::Mutex;

/// The variable `terminal_status` stands for.
pub const VAR: &str = "OSCAR_TERMINAL_STATUS";
/// Set by Herdr in each of its terminals.
pub const HERDR_VAR: &str = "HC_TERMINAL_ID";
/// The program the reports come from.
const APP: &str = "oscar";

/// What Oscar is doing, when nothing waits for the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    Working,
    Done,
    Error,
}

impl State {
    fn word(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Done => "done",
            Self::Error => "error",
        }
    }
}

/// What the person is needed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// An approval.
    Permission,
    /// A question (`clarify`, an MCP server's form, "carry out this plan?").
    Question,
    /// A sign-in, a key or a password.
    Auth,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
        }
    }
}

/// One report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Report {
    Is(State),
    Blocked(Kind),
    /// The status is dropped: a plain program again.
    Clear,
}

impl Report {
    /// `state=blocked:kind=permission:app=oscar`: fixed ASCII words only, so
    /// always escape-safe and short.
    pub fn payload(self) -> String {
        match self {
            Self::Is(state) => format!("state={}:app={APP}", state.word()),
            Self::Blocked(kind) => format!("state=blocked:kind={}:app={APP}", kind.word()),
            Self::Clear => format!("state=clear:app={APP}"),
        }
    }

    /// The escape sequence, ended with ST.
    pub fn sequence(self) -> String {
        format!("\u{1b}]7501;{}\u{1b}\\", self.payload())
    }
}

/// `terminal_status`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Setting {
    /// In a Herdr terminal only.
    #[default]
    Auto,
    /// In any terminal (for other terminals that read OSC 7501).
    On,
    Off,
}

impl Setting {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "on" | "yes" | "true" | "1" => Some(Self::On),
            "off" | "no" | "false" | "0" | "none" => Some(Self::Off),
            _ => None,
        }
    }

    /// As configured (the environment, then config.toml); a value that
    /// cannot be read is `auto`, with a warning.
    pub fn load(cfg: &Cfg) -> Self {
        let Some(value) = crate::connectors::Lookup::load(&cfg.home).get(VAR) else {
            return Self::Auto;
        };
        Self::parse(&value).unwrap_or_else(|| {
            tracing::warn!("terminal_status = `{value}` is not understood; using auto");
            Self::Auto
        })
    }
}

/// Whether reports are sent: never without a terminal to write them to;
/// with `auto`, only in Herdr.
pub fn wanted(setting: Setting, in_herdr: bool, terminal: bool) -> bool {
    terminal
        && match setting {
            Setting::Off => false,
            Setting::On => true,
            Setting::Auto => in_herdr,
        }
}

/// Where reports are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Out {
    Stdout,
    Stderr,
}

/// The line chat and `oscar run` write their prompts and notes on stderr,
/// the answer on stdout: reports go to stderr when it is the terminal, else
/// to stdout when that is; a pipe or a file never gets them.
pub fn line_out(stdout_terminal: bool, stderr_terminal: bool) -> Option<Out> {
    if stderr_terminal {
        Some(Out::Stderr)
    } else if stdout_terminal {
        Some(Out::Stdout)
    } else {
        None
    }
}

/// The state behind the reports: what the chat says it does, the questions
/// waiting for the person (the latest shows), and what the terminal was
/// last told, so repeats are not sent.
#[derive(Debug)]
pub struct Tracker {
    base: Report,
    blocks: Vec<Kind>,
    sent: Option<Report>,
    over: bool,
}

impl Default for Tracker {
    fn default() -> Self {
        Self {
            base: Report::Is(State::Idle),
            blocks: Vec::new(),
            sent: None,
            over: false,
        }
    }
}

impl Tracker {
    fn now(&self) -> Report {
        self.blocks
            .last()
            .map(|kind| Report::Blocked(*kind))
            .unwrap_or(self.base)
    }

    /// The report to send, when the terminal does not have it yet.
    fn next(&mut self) -> Option<Report> {
        if self.over {
            return None;
        }
        let now = self.now();
        (self.sent != Some(now)).then(|| {
            self.sent = Some(now);
            now
        })
    }

    /// What the chat does (or, in the full-screen chat, what it shows: a
    /// modal question is a block too).
    pub fn show(&mut self, report: Report) -> Option<Report> {
        if report != Report::Clear {
            self.base = report;
        }
        self.next()
    }

    /// A question for the person is shown.
    pub fn block(&mut self, kind: Kind) -> Option<Report> {
        self.blocks.push(kind);
        self.next()
    }

    /// It was answered (or given up).
    pub fn unblock(&mut self, kind: Kind) -> Option<Report> {
        if let Some(at) = self.blocks.iter().rposition(|k| *k == kind) {
            self.blocks.remove(at);
        }
        self.next()
    }

    /// Leaving: `clear` once, when anything was reported; nothing after.
    pub fn clear(&mut self) -> Option<Report> {
        let was = std::mem::replace(&mut self.over, true);
        (!was && self.sent.is_some_and(|r| r != Report::Clear)).then(|| {
            self.sent = Some(Report::Clear);
            Report::Clear
        })
    }

    /// The terminal goes to another program for a while (Ctrl+Z): `clear`
    /// now, and the status again with the next report.
    pub fn pause(&mut self) -> Option<Report> {
        if self.over || self.sent.is_none_or(|r| r == Report::Clear) {
            return None;
        }
        self.sent = None;
        Some(Report::Clear)
    }
}

struct Reporter {
    tracker: Tracker,
    out: Out,
}

/// The process's reporter, while a chat reports.
static REPORTER: Mutex<Option<Reporter>> = Mutex::new(None);

fn write(out: Out, report: Report) {
    let bytes = report.sequence();
    // One write per report, flushed: it never lands inside another
    // sequence, and the terminal has it at once.
    let _ = match out {
        Out::Stdout => {
            let mut stdout = std::io::stdout().lock();
            stdout
                .write_all(bytes.as_bytes())
                .and_then(|_| stdout.flush())
        }
        Out::Stderr => {
            let mut stderr = std::io::stderr().lock();
            stderr
                .write_all(bytes.as_bytes())
                .and_then(|_| stderr.flush())
        }
    };
}

/// Apply `change` and write what it says to send (in order: the lock is
/// held while writing).
fn with(change: impl FnOnce(&mut Tracker) -> Option<Report>) {
    let mut reporter = REPORTER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = reporter.as_mut()
        && let Some(report) = change(&mut r.tracker)
    {
        write(r.out, report);
    }
}

/// Which chat reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// The line chat.
    Line,
    /// The full-screen chat (it draws on stdout).
    Screen,
    /// `oscar run`, when someone is at the terminal.
    Run,
}

/// Reporting for one chat; `clear` when it is dropped.
#[must_use = "the status is cleared when this is dropped"]
pub struct Session(bool);

impl Drop for Session {
    fn drop(&mut self) {
        if self.0 {
            clear();
        }
    }
}

/// Start reporting for the chat at `place` when `terminal_status` and the
/// terminal say so: `idle` at once (`working` for `oscar run`).
///
/// In every terminal, SIGTERM (and, in the line chat, Ctrl+C while a turn
/// runs, which ends Oscar there) clears the status and ends Oscar with its
/// cleanup ([`crate::exit`]); `restore` first gives the terminal back (the
/// full screen).
pub fn start(cfg: &Cfg, place: Place, restore: Option<fn()>) -> Session {
    use std::io::IsTerminal;
    watch_signals(place == Place::Line, restore);
    let dumb = std::env::var("TERM").is_ok_and(|t| t == "dumb");
    let (stdout, stderr) = (
        std::io::stdout().is_terminal(),
        std::io::stderr().is_terminal(),
    );
    let out = match place {
        Place::Screen => stdout.then_some(Out::Stdout),
        Place::Line => line_out(stdout, stderr),
        // Only with a person at the terminal: a script's run reports nothing.
        Place::Run => line_out(stdout, stderr).filter(|_| crate::session_is_interactive()),
    };
    let in_herdr = std::env::var_os(HERDR_VAR).is_some_and(|v| !v.is_empty());
    let Some(out) = out.filter(|_| wanted(Setting::load(cfg), in_herdr, !dumb)) else {
        return Session(false);
    };
    *REPORTER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Reporter {
        tracker: Tracker::default(),
        out,
    });
    // `oscar run` starts working at once.
    set(if place == Place::Run {
        State::Working
    } else {
        State::Idle
    });
    Session(true)
}

/// SIGTERM, and SIGINT when `interrupt`: clear, give the terminal back,
/// and end as the signal would have (128 + its number).
fn watch_signals(interrupt: bool, restore: Option<fn()>) {
    use tokio::signal::unix::{SignalKind, signal};
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    // The handlers are set here, before this returns, not when the task
    // below first runs. The line chat's editor puts its own SIGINT handler
    // in while it reads a line and afterwards puts back the one it found:
    // set after the first read had begun (a busy machine starts the task
    // late), this one was replaced by the default for good, and Ctrl+C in
    // a turn ended Oscar without clearing the status.
    let _in_runtime = runtime.enter();
    let Ok(mut term) = signal(SignalKind::terminate()) else {
        return;
    };
    let mut int = if interrupt {
        signal(SignalKind::interrupt()).ok()
    } else {
        None
    };
    runtime.spawn(async move {
        let code = tokio::select! {
            _ = term.recv() => 143,
            Some(()) = async {
                match int.as_mut() {
                    Some(s) => s.recv().await,
                    None => std::future::pending().await,
                }
            } => 130,
        };
        clear();
        if let Some(restore) = restore {
            restore();
        }
        crate::exit(code);
    });
}

/// What the chat does now.
pub fn set(state: State) {
    show(Report::Is(state));
}

/// What the full-screen chat shows now (a modal question is a block).
pub fn show(report: Report) {
    with(|t| t.show(report));
}

/// The person is needed for `kind` until the guard is dropped; then the
/// status is what it was (`working` again during a turn).
pub fn blocked(kind: Kind) -> Blocked {
    with(|t| t.block(kind));
    Blocked(kind)
}

/// A command that calls the model outside a turn (`/compress`, `/refine`,
/// `/learn` in the line chat): `working` until the guard is dropped, then
/// `idle` (the prompt is back).
pub fn busy() -> Busy {
    set(State::Working);
    Busy
}

/// See [`busy`].
#[must_use = "the command counts as working until this is dropped"]
pub struct Busy;

impl Drop for Busy {
    fn drop(&mut self) {
        set(State::Idle);
    }
}

/// See [`blocked`].
#[must_use = "the block ends when this is dropped"]
pub struct Blocked(Kind);

impl Drop for Blocked {
    fn drop(&mut self) {
        let kind = self.0;
        with(|t| t.unblock(kind));
    }
}

/// Leaving: `clear`, and no more reports from this process.
pub fn clear() {
    with(Tracker::clear);
}

/// Leaving at once (an early exit, a fatal panic): like [`clear`], but never
/// waits for the lock (the panicking thread may hold it).
pub fn clear_for_exit() {
    let mut reporter = match REPORTER.try_lock() {
        Ok(r) => r,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    if let Some(r) = reporter.as_mut()
        && let Some(report) = r.tracker.clear()
    {
        write(r.out, report);
    }
}

/// The terminal goes to the shell (Ctrl+Z): `clear` until the next report.
pub fn pause() {
    with(Tracker::pause);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_report_is_a_short_escape_safe_osc_7501_sequence() {
        let cases = [
            (Report::Is(State::Idle), "state=idle:app=oscar"),
            (Report::Is(State::Working), "state=working:app=oscar"),
            (Report::Is(State::Done), "state=done:app=oscar"),
            (Report::Is(State::Error), "state=error:app=oscar"),
            (
                Report::Blocked(Kind::Permission),
                "state=blocked:kind=permission:app=oscar",
            ),
            (
                Report::Blocked(Kind::Question),
                "state=blocked:kind=question:app=oscar",
            ),
            (
                Report::Blocked(Kind::Auth),
                "state=blocked:kind=auth:app=oscar",
            ),
            (Report::Clear, "state=clear:app=oscar"),
        ];
        for (report, payload) in cases {
            assert_eq!(report.payload(), payload);
            assert_eq!(
                report.sequence(),
                format!("\u{1b}]7501;{payload}\u{1b}\\"),
                "{report:?}"
            );
            assert!(payload.len() < 64);
            assert!(
                payload
                    .chars()
                    .all(|c| c.is_ascii_graphic() && c != ';' && c != '\\'),
                "{payload:?}"
            );
        }
    }

    #[test]
    fn repeats_are_not_sent_and_answered_questions_give_the_state_back() {
        let mut t = Tracker::default();
        assert_eq!(
            t.show(Report::Is(State::Idle)),
            Some(Report::Is(State::Idle))
        );
        assert_eq!(t.show(Report::Is(State::Idle)), None, "a repeat");
        assert_eq!(
            t.show(Report::Is(State::Working)),
            Some(Report::Is(State::Working))
        );
        assert_eq!(
            t.block(Kind::Permission),
            Some(Report::Blocked(Kind::Permission))
        );
        // The turn's own state changes under the question: still blocked.
        assert_eq!(t.show(Report::Is(State::Working)), None);
        // A second question on top shows; answering it shows the first again.
        assert_eq!(t.block(Kind::Auth), Some(Report::Blocked(Kind::Auth)));
        assert_eq!(
            t.unblock(Kind::Auth),
            Some(Report::Blocked(Kind::Permission))
        );
        assert_eq!(
            t.unblock(Kind::Permission),
            Some(Report::Is(State::Working))
        );
        assert_eq!(t.unblock(Kind::Question), None, "nothing to unblock");
        assert_eq!(
            t.show(Report::Is(State::Done)),
            Some(Report::Is(State::Done))
        );
        // A question while idle (a background prompt's approval) gives back
        // what was there, not `working`.
        assert_eq!(
            t.block(Kind::Question),
            Some(Report::Blocked(Kind::Question))
        );
        assert_eq!(t.unblock(Kind::Question), Some(Report::Is(State::Done)));
        // The full screen shows its modal as a block, then the state.
        assert_eq!(
            t.show(Report::Blocked(Kind::Question)),
            Some(Report::Blocked(Kind::Question))
        );
        assert_eq!(t.show(Report::Blocked(Kind::Question)), None);
        assert_eq!(
            t.show(Report::Is(State::Done)),
            Some(Report::Is(State::Done))
        );
        // Ctrl+Z: clear, then the state again with the next report.
        assert_eq!(t.pause(), Some(Report::Clear));
        assert_eq!(t.pause(), None);
        assert_eq!(
            t.show(Report::Is(State::Done)),
            Some(Report::Is(State::Done))
        );
        // Leaving: clear once, then nothing.
        assert_eq!(t.clear(), Some(Report::Clear));
        assert_eq!(t.clear(), None);
        assert_eq!(t.show(Report::Is(State::Working)), None);
        assert_eq!(t.block(Kind::Permission), None);
        assert_eq!(t.pause(), None);
    }

    #[test]
    fn nothing_reported_means_nothing_to_clear() {
        let mut t = Tracker::default();
        assert_eq!(t.clear(), None);
        let mut t = Tracker::default();
        assert_eq!(t.pause(), None);
    }

    #[test]
    fn reports_go_out_in_herdr_or_when_on_and_only_to_a_terminal() {
        // auto: Herdr's terminals only.
        assert!(wanted(Setting::Auto, true, true));
        assert!(!wanted(Setting::Auto, false, true));
        // on: any terminal; off: never.
        assert!(wanted(Setting::On, false, true));
        assert!(wanted(Setting::On, true, true));
        assert!(!wanted(Setting::Off, true, true));
        assert!(!wanted(Setting::Off, false, true));
        // No terminal (a pipe, a file): never, whatever the setting.
        for setting in [Setting::Auto, Setting::On, Setting::Off] {
            assert!(!wanted(setting, true, false), "{setting:?}");
        }
        // The line chat and `oscar run`: stderr first, stdout when only it is
        // the terminal, nothing when neither is.
        assert_eq!(line_out(true, true), Some(Out::Stderr));
        assert_eq!(line_out(false, true), Some(Out::Stderr));
        assert_eq!(line_out(true, false), Some(Out::Stdout));
        assert_eq!(line_out(false, false), None);
    }

    #[test]
    fn the_setting_reads_auto_on_and_off() {
        assert_eq!(Setting::default(), Setting::Auto);
        assert_eq!(Setting::parse(" Auto "), Some(Setting::Auto));
        for on in ["on", "ON", "yes", "true", "1"] {
            assert_eq!(Setting::parse(on), Some(Setting::On), "{on}");
        }
        for off in ["off", "no", "false", "0", "none"] {
            assert_eq!(Setting::parse(off), Some(Setting::Off), "{off}");
        }
        assert_eq!(Setting::parse("loud"), None);
    }

    #[test]
    fn a_setting_from_config_toml_or_the_environment_is_read() {
        let dir = oscar_testkit::TempDir::new("term-status");
        std::fs::write(dir.join("config.toml"), "terminal_status = \"off\"\n").unwrap();
        let lookup = crate::connectors::Lookup::load(&dir);
        // The environment of this test process may set it; the file is read
        // through the same lookup as every connector key.
        let value = lookup.get(VAR);
        if std::env::var_os(VAR).is_none() {
            assert_eq!(value.as_deref(), Some("off"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
