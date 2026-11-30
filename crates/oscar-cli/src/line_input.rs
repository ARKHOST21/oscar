//! The line chat's one reader of standard input, so typing works while a
//! turn runs (redirect, queue, steer) without two readers racing for the
//! same line.
//!
//! A thread reads lines as they are typed. The chat takes them with
//! [`Hub::next`]; a question (an approval, a `clarify` answer, a secret)
//! takes them with [`Hub::ask_blocking`] and has priority: while one waits,
//! the chat gets nothing. A question first drops lines typed before it was
//! asked, so a message typed earlier is never taken as the answer, and the
//! answer to a secret prompt can never reach the chat as a message.
//!
//! Only the line chat starts the reader; elsewhere (`oscar run`, setup)
//! questions read standard input themselves, as before.
//!
//! On a terminal the chat's own messages are typed in a line editor
//! (rustyline): history shared with the full-screen chat
//! (`$OSCAR_HOME/history`), Tab completion of commands and paths,
//! multi-line input (Alt+Enter, Ctrl+J, a trailing backslash), Ctrl+R
//! search, Ctrl+G for `$EDITOR`. The editor is used only while the chat
//! waits for a message ([`Hub::next_message`]); while a turn runs, lines
//! are read the plain way (the terminal's own line editing), so the
//! streamed reply is never redrawn over, and questions are answered as
//! before. Answers to questions never reach the history.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Default)]
struct State {
    lines: VecDeque<String>,
    eof: bool,
    /// Questions waiting for a line: they come first.
    claims: usize,
    /// The chat waits for a message at this prompt (plain, styled): the
    /// line editor reads it.
    prompt: Option<(String, String)>,
    /// Text the next message starts with (`/prompt` from `$EDITOR`).
    initial: Option<String>,
    /// Another program has the terminal (an editor): the reader keeps off.
    paused: bool,
    /// The reader saw `paused` and is not reading.
    parked: bool,
    /// The line editor holds the terminal (raw mode, drawing what is typed)
    /// until its read returns. A hidden prompt must not start meanwhile:
    /// the editor would show what is typed into it.
    editing: bool,
}

/// Why a hidden prompt cannot be shown now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalBusy {
    /// The line editor is reading a message: it draws every key typed.
    Editing,
    /// Another program (`$EDITOR`) has the terminal.
    Paused,
}

impl TerminalBusy {
    /// For the person at the terminal.
    pub fn explain(self) -> &'static str {
        match self {
            Self::Editing => {
                "the prompt line is waiting for your message, and what is typed there shows on \
                 screen"
            }
            Self::Paused => "another program (your editor) has the terminal",
        }
    }
}

/// What the line editor needs: the history file, what Tab completes, the
/// key style, and where `$EDITOR` drafts go.
pub struct EditSetup {
    pub history: crate::input_history::History,
    pub completer: oscar_tui::Completer,
    pub vi: bool,
    pub tmp: PathBuf,
}

pub struct Hub {
    state: Mutex<State>,
    /// Wakes questions (they wait on a thread).
    cond: Condvar,
    /// Wakes the chat (it waits in a task).
    notify: tokio::sync::Notify,
}

static HUB: OnceLock<Hub> = OnceLock::new();

/// The reader, started on first use; with `edit`, messages are typed in
/// the line editor.
pub fn start(edit: Option<EditSetup>) -> &'static Hub {
    let mut fresh = false;
    let hub = HUB.get_or_init(|| {
        fresh = true;
        Hub {
            state: Mutex::default(),
            cond: Condvar::new(),
            notify: tokio::sync::Notify::new(),
        }
    });
    if fresh {
        EDITING.store(edit.is_some(), std::sync::atomic::Ordering::SeqCst);
        std::thread::spawn(move || reader(hub, edit));
    }
    hub
}

/// The line editor is in use (the chat does not print its own prompt).
static EDITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// How often the plain reader looks up to see whether the editor is wanted.
const LOOK_UP: Duration = Duration::from_millis(100);
/// A second Ctrl+C on an empty prompt within this long leaves.
const DOUBLE_INTERRUPT: Duration = Duration::from_secs(2);

