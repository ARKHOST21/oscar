//! Oscar's full-screen terminal interface (ratatui + crossterm).
//!
//! A client of the same runtime as every other surface: it gets
//! no capability the line chat or the gateway lacks and cannot bypass the
//! approval gate. This crate holds only the UI — state, keys, rendering,
//! completion; `oscar-cli` wires it to the agent.

#![forbid(unsafe_code)]

pub mod app;
pub mod complete;
pub mod diff;
pub mod editor;
pub mod hyperlink;
pub mod image_view;
pub mod logo;
pub mod markdown;
pub mod pet;
pub mod pet_def;
pub mod select;
pub mod tasks;
pub mod theme;
pub mod view;

pub use app::{
    Action, App, ApprovalView, BusyMode, ClarifyQuestion, ClarifyView, DOCK_LINGER_SECS, DiffLine,
    Drawn, EditorMode, Entry, HistorySearch, Masked, Monitor, PALETTE_PURPOSE, PASTE_CHARS,
    PASTE_LINES, PastedText, PickerItem, PickerView, PromptEntry, SecretFieldView, SecretView,
    Status, Timestamps, Tone, ToolBody, ToolDetail, ToolState, TranscriptView, VoiceState,
    WorkItem, WorkKind, WorkState, sanitize,
};
pub use complete::{
    ALIASES, COMMANDS, Completer, PathSource, ProposalSource, Suggestion, closest, normalize,
};
pub use logo::{LOGO_WIDTH, LogoRun, TAGLINE, logo};
pub use pet::{Mood, Pet, PetMode};
pub use pet_def::PetDef;
pub use ratatui;
pub use select::{Point, RowInfo, Selection};
pub use tasks::{TaskItem, TaskList, TaskStatus};
pub use theme::{
    BRANDING_KEYS, Branding, Depth, Role, SKIN_KEYS, Theme, ThemeName, background_is_light,
    colorfgbg_is_light, register_skin, xterm256_of,
};
pub use view::{STATUS_FIELDS, render, short_count, transcript_text};
