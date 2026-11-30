//! A small pixel pet above the input box that shows what Oscar is doing:
//! idle (it blinks, wanders now and then), thinking (it paces), running a
//! tool (it walks back and forth), waiting for you (it stops, faces you and
//! says what it waits for), done (a hop), an error (it slumps) and asleep
//! after a while with nothing to do.
//!
//! What a pet looks like comes from a pet file (see [`crate::pet_def`]):
//! a dozen come with Oscar, and `pets/<name>.toml` in Oscar's home adds
//! your own. `pet = "off"` (the default), `"on"` or `"still"` (no walking,
//! no blinking: nothing redraws unless Oscar's state changes) in
//! config.toml, with `pet_kind` picking the pet; `/pet` switches for the
//! chat.

use crate::pet_def::PetDef;
use crate::theme::{Role, Theme};
use ratatui::text::{Line, Span};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The screen must be at least this tall for the lane to show.
pub const MIN_SCREEN_ROWS: u16 = 22;
/// How often an animated pet moves.
pub const FRAME: Duration = Duration::from_millis(250);
/// How long "done" or "error" shows after a turn ends.
const OUTCOME: Duration = Duration::from_secs(4);
/// Idle this long, and it falls asleep.
const SLEEP_AFTER: Duration = Duration::from_secs(180);

/// How the pet behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PetMode {
    #[default]
    Off,
    /// Animated: walks, blinks, hops.
    On,
    /// Shows the state, never moves on its own.
    Still,
}

impl PetMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "no" | "false" | "0" | "none" => Some(Self::Off),
            "on" | "yes" | "true" | "1" | "animated" => Some(Self::On),
            "still" | "static" | "calm" => Some(Self::Still),
            _ => None,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Still => "still",
        }
    }
}

/// What Oscar is doing, as the pet shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mood {
    Idle,
    Thinking,
    Running,
    Waiting,
    Done,
    Error,
    Sleeping,
}

impl Mood {
    pub fn word(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Thinking => "thinking",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Done => "done",
            Self::Error => "error",
            Self::Sleeping => "sleeping",
        }
    }
}

/// What the chat tells the pet each frame.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Signals {
    /// A turn is running.
    pub busy: bool,
    /// The tool running now, if one is.
    pub tool: Option<String>,
    /// What waits for the user (`approval`, `a question`, `a secret`).
    pub waiting: Option<String>,
    /// Background helpers at work.
    pub helpers: usize,
    /// The turn under way (or the last one) showed an error.
    pub failed: bool,
    /// The task list's progress and step (`☰ 4/9 Restic restore`).
    pub task: Option<String>,
}

/// The pet and where it is.
#[derive(Debug, Clone)]
pub struct Pet {
    pub mode: PetMode,
    /// Its name (`pet_kind`, `/pet <name>`).
    pub kind: String,
    /// What it looks like.
    pub def: Arc<PetDef>,
    mood: Mood,
    /// The turn's outcome shows until then.
    outcome_until: Option<Instant>,
    was_busy: bool,
    idle_since: Instant,
    /// Left edge, in cells, and the way it walks (+1 right, -1 left).
    x: i32,
    dir: i32,
    /// Frames advanced so far (animation phase).
    step: u64,
    last_step: Instant,
    /// The lane's width at the last draw (where it turns around).
    lane: std::cell::Cell<u16>,
    /// What it says beside itself, and in which style role.
    bubble: String,
    bubble_role: Option<Role>,
}

impl Pet {
    /// The pet called `kind` (the blob when there is none of that name).
    pub fn new(mode: PetMode, kind: &str) -> Self {
        let def = crate::pet_def::find(kind)
            .or_else(|| crate::pet_def::find("blob"))
            .or_else(|| crate::pet_def::all().into_iter().next())
            .expect("the built-in pets are there");
        Self::with_def(mode, def)
    }

    /// A pet that looks like `def` (one not saved yet: a preview).
    pub fn with_def(mode: PetMode, def: Arc<PetDef>) -> Self {
        let now = Instant::now();
        Self {
            mode,
            kind: def.name.clone(),
            def,
            mood: Mood::Idle,
            outcome_until: None,
            was_busy: false,
            idle_since: now,
            x: 2,
            dir: 1,
            step: 0,
            last_step: now,
            lane: std::cell::Cell::new(80),
            bubble: String::new(),
            bubble_role: None,
        }
    }

    pub fn mood(&self) -> Mood {
        self.mood
    }

    pub fn visible(&self) -> bool {
        self.mode != PetMode::Off
    }

    /// Whether the chat should wake up every [`FRAME`] to move it (an
    /// animated pet that is not asleep, in a terminal that has the focus).
    pub fn animating(&self, focused: Option<bool>) -> bool {
        self.mode == PetMode::On && focused != Some(false) && self.mood != Mood::Sleeping
    }

