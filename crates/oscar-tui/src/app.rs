//! TUI state and key handling. No I/O here: the CLI feeds events in, reads
//! `Action`s out, and renders with `view::render`.

use crate::complete::{Completer, Suggestion, command_without_args};
use crate::editor::Editor;
use crate::select::{Point, RowInfo, Selection};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Widget};

/// Lines one Page Up / Page Down moves the transcript.
const PAGE_LINES: usize = 10;
/// Lines one notch of the mouse wheel moves the transcript.
const WHEEL_LINES: usize = 3;
/// How soon presses on the same cell make a double (and a triple) click.
const MULTI_CLICK: std::time::Duration = std::time::Duration::from_millis(500);
/// How long a flash (`copied 120 characters`) stays in the input box's
/// title.
const FLASH: std::time::Duration = std::time::Duration::from_secs(3);

/// The transcript as last drawn (the view keeps it): where it is on the
/// screen, which of its lines is at the top, and all of its rows, for
/// what a selection made with the mouse covers and copies.
#[derive(Debug, Default)]
pub struct Drawn {
    pub area: Rect,
    /// The line at the area's top row.
    pub top: usize,
    /// The line the "more lines below" note covers, while scrolled up.
    pub note: Option<usize>,
    pub lines: Vec<Line<'static>>,
    pub rows: Vec<RowInfo>,
}

/// What the CLI should do after an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    /// The user sent this line (a message or a command).
    Submit(String),
    /// Answer to the open approval prompt.
    Approve(bool),
    /// Allow, and do not ask again for it this session.
    ApproveSession,
    /// Allow, and save the rule the box showed (`ApprovalView::always`).
    ApproveAlways,
    /// Stop the running turn.
    Cancel,
    /// Typed while a turn runs (Enter in `interrupt` mode): redirect it.
    Redirect(String),
    /// Typed while a turn runs (Tab, or Enter in `queue` mode): run it as
    /// the next turn.
    Queue(String),
    /// Typed while a turn runs (Enter in `steer` mode): add it to the
    /// running turn after its next tool result.
    Steer(String),
    Quit,
    /// The open questions were answered: one entry per question, `None` for
    /// a skipped one.
    Clarified(Vec<Option<String>>),
    /// The user dismissed the open questions.
    ClarifyCancelled,
    /// The secret prompt was filled in: one value per field.
    SecretSubmitted(Vec<Masked>),
    /// The user cancelled the secret prompt.
    SecretCancelled,
    /// An item was chosen in the picker opened for `purpose`.
    Picked {
        purpose: String,
        id: String,
    },
    /// "Y" was pressed on an item's delete question in the picker opened for
    /// `purpose`: delete it.
    DeletePicked {
        purpose: String,
        id: String,
    },
    /// Esc twice on an empty prompt: go back to an earlier message. The CLI
    /// opens the transcript browser ([`App::open_transcript`]); nothing is
    /// taken back by it.
    RewindEdit,
    /// Deny the open approval, and give Oscar this instruction instead
    /// (typed in the approval box after `i`).
    DenyWithInstruction(String),
    /// From the transcript browser (Enter): the earlier message `id` goes
    /// back into the input box to edit; sending it continues in a fork made
    /// just before it (the original session stays as it is).
    EditFrom {
        id: String,
        text: String,
    },
    /// From the transcript browser (`f`): fork the session just before the
    /// earlier message `id`, and continue there with it in the input box.
    ForkFrom {
        id: String,
        text: String,
    },
    /// Stop this helper or background process (confirmed in the work
    /// monitor).
    StopWork(String),
    /// Add this text to a helper's work (from the work monitor).
    SteerWork {
        id: String,
        text: String,
    },
    /// Ctrl+B: start recording, or stop it and transcribe (voice mode).
    VoiceToggle,
    /// Esc while recording or transcribing: drop the recording.
    VoiceCancel,
    /// Ctrl+G or Ctrl+X Ctrl+E: edit this draft in `$VISUAL`/`$EDITOR`;
    /// the CLI puts the result back with [`App::set_draft`].
    OpenEditor(String),
    /// Ctrl+Z: suspend to the shell (`fg` comes back).
    Suspend,
    /// Ctrl+C twice within two seconds while a turn runs: stop it and
    /// leave at once.
    ForceQuit,
    /// Ctrl+V or Alt+V: attach the image on the clipboard.
    PasteImage,
    /// Text selected with the mouse (`copy_on_select`): put it on the
    /// clipboard, and say so with [`App::flash`].
    Copy(String),
    /// A line starting with `!`: run `command` in a shell yourself (no
    /// model turn). `share` (`!!`): its output goes to Oscar with the next
    /// message too.
    Shell {
        command: String,
        share: bool,
    },
}

/// How the input box edits (`editor_mode` in config.toml).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EditorMode {
    /// Readline/Emacs keys (the default).
    #[default]
    Emacs,
    /// Vim's normal and insert modes on top of the usual keys.
    Vim,
}

impl EditorMode {
    /// `vim`, anything else is the default.
    pub fn parse(value: &str) -> Self {
        if value.trim().eq_ignore_ascii_case("vim") || value.trim().eq_ignore_ascii_case("vi") {
            Self::Vim
        } else {
            Self::Emacs
        }
    }
}

/// Ctrl+R: a reverse search through the input history.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistorySearch {
    pub query: String,
    /// Matches passed over, newest first (Ctrl+R again: one more).
    pub skip: usize,
}

/// A long paste, shown in the draft as `chip` until it is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastedText {
    /// `[pasted 120 lines]`.
    pub chip: String,
    pub text: String,
}

/// A paste of more lines than this becomes a chip.
pub const PASTE_LINES: usize = 20;
/// A paste of more characters than this becomes a chip.
pub const PASTE_CHARS: usize = 2000;

/// Push-to-talk in the full-screen chat: what the voice input is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceState {
    #[default]
    Idle,
    /// The recorder runs, since this moment.
    Recording(std::time::Instant),
    /// The recording is being turned into text.
    Transcribing,
}

/// What a running piece of work is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkKind {
    /// A helper agent (`task`).
    Helper,
    /// A background process (`bash` in the background).
    Process,
}

/// Where a piece of work is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkState {
    Running,
    /// Finished (a process: exit status 0).
    Done,
    /// Failed (a process: another exit status).
    Failed,
    Stopped,
}

/// One helper or background process of this conversation, as the dock and
/// the work monitor show it. The CLI refreshes the list every second.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkItem {
    /// `h3` or `proc_…`.
    pub id: String,
    pub kind: WorkKind,
    /// The task's first line, or the command.
    pub label: String,
    pub state: WorkState,
    /// Seconds it has run (or ran).
    pub secs: u64,
    /// Seconds since it ended, once it has.
    pub ended_secs: Option<u64>,
    /// The model a helper runs on.
    pub model: Option<String>,
    /// What it did last (a helper's step, a process's last output line).
    pub activity: String,
    /// Its recent log, oldest first (for the monitor).
    pub log: Vec<String>,
}

/// Finished work stays in the dock this long after it ends.
pub const DOCK_LINGER_SECS: u64 = 20;

/// The full-screen work monitor (Ctrl+T or F6).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Monitor {
    /// The selected item's id (the first item when unset or gone).
    pub selected: Option<String>,
    /// The selected item's log is shown (Enter).
    pub log_open: bool,
    /// Lines the log is scrolled up from its end.
    pub scroll: usize,
    /// Text being typed to steer the selected helper (`s`).
    pub steer: Option<String>,
    /// `x` was pressed: waiting for `y` to stop the selected item.
    pub confirm_stop: bool,
    /// A short note for the user (why a key did nothing).
    pub note: Option<String>,
}

/// One entry of the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerItem {
    /// What choosing it hands back.
    pub id: String,
    /// The main text (a session's title).
    pub label: String,
    /// The muted text after it (when, how long, where from).
    pub detail: String,
}

/// A list to choose from: arrow keys move, typing filters, Enter picks,
/// Esc closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerView {
    pub title: String,
    /// Handed back with the choice, so the CLI knows what it was for.
    pub purpose: String,
    pub items: Vec<PickerItem>,
    pub filter: String,
    /// Index into [`PickerView::visible`].
    pub selected: usize,
    /// Typing matches letters in order, not only whole words (`cmprs`
    /// finds `/compress`), best matches first.
    pub fuzzy: bool,
    /// Ctrl+D asks to delete the highlighted item (the session picker).
    pub allow_delete: bool,
    /// Ctrl+D was pressed: the highlighted row shows the delete question,
    /// waiting for Y (N or any other key cancels).
    pub confirm_delete: bool,
    /// The question the highlighted row shows while confirming deletion, in
    /// place of its detail.
    pub delete_prompt: String,
    /// Why the last delete was refused, shown above the keys until the next
    /// key (the transcript may be hidden behind the picker).
    pub refused: String,
}

impl PickerView {
    pub fn new(
        title: impl Into<String>,
        purpose: impl Into<String>,
        items: Vec<PickerItem>,
    ) -> Self {
        Self {
            title: title.into(),
            purpose: purpose.into(),
            items,
            filter: String::new(),
            selected: 0,
            fuzzy: false,
            allow_delete: false,
            confirm_delete: false,
            delete_prompt: "Delete? - Y / N".into(),
            refused: String::new(),
        }
    }

    /// The items the filter lets through: every word of it must appear in
    /// the label, the detail or the id (any case). A fuzzy picker takes a
    /// word whose letters appear in order in the label or the id, and lists
    /// the closest matches first.
    pub fn visible(&self) -> Vec<&PickerItem> {
        let words: Vec<String> = self
            .filter
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        if self.fuzzy && !words.is_empty() {
            let mut scored: Vec<(usize, usize, &PickerItem)> = self
                .items
                .iter()
                .enumerate()
                .filter_map(|(at, item)| {
                    let name = format!("{} {}", item.label, item.id).to_lowercase();
                    let hay = format!("{name} {}", item.detail.to_lowercase());
                    let mut score = 0;
                    for w in &words {
                        score += if name.contains(w.as_str()) {
                            // A whole word in the name: best; at its start: better.
                            if name.starts_with(w.as_str()) || name.starts_with(&format!("/{w}")) {
                                0
                            } else {
                                1
                            }
                        } else if hay.contains(w.as_str()) {
                            3
                        } else if subsequence(w, &name) {
                            6
                        } else {
                            return None;
                        };
                    }
                    Some((score, at, item))
                })
                .collect();
            scored.sort_by_key(|(score, at, _)| (*score, *at));
            return scored.into_iter().map(|(_, _, item)| item).collect();
        }
        self.items
            .iter()
            .filter(|item| {
                let hay = format!("{} {} {}", item.label, item.detail, item.id).to_lowercase();
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .collect()
    }

    fn clamp(&mut self) {
        let n = self.visible().len();
        self.selected = if n == 0 { 0 } else { self.selected.min(n - 1) };
    }
}

/// Whether the letters of `needle` appear in `hay` in order.
fn subsequence(needle: &str, hay: &str) -> bool {
    let mut hay = hay.chars();
    needle.chars().all(|c| hay.any(|h| h == c))
}

/// One earlier message in the transcript browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptEntry {
    /// What the CLI needs to fork before it (the message's place).
    pub id: String,
    /// The message as typed.
    pub text: String,
    /// The start of Oscar's reply to it ("" when there was none).
    pub reply: String,
    /// When it was sent, as shown (`14:02`).
    pub at: String,
}

/// The transcript browser (Esc Esc on an empty prompt): earlier messages
/// and the start of each reply, newest selected. Nothing is changed by
/// looking: Enter edits the selected message (and sending the edit forks
/// the session just before it), `f` forks there at once, Esc closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptView {
    pub prompts: Vec<PromptEntry>,
    /// Index into `prompts`.
    pub selected: usize,
}

impl TranscriptView {
    /// The browser over `prompts` (oldest first), the newest selected.
    pub fn new(prompts: Vec<PromptEntry>) -> Self {
        let selected = prompts.len().saturating_sub(1);
        Self { prompts, selected }
    }
}

/// Times beside messages (`timestamps` in config.toml, `/timestamps`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Timestamps {
    #[default]
    Off,
    /// `14:02`.
    Time,
    /// `2026-11-23 14:02:05`.
    Full,
}

impl Timestamps {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "no" | "false" | "0" | "none" => Some(Self::Off),
            "time" | "on" | "short" | "yes" | "true" => Some(Self::Time),
            "full" | "date" | "long" => Some(Self::Full),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Time => "time",
            Self::Full => "full",
        }
    }
}