/// The reading thread: the line editor while the chat waits for a
/// message, plain lines otherwise.
fn reader(hub: &'static Hub, edit: Option<EditSetup>) {
    let mut editor = edit.and_then(|setup| match crate::line_edit::LineEditor::new(setup) {
        Ok(editor) => Some(editor),
        Err(e) => {
            eprintln!("(line editing is off: {e})");
            EDITING.store(false, std::sync::atomic::Ordering::SeqCst);
            None
        }
    });
    let stdin = std::io::stdin();
    let mut pending: Vec<u8> = Vec::new();
    let mut last_interrupt: Option<Instant> = None;
    loop {
        // Wait while another program has the terminal; then see whether
        // the chat waits for a message.
        let wanted = {
            let mut state = hub.state();
            loop {
                if state.paused {
                    state.parked = true;
                    hub.cond.notify_all();
                    state = match hub.cond.wait_timeout(state, LOOK_UP) {
                        Ok((state, _)) => state,
                        Err(e) => e.into_inner().0,
                    };
                    continue;
                }
                state.parked = false;
                break editor_turn(&mut state, editor.is_some() && pending.is_empty());
            }
        };
        if let (Some(ed), Some((prompt, initial))) = (editor.as_mut(), wanted) {
            let read = ed.read(&prompt, initial.as_deref());
            hub.state().editing = false;
            match read {
                Ok(line) => {
                    last_interrupt = None;
                    hub.push_typed(line, Some(ed));
                }
                Err(crate::line_edit::Stop::Interrupted) => {
                    let now = Instant::now();
                    if last_interrupt.is_some_and(|t| now.duration_since(t) <= DOUBLE_INTERRUPT) {
                        hub.push(None);
                        break;
                    }
                    last_interrupt = Some(now);
                    eprintln!("(Ctrl-C again leaves; so do Ctrl-D and /exit)");
                }
                Err(crate::line_edit::Stop::Eof) => {
                    hub.push(None);
                    break;
                }
                Err(crate::line_edit::Stop::Broken(e)) => {
                    eprintln!("(line editing is off: {e})");
                    EDITING.store(false, std::sync::atomic::Ordering::SeqCst);
                    editor = None;
                }
            }
            continue;
        }
        // Plain lines. With the editor around, look up every so often so
        // the editor can take over when the chat waits for a message.
        if editor.is_some() && !readable(&stdin, LOOK_UP) {
            continue;
        }
        let mut chunk = [0u8; 4096];
        match rustix::io::read(&stdin, &mut chunk[..]) {
            // A signal (a window resize) interrupted the read: read again.
            Err(e) if e == rustix::io::Errno::INTR => {}
            Err(e) if e == rustix::io::Errno::AGAIN => std::thread::sleep(LOOK_UP),
            Ok(0) | Err(_) => {
                if !pending.is_empty() {
                    let len = pending.len();
                    let line = take_line(&mut pending, len);
                    hub.push_typed(line, editor.as_mut());
                }
                hub.push(None);
                break;
            }
            Ok(n) => {
                pending.extend_from_slice(&chunk[..n]);
                zeroize::Zeroize::zeroize(&mut chunk[..]);
                while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                    let line = take_line(&mut pending, end + 1);
                    hub.push_typed(line, editor.as_mut());
                }
            }
        }
    }
}

/// Whether the line editor reads the next message now: the chat waits at a
/// prompt, nothing else is waiting to be read, and no question (or hidden
/// prompt) has claimed input. `editor_ready`: there is an editor and no
/// half-read plain line. Decided under the hub's lock, and marked as
/// [`State::editing`] in the same step, so a hidden prompt either sees the
/// editor reading and declines, or holds input first and the editor waits.
fn editor_turn(
    state: &mut State,
    editor_ready: bool,
) -> Option<((String, String), Option<String>)> {
    let prompt = state.prompt.clone()?;
    if !editor_ready || state.claims > 0 || !state.lines.is_empty() {
        return None;
    }
    state.editing = true;
    Some((prompt, state.initial.take()))
}

