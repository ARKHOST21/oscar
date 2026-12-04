//! `oscar skills toggle`: tick skills on and off in a list on the terminal,
//! or whole categories at once (`--categories`). Type to narrow the list,
//! ↑/↓ (PgUp/PgDn) move, Space switches the one under the cursor, Enter
//! saves, Esc leaves without a change. `oscar-agent` is always on, and in a
//! surface's list a skill turned off everywhere stays off.
//!
//! The list's state and keys are plain code ([`Checklist`]); only [`run`]
//! touches the terminal.
use crate::toolsets::Surface;
use crate::visible_inline;
use anyhow::{Result, anyhow, bail};
use oscar_skills::{Library, Skill};
use oscar_tui::ratatui::crossterm::event::KeyCode;
use std::collections::{BTreeMap, BTreeSet};

/// One row: a skill or a category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub label: String,
    pub note: String,
    pub on: bool,
    /// Why it cannot be switched here (`None`: it can).
    pub locked: Option<String>,
}

/// What a key did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Go,
    Save,
    Cancel,
}

#[derive(Debug, Clone)]
pub struct Checklist {
    pub items: Vec<Item>,
    pub query: String,
    /// Index into `items` of the row under the cursor.
    pub cursor: usize,
}

impl Checklist {
    pub fn new(items: Vec<Item>) -> Self {
        Self {
            items,
            query: String::new(),
            cursor: 0,
        }
    }

    /// The rows that match what was typed: every word of it in the label or
    /// the note (any case), in list order.
    pub fn shown(&self) -> Vec<usize> {
        let words: Vec<String> = self
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        self.items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                let hay = format!("{} {}", item.label, item.note).to_lowercase();
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Keep the cursor on a shown row.
    fn settle(&mut self, shown: &[usize]) {
        if !shown.contains(&self.cursor) {
            self.cursor = shown.first().copied().unwrap_or(0);
        }
    }

    pub fn key(&mut self, code: KeyCode, ctrl: bool) -> Step {
        let shown = self.shown();
        self.settle(&shown);
        let at = shown.iter().position(|i| *i == self.cursor);
        let jump = |at: Option<usize>, by: isize| -> Option<usize> {
            let at = at? as isize;
            let to = (at + by).clamp(0, shown.len() as isize - 1);
            shown.get(to as usize).copied()
        };
        match code {
            KeyCode::Esc => return Step::Cancel,
            KeyCode::Char('c') if ctrl => return Step::Cancel,
            KeyCode::Enter => return Step::Save,
            KeyCode::Up => self.cursor = jump(at, -1).unwrap_or(self.cursor),
            KeyCode::Down => self.cursor = jump(at, 1).unwrap_or(self.cursor),
            KeyCode::PageUp => self.cursor = jump(at, -10).unwrap_or(self.cursor),
            KeyCode::PageDown => self.cursor = jump(at, 10).unwrap_or(self.cursor),
            KeyCode::Char(' ') => {
                if at.is_some()
                    && let Some(item) = self.items.get_mut(self.cursor)
                    && item.locked.is_none()
                {
                    item.on = !item.on;
                }
            }
            KeyCode::Backspace => {
                self.query.pop();
                let shown = self.shown();
                self.settle(&shown);
            }
            KeyCode::Char(c) if !ctrl && !c.is_control() => {
                self.query.push(c);
                let shown = self.shown();
                self.settle(&shown);
            }
            _ => {}
        }
        Step::Go
    }

    /// The screen: a title, the filter, up to `rows` rows around the
    /// cursor, and a count when more match.
    pub fn lines(&self, title: &str, rows: usize) -> Vec<String> {
        let shown = self.shown();
        let at = shown.iter().position(|i| *i == self.cursor).unwrap_or(0);
        let start = at.saturating_sub(rows.saturating_sub(1));
        let mut out = vec![
            title.to_string(),
            "type to narrow · ↑/↓ move · Space switches · Enter saves · Esc leaves".to_string(),
            format!("> {}", visible_inline(&self.query)),
        ];
        for &i in shown.iter().skip(start).take(rows) {
            let item = &self.items[i];
            let cursor = if i == self.cursor { "›" } else { " " };
            let mark = if item.on { "[x]" } else { "[ ]" };
            let why = item
                .locked
                .as_deref()
                .map(|w| format!(" ({w})"))
                .unwrap_or_default();
            out.push(format!(
                "{cursor} {mark} {:<28} {}{why}",
                visible_inline(&item.label),
                visible_inline(&item.note)
            ));
        }
        if shown.is_empty() {
            out.push("  (nothing matches)".into());
        } else if shown.len() > rows {
            out.push(format!("  … {} in all; type to narrow", shown.len()));
        }
        out
    }
}

/// A description cut to fit a row.
fn short(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max {
        text
    } else {
        text.chars().take(max - 1).collect::<String>() + "…"
    }
}

fn essential(name: &str) -> bool {
    oscar_skills::bundled::ESSENTIAL.contains(&name)
}

/// The rows for skills: by category, then name. `listed`: the list being
/// edited; `surface`: whose list it is (`None`: everywhere's).
pub fn skill_items(
    lib: &Library,
    skills: &[(Skill, String)],
    listed: &BTreeSet<String>,
    surface: Option<Surface>,
) -> Vec<Item> {
    let mut sorted: Vec<&(Skill, String)> = skills.iter().collect();
    sorted.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.name.cmp(&b.0.name)));
    sorted
        .into_iter()
        .map(|(skill, category)| {
            let off_everywhere = surface.is_some() && lib.disabled_where(&skill.name).everywhere;
            let locked = if essential(&skill.name) {
                Some("always on".to_string())
            } else if off_everywhere {
                Some("off everywhere".to_string())
            } else {
                None
            };
            Item {
                label: skill.name.clone(),
                note: format!("{category} · {}", short(&skill.description, 60)),
                on: essential(&skill.name) || (!off_everywhere && !listed.contains(&skill.name)),
                locked,
            }
        })
        .collect()
}