/// How much tool activity the transcript shows (`/verbose`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ToolDetail {
    /// No tool cards (a turn's footer still counts what ran).
    Off,
    /// One line per call, no changes shown.
    Brief,
    /// One line per call and the start of a file change (the default).
    #[default]
    Normal,
    /// Every card open: the whole change and the output.
    Full,
}

impl ToolDetail {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "quiet" => Some(Self::Off),
            "brief" | "new" | "short" => Some(Self::Brief),
            "normal" | "all" | "default" => Some(Self::Normal),
            "full" | "verbose" => Some(Self::Full),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Brief => "brief",
            Self::Normal => "normal",
            Self::Full => "full",
        }
    }

    /// The level after this one (`/verbose` alone).
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Brief,
            Self::Brief => Self::Normal,
            Self::Normal => Self::Full,
            Self::Full => Self::Off,
        }
    }
}

/// Text typed into a secret prompt. `Debug` never shows it and the buffer
/// is wiped on drop.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Masked(String);

impl Masked {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn chars(&self) -> usize {
        self.0.chars().count()
    }

    fn push(&mut self, c: char) {
        self.0.push(c);
    }

    fn pop(&mut self) {
        self.0.pop();
    }

    fn clear(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

impl std::fmt::Debug for Masked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Masked(***)")
    }
}

impl Drop for Masked {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

/// One input of the secret prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretFieldView {
    pub label: String,
    /// Shown as bullets while typed.
    pub masked: bool,
}

/// A prompt for a secret (a login to save), one field at a time. Masked
/// fields are drawn as bullets; nothing typed here reaches the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretView {
    pub title: String,
    pub detail: String,
    pub fields: Vec<SecretFieldView>,
    /// The field being typed.
    pub index: usize,
    pub input: Masked,
    pub values: Vec<Masked>,
}

impl SecretView {
    pub fn new(title: String, detail: String, fields: Vec<SecretFieldView>) -> Self {
        Self {
            title,
            detail,
            fields,
            index: 0,
            input: Masked::default(),
            values: Vec::new(),
        }
    }

    pub fn current(&self) -> Option<&SecretFieldView> {
        self.fields.get(self.index)
    }
}

/// What Enter does while a turn runs (`busy_input_mode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BusyMode {
    /// Redirect the running turn (the default).
    #[default]
    Interrupt,
    /// Queue the message as the next turn.
    Queue,
    /// Add it to the running turn after its next tool result.
    Steer,
}

impl BusyMode {
    /// The hint for the status line while a turn runs.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Interrupt => "enter redirect · tab queue · ctrl+c stop",
            Self::Queue => "enter queue · ctrl+c stop",
            Self::Steer => "enter steer · tab queue · ctrl+c stop",
        }
    }
}

/// One line of a file change, for the tool card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    Added(String),
    Removed(String),
    Context(String),
    /// A hunk or file header (`@@ … @@`, `*** Update File: …`).
    Header(String),
}

/// What a finished call showed: the change it made (file tools) and its
/// output, expandable on the card.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolBody {
    pub diff: Vec<DiffLine>,
    pub output: String,
    /// Shown in full (selected with Ctrl-O, then Enter or `o`).
    pub expanded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolState {
    Running,
    Ok,
    Failed,
    /// Never ran, and why in words: "refused", "invalid arguments" …
    NotRun(String),
}

/// How a part of an [`Entry::Styled`] notice looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Stands out (a name).
    Strong,
    /// In the background (a description, a hint).
    Muted,
    /// Picked out in the theme's accent colour.
    Accent,
    /// Wants a look.
    Warn,
    /// Off, or wrong.
    Bad,
}

/// One block in the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Banner,
    User(String),
    Assistant(String),
    Tool {
        name: String,
        summary: String,
        state: ToolState,
        /// How long it ran, once finished.
        took: Option<std::time::Duration>,
        started: std::time::Instant,
        /// The change and the output, once finished (see [`App::tool_output`]).
        body: Option<ToolBody>,
        /// A change to what Oscar knows, his memory or his skills (see
        /// [`App::learning_call`]).
        learning: bool,
    },
    Notice(String),
    /// A notice whose parts have their own look, one `Vec` per line (see
    /// [`App::styled_notice`]).
    Styled(Vec<Vec<(Tone, String)>>),
    /// What Oscar learned (see [`App::learned`]).
    Learned(String),
    Error(String),
    Footer(String),
    /// What the model shared of its reasoning, shown dimmed (only when the
    /// user asked to see it).
    Reasoning(String),
    /// An answer beside the conversation (`/btw`, a background prompt's
    /// result): its label and Markdown text.
    Aside {
        label: String,
        text: String,
    },
    /// An image shown in the conversation (one attached, one a tool made),
    /// drawn with half blocks (see [`crate::image_view`]).
    Image(std::sync::Arc<crate::image_view::InlineImage>),
}

/// What the session uses, shown in the banner and status bar.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub version: String,
    pub provider: String,
    pub model: String,
    pub workspace: String,
    pub approve: String,
    /// `host` or `workspace`.
    pub sandbox: String,
    pub session: String,
    /// The session's tokens, as of the last finished turn.
    pub tokens: u64,
    /// Tokens of the running turn's model calls so far: shown on top of
    /// `tokens` while it runs, settled when it ends.
    pub turn_tokens: u64,
    pub cost: Option<String>,
    pub busy: bool,
    /// The reasoning effort, when one is set (`high`).
    pub reasoning: Option<String>,
    /// Priority processing (`/fast`) is on.
    pub fast: bool,
    /// The session's title, once it has one.
    pub title: Option<String>,
    /// How full the context window is (`42%`), when known.
    pub context: Option<String>,
    /// The model's context window in tokens, when known: what `context`
    /// is a share of, kept so the share can follow each model call.
    pub context_window: Option<u64>,
    /// Messages waiting to run after the current turn.
    pub queued: usize,
    /// The standing goal, shortened, with its progress (`ship v2 · 3/10`).
    pub goal: Option<String>,
    /// Background prompts (`/bg`) running.
    pub background: usize,
    /// Unread results in the inbox (`/inbox`).
    pub inbox: usize,
    /// A `/loop` or `/heartbeat` standing in this session (`↻ loop 5m`).
    pub repeating: Option<String>,
    /// The workspace's git branch, when it is in a repository.
    pub branch: Option<String>,
    /// When the running turn started (its elapsed time shows while busy).
    pub turn_started: Option<std::time::Instant>,
    /// When this session was opened here (the session's duration).
    pub session_started: Option<std::time::Instant>,
    /// How many times the conversation was compressed in this chat.
    pub compressions: usize,
    /// Output tokens per second of the last turn.
    pub tokens_per_sec: Option<u32>,
    /// Share of the last turn's prompt read from the provider's cache (%).
    pub cache_hit: Option<u8>,
    /// Which fields the status line shows, in order (`status_fields` in
    /// config.toml; empty: all, in the usual order). See
    /// [`STATUS_FIELDS`](crate::view::STATUS_FIELDS).
    pub fields: Vec<String>,
}

/// An approval request waiting for y/n.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalView {
    pub tool: String,
    pub reason: String,
    pub detail: String,
    /// What "allow for this session" would cover and for how long; `None`
    /// for the few calls that ask every time.
    pub session_scope: Option<String>,
    /// The allow rule "allow always" saves, shown in the box before the
    /// choice; `None` when it is not offered (dangerous commands and more).
    pub always: Option<String>,
}

/// One question the agent asks (see the `clarify` tool).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClarifyQuestion {
    pub question: String,
    /// Recommended first; empty for an open question.
    pub choices: Vec<String>,
    pub multi_select: bool,
}

/// Questions waiting for answers, one at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClarifyView {
    pub questions: Vec<ClarifyQuestion>,
    /// The question on screen.
    pub index: usize,
    /// Which choices of the current question are picked.
    pub picked: Vec<bool>,
    /// A typed answer ("Other"); wins over picks.
    pub input: String,
    pub answers: Vec<Option<String>>,
}

impl ClarifyView {
    pub fn new(questions: Vec<ClarifyQuestion>) -> Self {
        let picked = vec![false; questions.first().map_or(0, |q| q.choices.len())];
        Self {
            questions,
            index: 0,
            picked,
            input: String::new(),
            answers: Vec::new(),
        }
    }

    pub fn current(&self) -> Option<&ClarifyQuestion> {
        self.questions.get(self.index)
    }

    /// Record the current answer and move on; true when all are answered.
    fn next(&mut self) -> bool {
        let Some(q) = self.current() else {
            return true;
        };
        let typed = self.input.trim();
        let answer = if !typed.is_empty() {
            Some(typed.to_string())
        } else {
            let chosen: Vec<&str> = q
                .choices
                .iter()
                .zip(&self.picked)
                .filter(|(_, p)| **p)
                .map(|(c, _)| c.as_str())
                .collect();
            (!chosen.is_empty()).then(|| chosen.join(", "))
        };
        self.answers.push(answer);
        self.index += 1;
        self.input.clear();
        self.picked = vec![false; self.current().map_or(0, |q| q.choices.len())];
        self.index >= self.questions.len()
    }
}

#[derive(Debug, Default)]
pub struct App {
    pub entries: Vec<Entry>,
    pub editor: Editor,
    pub status: Status,
    pub completer: Completer,
    pub approval: Option<ApprovalView>,
    /// Questions from the agent, answered in a modal.
    pub clarify: Option<ClarifyView>,
    /// A secret prompt (masked input), answered in a modal.
    pub secret: Option<SecretView>,
    /// A list to choose from (`/resume` without a name), in a modal.
    pub picker: Option<PickerView>,
    /// Lines scrolled up from the bottom; 0 follows new output.
    pub scroll: usize,
    /// How far the transcript can scroll at its current size, as last drawn
    /// (the view sets it): scrolling never goes past the top.
    pub scroll_limit: std::cell::Cell<usize>,
    pub selected: usize,
    history: Vec<String>,
    history_pos: Option<usize>,
    draft: String,
    /// Set by the first Ctrl-C on an idle, empty prompt; the second quits.
    quit_armed: bool,
    /// The last assistant entry still receives deltas.
    open_reply: bool,
    /// The last reasoning entry still receives reasoning.
    open_thought: bool,
    /// When Esc was last pressed on an empty prompt (a second press soon
    /// after rewinds).
    last_esc: Option<std::time::Instant>,
    /// What Enter does while a turn runs.
    pub busy_mode: BusyMode,
    /// The tool card picked with Ctrl-O (an index into `entries`).
    pub selected_tool: Option<usize>,
    /// Helpers and background processes of this conversation (the dock
    /// and the work monitor).
    pub work: Vec<WorkItem>,
    /// The messages queued for after the turn, shortened (for the dock).
    pub queued_preview: Vec<String>,
    /// The dock is one summary line (Ctrl+R toggles).
    pub dock_compact: bool,
    /// The work monitor, when open (Ctrl+T or F6).
    pub monitor: Option<Monitor>,
    /// Push-to-talk (Ctrl+B): recording, transcribing or idle.
    pub voice: VoiceState,
    /// The input holds a transcript that has not been sent: a second Ctrl+B
    /// sends it (as Enter does).
    pub voice_draft: bool,
    /// The last message sent was spoken (for spoken replies).
    pub last_submit_voice: bool,
    /// Emacs keys (default) or vim modes.
    pub editor_mode: EditorMode,
    /// Vim mode: in normal mode (Esc), not inserting.
    pub vim_normal: bool,
    /// Vim mode: the first key of a two-key command (`d` of `dd`).
    vim_pending: Option<char>,
    /// The message a model proposes to send next, with the reply it follows.
    proposed: Option<(String, Option<String>)>,
    /// Drafts put aside with Ctrl+S, the last one on top.
    pub stash: Vec<String>,
    /// Ctrl+R's reverse search, while open.
    pub search: Option<HistorySearch>,
    /// Ctrl+X was pressed: Ctrl+E next opens `$EDITOR`.
    ctrl_x: bool,
    /// When Ctrl+C last stopped a turn (a second press soon after leaves).
    last_stop: Option<std::time::Instant>,
    /// Long pastes waiting in the draft as chips.
    pub pastes: Vec<PastedText>,
    /// Lines sent since the CLI last saved the history.
    history_added: Vec<String>,
    /// A `!command` runs (Ctrl+C on an empty prompt stops it).
    pub shell_running: bool,
    /// The approval box takes an instruction instead of a choice (`i`):
    /// what is typed so far.
    pub approval_note: Option<String>,
    /// What every approval box says about its time limit ("⏳ 30 min to
    /// answer, then it counts as denied"); `None`: nothing.
    pub approval_wait: Option<String>,
    /// Rows the open question box (an approval, a question, a secret
    /// prompt: one at a time) is scrolled down from the top of what it asks
    /// (the command, the question, the help text), when that is taller than
    /// the box. [`App::ask`], [`App::ask_questions`] and [`App::ask_secret`]
    /// open each at the top.
    pub modal_scroll: usize,
    /// How far it can scroll (0: it fits), as last drawn (the view sets it).
    pub modal_scroll_limit: std::cell::Cell<usize>,
    /// How many of those rows the box shows, as last drawn.
    pub modal_rows: std::cell::Cell<usize>,
    /// The transcript browser, when open (Esc Esc on an empty prompt).
    pub transcript: Option<TranscriptView>,
    /// The earlier message being edited from the transcript browser (its
    /// id): sending the draft forks the session just before it.
    pub editing_from: Option<String>,
    /// Times beside messages, and what writes them (the CLI's local
    /// clock: `2026-11-23 14:02:05`).
    pub timestamps: Timestamps,
    pub clock: Option<fn() -> String>,
    /// The time each entry was added, where one was recorded.
    stamps: Vec<Option<String>>,
    /// How much tool activity the transcript shows (`/verbose`).
    pub tool_detail: ToolDetail,
    /// Whether the terminal has the focus: `None` until it says (terminals
    /// that report focus changes).
    pub focused: Option<bool>,
    /// `/focus`: the dock and the status line are hidden.
    pub focus: bool,
    /// `/statusbar off`: the status line is hidden.
    pub status_hidden: bool,
    /// Dragging the mouse over the transcript selects text, copied when the
    /// button is let go (`copy_on_select`; off: the mouse only scrolls).
    pub copy_on_select: bool,
    /// The text marked with the mouse, while it shows.
    pub selection: std::cell::Cell<Option<Selection>>,
    /// The transcript as last drawn (the view sets it).
    pub drawn: std::cell::RefCell<Drawn>,
    /// Where the last full draw put the status line: a spinner tick draws
    /// only that line again ([`crate::view::render_spinner_tick`]).
    pub drawn_status: std::cell::Cell<Option<Rect>>,
    /// Where the last full draw put the input box's cursor (none while a
    /// modal or the work monitor is open).
    pub drawn_cursor: std::cell::Cell<Option<(u16, u16)>>,
    /// The last press: when, where, and how many in a row (double and
    /// triple clicks).
    last_press: Option<(std::time::Instant, u16, u16, u8)>,
    /// A short word in the input box's title, until the time given.
    flash: Option<(String, std::time::Instant)>,
    /// The conversation's task list (`todo_list`), as the CLI last read it.
    pub tasks: crate::tasks::TaskList,
    /// The pixel pet above the input box (`pet` in config.toml, `/pet`).
    pub pet: Option<crate::pet::Pet>,
    /// A pet `/pet new` drew, shown in its picker until saved or dropped.
    pub pet_draft: Option<std::sync::Arc<crate::pet_def::PetDef>>,
    /// Web addresses in the transcript are clickable (OSC 8; `hyperlinks`).
    pub hyperlinks: bool,
}