/// The first `len` bytes of `pending` as a line (its ending removed); the
/// bytes are wiped.
fn take_line(pending: &mut Vec<u8>, len: usize) -> String {
    let mut bytes: Vec<u8> = pending.drain(..len).collect();
    let text = String::from_utf8_lossy(&bytes)
        .trim_end_matches(['\n', '\r'])
        .to_string();
    zeroize::Zeroize::zeroize(&mut bytes);
    text
}

/// Whether `stdin` (standard input, or what stands in for it) has
/// something to read within `wait`.
fn readable(stdin: &impl std::os::fd::AsFd, wait: Duration) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec};
    let mut fds = [PollFd::new(stdin, PollFlags::IN)];
    let timeout = Timespec {
        tv_sec: wait.as_secs() as _,
        tv_nsec: wait.subsec_nanos() as _,
    };
    matches!(rustix::event::poll(&mut fds, Some(&timeout)), Ok(n) if n > 0)
}

/// The line editor is in use.
pub fn editing() -> bool {
    EDITING.load(std::sync::atomic::Ordering::SeqCst)
}

/// The reader, when the line chat started one.
pub fn hub() -> Option<&'static Hub> {
    HUB.get()
}

impl Hub {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A line the user typed: kept in the history when it is a message
    /// (no question was waiting for it), then handed on.
    fn push_typed(&self, line: String, editor: Option<&mut crate::line_edit::LineEditor>) {
        if let Some(editor) = editor
            && self.state().claims == 0
        {
            editor.remember(&line);
        }
        self.push(Some(line));
    }

    fn push(&self, line: Option<String>) {
        {
            let mut state = self.state();
            match line {
                Some(line) => state.lines.push_back(line),
                None => state.eof = true,
            }
        }
        self.cond.notify_all();
        self.notify.notify_waiters();
    }

    /// The next line for the chat, once no question is waiting; `None` at
    /// the end of input.
    pub async fn next(&self) -> Option<String> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.state();
                if state.claims == 0 {
                    if let Some(line) = state.lines.pop_front() {
                        return Some(line);
                    }
                    if state.eof {
                        return None;
                    }
                }
            }
            notified.await;
        }
    }

    /// The next message, typed in the line editor at `prompt` (plain,
    /// styled) when there is one; like [`Hub::next`] otherwise.
    pub async fn next_message(&self, prompt: (String, String)) -> Option<String> {
        struct Waiting<'a>(&'a Hub);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.state().prompt = None;
            }
        }
        self.state().prompt = Some(prompt);
        self.cond.notify_all();
        let _waiting = Waiting(self);
        self.next().await
    }

    /// Start the next message with `text` (from `$EDITOR`).
    pub fn prefill(&self, text: String) {
        self.state().initial = Some(text);
    }

    /// Keep the reader off the terminal while another program uses it
    /// (until the guard is dropped).
    pub fn pause(&self) -> Paused<'_> {
        let mut state = self.state();
        state.paused = true;
        state.parked = false;
        self.cond.notify_all();
        let deadline = Instant::now() + Duration::from_secs(1);
        while !state.parked && Instant::now() < deadline {
            state = match self.cond.wait_timeout(state, Duration::from_millis(50)) {
                Ok((state, _)) => state,
                Err(e) => e.into_inner().0,
            };
        }
        Paused(self)
    }

    /// Hold the terminal's input for a hidden prompt (a secret, a code):
    /// while the hold lives, typed lines go to questions only and the line
    /// editor does not start. Refused while the line editor or another
    /// program has the terminal, where what is typed would show: a hidden
    /// prompt never starts in that state (a helper's report turn may run
    /// while the editor waits for your message).
    pub fn hold_for_secret(&self) -> Result<SecretHold<'_>, TerminalBusy> {
        let mut state = self.state();
        if state.editing {
            return Err(TerminalBusy::Editing);
        }
        if state.paused {
            return Err(TerminalBusy::Paused);
        }
        state.claims += 1;
        Ok(SecretHold(self))
    }

    /// The answer to a question: the next line typed after it was asked
    /// (earlier ones are dropped). Blocks; call it off the runtime.
    pub fn ask_blocking(&self) -> Option<String> {
        let mut state = self.state();
        state.claims += 1;
        state.lines.clear();
        let answer = loop {
            if let Some(line) = state.lines.pop_front() {
                break Some(line);
            }
            if state.eof {
                break None;
            }
            state = self.cond.wait(state).unwrap_or_else(|e| e.into_inner());
        };
        state.claims -= 1;
        drop(state);
        // The chat may take lines again.
        self.notify.notify_waiters();
        answer
    }

    /// [`Hub::ask_blocking`], giving up at `deadline` or once `cancelled`
    /// is set (whoever asked no longer waits): the question stops claiming
    /// lines, so nothing typed later is swallowed. What is typed without
    /// Enter stays the chat's (its next message): nothing is discarded.
    pub fn ask_until(
        &self,
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<Option<String>, NoAnswer> {
        let mut state = self.state();
        state.claims += 1;
        state.lines.clear();
        let answer = loop {
            if let Some(line) = state.lines.pop_front() {
                break Ok(Some(line));
            }
            if state.eof {
                break Ok(None);
            }
            let now = Instant::now();
            if now >= deadline || cancelled.load(Ordering::SeqCst) {
                break Err(NoAnswer { discarded: false });
            }
            state = match self.cond.wait_timeout(state, (deadline - now).min(LOOK_UP)) {
                Ok((state, _)) => state,
                Err(e) => e.into_inner().0,
            };
        };
        state.claims -= 1;
        drop(state);
        self.notify.notify_waiters();
        answer
    }
}