    /// Follow the chat's state; move on as many frames as have passed.
    pub fn update(&mut self, now: Instant, s: &Signals) {
        if !self.visible() {
            return;
        }
        if self.was_busy && !s.busy && s.waiting.is_none() {
            self.outcome_until = Some(now + OUTCOME);
            self.mood = if s.failed { Mood::Error } else { Mood::Done };
        }
        if s.busy || s.waiting.is_some() || s.helpers > 0 {
            self.idle_since = now;
        }
        self.was_busy = s.busy;
        let outcome = self
            .outcome_until
            .filter(|until| now < *until)
            .map(|_| self.mood)
            .filter(|m| matches!(m, Mood::Done | Mood::Error));
        let mood = if s.waiting.is_some() {
            Mood::Waiting
        } else if s.busy && s.tool.is_some() {
            Mood::Running
        } else if s.busy {
            Mood::Thinking
        } else if let Some(m) = outcome {
            m
        } else if s.helpers > 0 {
            Mood::Running
        } else if now.duration_since(self.idle_since) >= SLEEP_AFTER {
            Mood::Sleeping
        } else {
            Mood::Idle
        };
        if outcome.is_none() {
            self.outcome_until = None;
        }
        self.mood = mood;
        let (text, role) = bubble(mood, s);
        self.bubble = text;
        self.bubble_role = role;
        // Frames since the last look (at most a few: a chat that slept
        // does not run its pet across the screen at once).
        if self.mode == PetMode::On {
            let passed = now.duration_since(self.last_step).as_millis() / FRAME.as_millis();
            let passed = passed.min(8) as u64;
            if passed > 0 {
                self.last_step = now;
                for _ in 0..passed {
                    self.advance();
                }
            }
        }
    }

    /// One frame of movement.
    fn advance(&mut self) {
        self.step = self.step.wrapping_add(1);
        let lane = i32::from(self.lane.get());
        let room = (lane - self.def.width as i32 - 1).max(0);
        let walk = match self.mood {
            Mood::Running => true,
            // Pacing: every other frame.
            Mood::Thinking => self.step.is_multiple_of(2),
            // Now and then a short stroll.
            Mood::Idle => (self.step / 16) % 6 == 5,
            _ => false,
        };
        if walk && room > 0 {
            if self.x + self.dir < 0 || self.x + self.dir > room {
                self.dir = -self.dir;
            }
            self.x = (self.x + self.dir).clamp(0, room);
        }
        if self.x > room {
            self.x = room;
        }
    }

    /// The frame to show now (an index into [`crate::pet_def::FRAMES`]).
    fn frame(&self) -> usize {
        const STAND: usize = 0;
        const BLINK: usize = 1;
        const WALK_A: usize = 2;
        const WALK_B: usize = 3;
        const THINK: usize = 4;
        const WAIT: usize = 5;
        const DONE: usize = 6;
        const ERROR: usize = 7;
        const SLEEP: usize = 8;
        let still = self.mode == PetMode::Still;
        let phase = self.step;
        let walking = if phase.is_multiple_of(2) {
            WALK_A
        } else {
            WALK_B
        };
        match self.mood {
            Mood::Running if still => WALK_A,
            Mood::Running => walking,
            Mood::Thinking if !still && phase % 4 == 3 => STAND,
            Mood::Thinking => THINK,
            Mood::Waiting => WAIT,
            Mood::Done if !still && phase % 2 == 1 => STAND,
            Mood::Done => DONE,
            Mood::Error => ERROR,
            Mood::Sleeping => SLEEP,
            Mood::Idle if !still && phase.is_multiple_of(20) => BLINK,
            Mood::Idle if !still && (phase / 16) % 6 == 5 => walking,
            Mood::Idle => STAND,
        }
    }

    /// Rows of cells the lane takes (the pet's height).
    pub fn lane_rows(&self) -> u16 {
        self.def.cell_rows()
    }

