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

/// Whether standard input has something to read within `wait`.
fn readable(stdin: &std::io::Stdin, wait: Duration) -> bool {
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

    /// [`Hub::ask_blocking`], giving up after `limit` (`Err(())`): the
    /// question stops claiming lines, so nothing typed later is swallowed.
    pub fn ask_within(&self, limit: std::time::Duration) -> Result<Option<String>, ()> {
        let deadline = std::time::Instant::now() + limit;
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
            let now = std::time::Instant::now();
            if now >= deadline {
                break Err(());
            }
            state = match self.cond.wait_timeout(state, deadline - now) {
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
            tokio::task::spawn_blocking(move || hub.ask_within(Duration::from_millis(50)))
        };
        assert_eq!(asking.await.unwrap(), Err(()));
        assert_eq!(hub.state().claims, 0);
        hub.push(Some("a message".into()));
        assert_eq!(hub.next().await.as_deref(), Some("a message"));
        // Answered in time: the line is the answer.
        let asking = {
            let hub = hub.clone();
            tokio::task::spawn_blocking(move || hub.ask_within(Duration::from_secs(5)))
        };
        while hub.state().claims == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        hub.push(Some("a".into()));
        assert_eq!(asking.await.unwrap(), Ok(Some("a".into())));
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