/// The skills of each category (not `oscar-agent`, which no list holds).
pub fn by_category(skills: &[(Skill, String)]) -> BTreeMap<String, Vec<String>> {
    let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (skill, category) in skills {
        let names = by.entry(category.clone()).or_default();
        if !essential(&skill.name) {
            names.push(skill.name.clone());
        }
    }
    by
}

/// The rows for categories: on while any of its skills is on.
pub fn category_items(skills: &[(Skill, String)], listed: &BTreeSet<String>) -> Vec<Item> {
    by_category(skills)
        .into_iter()
        .map(|(category, names)| {
            let off = names.iter().filter(|n| listed.contains(*n)).count();
            let total = skills.iter().filter(|(_, c)| *c == category).count();
            let note = match off {
                0 => format!("{total} skills"),
                _ => format!("{total} skills, {off} off"),
            };
            Item {
                on: names.is_empty() || off < names.len(),
                locked: names.is_empty().then(|| "always on".to_string()),
                label: category,
                note,
            }
        })
        .collect()
}

/// The list after a skills checklist: what was unticked (and could be),
/// plus the names on it that are no skill here now, and the skills off
/// everywhere that the list already held.
pub fn list_after_skills(listed: &BTreeSet<String>, items: &[Item]) -> BTreeSet<String> {
    let known: BTreeSet<&str> = items.iter().map(|i| i.label.as_str()).collect();
    let mut after: BTreeSet<String> = listed
        .iter()
        .filter(|n| !known.contains(n.as_str()))
        .cloned()
        .collect();
    for item in items {
        let keep_as_was = item.locked.as_deref() == Some("off everywhere");
        if (item.locked.is_none() && !item.on) || (keep_as_was && listed.contains(&item.label)) {
            after.insert(item.label.clone());
        }
    }
    after
}

/// The list after a categories checklist: a category switched off adds
/// all its skills, one switched on takes them all off the list.
pub fn list_after_categories(
    listed: &BTreeSet<String>,
    skills: &[(Skill, String)],
    before: &[Item],
    items: &[Item],
) -> BTreeSet<String> {
    let by = by_category(skills);
    let mut after = listed.clone();
    for (was, now) in before.iter().zip(items) {
        if was.on == now.on {
            continue;
        }
        let names = by.get(&now.label).cloned().unwrap_or_default();
        if now.on {
            for name in &names {
                after.remove(name);
            }
        } else {
            after.extend(names);
        }
    }
    after
}

/// Show the checklist and return the list as it should be saved (`None`:
/// left with Esc).
pub fn run(
    lib: &Library,
    skills: &[(Skill, String)],
    listed: &BTreeSet<String>,
    surface: Option<Surface>,
    categories: bool,
) -> Result<Option<BTreeSet<String>>> {
    if !crate::setup::terminal() {
        bail!(
            "`oscar skills toggle` needs a terminal; `oscar skills disable | enable <names>` work \
             anywhere"
        );
    }
    let place = match surface {
        Some(surface) => format!("on {}", surface.id()),
        None => "everywhere".into(),
    };
    let before = if categories {
        category_items(skills, listed)
    } else {
        skill_items(lib, skills, listed, surface)
    };
    let title = if categories {
        format!("Skill categories {place}: [x] on, [ ] off")
    } else {
        format!("Skills {place}: [x] on, [ ] off")
    };
    let mut list = Checklist::new(before.clone());
    match show(&mut list, &title)? {
        Step::Save => Ok(Some(if categories {
            list_after_categories(listed, skills, &before, &list.items)
        } else {
            list_after_skills(listed, &list.items)
        })),
        _ => Ok(None),
    }
}