    /// The lane: [`Pet::lane_rows`] lines `width` cells wide, the pet at
    /// its place and what it says beside it.
    pub fn lines(&self, theme: &Theme, width: u16) -> Vec<Line<'static>> {
        self.lane.set(width);
        let width = width as usize;
        let pet_width = self.def.width;
        let room = width.saturating_sub(pet_width + 1);
        let x = (self.x.max(0) as usize).min(room);
        let mirrored = self.dir < 0
            && matches!(self.mood, Mood::Running | Mood::Thinking | Mood::Idle)
            && self.mode == PetMode::On;
        let cells = self.def.cells(theme, self.frame(), mirrored);
        let middle = cells.len().saturating_sub(1) / 2;
        let mut lines = Vec::with_capacity(cells.len());
        for (cell_row, row) in cells.into_iter().enumerate() {
            let mut spans: Vec<Span<'static>> = vec![Span::raw(" ".repeat(x))];
            spans.extend(row);
            // It speaks on its middle row: right of it when there is room,
            // else left.
            if cell_row == middle && !self.bubble.is_empty() {
                let style = match self.bubble_role {
                    Some(Role::Warn) => theme.ask(),
                    Some(Role::Bad) => theme.bad(),
                    Some(Role::Ok) => theme.ok(),
                    _ => theme.muted(),
                };
                let text: String = self.bubble.chars().take(width.saturating_sub(4)).collect();
                let len = text.chars().count() + 1;
                if x + pet_width + len < width {
                    spans.push(Span::styled(format!(" {text}"), style));
                } else if x > len {
                    spans[0] = Span::raw(" ".repeat(x - len));
                    spans.insert(1, Span::styled(format!("{text} "), style));
                }
            }
            lines.push(Line::from(spans));
        }
        lines
    }
}

impl crate::app::App {
    /// What the pet should show now, from the chat's state.
    pub fn pet_signals(&self) -> Signals {
        use crate::app::{Entry, ToolState, WorkKind, WorkState};
        let waiting = if self.approval.is_some() {
            Some("your OK".to_string())
        } else if self.clarify.is_some() {
            Some("an answer".to_string())
        } else if self.secret.is_some() {
            Some("a secret".to_string())
        } else {
            None
        };
        let mut tool = None;
        let mut failed = false;
        for entry in self.entries.iter().rev() {
            match entry {
                Entry::User(_) => break,
                Entry::Error(_) => failed = true,
                Entry::Tool {
                    name,
                    state: ToolState::Running,
                    ..
                } if tool.is_none() => tool = Some(name.clone()),
                _ => {}
            }
        }
        let helpers = self
            .dock_items()
            .iter()
            .filter(|w| w.kind == WorkKind::Helper && w.state == WorkState::Running)
            .count();
        let task = self.tasks.current().filter(|_| self.tasks.open()).map(|t| {
            let (done, total) = self.tasks.progress();
            let text: String = t.content.split_whitespace().collect::<Vec<_>>().join(" ");
            let text: String = text.chars().take(48).collect();
            format!("☰ {done}/{total} {text}")
        });
        Signals {
            busy: self.status.busy,
            tool: tool.filter(|_| self.status.busy),
            waiting,
            helpers,
            failed,
            task,
        }
    }

    /// Move the pet on (called before each frame).
    pub fn tick_pet(&mut self, now: Instant) {
        if self.pet.is_none() {
            return;
        }
        let signals = self.pet_signals();
        if let Some(pet) = self.pet.as_mut() {
            pet.update(now, &signals);
        }
    }

    /// The chat should wake every [`FRAME`] for the pet.
    pub fn pet_animating(&self) -> bool {
        self.pet.as_ref().is_some_and(|p| p.animating(self.focused))
    }
}

/// The picker's purpose for choosing a pet (`/pet`).
pub const PICK_PURPOSE: &str = "pet";
/// The picker's purpose for a pet `/pet new` drew (save, again, drop).
pub const DRAFT_PURPOSE: &str = "pet-new";

/// What the `/pet` pickers show under their items: the pet highlighted
/// (or the new one) in every state, in at most `max_lines` lines (only its
/// first row of states when all do not fit, nothing when that does not
/// either). Nothing for other pickers.
pub fn picker_preview(
    app: &crate::app::App,
    view: &crate::app::PickerView,
    theme: &Theme,
    width: usize,
    max_lines: usize,
) -> Vec<Line<'static>> {
    let def = match view.purpose.as_str() {
        PICK_PURPOSE => {
            let visible = view.visible();
            visible
                .get(view.selected.min(visible.len().saturating_sub(1)))
                .and_then(|item| crate::pet_def::find(&item.id))
        }
        DRAFT_PURPOSE => app.pet_draft.clone(),
        _ => None,
    };
    let Some(def) = def else {
        return Vec::new();
    };
    let mut lines = vec![Line::from(Span::styled(
        if def.about.is_empty() {
            def.title.clone()
        } else {
            format!("{}: {}", def.title, def.about)
        },
        theme.muted(),
    ))];
    let states = def.preview(theme, width);
    let first_row = def.cell_rows() as usize + 1;
    if states.len() < max_lines {
        lines.extend(states);
    } else if first_row < max_lines {
        lines.extend(states.into_iter().take(first_row));
    } else {
        return Vec::new();
    }
    lines
}