/// The picker purpose of the command palette (handled here, never handed
/// to the CLI).
pub const PALETTE_PURPOSE: &str = "command";

/// How soon a second Esc must follow the first to rewind.
const DOUBLE_ESC: std::time::Duration = std::time::Duration::from_millis(1500);

/// The status line's spinner while Oscar works: braille dots, one cell wide
/// in practically every terminal font.
pub const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// How long each spinner frame shows.
pub const SPIN_FRAME: std::time::Duration = std::time::Duration::from_millis(100);

/// How soon a second Ctrl+C must follow the one that stopped a turn to
/// leave.
const DOUBLE_STOP: std::time::Duration = std::time::Duration::from_secs(2);

/// Escape control characters (ESC, CR, bidi overrides) so model or tool text
/// cannot drive the terminal through a cell. Newlines and tabs stay.
pub fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if c.is_control()
                || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}') =>
            {
                out.push_str(&format!("\\u{{{:04x}}}", c as u32))
            }
            c => out.push(c),
        }
    }
    out
}

impl App {
    pub fn new(status: Status, completer: Completer) -> Self {
        Self {
            entries: vec![Entry::Banner],
            status,
            completer,
            copy_on_select: true,
            hyperlinks: true,
            ..Default::default()
        }
    }

    /// Say `text` in the input box's title for a few seconds (the CLI:
    /// how a copy went).
    pub fn flash(&mut self, text: &str) {
        self.flash = Some((
            sanitize(text).replace('\n', " "),
            std::time::Instant::now() + FLASH,
        ));
    }

    /// The flash still showing.
    pub fn flash_text(&self) -> Option<&str> {
        self.flash
            .as_ref()
            .filter(|(_, until)| std::time::Instant::now() < *until)
            .map(|(text, _)| text.as_str())
    }

    // ---- fed by the CLI ----

    /// A transcript for the input box: added to what is there, ready to be
    /// read over and sent with Enter or a second Ctrl+B.
    pub fn voice_transcript(&mut self, text: &str) {
        self.voice = VoiceState::Idle;
        let text = sanitize(text).replace('\n', " ");
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if !self.editor.is_empty() && !self.editor.text().ends_with(' ') {
            self.editor.insert(' ');
        }
        self.editor.insert_str(text);
        self.voice_draft = true;
        self.selected = 0;
    }

    pub fn user(&mut self, text: &str) {
        self.close_reply();
        self.proposed = None;
        self.push_entry(Entry::User(sanitize(text)));
        self.scroll = 0;
    }

    /// Reasoning the model shared, appended to the open reasoning block.
    pub fn reasoning(&mut self, text: &str) {
        let text = sanitize(text);
        if self.open_thought
            && let Some(Entry::Reasoning(thought)) = self.entries.last_mut()
        {
            thought.push_str(&text);
            return;
        }
        let trimmed = text.trim_start();
        if trimmed.is_empty() {
            return;
        }
        self.close_reply();
        self.push_entry(Entry::Reasoning(trimmed.to_string()));
        self.open_thought = true;
    }

    pub fn delta(&mut self, text: &str) {
        let text = sanitize(text);
        self.open_thought = false;
        if self.open_reply
            && let Some(Entry::Assistant(reply)) = self.entries.last_mut()
        {
            reply.push_str(&text);
            return;
        }
        let trimmed = text.trim_start_matches('\n');
        if trimmed.is_empty() {
            return;
        }
        self.push_entry(Entry::Assistant(trimmed.to_string()));
        self.open_reply = true;
    }

    pub fn tool_call(&mut self, name: &str, summary: &str) {
        self.push_call(name, summary, false);
    }

    /// A call that changes what Oscar knows (a memory or skill change, not
    /// a read): its card is in the learning colour, with its sign.
    pub fn learning_call(&mut self, name: &str, summary: &str) {
        self.push_call(name, summary, true);
    }

    fn push_call(&mut self, name: &str, summary: &str, learning: bool) {
        self.close_reply();
        self.push_entry(Entry::Tool {
            name: sanitize(name),
            summary: sanitize(summary).replace('\n', " "),
            state: ToolState::Running,
            took: None,
            started: std::time::Instant::now(),
            body: None,
            learning,
        });
    }

    /// The change and output of the most recent finished card for `name`
    /// that has none yet.
    pub fn tool_output(&mut self, name: &str, diff: Vec<DiffLine>, output: &str) {
        let name = sanitize(name);
        let clean = |line: String| sanitize(&line).replace('\n', " ");
        let diff = diff
            .into_iter()
            .map(|line| match line {
                DiffLine::Added(t) => DiffLine::Added(clean(t)),
                DiffLine::Removed(t) => DiffLine::Removed(clean(t)),
                DiffLine::Context(t) => DiffLine::Context(clean(t)),
                DiffLine::Header(t) => DiffLine::Header(clean(t)),
            })
            .collect();
        if let Some(Entry::Tool { body, .. }) = self.entries.iter_mut().rev().find(|e| {
            matches!(e, Entry::Tool { name: n, state, body: None, .. }
                if *n == name && *state != ToolState::Running)
        }) {
            *body = Some(ToolBody {
                diff,
                output: sanitize(output),
                expanded: false,
            });
        }
    }