/// The reader stays off the terminal while this lives.
pub struct Paused<'a>(&'a Hub);

impl Drop for Paused<'_> {
    fn drop(&mut self) {
        self.0.state().paused = false;
        self.0.cond.notify_all();
    }
}

/// Input held for a hidden prompt (see [`Hub::hold_for_secret`]); let go
/// when dropped.
pub struct SecretHold<'a>(&'a Hub);

impl Drop for SecretHold<'_> {
    fn drop(&mut self) {
        {
            let mut state = self.0.state();
            state.claims = state.claims.saturating_sub(1);
        }
        self.0.cond.notify_all();
        self.0.notify.notify_waiters();
    }
}

/// One answer line: through the reader when the line chat runs one,
/// otherwise straight from standard input. Blocks.
pub fn read_answer() -> Option<String> {
    if let Some(hub) = hub() {
        return hub.ask_blocking();
    }
    use std::io::BufRead;
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => {
            let text = line.trim_end_matches(['\n', '\r']).to_string();
            zeroize::Zeroize::zeroize(&mut line);
            Some(text)
        }
    }
}

/// No answer line was read: the time ran out, or the wait was called off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoAnswer {
    /// Something had been typed without Enter, and was thrown away so that
    /// it cannot become the start of the next answer.
    pub discarded: bool,
}

/// What the user is told when [`NoAnswer::discarded`].
pub const DISCARDED_NOTE: &str = "What you had typed without Enter was discarded.";

/// [`read_answer`], waiting at most `limit` for the line (`Err`: none came
/// in time). See [`read_answer_until`].
pub fn read_answer_within(limit: Duration) -> Result<Option<String>, NoAnswer> {
    read_answer_until(Instant::now() + limit, &AtomicBool::new(false))
}