/// What the pet says for a mood.
fn bubble(mood: Mood, s: &Signals) -> (String, Option<Role>) {
    let task = s
        .task
        .as_deref()
        .map(|t| format!(" · {t}"))
        .unwrap_or_default();
    match mood {
        Mood::Waiting => (
            format!("! waiting for {}", s.waiting.as_deref().unwrap_or("you")),
            Some(Role::Warn),
        ),
        Mood::Running if s.busy => (
            format!("running {}{task}", s.tool.as_deref().unwrap_or("a tool")),
            None,
        ),
        Mood::Running => (
            format!(
                "{} helper{} at work",
                s.helpers,
                if s.helpers == 1 { "" } else { "s" }
            ),
            None,
        ),
        Mood::Thinking => (format!("thinking…{task}"), None),
        Mood::Done => ("✓ done".into(), Some(Role::Ok)),
        Mood::Error => ("✗ something went wrong".into(), Some(Role::Bad)),
        Mood::Sleeping => ("z z z".into(), None),
        Mood::Idle => (String::new(), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Depth;

    fn signals() -> Signals {
        Signals::default()
    }

    #[test]
    fn an_unknown_kind_is_the_blob_and_a_big_pet_takes_more_rows() {
        assert_eq!(Pet::new(PetMode::On, "dragon").kind, "blob");
        assert_eq!(Pet::new(PetMode::On, "blob").lane_rows(), 3);
        assert_eq!(Pet::new(PetMode::On, "owl").lane_rows(), 4);
    }

    #[test]
    fn moods_follow_the_chat() {
        let mut pet = Pet::new(PetMode::On, "blob");
        let t = Instant::now();
        pet.update(t, &signals());
        assert_eq!(pet.mood(), Mood::Idle);
        let busy = Signals {
            busy: true,
            ..signals()
        };
        pet.update(t, &busy);
        assert_eq!(pet.mood(), Mood::Thinking);
        let tool = Signals {
            busy: true,
            tool: Some("bash".into()),
            ..signals()
        };
        pet.update(t, &tool);
        assert_eq!(pet.mood(), Mood::Running);
        let waiting = Signals {
            busy: true,
            waiting: Some("approval".into()),
            ..signals()
        };
        pet.update(t, &waiting);
        assert_eq!(pet.mood(), Mood::Waiting);
        pet.update(t, &busy);
        pet.update(t + Duration::from_secs(1), &signals());
        assert_eq!(pet.mood(), Mood::Done);
        pet.update(t + Duration::from_secs(6), &signals());
        assert_eq!(pet.mood(), Mood::Idle);
        pet.update(t + Duration::from_secs(400), &signals());
        assert_eq!(pet.mood(), Mood::Sleeping);
        assert!(!pet.animating(Some(true)));
    }

    #[test]
    fn a_failed_turn_ends_in_error() {
        let mut pet = Pet::new(PetMode::Still, "cat");
        let t = Instant::now();
        pet.update(
            t,
            &Signals {
                busy: true,
                ..signals()
            },
        );
        pet.update(
            t,
            &Signals {
                failed: true,
                ..signals()
            },
        );
        assert_eq!(pet.mood(), Mood::Error);
        assert!(!pet.animating(Some(true)), "still never animates");
    }

    #[test]
    fn the_lane_is_three_rows_of_the_given_width() {
        let theme = Theme::new(Depth::TrueColor);
        let mut pet = Pet::new(PetMode::On, "bot");
        pet.update(
            Instant::now(),
            &Signals {
                busy: true,
                tool: Some("bash".into()),
                ..signals()
            },
        );
        let lines = pet.lines(&theme, 60);
        assert_eq!(lines.len(), pet.lane_rows() as usize);
        for line in &lines {
            assert!(line.width() <= 60, "{}", line.width());
        }
        let middle: String = lines[1].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(middle.contains("running bash"), "{middle:?}");
    }

    #[test]
    fn walking_stays_inside_the_lane() {
        let theme = Theme::new(Depth::TrueColor);
        let mut pet = Pet::new(PetMode::On, "blob");
        let t = Instant::now();
        let run = Signals {
            busy: true,
            tool: Some("bash".into()),
            ..signals()
        };
        let _ = pet.lines(&theme, 24);
        for i in 0..200 {
            pet.update(t + FRAME * i, &run);
            for line in pet.lines(&theme, 24) {
                assert!(line.width() <= 24);
            }
        }
    }

    #[test]
    fn modes_parse() {
        assert_eq!(PetMode::parse("Still"), Some(PetMode::Still));
        assert_eq!(PetMode::parse("on"), Some(PetMode::On));
        assert_eq!(PetMode::parse("off"), Some(PetMode::Off));
        assert_eq!(PetMode::parse("dance"), None);
    }
}