    /// The tool cards, as indexes into `entries`.
    fn tool_cards(&self) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| matches!(e, Entry::Tool { .. }))
            .map(|(i, _)| i)
            .collect()
    }

    /// Ctrl-O: pick the newest tool card, or put the pick down.
    fn toggle_tool_selection(&mut self) {
        if self.selected_tool.take().is_some() {
            return;
        }
        match self.tool_cards().last() {
            Some(&last) => {
                self.selected_tool = Some(last);
                self.scroll = 0;
            }
            None => self.notice("No tool calls to show yet."),
        }
    }

    /// Keys while a tool card is picked; `None` when the key is not ours.
    fn on_selection_key(&mut self, key: KeyEvent) -> Option<Action> {
        let current = self.selected_tool?;
        let cards = self.tool_cards();
        let at = cards.iter().position(|&i| i == current).unwrap_or(0);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected_tool = Some(cards[at.saturating_sub(1)]);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected_tool = Some(cards[(at + 1).min(cards.len() - 1)]);
            }
            KeyCode::Enter | KeyCode::Char('o') | KeyCode::Char(' ') => {
                if let Some(Entry::Tool { body, .. }) = self.entries.get_mut(current) {
                    match body {
                        Some(body) => body.expanded = !body.expanded,
                        None => {
                            // Still running, or nothing was recorded.
                            *body = Some(ToolBody {
                                expanded: true,
                                ..ToolBody::default()
                            });
                        }
                    }
                }
            }
            KeyCode::Esc | KeyCode::Char('q') => self.selected_tool = None,
            KeyCode::PageUp | KeyCode::PageDown => return None,
            _ => {
                // Anything else goes back to typing.
                self.selected_tool = None;
                return None;
            }
        }
        Some(Action::None)
    }

    /// Marks the most recent running card for `name`.
    pub fn tool_result(&mut self, name: &str, ok: bool) {
        let name = sanitize(name);
        if let Some(Entry::Tool {
            state,
            took,
            started,
            ..
        }) = self.entries.iter_mut().rev().find(
            |e| matches!(e, Entry::Tool { name: n, state: ToolState::Running, .. } if *n == name),
        ) {
            *state = if ok { ToolState::Ok } else { ToolState::Failed };
            *took = Some(started.elapsed());
        }
    }

    /// A call that never ran; `why` says it in words ("refused",
    /// "invalid arguments").
    pub fn tool_not_run(&mut self, name: &str, why: &str) {
        let name = sanitize(name);
        let running = self.entries.iter_mut().rev().find(
            |e| matches!(e, Entry::Tool { name: n, state: ToolState::Running, .. } if *n == name),
        );
        match running {
            Some(Entry::Tool { state, .. }) => *state = ToolState::NotRun(sanitize(why)),
            _ => {
                self.close_reply();
                self.push_entry(Entry::Tool {
                    name,
                    summary: String::new(),
                    state: ToolState::NotRun(sanitize(why)),
                    took: None,
                    started: std::time::Instant::now(),
                    body: None,
                    learning: false,
                });
            }
        }
    }

    pub fn notice(&mut self, text: &str) {
        self.close_reply();
        self.push_entry(Entry::Notice(sanitize(text)));
    }

    /// A notice whose parts have their own look (a list with tags): one
    /// `Vec` of parts per line.
    pub fn styled_notice(&mut self, lines: Vec<Vec<(Tone, String)>>) {
        self.close_reply();
        let lines = lines
            .into_iter()
            .map(|line| {
                line.into_iter()
                    .map(|(tone, text)| (tone, sanitize(&text).replace('\n', " ")))
                    .collect()
            })
            .collect();
        self.push_entry(Entry::Styled(lines));
    }

    /// A note about what Oscar learned (a memory or a skill saved,
    /// proposed or waiting for a yes), shown in the learning colour.
    pub fn learned(&mut self, text: &str) {
        self.close_reply();
        self.push_entry(Entry::Learned(sanitize(text)));
    }

    /// A `!command` started: the line as typed, and a `$` card for it.
    pub fn shell_started(&mut self, line: &str, command: &str) {
        self.user(line);
        self.tool_call("$", command);
        self.shell_running = true;
    }

    /// The `!command` ended: its card shows how, with the output open.
    pub fn shell_finished(&mut self, ok: bool, output: &str, summary: &str) {
        self.shell_running = false;
        self.tool_result("$", ok);
        self.tool_output("$", Vec::new(), output);
        if let Some(Entry::Tool {
            body: Some(body), ..
        }) = self
            .entries
            .iter_mut()
            .rev()
            .find(|e| matches!(e, Entry::Tool { name, .. } if name == "$"))
        {
            body.expanded = true;
        }
        if !ok {
            self.notice(&format!("your command: {summary}"));
        }
        self.scroll = 0;
    }

    /// An answer beside the conversation, under `label` (`btw › `).
    pub fn aside(&mut self, label: &str, text: &str) {
        self.close_reply();
        self.push_entry(Entry::Aside {
            label: sanitize(label).replace('\n', " "),
            text: sanitize(text),
        });
        self.scroll = 0;
    }

    pub fn error(&mut self, text: &str) {
        self.close_reply();
        self.push_entry(Entry::Error(sanitize(text)));
    }

    /// An image in the conversation.
    pub fn image(&mut self, image: crate::image_view::InlineImage) {
        self.close_reply();
        self.push_entry(Entry::Image(std::sync::Arc::new(image)));
        self.scroll = 0;
    }

    /// A model call of the running turn used `tokens`: the status line
    /// counts them as they come, not only when the turn ends.
    pub fn call_tokens(&mut self, tokens: u64) {
        self.status.turn_tokens += tokens;
    }

    /// Oscar is working and nothing waits for the user's answer: the status
    /// line's dot turns. It stands still while an approval, a question or a
    /// secret prompt is open: moving, Oscar is busy; still, it is your turn.
    pub fn spinning(&self) -> bool {
        self.status.busy
            && self.approval.is_none()
            && self.clarify.is_none()
            && self.secret.is_none()
    }

    /// A spinner frame is due every [`SPIN_FRAME`]: while it turns, the
    /// status line shows and the terminal has the focus. Without the focus
    /// it still moves on with the chat's once-a-second redraw.
    pub fn spinner_animating(&self) -> bool {
        self.spinning() && !self.focus && !self.status_hidden && self.focused != Some(false)
    }

    /// A turn starts: what an earlier one that did not finish (stopped,
    /// failed) used so far stays in the count.
    pub fn start_turn_tokens(&mut self) {
        self.status.tokens += std::mem::take(&mut self.status.turn_tokens);
    }

    /// End of a turn: the footer line and the status meter (the turn's
    /// total replaces what its calls counted on the way).
    pub fn finish_turn(&mut self, tokens: u64, footer: &str) {
        self.close_reply();
        self.status.turn_tokens = 0;
        self.status.tokens += tokens;
        self.status.busy = false;
        self.status.turn_started = None;
        self.push_entry(Entry::Footer(sanitize(footer)));
    }

    /// Add an entry, with the time when it is a message and a clock is set.
    fn push_entry(&mut self, entry: Entry) {
        let stamp = match (&entry, self.clock) {
            (Entry::User(_) | Entry::Assistant(_) | Entry::Aside { .. }, Some(clock)) => {
                Some(clock())
            }
            _ => None,
        };
        self.stamps.resize(self.entries.len(), None);
        self.stamps.push(stamp);
        self.entries.push(entry);
    }

    /// The time entry `index` was added, as `timestamps` shows it (`None`
    /// when off, or when none was recorded: replayed history).
    pub fn stamp(&self, index: usize) -> Option<String> {
        let full = self.stamps.get(index).cloned().flatten()?;
        match self.timestamps {
            Timestamps::Off => None,
            Timestamps::Full => Some(full),
            // `2026-11-23 14:02:05` → `14:02`.
            Timestamps::Time => Some(
                full.split(' ')
                    .nth(1)
                    .map(|t| t.chars().take(5).collect())
                    .unwrap_or(full),
            ),
        }
    }

    /// Open the transcript browser over earlier messages (oldest first).
    pub fn open_transcript(&mut self, prompts: Vec<PromptEntry>) {
        if prompts.is_empty() {
            self.notice("No earlier messages in this session yet.");
            return;
        }
        let clean = |s: &str| sanitize(s);
        let prompts = prompts
            .into_iter()
            .map(|p| PromptEntry {
                text: clean(&p.text),
                reply: clean(&p.reply),
                at: clean(&p.at).replace('\n', " "),
                ..p
            })
            .collect();
        self.transcript = Some(TranscriptView::new(prompts));
        self.selected_tool = None;
    }

    /// Ctrl+P, `/commands`: every command, skill and quick command in a
    /// list that narrows as you type (letters in order are enough); Enter
    /// puts the choice in the input box, and runs it when it needs nothing
    /// more.
    pub fn open_palette(&mut self) {
        let items = self
            .completer
            .palette()
            .into_iter()
            .map(|s| PickerItem {
                id: s.replacement,
                label: s.label,
                detail: s.help,
            })
            .collect();
        let mut view = PickerView::new(
            "Commands — type to search, Enter picks",
            PALETTE_PURPOSE,
            items,
        );
        view.fuzzy = true;
        self.open_picker(view);
    }

    pub fn clear(&mut self) {
        self.entries = vec![Entry::Banner];
        self.proposed = None;
        self.stamps.clear();
        self.close_reply();
        self.scroll = 0;
        self.selected_tool = None;
    }

    /// The reply being streamed ends here (the turn was redirected): the
    /// next text starts a new reply.
    pub fn end_reply(&mut self) {
        self.close_reply();
    }

    /// Open a list to choose from; the choice comes back as
    /// [`Action::Picked`].
    pub fn open_picker(&mut self, view: PickerView) {
        self.picker = Some(view);
        self.selected = 0;
    }

    fn close_reply(&mut self) {
        self.open_reply = false;
        self.open_thought = false;
    }

    // ---- running work: the dock and the monitor ----

    /// The conversation's helpers and background processes, as they are
    /// now (text from tools and models is made safe to draw).
    pub fn set_work(&mut self, items: Vec<WorkItem>) {
        let line = |s: &str| sanitize(s).replace('\n', " ");
        self.work = items
            .into_iter()
            .map(|item| WorkItem {
                id: line(&item.id),
                label: line(&item.label),
                model: item.model.as_deref().map(line),
                activity: line(&item.activity),
                log: item.log.iter().map(|l| line(l)).collect(),
                ..item
            })
            .collect();
        if let Some(monitor) = self.monitor.as_mut()
            && let Some(id) = &monitor.selected
            && !self.work.iter().any(|w| &w.id == id)
        {
            monitor.selected = None;
            monitor.steer = None;
            monitor.confirm_stop = false;
        }
    }

    /// The queued messages, shortened, for the dock.
    pub fn set_queued(&mut self, previews: Vec<String>) {
        self.queued_preview = previews
            .iter()
            .map(|p| sanitize(p).replace('\n', " "))
            .collect();
    }

    /// What the dock lists: running work, and work that ended a moment ago.
    pub fn dock_items(&self) -> Vec<&WorkItem> {
        self.work
            .iter()
            .filter(|w| {
                w.state == WorkState::Running || w.ended_secs.is_some_and(|s| s < DOCK_LINGER_SECS)
            })
            .collect()
    }

    /// Whether the dock shows: something runs, a goal stands or messages
    /// are queued.
    pub fn dock_visible(&self) -> bool {
        !self.dock_items().is_empty()
            || self.status.goal.is_some()
            || !self.queued_preview.is_empty()
            || self.tasks.open()
    }

    /// The monitor's selected item, as an index into `work`.
    pub fn monitor_index(&self) -> Option<usize> {
        let monitor = self.monitor.as_ref()?;
        if self.work.is_empty() {
            return None;
        }
        Some(
            monitor
                .selected
                .as_ref()
                .and_then(|id| self.work.iter().position(|w| &w.id == id))
                .unwrap_or(0),
        )
    }

    /// Open the work monitor (the draft stays as it is).
    pub fn open_monitor(&mut self) {
        // Start on the first running item.
        let selected = self
            .work
            .iter()
            .find(|w| w.state == WorkState::Running)
            .or(self.work.first())
            .map(|w| w.id.clone());
        self.monitor = Some(Monitor {
            selected,
            ..Monitor::default()
        });
        self.selected_tool = None;
    }

    /// Keys while the monitor is open.
    fn on_monitor_key(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let index = self.monitor_index();
        let item = index.and_then(|i| self.work.get(i)).cloned();
        let Some(monitor) = self.monitor.as_mut() else {
            return Action::None;
        };
        // Typing a steer for the selected helper.
        if let Some(text) = monitor.steer.as_mut() {
            match key.code {
                KeyCode::Esc => {
                    monitor.steer = None;
                    monitor.note = Some("not sent".into());
                }
                KeyCode::Char('c') if ctrl => monitor.steer = None,
                KeyCode::Enter => {
                    let text = std::mem::take(text).trim().to_string();
                    monitor.steer = None;
                    if let Some(item) = item
                        && !text.is_empty()
                    {
                        monitor.note = Some(format!("sent to {}", item.id));
                        return Action::SteerWork { id: item.id, text };
                    }
                }
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Char('u') if ctrl => text.clear(),
                KeyCode::Char(c) if !ctrl && !alt => text.push(c),
                _ => {}
            }
            return Action::None;
        }
        // `x` asked: `y` stops, anything else keeps it running.
        if monitor.confirm_stop {
            monitor.confirm_stop = false;
            if let (KeyCode::Char('y') | KeyCode::Char('Y'), Some(item)) = (key.code, item) {
                monitor.note = Some(format!("stopping {}", item.id));
                return Action::StopWork(item.id);
            }
            monitor.note = Some("not stopped".into());
            return Action::None;
        }
        monitor.note = None;
        let count = self.work.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                if monitor.log_open {
                    monitor.log_open = false;
                    monitor.scroll = 0;
                } else {
                    self.monitor = None;
                }
            }
            KeyCode::Char('t') | KeyCode::Char('c') if ctrl => self.monitor = None,
            KeyCode::F(6) => self.monitor = None,
            KeyCode::Up | KeyCode::Char('k') if count > 0 => {
                let at = index.unwrap_or(0).saturating_sub(1);
                monitor.selected = Some(self.work[at].id.clone());
                monitor.scroll = 0;
            }
            KeyCode::Down | KeyCode::Char('j') if count > 0 => {
                let at = (index.unwrap_or(0) + 1).min(count - 1);
                monitor.selected = Some(self.work[at].id.clone());
                monitor.scroll = 0;
            }
            KeyCode::Enter | KeyCode::Char('o') if item.is_some() => {
                monitor.log_open = !monitor.log_open;
                monitor.scroll = 0;
            }
            KeyCode::PageUp => monitor.scroll += 10,
            KeyCode::PageDown => monitor.scroll = monitor.scroll.saturating_sub(10),
            KeyCode::Char('s') => match item {
                Some(item) if item.kind == WorkKind::Process => {
                    monitor.note = Some(
                        "a process cannot be steered (the model can send it input with \
                         process_manage)"
                            .into(),
                    )
                }
                Some(item) if item.state == WorkState::Running => {
                    monitor.steer = Some(String::new())
                }
                Some(item) => monitor.note = Some(format!("{} is not running", item.id)),
                None => monitor.note = Some("nothing to steer".into()),
            },
            KeyCode::Char('x') => match item {
                Some(item) if item.state == WorkState::Running => monitor.confirm_stop = true,
                Some(item) => monitor.note = Some(format!("{} is not running", item.id)),
                None => monitor.note = Some("nothing to stop".into()),
            },
            _ => {}
        }
        Action::None
    }

    // ---- the palette ----

    pub fn suggestions(&self) -> Vec<Suggestion> {
        if self.approval.is_some()
            || self.clarify.is_some()
            || self.secret.is_some()
            || self.picker.is_some()
            || self.monitor.is_some()
            || self.transcript.is_some()
        {
            return Vec::new();
        }
        self.completer.suggest(&self.editor.text())
    }

    /// Whether the prompt is empty and free to type in: no turn running, no
    /// box, picker or other view open.
    pub fn prompt_is_free(&self) -> bool {
        !(self.status.busy
            || !self.editor.is_empty()
            || self.search.is_some()
            || self.editing_from.is_some()
            || self.modal_open()
            || self.picker.is_some()
            || self.monitor.is_some()
            || self.transcript.is_some())
    }

    /// The last `n` messages of the user with the reply each ended in, as
    /// shown, oldest first. Empty unless a reply came last.
    pub fn last_exchanges(&self, n: usize) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let mut reply: Option<&String> = None;
        for entry in self.entries.iter().rev() {
            match entry {
                Entry::Assistant(text) => {
                    reply.get_or_insert(text);
                }
                Entry::User(text) => {
                    match reply.take() {
                        Some(reply) => out.push((text.clone(), reply.clone())),
                        // Unanswered: a message sent into a running turn.
                        None if out.is_empty() => return Vec::new(),
                        None => {}
                    }
                    if out.len() == n {
                        break;
                    }
                }
                Entry::Error(_) if out.is_empty() && reply.is_none() => return Vec::new(),
                _ => {}
            }
        }
        out.reverse();
        out
    }

    /// The message a model proposes to send after `reply`. Shown only while
    /// that is the last reply (see [`App::suggested_answer`]). `None`: it
    /// sees no clear one, and the empty prompt offers nothing, no "yes"
    /// either (the reply may ask for a name or a date).
    pub fn propose_next(&mut self, reply: &str, text: Option<&str>) {
        let text = text.map(|t| sanitize(t).replace('\n', " "));
        self.proposed = Some((reply.to_string(), text));
    }

    /// What → or Tab fills in on the empty prompt, which shows it: the
    /// message proposed after Oscar's last reply, else "yes" when that
    /// reply ends in a question. Nothing once something came after the
    /// reply, while a turn runs or a question box is open.
    pub fn suggested_answer(&self) -> Option<&str> {
        if !self.prompt_is_free() {
            return None;
        }
        for entry in self.entries.iter().rev() {
            match entry {
                Entry::Assistant(reply) => {
                    return match &self.proposed {
                        Some((to, text)) if to == reply => text.as_deref(),
                        _ => asks(reply).then_some("yes"),
                    };
                }
                Entry::User(_) | Entry::Aside { .. } | Entry::Error(_) => return None,
                _ => {}
            }
        }
        None
    }

    fn apply_suggestion(&mut self) -> bool {
        let suggestions = self.suggestions();
        if suggestions.is_empty() {
            return false;
        }
        let pick = &suggestions[self.selected.min(suggestions.len() - 1)];
        self.editor.set(&pick.replacement);
        self.selected = 0;
        true
    }

    // ---- input ----

    /// Scroll the transcript up (positive) or down (negative) by `lines`,
    /// never past the top or below the newest line.
    pub fn scroll_by(&mut self, lines: isize) {
        let limit = self.scroll_limit.get();
        self.scroll = if lines >= 0 {
            (self.scroll + lines as usize).min(limit)
        } else {
            self.scroll.saturating_sub(lines.unsigned_abs())
        };
    }

    /// Open the approval box for `view`, at the top of its command.
    pub fn ask(&mut self, view: ApprovalView) {
        self.approval = Some(view);
        self.approval_note = None;
        self.modal_top();
    }

    /// Open the question box for `questions`, at the top of the first.
    pub fn ask_questions(&mut self, questions: Vec<ClarifyQuestion>) {
        self.clarify = Some(ClarifyView::new(questions));
        self.modal_top();
    }

    /// Open the secret prompt for `view`, at the top of its help text.
    pub fn ask_secret(&mut self, view: SecretView) {
        self.secret = Some(view);
        self.modal_top();
    }

    /// The open question box at the top of what it asks.
    fn modal_top(&mut self) {
        self.modal_scroll = 0;
        self.modal_scroll_limit.set(0);
    }

    /// Whether a question box is open (an approval, a question, a secret
    /// prompt).
    fn modal_open(&self) -> bool {
        self.approval.is_some() || self.clarify.is_some() || self.secret.is_some()
    }

    /// Scroll the open question box down (positive) or up (negative) by
    /// `rows`, within what it asks as last drawn.
    fn scroll_modal(&mut self, rows: isize) {
        let limit = self.modal_scroll_limit.get();
        let now = self.modal_scroll.min(limit);
        self.modal_scroll = if rows >= 0 {
            (now + rows as usize).min(limit)
        } else {
            now.saturating_sub(rows.unsigned_abs())
        };
    }

    /// The keys that scroll what a question box asks when it is taller than
    /// the box: ↑↓, PgUp/PgDn (the rows the box shows, less one, so a row
    /// stays in view), Home and End. Whether `code` was one.
    fn modal_scroll_key(&mut self, code: KeyCode) -> bool {
        let page = self.modal_rows.get().saturating_sub(1).max(1) as isize;
        match code {
            KeyCode::Up => self.scroll_modal(-1),
            KeyCode::Down => self.scroll_modal(1),
            KeyCode::PageUp => self.scroll_modal(-page),
            KeyCode::PageDown => self.scroll_modal(page),
            KeyCode::Home => self.modal_scroll = 0,
            KeyCode::End => self.modal_scroll = self.modal_scroll_limit.get(),
            _ => return false,
        }
        true
    }

    pub fn on_event(&mut self, event: Event) -> Action {
        // A paste takes the mouse selection away, as a key does.
        if matches!(event, Event::Paste(_)) {
            self.selection.set(None);
        }
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.on_key(key),
            // Over a question box whose command, question or help text is
            // taller than the box, the wheel scrolls that (else the
            // transcript, as below).
            Event::Mouse(mouse) if self.modal_open() && self.modal_scroll_limit.get() > 0 => {
                match mouse.kind {
                    MouseEventKind::ScrollUp => self.scroll_modal(-(WHEEL_LINES as isize)),
                    MouseEventKind::ScrollDown => self.scroll_modal(WHEEL_LINES as isize),
                    _ => {}
                }
                Action::None
            }
            // The mouse wheel (or a touchpad) scrolls the transcript, and
            // the left button selects text in it (see `on_mouse`).
            // In the work monitor it scrolls the open log instead.
            Event::Mouse(mouse) if self.monitor.is_some() => {
                if let Some(monitor) = self.monitor.as_mut() {
                    match mouse.kind {
                        MouseEventKind::ScrollUp => monitor.scroll += WHEEL_LINES,
                        MouseEventKind::ScrollDown => {
                            monitor.scroll = monitor.scroll.saturating_sub(WHEEL_LINES)
                        }
                        _ => {}
                    }
                }
                Action::None
            }
            Event::Mouse(mouse) => self.on_mouse(mouse),
            // Another width lays the transcript out again: what was marked
            // is somewhere else.
            Event::Resize(..) => {
                self.selection.set(None);
                Action::None
            }
            // Terminals that report focus: notifications go out only while
            // the user looks elsewhere.
            Event::FocusGained => {
                self.focused = Some(true);
                Action::None
            }
            Event::FocusLost => {
                self.focused = Some(false);
                Action::None
            }
            // An instruction typed in the approval box takes a paste.
            Event::Paste(text) if self.approval.is_some() => {
                if let Some(note) = self.approval_note.as_mut() {
                    note.push_str(&sanitize(&text).replace('\n', " "));
                }
                Action::None
            }
            Event::Paste(_) if self.transcript.is_some() => Action::None,
            // A password manager's paste lands in the secret field.
            Event::Paste(mut text) if self.secret.is_some() => {
                if let Some(view) = self.secret.as_mut() {
                    text.chars()
                        .filter(|c| !c.is_control())
                        .for_each(|c| view.input.push(c));
                }
                zeroize::Zeroize::zeroize(&mut text);
                Action::None
            }
            Event::Paste(text) if self.picker.is_some() => {
                if let Some(view) = self.picker.as_mut() {
                    view.confirm_delete = false;
                    view.filter.push_str(&sanitize(&text).replace('\n', " "));
                    view.clamp();
                }
                Action::None
            }
            Event::Paste(text) if self.clarify.is_some() => {
                if let Some(view) = self.clarify.as_mut() {
                    view.input.push_str(&sanitize(&text).replace('\n', " "));
                }
                Action::None
            }
            // In the monitor a paste goes to the steer being typed, never
            // into the hidden draft.
            Event::Paste(text) if self.monitor.is_some() && self.approval.is_none() => {
                if let Some(steer) = self.monitor.as_mut().and_then(|m| m.steer.as_mut()) {
                    steer.push_str(&sanitize(&text).replace('\n', " "));
                }
                Action::None
            }
            Event::Paste(text) if self.search.is_some() && self.approval.is_none() => {
                if let Some(search) = self.search.as_mut() {
                    search.query.push_str(&sanitize(&text).replace('\n', " "));
                    search.skip = 0;
                }
                Action::None
            }
            Event::Paste(text) if self.approval.is_none() => {
                self.paste(&text);
                Action::None
            }
            _ => Action::None,
        }
    }

    // ---- the mouse ----

    /// The wheel scrolls; the left button, pressed, dragged and let go over
    /// the transcript, selects text and copies it (`copy_on_select`). A
    /// click without a drag only takes an earlier selection away; a double
    /// click picks a word, a triple click a line. A press with Shift is the
    /// terminal's (most keep Shift+drag for their own selection and never
    /// send it).
    fn on_mouse(&mut self, mouse: MouseEvent) -> Action {
        match mouse.kind {
            MouseEventKind::ScrollUp => self.scroll_by(WHEEL_LINES as isize),
            MouseEventKind::ScrollDown => self.scroll_by(-(WHEEL_LINES as isize)),
            MouseEventKind::Down(MouseButton::Left) => self.press(mouse),
            MouseEventKind::Drag(MouseButton::Left) => self.drag(mouse),
            MouseEventKind::Up(MouseButton::Left) => return self.release(mouse),
            _ => {}
        }
        Action::None
    }

    /// Something open that Esc closes or cancels.
    fn esc_waits(&self) -> bool {
        !self.selecting()
            || self.search.is_some()
            || self.selected_tool.is_some()
            || self.voice != VoiceState::Idle
    }

    /// Selecting is on, and nothing is drawn over the transcript.
    fn selecting(&self) -> bool {
        self.copy_on_select
            && self.approval.is_none()
            && self.clarify.is_none()
            && self.secret.is_none()
            && self.picker.is_none()
            && self.transcript.is_none()
            && self.monitor.is_none()
    }

    /// The transcript point under screen cell (`col`, `row`) as last drawn,
    /// the cell brought inside the transcript first; past the last line,
    /// the end of it.
    fn point_in(drawn: &Drawn, col: u16, row: u16) -> Point {
        let area = drawn.area;
        let col = col.saturating_sub(area.x).min(area.width.saturating_sub(1));
        let row = row
            .saturating_sub(area.y)
            .min(area.height.saturating_sub(1));
        let line = drawn.top + row as usize;
        let last = drawn.lines.len().saturating_sub(1);
        if line > last {
            Point {
                line: last,
                col: area.width.saturating_sub(1),
            }
        } else {
            Point { line, col }
        }
    }

    /// Line `line` of the transcript as drawn, in `buf` (one row).
    fn draw_line(drawn: &Drawn, line: usize, buf: &mut Buffer) {
        buf.reset();
        if let Some(text) = drawn.lines.get(line) {
            Paragraph::new(text.clone()).render(buf.area, buf);
        }
    }

    fn press(&mut self, mouse: MouseEvent) {
        self.selection.set(None);
        let drawn = self.drawn.borrow();
        let area = drawn.area;
        let inside = area.contains(ratatui::layout::Position {
            x: mouse.column,
            y: mouse.row,
        });
        if !self.selecting()
            || !inside
            || drawn.lines.is_empty()
            || mouse.modifiers.contains(KeyModifiers::SHIFT)
        {
            drop(drawn);
            self.last_press = None;
            return;
        }
        let at = Self::point_in(&drawn, mouse.column, mouse.row);
        let now = std::time::Instant::now();
        let count = match self.last_press {
            Some((when, col, row, n))
                if col == mouse.column
                    && row == mouse.row
                    && now.duration_since(when) <= MULTI_CLICK =>
            {
                n % 3 + 1
            }
            _ => 1,
        };
        // Under the "more lines below" note there is nothing to pick.
        let count = if drawn.note == Some(at.line) {
            1
        } else {
            count
        };
        let (anchor, head) = match count {
            2 => {
                let mut buf = Buffer::empty(Rect::new(0, 0, area.width, 1));
                Self::draw_line(&drawn, at.line, &mut buf);
                let (from, to) = crate::select::word_at(&buf, 0, at.col);
                (
                    Point {
                        line: at.line,
                        col: from,
                    },
                    Point {
                        line: at.line,
                        col: to,
                    },
                )
            }
            3 => (
                Point {
                    line: at.line,
                    col: 0,
                },
                Point {
                    line: at.line,
                    col: area.width.saturating_sub(1),
                },
            ),
            _ => (at, at),
        };
        let selection = Selection {
            anchor,
            head,
            dragging: true,
            moved: count > 1,
            lines: drawn.lines.len(),
            width: area.width,
        };
        drop(drawn);
        self.last_press = Some((now, mouse.column, mouse.row, count));
        self.selection.set(Some(selection));
    }

    fn drag(&mut self, mouse: MouseEvent) {
        let Some(mut selection) = self.selection.get().filter(|s| s.dragging) else {
            return;
        };
        let (head, scroll, lines) = {
            let drawn = self.drawn.borrow();
            if drawn.lines.is_empty() {
                return;
            }
            let area = drawn.area;
            let last = drawn.lines.len() - 1;
            let mut head = Self::point_in(&drawn, mouse.column, mouse.row);
            // Below the transcript it scrolls down a line at a time; on its
            // top row, dragging up, up a line.
            let scroll = if mouse.row >= area.bottom() && self.scroll > 0 {
                head.line = (drawn.top + area.height as usize).min(last);
                -1
            } else if mouse.row <= area.y && drawn.top > 0 && selection.anchor.line > drawn.top {
                head.line = drawn.top - 1;
                1
            } else {
                0
            };
            (head, scroll, drawn.lines.len())
        };
        if scroll != 0 {
            self.scroll_by(scroll);
        }
        // A drag is no click: the next press starts counting again.
        if head != selection.anchor {
            self.last_press = None;
        }
        selection.head = head;
        selection.moved |= head != selection.anchor;
        selection.lines = lines;
        self.selection.set(Some(selection));
    }

    fn release(&mut self, mouse: MouseEvent) -> Action {
        let Some(mut selection) = self.selection.get().filter(|s| s.dragging) else {
            return Action::None;
        };
        selection.dragging = false;
        {
            let drawn = self.drawn.borrow();
            // Let go somewhere else than pressed: there is the end (a
            // double or triple click keeps the word or line it picked).
            let pressed = self.last_press.map(|(_, col, row, _)| (col, row));
            if !drawn.lines.is_empty() && pressed != Some((mouse.column, mouse.row)) {
                let head = Self::point_in(&drawn, mouse.column, mouse.row);
                selection.moved |= head != selection.anchor;
                selection.head = head;
            }
            selection.lines = drawn.lines.len();
        }
        if !selection.moved {
            // A click: nothing is selected.
            self.selection.set(None);
            return Action::None;
        }
        self.selection.set(Some(selection));
        match self.selection_text() {
            Some(text) => Action::Copy(text),
            None => {
                self.selection.set(None);
                Action::None
            }
        }
    }

    /// The text of the selection as drawn (see [`crate::select`]): the
    /// layout's padding, borders and wrap breaks taken out; `None` when it
    /// covers no text.
    pub fn selection_text(&self) -> Option<String> {
        let selection = self.selection.get()?;
        let drawn = self.drawn.borrow();
        let last = drawn.lines.len().checked_sub(1)?;
        let (from, to) = selection.span();
        if from.line > last {
            return None;
        }
        let width = drawn.area.width.max(1);
        let mut buf = Buffer::empty(Rect::new(0, 0, width, 1));
        let mut pieces = Vec::new();
        let last_line = to.line.min(last);
        for line in from.line..=last_line {
            let mut info = drawn.rows.get(line).copied().unwrap_or_default();
            // Ending on the "more lines below" note: the line under it is
            // not on the screen. (A selection that goes on past it, made
            // scrolling, takes it.)
            info.chrome |= drawn.note == Some(line) && line == last_line;
            let piece = match selection.columns(line, width) {
                Some((first_col, last_col)) if !info.chrome => {
                    Self::draw_line(&drawn, line, &mut buf);
                    crate::select::row_piece(&buf, 0, &info, first_col, last_col + 1)
                }
                _ => None,
            };
            pieces.push((piece, info));
        }
        let text = crate::select::join(pieces);
        (!text.is_empty()).then_some(text)
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        // A key takes the mouse selection away. Esc does only that, unless
        // something open waits for it.
        if self.selection.take().is_some() && key.code == KeyCode::Esc && !self.esc_waits() {
            return Action::None;
        }

        // An open approval takes every key: o (or y) allows once, s for the
        // session, a always, d (or n, Esc) denies, and i denies with an
        // instruction typed for Oscar. Nothing else can happen until it is
        // answered. ↑↓, PgUp/PgDn, Home and End scroll a command taller
        // than the box, while choosing or typing.
        if self.approval.is_some() {
            if self.modal_scroll_key(key.code) {
                return Action::None;
            }
            if let Some(note) = self.approval_note.as_mut() {
                return match key.code {
                    // Back to the choices; the box stays open.
                    KeyCode::Esc => {
                        self.approval_note = None;
                        Action::None
                    }
                    KeyCode::Char('c') if ctrl => {
                        self.approval_note = None;
                        self.approval = None;
                        Action::Approve(false)
                    }
                    KeyCode::Enter => {
                        let text = std::mem::take(note).trim().to_string();
                        self.approval_note = None;
                        self.approval = None;
                        if text.is_empty() {
                            Action::Approve(false)
                        } else {
                            Action::DenyWithInstruction(text)
                        }
                    }
                    KeyCode::Backspace => {
                        note.pop();
                        Action::None
                    }
                    KeyCode::Char('u') if ctrl => {
                        note.clear();
                        Action::None
                    }
                    KeyCode::Char(c) if !ctrl && !alt => {
                        note.push(c);
                        Action::None
                    }
                    _ => Action::None,
                };
            }
            return match key.code {
                KeyCode::Char('y' | 'Y' | 'o' | 'O') if !ctrl && !alt => {
                    self.approval = None;
                    Action::Approve(true)
                }
                KeyCode::Char('i' | 'I') if !ctrl && !alt => {
                    self.approval_note = Some(String::new());
                    Action::None
                }
                KeyCode::Char('d' | 'D') if !ctrl && !alt => {
                    self.approval = None;
                    Action::Approve(false)
                }
                KeyCode::Char('s') | KeyCode::Char('S')
                    if self
                        .approval
                        .as_ref()
                        .is_some_and(|a| a.session_scope.is_some()) =>
                {
                    self.approval = None;
                    Action::ApproveSession
                }
                KeyCode::Char('a') | KeyCode::Char('A')
                    if self.approval.as_ref().is_some_and(|a| a.always.is_some()) =>
                {
                    self.approval = None;
                    Action::ApproveAlways
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    self.approval = None;
                    Action::Approve(false)
                }
                KeyCode::Char('c') if ctrl => {
                    self.approval = None;
                    Action::Approve(false)
                }
                _ => Action::None,
            };
        }

        // A secret prompt takes every key: typing fills the current field,
        // Enter moves to the next (and submits after the last), Esc cancels;
        // ↑↓, PgUp/PgDn, Home and End scroll help text taller than the box.
        if self.secret.is_some() && self.modal_scroll_key(key.code) {
            return Action::None;
        }
        if let Some(view) = self.secret.as_mut() {
            return match key.code {
                KeyCode::Esc => {
                    self.secret = None;
                    Action::SecretCancelled
                }
                KeyCode::Char('c') if ctrl => {
                    self.secret = None;
                    Action::SecretCancelled
                }
                KeyCode::Enter => {
                    let value = std::mem::take(&mut view.input);
                    view.values.push(value);
                    view.index += 1;
                    if view.index >= view.fields.len() {
                        let values = std::mem::take(&mut view.values);
                        self.secret = None;
                        Action::SecretSubmitted(values)
                    } else {
                        Action::None
                    }
                }
                KeyCode::Backspace => {
                    view.input.pop();
                    Action::None
                }
                KeyCode::Char('u') if ctrl => {
                    view.input.clear();
                    Action::None
                }
                KeyCode::Char(c) if !ctrl && !alt => {
                    view.input.push(c);
                    Action::None
                }
                _ => Action::None,
            };
        }

        // Open questions take every key: a digit picks a choice (toggles
        // with multi-select), typing writes your own answer, Enter moves on
        // (empty = skip), Esc dismisses them all; ↑↓, PgUp/PgDn, Home and
        // End scroll a question taller than the box.
        if self.clarify.is_some() && self.modal_scroll_key(key.code) {
            return Action::None;
        }
        if let Some(view) = self.clarify.as_mut() {
            return match key.code {
                KeyCode::Esc => {
                    self.clarify = None;
                    Action::ClarifyCancelled
                }
                KeyCode::Char('c') if ctrl => {
                    self.clarify = None;
                    Action::ClarifyCancelled
                }
                KeyCode::Enter => {
                    if view.next() {
                        let answers = std::mem::take(&mut view.answers);
                        self.clarify = None;
                        Action::Clarified(answers)
                    } else {
                        // The next question, from its top.
                        self.modal_top();
                        Action::None
                    }
                }
                KeyCode::Backspace => {
                    view.input.pop();
                    Action::None
                }
                KeyCode::Char(c) if view.input.is_empty() && c.is_ascii_digit() => {
                    let n = c.to_digit(10).unwrap_or(0) as usize;
                    let multi = view.current().is_some_and(|q| q.multi_select);
                    if n >= 1 && n <= view.picked.len() {
                        if multi {
                            view.picked[n - 1] = !view.picked[n - 1];
                        } else {
                            view.picked = vec![false; view.picked.len()];
                            view.picked[n - 1] = true;
                        }
                    } else {
                        view.input.push(c);
                    }
                    Action::None
                }
                KeyCode::Char(c) if !ctrl && !alt => {
                    view.input.push(c);
                    Action::None
                }
                _ => Action::None,
            };
        }

        // The picker takes every key: arrows move, typing filters, Enter
        // picks, Esc closes.
        if let Some(view) = self.picker.as_mut() {
            view.refused.clear();
            // Ctrl+D on a deletable item shows a Y/N question; only a fresh
            // Y press deletes. Holding Ctrl+D (Repeat), or pressing it again,
            // never confirms.
            if ctrl
                && matches!(key.code, KeyCode::Char('d') | KeyCode::Char('D'))
                && view.allow_delete
            {
                if key.kind != KeyEventKind::Press {
                    return Action::None;
                }
                view.confirm_delete = !view.confirm_delete;
                return Action::None;
            }
            if view.confirm_delete {
                if key.kind == KeyEventKind::Repeat {
                    return Action::None;
                }
                if key.kind == KeyEventKind::Press
                    && !ctrl
                    && !alt
                    && matches!(key.code, KeyCode::Char('y') | KeyCode::Char('Y'))
                {
                    let chosen = view.visible().get(view.selected).map(|i| i.id.clone());
                    view.confirm_delete = false;
                    return match chosen {
                        Some(id) => Action::DeletePicked {
                            purpose: view.purpose.clone(),
                            id,
                        },
                        None => Action::None,
                    };
                }
                // N, Esc or any other key cancels the question.
                view.confirm_delete = false;
                if matches!(key.code, KeyCode::Char('n') | KeyCode::Char('N')) && !ctrl && !alt {
                    return Action::None;
                }
            }
            return match key.code {
                KeyCode::Esc => {
                    self.picker = None;
                    Action::None
                }
                KeyCode::Char('c') if ctrl => {
                    self.picker = None;
                    Action::None
                }
                KeyCode::Enter => {
                    let chosen = view.visible().get(view.selected).map(|i| i.id.clone());
                    match chosen {
                        Some(id) => {
                            let purpose = view.purpose.clone();
                            self.picker = None;
                            if purpose == PALETTE_PURPOSE {
                                return self.pick_command(&id);
                            }
                            Action::Picked { purpose, id }
                        }
                        None => Action::None,
                    }
                }
                KeyCode::Up => {
                    view.selected = view.selected.saturating_sub(1);
                    Action::None
                }
                KeyCode::Down => {
                    view.selected += 1;
                    view.clamp();
                    Action::None
                }
                KeyCode::PageUp => {
                    view.selected = view.selected.saturating_sub(10);
                    Action::None
                }
                KeyCode::PageDown => {
                    view.selected += 10;
                    view.clamp();
                    Action::None
                }
                KeyCode::Home => {
                    view.selected = 0;
                    Action::None
                }
                KeyCode::End => {
                    view.selected = usize::MAX;
                    view.clamp();
                    Action::None
                }
                KeyCode::Backspace => {
                    view.filter.pop();
                    view.selected = 0;
                    Action::None
                }
                KeyCode::Char('u') if ctrl => {
                    view.filter.clear();
                    view.selected = 0;
                    Action::None
                }
                KeyCode::Char(c) if !ctrl && !alt => {
                    view.filter.push(c);
                    view.selected = 0;
                    Action::None
                }
                _ => Action::None,
            };
        }

        // The transcript browser takes every key; nothing changes until a
        // message is picked.
        if self.transcript.is_some() {
            return self.on_transcript_key(key);
        }

        // The work monitor takes every key; the draft waits underneath.
        if self.monitor.is_some() {
            return self.on_monitor_key(key);
        }

        // Ctrl+R's reverse search takes the keys while it is open.
        if self.search.is_some() {
            return self.on_search_key(key);
        }

        if !(ctrl && key.code == KeyCode::Char('c')) {
            self.quit_armed = false;
            self.last_stop = None;
        }
        if key.code != KeyCode::Esc {
            self.last_esc = None;
        }

        // Push-to-talk: Ctrl+B starts and stops recording; with a
        // transcript waiting in the input, it sends it. Esc drops a
        // recording (or a transcription in progress).
        if ctrl && key.code == KeyCode::Char('b') {
            return match self.voice {
                VoiceState::Recording(_) => Action::VoiceToggle,
                VoiceState::Transcribing => Action::None,
                VoiceState::Idle if self.voice_draft && !self.editor.text().trim().is_empty() => {
                    self.submit()
                }
                VoiceState::Idle => Action::VoiceToggle,
            };
        }
        if key.code == KeyCode::Esc && self.voice != VoiceState::Idle {
            self.voice = VoiceState::Idle;
            return Action::VoiceCancel;
        }

        // A picked tool card takes the arrows, Enter/`o` and Esc.
        if self.selected_tool.is_some()
            && !ctrl
            && let Some(action) = self.on_selection_key(key)
        {
            return action;
        }

        // Ctrl+X, then Ctrl+E: the draft in $EDITOR (another key after
        // Ctrl+X just does what it does).
        if std::mem::take(&mut self.ctrl_x) && ctrl && key.code == KeyCode::Char('e') {
            return self.open_editor();
        }
        if ctrl && key.code == KeyCode::Char('x') {
            self.ctrl_x = true;
            return Action::None;
        }

        // Vim mode: normal mode takes its keys (Ctrl keys work as always).
        if self.editor_mode == EditorMode::Vim && self.vim_normal {
            if ctrl && key.code == KeyCode::Char('r') {
                self.editor.redo();
                return Action::None;
            }
            if !ctrl && let Some(action) = self.on_vim_key(key) {
                return action;
            }
        }

        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Char('o') if ctrl => {
                self.toggle_tool_selection();
                Action::None
            }
            // The command palette: commands, skills and quick commands.
            KeyCode::Char('p') if ctrl => {
                self.open_palette();
                Action::None
            }
            KeyCode::Char('t') if ctrl => {
                self.open_monitor();
                Action::None
            }
            KeyCode::F(6) => {
                self.open_monitor();
                Action::None
            }
            // The dock folds with F7 or Alt+R (Ctrl+R searches the history).
            KeyCode::F(7) => {
                self.dock_compact = !self.dock_compact;
                Action::None
            }
            KeyCode::Char('r') if alt && !ctrl => {
                self.dock_compact = !self.dock_compact;
                Action::None
            }
            KeyCode::Char('r') if ctrl => {
                self.search = Some(HistorySearch::default());
                self.selected = 0;
                Action::None
            }
            KeyCode::Char('c') if ctrl => {
                // A draft is cleared first, busy or not; then Ctrl-C stops
                // the turn (a second press within two seconds leaves), and
                // on an idle empty prompt arms quitting.
                if !self.editor.is_empty() {
                    self.editor.clear();
                    self.pastes.clear();
                    self.selected = 0;
                    self.voice_draft = false;
                    if self.editing_from.take().is_some() {
                        self.notice("Edit dropped: the session is as it was.");
                    }
                    return Action::None;
                }
                let now = std::time::Instant::now();
                if self
                    .last_stop
                    .is_some_and(|first| now.duration_since(first) <= DOUBLE_STOP)
                {
                    self.last_stop = None;
                    return Action::ForceQuit;
                }
                if self.status.busy {
                    self.last_stop = Some(now);
                    return Action::Cancel;
                }
                if self.shell_running {
                    return Action::Cancel;
                }
                if self.quit_armed {
                    return Action::Quit;
                }
                self.quit_armed = true;
                self.notice("Press Ctrl-C again to leave (or Ctrl-D, or /exit).");
                Action::None
            }
            // Ctrl+D: leave on an empty prompt; with text, delete the
            // character under the cursor.
            KeyCode::Char('d') if ctrl && !alt => {
                if self.editor.is_empty() {
                    return Action::Quit;
                }
                self.editor.delete();
                self.selected = 0;
                Action::None
            }
            KeyCode::Char('u') if ctrl => {
                self.editor.kill_to_start();
                self.selected = 0;
                Action::None
            }
            KeyCode::Char('k') if ctrl => {
                self.editor.kill_to_end();
                self.selected = 0;
                Action::None
            }
            KeyCode::Char('w') if ctrl => {
                self.editor.kill_word();
                self.selected = 0;
                Action::None
            }
            KeyCode::Char('y') if ctrl => {
                self.editor.yank();
                self.selected = 0;
                Action::None
            }
            KeyCode::Char('h') if ctrl => {
                self.editor.backspace();
                self.selected = 0;
                Action::None
            }
            KeyCode::Char('a') if ctrl => {
                self.editor.home();
                Action::None
            }
            KeyCode::Char('e') if ctrl => {
                self.editor.end();
                Action::None
            }
            KeyCode::Char('l') if ctrl => {
                self.clear();
                Action::None
            }
            // Ctrl+J: a new line (as Alt+Enter and, where the terminal
            // tells it apart, Shift+Enter).
            KeyCode::Char('j') if ctrl => {
                self.editor.insert('\n');
                Action::None
            }
            KeyCode::Char('g') if ctrl => self.open_editor(),
            KeyCode::Char('s') if ctrl => {
                self.stash_or_restore();
                Action::None
            }
            KeyCode::Char('z' | 'Z') if ctrl && shift => {
                self.editor.redo();
                Action::None
            }
            KeyCode::Char('z') if ctrl => Action::Suspend,
            KeyCode::Char('v' | 'V') if ctrl || alt => Action::PasteImage,
            KeyCode::Char(c) if ctrl && is_undo_key(c, shift) => {
                self.editor.undo();
                self.selected = 0;
                Action::None
            }
            KeyCode::Char(c) if alt && !ctrl && is_redo_key(c, shift) => {
                self.editor.redo();
                self.selected = 0;
                Action::None
            }
            KeyCode::Char('b') if alt && !ctrl => {
                self.editor.word_left();
                Action::None
            }
            KeyCode::Char('f') if alt && !ctrl => {
                self.editor.word_right();
                Action::None
            }
            KeyCode::Char('d') if alt && !ctrl => {
                self.editor.kill_word_forward();
                self.selected = 0;
                Action::None
            }
            KeyCode::Backspace if alt || ctrl => {
                self.editor.kill_word_back();
                self.selected = 0;
                Action::None
            }
            KeyCode::Left if ctrl || alt => {
                self.editor.word_left();
                Action::None
            }
            KeyCode::Right if ctrl || alt => {
                self.editor.word_right();
                Action::None
            }
            KeyCode::Enter if alt || shift || ctrl => {
                self.editor.insert('\n');
                Action::None
            }
            KeyCode::Enter => {
                // A backslash right before Enter (at the end of a line)
                // continues the message on a new line.
                if self.editor.before_cursor() == Some('\\') && self.editor.at_line_end() {
                    let at = self.editor.cursor();
                    self.editor.replace(at - 1, at, "\n");
                    return Action::None;
                }
                self.submit()
            }
            KeyCode::Tab => {
                // After a reply that asks something, Tab on the empty
                // prompt fills in the suggested answer.
                if let Some(answer) = self.suggested_answer().map(str::to_string) {
                    self.editor.set(&answer);
                    return Action::None;
                }
                // A collapsed paste at the cursor opens up in place.
                if self.expand_paste_at_cursor() {
                    return Action::None;
                }
                // While a turn runs, Tab queues the draft for after it
                // (unless a command is being completed).
                if self.status.busy && self.suggestions().is_empty() && !self.editor.is_empty() {
                    let text = self.editor.text();
                    if !text.trim().is_empty()
                        && !text.trim_start().starts_with('/')
                        && !text.starts_with('!')
                    {
                        return self.take_draft(Action::Queue);
                    }
                }
                self.apply_suggestion();
                Action::None
            }
            KeyCode::BackTab => {
                let n = self.suggestions().len();
                if n > 0 {
                    self.selected = (self.selected + n - 1) % n;
                }
                Action::None
            }
            KeyCode::Up => {
                let n = self.suggestions().len();
                if n > 0 {
                    self.selected = (self.selected + n - 1) % n;
                } else if !self.editor.up() {
                    self.history_back();
                }
                Action::None
            }
            KeyCode::Down => {
                let n = self.suggestions().len();
                if n > 0 {
                    self.selected = (self.selected + 1) % n;
                } else if !self.editor.down() {
                    self.history_forward();
                }
                Action::None
            }
            KeyCode::Esc => {
                // Vim mode: Esc leaves insert mode.
                if self.editor_mode == EditorMode::Vim && !self.vim_normal {
                    self.vim_normal = true;
                    self.vim_pending = None;
                    if self.editor.cursor() > self.editor.line_start(self.editor.cursor()) {
                        self.editor.left();
                    }
                    return Action::None;
                }
                self.selected = 0;
                if !self.suggestions().is_empty() {
                    self.editor.clear();
                    self.last_esc = None;
                    return Action::None;
                }
                // Editing an earlier message: Esc, Esc drops the edit (the
                // session is as it was).
                if self.editing_from.is_some() {
                    let now = std::time::Instant::now();
                    if self
                        .last_esc
                        .is_some_and(|first| now.duration_since(first) <= DOUBLE_ESC)
                    {
                        self.last_esc = None;
                        self.editing_from = None;
                        self.editor.clear();
                        self.pastes.clear();
                        self.notice("Edit dropped: the session is as it was.");
                    } else {
                        self.last_esc = Some(now);
                    }
                    return Action::None;
                }
                // Esc, Esc on an empty prompt while idle: go back to an
                // earlier message (the CLI opens the transcript browser).
                if self.editor.is_empty() && !self.status.busy {
                    let now = std::time::Instant::now();
                    if self
                        .last_esc
                        .is_some_and(|first| now.duration_since(first) <= DOUBLE_ESC)
                    {
                        self.last_esc = None;
                        return Action::RewindEdit;
                    }
                    self.last_esc = Some(now);
                }
                Action::None
            }
            KeyCode::PageUp => {
                self.scroll_by(PAGE_LINES as isize);
                Action::None
            }
            KeyCode::PageDown => {
                self.scroll_by(-(PAGE_LINES as isize));
                Action::None
            }
            KeyCode::Left => {
                self.editor.left();
                Action::None
            }
            KeyCode::Right => {
                // After a reply that asks something, → on the empty prompt
                // fills in the suggested answer (as Tab does).
                match self.suggested_answer().map(str::to_string) {
                    Some(answer) => self.editor.set(&answer),
                    None => self.editor.right(),
                }
                Action::None
            }
            KeyCode::Home => {
                self.editor.home();
                Action::None
            }
            KeyCode::End => {
                self.editor.end();
                Action::None
            }
            KeyCode::Backspace => {
                self.editor.backspace();
                self.selected = 0;
                Action::None
            }
            KeyCode::Delete => {
                self.editor.delete();
                self.selected = 0;
                Action::None
            }
            KeyCode::Char(c) if !ctrl => {
                self.editor.insert(c);
                self.selected = 0;
                Action::None
            }
            _ => Action::None,
        }
    }

    /// Keys in vim's normal mode; `None` for a key it leaves to the usual
    /// handling (Enter, Esc, Tab, the page keys).
    fn on_vim_key(&mut self, key: KeyEvent) -> Option<Action> {
        // → fills in a suggested answer here too.
        if key.code == KeyCode::Right && self.suggested_answer().is_some() {
            return None;
        }
        let pending = self.vim_pending.take();
        let e = &mut self.editor;
        match key.code {
            KeyCode::Char('d') if pending == Some('d') => e.kill_line(),
            KeyCode::Char('d') => self.vim_pending = Some('d'),
            KeyCode::Char('h') | KeyCode::Left | KeyCode::Backspace => {
                if e.cursor() > e.line_start(e.cursor()) {
                    e.left();
                }
            }
            KeyCode::Char('l') | KeyCode::Right => {
                if !e.at_line_end() {
                    e.right();
                }
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if !e.down() {
                    self.history_forward();
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if !e.up() {
                    self.history_back();
                }
            }
            KeyCode::Char('w') => e.vim_word_next(),
            KeyCode::Char('b') => e.vim_word_back(),
            KeyCode::Char('e') => e.vim_word_end(),
            KeyCode::Char('0') | KeyCode::Home => e.line_home(),
            KeyCode::Char('$') | KeyCode::End => e.line_end_move(),
            KeyCode::Char('x') | KeyCode::Delete => e.delete(),
            KeyCode::Char('u') => {
                e.undo();
            }
            KeyCode::Char('i') => self.vim_normal = false,
            KeyCode::Char('a') => {
                if !e.at_line_end() {
                    e.right();
                }
                self.vim_normal = false;
            }
            KeyCode::Char('A') => {
                e.line_end_move();
                self.vim_normal = false;
            }
            KeyCode::Char('I') => {
                e.line_first_text();
                self.vim_normal = false;
            }
            KeyCode::Char('o') => {
                e.open_below();
                self.vim_normal = false;
            }
            // Other letters do nothing in normal mode (they never type).
            KeyCode::Char(_) => {}
            _ => return None,
        }
        self.selected = 0;
        Some(Action::None)
    }

    /// Keys while Ctrl+R's search is open: typing narrows it, Ctrl+R
    /// again goes to an older match, Enter takes the match into the
    /// prompt, Esc leaves the draft as it was.
    fn on_search_key(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let found = self.search_match().map(str::to_string);
        let Some(search) = self.search.as_mut() else {
            return Action::None;
        };
        match key.code {
            KeyCode::Esc => self.search = None,
            KeyCode::Char('c' | 'g') if ctrl => self.search = None,
            KeyCode::Char('r') if ctrl => {
                search.skip += 1;
                if self.search_match().is_none()
                    && let Some(search) = self.search.as_mut()
                {
                    // No older match: stay on this one.
                    search.skip -= 1;
                }
            }
            KeyCode::Up => {
                search.skip += 1;
                if self.search_match().is_none()
                    && let Some(search) = self.search.as_mut()
                {
                    search.skip -= 1;
                }
            }
            KeyCode::Char('s') if ctrl => search.skip = search.skip.saturating_sub(1),
            KeyCode::Down => search.skip = search.skip.saturating_sub(1),
            KeyCode::Backspace => {
                search.query.pop();
                search.skip = 0;
            }
            KeyCode::Char('u') if ctrl => {
                search.query.clear();
                search.skip = 0;
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                search.query.push(c);
                search.skip = 0;
            }
            // Enter (or a movement key) takes the match into the prompt,
            // to edit or send; nothing is sent yet.
            KeyCode::Enter
            | KeyCode::Tab
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Home
            | KeyCode::End => {
                self.search = None;
                if let Some(text) = found {
                    self.editor.set(&text);
                    self.history_pos = None;
                }
            }
            _ => {}
        }
        self.selected = 0;
        Action::None
    }

    /// Keys in the transcript browser: ↑/↓ (or ←/→, k/j, h/l) pick an older
    /// or newer message, Enter edits the picked one (sending the edit forks
    /// the session just before it), `f` forks there now, Esc or `q` closes.
    fn on_transcript_key(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let Some(view) = self.transcript.as_mut() else {
            return Action::None;
        };
        let last = view.prompts.len().saturating_sub(1);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.transcript = None,
            KeyCode::Char('c') if ctrl => self.transcript = None,
            KeyCode::Up | KeyCode::Left | KeyCode::Char('k') | KeyCode::Char('h') => {
                view.selected = view.selected.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Right | KeyCode::Char('j') | KeyCode::Char('l') => {
                view.selected = (view.selected + 1).min(last)
            }
            KeyCode::PageUp => view.selected = view.selected.saturating_sub(5),
            KeyCode::PageDown => view.selected = (view.selected + 5).min(last),
            KeyCode::Home => view.selected = 0,
            KeyCode::End => view.selected = last,
            KeyCode::Enter => {
                if let Some(picked) = view.prompts.get(view.selected).cloned() {
                    self.transcript = None;
                    self.editor.set(&picked.text);
                    self.pastes.clear();
                    self.editing_from = Some(picked.id.clone());
                    self.selected = 0;
                    return Action::EditFrom {
                        id: picked.id,
                        text: picked.text,
                    };
                }
            }
            KeyCode::Char('f') if !ctrl => {
                if let Some(picked) = view.prompts.get(view.selected).cloned() {
                    self.transcript = None;
                    return Action::ForkFrom {
                        id: picked.id,
                        text: picked.text,
                    };
                }
            }
            _ => {}
        }
        Action::None
    }

    /// A command chosen in the palette: into the input box, run at once when
    /// it takes nothing more.
    fn pick_command(&mut self, replacement: &str) -> Action {
        self.editor.set(replacement);
        self.pastes.clear();
        self.selected = 0;
        if replacement.ends_with(' ') {
            return Action::None;
        }
        self.submit()
    }

    /// The history entry Ctrl+R's search shows: newest first, every match
    /// of the query (any case), `skip` of them passed over.
    pub fn search_match(&self) -> Option<&str> {
        let search = self.search.as_ref()?;
        let query = search.query.to_lowercase();
        self.history
            .iter()
            .rev()
            .filter(|entry| entry.to_lowercase().contains(&query))
            .nth(search.skip)
            .map(String::as_str)
    }

    /// What the input box shows, and where its cursor is: the search's
    /// match while Ctrl+R is open, else the draft.
    pub fn input_shown(&self) -> (String, usize) {
        if self.search.is_some() {
            let text = self.search_match().unwrap_or_default().to_string();
            let end = text.chars().count();
            return (text, end);
        }
        (self.editor.text(), self.editor.cursor())
    }

    /// Ctrl+S: put the draft aside (empty prompt: bring the last one back).
    fn stash_or_restore(&mut self) {
        if !self.editor.text().trim().is_empty() {
            let text = self.editor.take();
            self.stash.push(text);
        } else if let Some(text) = self.stash.pop() {
            self.editor.set(&text);
        }
        self.selected = 0;
    }

    /// Ctrl+G or Ctrl+X Ctrl+E: hand the draft (pastes opened up) to the
    /// CLI for `$EDITOR`.
    fn open_editor(&mut self) -> Action {
        self.ctrl_x = false;
        Action::OpenEditor(self.expand_pastes(&self.editor.text()))
    }

    // ---- pastes ----

    /// A bracketed paste: short text goes in as it is; a long one (more
    /// than 20 lines or 2,000 characters) becomes a chip in the draft that
    /// opens up when sent (Tab on it opens it in place).
    fn paste(&mut self, text: &str) {
        let clean: String = text
            .chars()
            .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
            .collect();
        let lines = clean.lines().count();
        let chars = clean.chars().count();
        if lines > PASTE_LINES || chars > PASTE_CHARS {
            let base = if lines > 1 {
                format!("pasted {lines} lines")
            } else {
                format!("pasted {chars} chars")
            };
            let mut chip = format!("[{base}]");
            let mut n = 1;
            while self.pastes.iter().any(|p| p.chip == chip) {
                n += 1;
                chip = format!("[{base} #{n}]");
            }
            self.editor.insert_str(&chip);
            self.pastes.push(PastedText { chip, text: clean });
        } else {
            self.editor.insert_str(&clean);
        }
        self.selected = 0;
    }

    /// `text` with every paste chip in it replaced by what was pasted.
    pub fn expand_pastes(&self, text: &str) -> String {
        let mut out = text.to_string();
        for paste in &self.pastes {
            out = out.replacen(&paste.chip, &paste.text, 1);
        }
        out
    }

    /// Open up the paste chip the cursor is in or right after; false when
    /// there is none.
    fn expand_paste_at_cursor(&mut self) -> bool {
        let text = self.editor.text();
        let cursor = self.editor.cursor();
        let hit = self.pastes.iter().enumerate().find_map(|(index, paste)| {
            text.match_indices(&paste.chip).find_map(|(at, _)| {
                let start = text[..at].chars().count();
                let end = start + paste.chip.chars().count();
                (start <= cursor && cursor <= end).then_some((index, start, end))
            })
        });
        let Some((index, start, end)) = hit else {
            return false;
        };
        let paste = self.pastes.remove(index);
        self.editor.replace(start, end, &paste.text);
        true
    }

    /// Put `text` in the input box (from `$EDITOR`, a rewind), replacing
    /// the draft and its pastes.
    pub fn set_draft(&mut self, text: &str) {
        self.editor.set(text);
        self.pastes.clear();
        self.selected = 0;
    }

    // ---- sending and history ----

    fn submit(&mut self) -> Action {
        // `!command` runs a shell command yourself; `!!command` also hands
        // it and its output to Oscar with your next message. Never a turn.
        if self.editor.text().starts_with('!') {
            return self.take_draft(|text| {
                let (share, command) = match text.strip_prefix("!!") {
                    Some(rest) => (true, rest),
                    None => (false, &text[1..]),
                };
                Action::Shell {
                    command: command.trim().to_string(),
                    share,
                }
            });
        }
        let text = self.editor.text();
        // Enter while still typing a command name picks the highlighted
        // completion (and runs it when it takes no arguments). Once arguments
        // are being typed, Enter sends exactly what is there: Tab completes.
        let suggestions = self.suggestions();
        let naming_command = text.starts_with('/') && !text.contains(' ');
        if naming_command && !suggestions.is_empty() && command_without_args(&text).is_none() {
            let pick = suggestions[self.selected.min(suggestions.len() - 1)].clone();
            if pick.replacement.trim() != text.trim() {
                self.editor.set(&pick.replacement);
                self.selected = 0;
                if command_without_args(&pick.replacement).is_none() {
                    return Action::None;
                }
            }
        }
        let text = self.editor.text();
        if text.trim().is_empty() {
            return Action::None;
        }
        // While a turn runs a message never starts a second turn: it
        // redirects, queues or steers (commands still run).
        if self.status.busy && !text.trim_start().starts_with('/') {
            let mode = self.busy_mode;
            return self.take_draft(|t| match mode {
                BusyMode::Interrupt => Action::Redirect(t),
                BusyMode::Queue => Action::Queue(t),
                BusyMode::Steer => Action::Steer(t),
            });
        }
        self.take_draft(Action::Submit)
    }

    /// Empty the input (its pastes opened up) into `make`, and into the
    /// history.
    fn take_draft(&mut self, make: impl FnOnce(String) -> Action) -> Action {
        let raw = self.editor.take();
        let text = self.expand_pastes(&raw);
        self.pastes.clear();
        self.last_submit_voice = std::mem::take(&mut self.voice_draft);
        self.selected = 0;
        self.vim_normal = false;
        self.vim_pending = None;
        self.remember(&text);
        self.history_pos = None;
        make(text)
    }

    /// Add a sent line to the history (an earlier copy moves to the end).
    fn remember(&mut self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        self.history.retain(|h| h != text);
        self.history.push(text.to_string());
        self.history_added.push(text.to_string());
    }

    /// The input history to start with (oldest first), e.g. from
    /// `$OSCAR_HOME/history`.
    pub fn set_history(&mut self, entries: Vec<String>) {
        self.history = entries;
        self.history_pos = None;
    }

    /// The lines sent since the last call, for the CLI to save.
    pub fn take_history_added(&mut self) -> Vec<String> {
        std::mem::take(&mut self.history_added)
    }

    fn history_back(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let pos = match self.history_pos {
            None => {
                self.draft = self.editor.text();
                self.history.len() - 1
            }
            Some(0) => 0,
            Some(p) => p - 1,
        };
        self.history_pos = Some(pos);
        self.editor.set(&self.history[pos]);
    }

    fn history_forward(&mut self) {
        let Some(pos) = self.history_pos else { return };
        if pos + 1 < self.history.len() {
            self.history_pos = Some(pos + 1);
            self.editor.set(&self.history[pos + 1]);
        } else {
            self.history_pos = None;
            let draft = std::mem::take(&mut self.draft);
            self.editor.set(&draft);
        }
    }
}

/// Ctrl+_ undoes. Terminals send it as Ctrl+7 or Ctrl+/ (the same byte);
/// with the extended keyboard it may come as Ctrl+Shift+-.
fn is_undo_key(c: char, shift: bool) -> bool {
    matches!(c, '_' | '7' | '/') || (c == '-' && shift)
}

/// Alt+_ redoes (Ctrl+Shift+Z too, where the terminal tells it apart).
fn is_redo_key(c: char, shift: bool) -> bool {
    c == '_' || (c == '-' && shift)
}

/// Whether a reply asks the user something: it ends in a question mark,
/// past closing Markdown, brackets and quotes.
fn asks(reply: &str) -> bool {
    reply
        .trim_end_matches(|c: char| c.is_whitespace() || "*_`)]\"'”’»".contains(c))
        .ends_with(['?', '？'])
}