/// Draw and read keys until Enter or Esc.
fn show(list: &mut Checklist, title: &str) -> Result<Step> {
    use oscar_tui::ratatui::crossterm::{
        cursor,
        event::{self, Event, KeyEventKind, KeyModifiers},
        queue,
        terminal::{self, Clear, ClearType},
    };
    use std::io::Write;
    struct Raw;
    impl Drop for Raw {
        fn drop(&mut self) {
            let _ = terminal::disable_raw_mode();
        }
    }
    terminal::enable_raw_mode().map_err(|e| anyhow!("the terminal cannot be used: {e}"))?;
    let _raw = Raw;
    let rows = terminal::size()
        .map(|(_, h)| (h as usize).saturating_sub(6).clamp(5, 20))
        .unwrap_or(12);
    let mut out = std::io::stderr();
    let mut drawn = 0u16;
    loop {
        if drawn > 0 {
            queue!(out, cursor::MoveUp(drawn))?;
        }
        queue!(
            out,
            cursor::MoveToColumn(0),
            Clear(ClearType::FromCursorDown)
        )?;
        let lines = list.lines(title, rows);
        for line in &lines {
            write!(out, "{line}\r\n")?;
        }
        out.flush()?;
        drawn = lines.len() as u16;
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match list.key(key.code, key.modifiers.contains(KeyModifiers::CONTROL)) {
            Step::Go => {}
            step => return Ok(step),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str, on: bool, locked: Option<&str>) -> Item {
        Item {
            label: label.into(),
            note: format!("note of {label}"),
            on,
            locked: locked.map(str::to_string),
        }
    }

    #[test]
    fn typing_narrows_space_switches_and_locked_rows_stay() {
        let mut list = Checklist::new(vec![
            item("pdf", true, None),
            item("xlsx", true, None),
            item("oscar-agent", true, Some("always on")),
        ]);
        assert_eq!(list.shown(), vec![0, 1, 2]);
        list.key(KeyCode::Char(' '), false);
        assert!(!list.items[0].on, "Space switches the row under the cursor");
        list.key(KeyCode::Char('x'), false);
        assert_eq!(list.shown(), vec![1], "typing narrows");
        assert_eq!(list.cursor, 1, "the cursor moves onto a shown row");
        list.key(KeyCode::Char(' '), false);
        assert!(!list.items[1].on);
        list.key(KeyCode::Backspace, false);
        list.key(KeyCode::Down, false);
        assert_eq!(list.cursor, 2);
        list.key(KeyCode::Char(' '), false);
        assert!(list.items[2].on, "a locked row does not switch");
        list.key(KeyCode::Down, false);
        assert_eq!(list.cursor, 2, "stays on the last row");
        assert_eq!(list.key(KeyCode::Enter, false), Step::Save);
        assert_eq!(list.key(KeyCode::Esc, false), Step::Cancel);
        assert_eq!(list.key(KeyCode::Char('c'), true), Step::Cancel);
    }

    #[test]
    fn the_screen_marks_rows_and_says_why_one_is_locked() {
        let list = Checklist::new(vec![
            item("pdf", false, None),
            item("oscar-agent", true, Some("always on")),
        ]);
        let lines = list.lines("Skills everywhere", 10).join("\n");
        assert!(lines.contains("› [ ] pdf"), "{lines}");
        assert!(lines.contains("  [x] oscar-agent"), "{lines}");
        assert!(lines.contains("(always on)"), "{lines}");
    }

    #[test]
    fn the_saved_list_keeps_unknown_names_and_what_is_off_everywhere() {
        let listed: BTreeSet<String> = ["gone", "pdf", "old"].map(String::from).into();
        let items = vec![
            item("pdf", true, None),
            item("xlsx", false, None),
            item("old", false, Some("off everywhere")),
            item("oscar-agent", true, Some("always on")),
        ];
        let after: Vec<String> = list_after_skills(&listed, &items).into_iter().collect();
        assert_eq!(after, vec!["gone", "old", "xlsx"]);
    }
}