/// [`read_answer`], waiting until `deadline` at most, and no longer than
/// `cancelled` stays unset (`Err`: no line came). Through the reader when
/// the line chat runs one; otherwise straight from standard input (`oscar
/// run`, `oscar rollback`), which is read only once it has something to
/// give. So a question nobody answered leaves no read behind: the next
/// line typed is not swallowed, and the program can end without anyone
/// pressing Enter. Several questions asked in a row share one `deadline`,
/// and whoever stops waiting for them sets `cancelled`.
pub fn read_answer_until(
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<Option<String>, NoAnswer> {
    if let Some(hub) = hub() {
        return hub.ask_until(deadline, cancelled);
    }
    read_line_until(&std::io::stdin(), deadline, cancelled)
}

/// One line from `input` by `deadline`: `Ok(None)` at its end, `Err` when
/// no whole line came in time or `cancelled` was set meanwhile (looked at
/// every [`LOOK_UP`]). Bytes are taken one at a time, and only when
/// `input` has some, so nothing after the line's end is read and nothing
/// is read at all while it has nothing.
///
/// Giving up throws away what was typed without Enter ([`discard_typed`]):
/// a terminal keeps a half-typed line to itself until Enter, and the next
/// prompt would get it as the start of its answer.
fn read_line_until(
    input: &impl std::os::fd::AsFd,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<Option<String>, NoAnswer> {
    let mut line: Vec<u8> = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || cancelled.load(Ordering::SeqCst) {
            let half = !line.is_empty();
            zeroize::Zeroize::zeroize(&mut line);
            return Err(NoAnswer {
                discarded: discard_typed(input) || half,
            });
        }
        if !readable(input, left.min(LOOK_UP)) {
            continue;
        }
        let mut byte = [0u8; 1];
        match rustix::io::read(input, &mut byte[..]) {
            // A signal interrupted the read, or the input is non-blocking
            // and what `poll` saw is gone: look again.
            Err(e) if e == rustix::io::Errno::INTR || e == rustix::io::Errno::AGAIN => {}
            Ok(0) | Err(_) if line.is_empty() => return Ok(None),
            Ok(0) | Err(_) => break,
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => line.push(byte[0]),
        }
    }
    let len = line.len();
    Ok(Some(take_line(&mut line, len)))
}

/// Throw away what was typed into the terminal `input` and not read yet;
/// whether there was anything. Not a terminal: nothing to do (what a pipe
/// held of a half line was already taken).
///
/// In line mode a terminal does not say how much of a line is typed (it
/// counts whole lines only), so line mode is switched off for the moment
/// of the count and put back before the input is flushed.
fn discard_typed(input: &impl std::os::fd::AsFd) -> bool {
    use rustix::termios::{
        LocalModes, OptionalActions, QueueSelector, isatty, tcflush, tcgetattr, tcsetattr,
    };
    if !isatty(input) {
        return false;
    }
    // In the background of its own terminal a program that changes the
    // terminal is stopped: leave it alone there.
    if rustix::termios::tcgetpgrp(input).is_ok_and(|front| front != rustix::process::getpgrp()) {
        return false;
    }
    let waiting = || rustix::io::ioctl_fionread(input).is_ok_and(|n| n > 0);
    let typed = match tcgetattr(input) {
        Ok(modes) if modes.local_modes.contains(LocalModes::ICANON) => {
            let mut counting = modes.clone();
            counting.local_modes.remove(LocalModes::ICANON);
            if tcsetattr(input, OptionalActions::Now, &counting).is_ok() {
                let typed = waiting();
                let _ = tcsetattr(input, OptionalActions::Now, &modes);
                typed
            } else {
                false
            }
        }
        _ => waiting(),
    };
    let _ = tcflush(input, QueueSelector::IFlush);
    typed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    fn hub() -> Arc<Hub> {
        Arc::new(Hub {
            state: Mutex::default(),
            cond: Condvar::new(),
            notify: tokio::sync::Notify::new(),
        })
    }

    /// [`read_line_until`] with `limit` from now, never called off.
    fn read_line_within(
        input: &impl std::os::fd::AsFd,
        limit: Duration,
    ) -> Result<Option<String>, NoAnswer> {
        read_line_until(input, Instant::now() + limit, &AtomicBool::new(false))
    }

    /// No answer, and nothing typed was thrown away.
    const NOTHING: Result<Option<String>, NoAnswer> = Err(NoAnswer { discarded: false });
    /// No answer; half a line was thrown away.
    const HALF_A_LINE: Result<Option<String>, NoAnswer> = Err(NoAnswer { discarded: true });

    /// Everything still waiting in `input`, without blocking.
    fn rest(input: &impl std::os::fd::AsFd) -> String {
        let mut out = Vec::new();
        let mut chunk = [0u8; 256];
        while readable(input, Duration::from_millis(20)) {
            match rustix::io::read(input, &mut chunk[..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => out.extend_from_slice(&chunk[..n]),
            }
        }
        String::from_utf8(out).unwrap()
    }

    /// The answer read with a limit (as `oscar run` reads one when
    /// `approval_timeout` is set) takes its own line and nothing more, and
    /// when no line comes it gives up having read nothing.
    #[test]
    fn a_line_read_with_a_limit_takes_only_its_line_and_gives_up_cleanly() {
        let (read, write) = rustix::pipe::pipe().unwrap();
        // Nothing typed: no answer in time, and it is over when it says so
        // (no read is left behind to take what comes next).
        let started = std::time::Instant::now();
        assert_eq!(read_line_within(&read, Duration::from_millis(300)), NOTHING);
        let took = started.elapsed();
        assert!(
            took >= Duration::from_millis(280) && took < Duration::from_secs(5),
            "{took:?}"
        );
        // What is typed after the question ran out is still there, whole,
        // for whoever reads next.
        rustix::io::write(&write, b"typed later\n").unwrap();
        assert_eq!(rest(&read), "typed later\n");

        // An answer and more behind it: only the answer's line is taken.
        rustix::io::write(&write, b"y\r\nthe next line\n").unwrap();
        assert_eq!(
            read_line_within(&read, Duration::from_secs(5)),
            Ok(Some("y".into()))
        );
        assert_eq!(rest(&read), "the next line\n");

        // Half a line when the time is up: no answer, and the half is
        // gone (said, so the user can be told).
        rustix::io::write(&write, b"ye").unwrap();
        assert_eq!(
            read_line_within(&read, Duration::from_millis(200)),
            HALF_A_LINE
        );

        // An answer that arrives while it waits is taken at once.
        let writer = std::thread::spawn({
            let write = write.try_clone().unwrap();
            move || {
                std::thread::sleep(Duration::from_millis(200));
                rustix::io::write(&write, b"n\n").unwrap();
            }
        });
        let started = std::time::Instant::now();
        assert_eq!(
            read_line_within(&read, Duration::from_secs(20)),
            Ok(Some("n".into()))
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        writer.join().unwrap();

        // The input ended: no line, and no waiting for the limit; a last
        // line without its newline still counts.
        rustix::io::write(&write, b"last").unwrap();
        drop(write);
        assert_eq!(
            read_line_within(&read, Duration::from_secs(20)),
            Ok(Some("last".into()))
        );
        let started = std::time::Instant::now();
        assert_eq!(read_line_within(&read, Duration::from_secs(20)), Ok(None));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn a_question_takes_the_next_line_and_the_chat_waits_meanwhile() {
        let hub = hub();
        hub.push(Some("typed before the question".into()));
        let asking = {
            let hub = hub.clone();
            tokio::task::spawn_blocking(move || hub.ask_blocking())
        };
        // Let the question claim input.
        while hub.state().claims == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let chat = {
            let hub = hub.clone();
            tokio::spawn(async move { hub.next().await })
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        hub.push(Some("y".into()));
        assert_eq!(asking.await.unwrap().as_deref(), Some("y"));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!chat.is_finished(), "the answer never reaches the chat");
        hub.push(Some("next message".into()));
        assert_eq!(chat.await.unwrap().as_deref(), Some("next message"));
        hub.push(None);
        assert_eq!(hub.next().await, None);
    }

    #[tokio::test]
    async fn a_question_that_times_out_leaves_later_lines_to_the_chat() {
        let hub = hub();
        let asking = {
            let hub = hub.clone();
            tokio::task::spawn_blocking(move || {
                hub.ask_until(
                    Instant::now() + Duration::from_millis(50),
                    &AtomicBool::new(false),
                )
            })
        };
        assert_eq!(asking.await.unwrap(), NOTHING);
        assert_eq!(hub.state().claims, 0);
        hub.push(Some("a message".into()));
        assert_eq!(hub.next().await.as_deref(), Some("a message"));
        // Answered in time: the line is the answer.
        let asking = {
            let hub = hub.clone();
            tokio::task::spawn_blocking(move || {
                hub.ask_until(
                    Instant::now() + Duration::from_secs(5),
                    &AtomicBool::new(false),
                )
            })
        };
        while hub.state().claims == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        hub.push(Some("a".into()));
        assert_eq!(asking.await.unwrap(), Ok(Some("a".into())));
    }

    /// A question whose asker stopped waiting (the `clarify` tool's limit
    /// ran out while a later question was up, the turn was stopped) is
    /// over at once, long before its own deadline: it claims no more
    /// lines in the chat, and reads nothing more of standard input.
    #[tokio::test]
    async fn a_question_called_off_stops_reading_long_before_its_deadline() {
        let far = Duration::from_secs(120);
        // In the line chat.
        let hub = hub();
        let cancelled = Arc::new(AtomicBool::new(false));
        let asking = {
            let (hub, cancelled) = (hub.clone(), cancelled.clone());
            tokio::task::spawn_blocking(move || hub.ask_until(Instant::now() + far, &cancelled))
        };
        while hub.state().claims == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let started = Instant::now();
        cancelled.store(true, Ordering::SeqCst);
        assert_eq!(asking.await.unwrap(), NOTHING);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(hub.state().claims, 0);
        hub.push(Some("the next message".into()));
        assert_eq!(hub.next().await.as_deref(), Some("the next message"));

        // Straight from standard input (`oscar run`): a pipe stands in.
        let (read, write) = rustix::pipe::pipe().unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let asking = {
            let (read, cancelled) = (read.try_clone().unwrap(), cancelled.clone());
            tokio::task::spawn_blocking(move || {
                read_line_until(&read, Instant::now() + far, &cancelled)
            })
        };
        tokio::time::sleep(Duration::from_millis(150)).await;
        let started = Instant::now();
        cancelled.store(true, Ordering::SeqCst);
        assert_eq!(asking.await.unwrap(), NOTHING);
        assert!(started.elapsed() < Duration::from_secs(5));
        // The line typed next is whole, for whoever asks next.
        rustix::io::write(&write, b"y\n").unwrap();
        assert_eq!(rest(&read), "y\n");
    }

    /// On a terminal a half-typed line is the terminal's until Enter: a
    /// read cannot see it, and the next prompt would get it as the start
    /// of its answer ("ye" typed at a prompt that ran out, then "n" and
    /// Enter at the next one: "yen"). It is thrown away when the time runs
    /// out, and the terminal is left as it was.
    #[cfg(target_os = "linux")]
    #[test]
    fn what_is_typed_without_enter_is_discarded_when_the_time_runs_out() {
        use rustix::termios::{LocalModes, tcgetattr};
        use std::io::Write;
        let (mut pty, pts) = pty_process::blocking::open().unwrap();
        let before = tcgetattr(&pts).unwrap().local_modes;
        assert!(
            before.contains(LocalModes::ICANON),
            "a terminal in line mode"
        );
        // Nothing typed: nothing to throw away.
        assert_eq!(read_line_within(&pts, Duration::from_millis(200)), NOTHING);
        // Half an answer, no Enter.
        pty.write_all(b"ye").unwrap();
        pty.flush().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            read_line_within(&pts, Duration::from_millis(300)),
            HALF_A_LINE
        );
        assert_eq!(
            tcgetattr(&pts).unwrap().local_modes,
            before,
            "the terminal's modes are as they were"
        );
        // The next prompt's answer is what is typed at it, nothing more.
        pty.write_all(b"n\n").unwrap();
        pty.flush().unwrap();
        assert_eq!(
            read_line_within(&pts, Duration::from_secs(10)),
            Ok(Some("n".into()))
        );
        // A whole line typed too late is discarded as well (it answered a
        // question that is over), and said.
        pty.write_all(b"late\n").unwrap();
        pty.flush().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(read_line_within(&pts, Duration::ZERO), HALF_A_LINE);
        assert!(!readable(&pts, Duration::from_millis(100)));
    }

    #[tokio::test]
    async fn waiting_for_a_message_offers_the_prompt_to_the_editor_until_a_line_comes() {
        let hub = hub();
        let waiting = {
            let hub = hub.clone();
            tokio::spawn(async move { hub.next_message(("you › ".into(), "you › ".into())).await })
        };
        while hub.state().prompt.is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(hub.state().prompt.as_ref().unwrap().0, "you › ");
        hub.prefill("from the editor".into());
        assert_eq!(hub.state().initial.as_deref(), Some("from the editor"));
        hub.push(Some("typed".into()));
        assert_eq!(waiting.await.unwrap().as_deref(), Some("typed"));
        assert!(hub.state().prompt.is_none(), "not waiting any more");
        // Given up (a helper's report came first): the prompt goes too.
        let given_up = {
            let hub = hub.clone();
            tokio::spawn(async move {
                tokio::time::timeout(
                    Duration::from_millis(30),
                    hub.next_message(("p".into(), "p".into())),
                )
                .await
            })
        };
        assert!(given_up.await.unwrap().is_err());
        assert!(hub.state().prompt.is_none());
    }

    #[test]
    fn a_hidden_prompt_never_starts_while_the_line_editor_reads() {
        let hub = hub();
        hub.state().prompt = Some(("you › ".into(), "you › ".into()));
        // The editor takes its turn: marked in the same step.
        let turn = editor_turn(&mut hub.state(), true);
        assert!(turn.is_some());
        assert!(hub.state().editing);
        // A helper's report turn wants a secret meanwhile: refused, and
        // input is not claimed (the editor's line stays a message).
        assert_eq!(hub.hold_for_secret().err(), Some(TerminalBusy::Editing));
        assert_eq!(hub.state().claims, 0);
        // Once the editor's read returned, the prompt may hold input, and
        // the editor waits for it to let go.
        hub.state().editing = false;
        let hold = hub.hold_for_secret().expect("free now");
        assert_eq!(hub.state().claims, 1);
        assert!(
            editor_turn(&mut hub.state(), true).is_none(),
            "the editor does not start under a hidden prompt"
        );
        assert!(!hub.state().editing);
        drop(hold);
        assert_eq!(hub.state().claims, 0);
        assert!(editor_turn(&mut hub.state(), true).is_some());
        // Another program on the terminal refuses it too.
        let hub2 = self::hub();
        hub2.state().paused = true;
        assert_eq!(hub2.hold_for_secret().err(), Some(TerminalBusy::Paused));
    }

    #[tokio::test]
    async fn a_held_prompt_takes_the_next_line_and_the_chat_gets_none_of_it() {
        let hub = hub();
        let hold = hub.hold_for_secret().unwrap();
        let chat = {
            let hub = hub.clone();
            tokio::spawn(async move { hub.next().await })
        };
        let asking = {
            let hub = hub.clone();
            tokio::task::spawn_blocking(move || hub.ask_blocking())
        };
        while hub.state().claims < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        hub.push(Some("s3cret".into()));
        assert_eq!(asking.await.unwrap().as_deref(), Some("s3cret"));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!chat.is_finished(), "still held: nothing reaches the chat");
        drop(hold);
        hub.push(Some("a message".into()));
        assert_eq!(chat.await.unwrap().as_deref(), Some("a message"));
    }

    #[tokio::test]
    async fn a_pause_waits_for_the_reader_to_park_and_lifts_when_dropped() {
        let hub = hub();
        // A stand-in reader that parks when asked.
        let reader = {
            let hub = hub.clone();
            std::thread::spawn(move || {
                let mut state = hub.state();
                while !state.paused {
                    state = hub.cond.wait(state).unwrap();
                }
                state.parked = true;
                hub.cond.notify_all();
                while state.paused {
                    state = hub.cond.wait(state).unwrap();
                }
                state.parked = false;
            })
        };
        let started = std::time::Instant::now();
        let paused = hub.pause();
        assert!(hub.state().parked);
        assert!(started.elapsed() < Duration::from_millis(900), "no timeout");
        drop(paused);
        reader.join().unwrap();
        assert!(!hub.state().paused);
        assert!(!hub.state().parked);
    }
}
