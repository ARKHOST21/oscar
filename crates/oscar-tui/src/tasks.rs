//! The conversation's task list (`todo_list`) in the full-screen chat: a
//! line in the dock with the step under way and the progress (`☰ 4/9 ·
//! Restic scratch restore`), the whole list when the dock is unfolded, and
//! the `tasks` field of the status line. The CLI reads the list from the
//! session store and hands it over with [`crate::App::set_tasks`].

use crate::theme::Theme;
use ratatui::style::Style;
use ratatui::text::Span;

/// Where an item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

impl TaskStatus {
    /// `todo_list`'s words (`done` is `completed`); anything else pending.
    pub fn parse(word: &str) -> Self {
        match word.trim().to_ascii_lowercase().as_str() {
            "in_progress" | "in-progress" | "active" => Self::InProgress,
            "completed" | "done" => Self::Completed,
            "cancelled" | "canceled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }

    fn mark(self) -> &'static str {
        match self {
            Self::Pending => "○",
            Self::InProgress => "▸",
            Self::Completed => "✓",
            Self::Cancelled => "×",
        }
    }
}

/// One item of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskItem {
    pub id: String,
    pub content: String,
    pub status: TaskStatus,
    /// Another item's id: this one is its subtask.
    pub parent: Option<String>,
}

/// The list as last read, in its order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskList {
    pub items: Vec<TaskItem>,
    /// The store's revision it was read at (unchanged: nothing to redraw).
    pub revision: i64,
}

impl TaskList {
    /// Items that count: everything but the cancelled ones.
    fn counted(&self) -> impl Iterator<Item = &TaskItem> {
        self.items
            .iter()
            .filter(|t| t.status != TaskStatus::Cancelled)
    }

    /// `(done, total)`, cancelled items left out.
    pub fn progress(&self) -> (usize, usize) {
        let total = self.counted().count();
        let done = self
            .counted()
            .filter(|t| t.status == TaskStatus::Completed)
            .count();
        (done, total)
    }

    /// Something is left to do (a finished or empty list shows nothing).
    pub fn open(&self) -> bool {
        self.counted().any(|t| t.status != TaskStatus::Completed)
    }

    /// The step under way: the in-progress item (the deepest one when a
    /// subtask is under way too), else the first pending one.
    pub fn current(&self) -> Option<&TaskItem> {
        let active: Vec<&TaskItem> = self
            .items
            .iter()
            .filter(|t| t.status == TaskStatus::InProgress)
            .collect();
        active
            .iter()
            .copied()
            .find(|t| t.parent.is_some())
            .or_else(|| active.first().copied())
            .or_else(|| self.items.iter().find(|t| t.status == TaskStatus::Pending))
    }

    /// The status line's `tasks` field: `☰ 4/9`.
    pub fn field(&self) -> Option<String> {
        if !self.open() {
            return None;
        }
        let (done, total) = self.progress();
        Some(format!("☰ {done}/{total}"))
    }

    /// How deep an item sits (0 at the top), following parents (a cycle or
    /// a missing parent stops the count).
    fn depth(&self, item: &TaskItem) -> usize {
        let mut depth = 0;
        let mut parent = item.parent.as_deref();
        while let Some(id) = parent {
            if depth >= 4 {
                break;
            }
            match self.items.iter().find(|t| t.id == id) {
                Some(p) => {
                    depth += 1;
                    parent = p.parent.as_deref();
                }
                None => break,
            }
        }
        depth
    }

    /// The dock's lines: one when folded (`☰ 4/9 · step`), else a header
    /// and up to `max` items around the current one, parents before their
    /// subtasks as the list orders them.
    pub fn dock_rows(&self, theme: &Theme, folded: bool, max: usize) -> Vec<Vec<Span<'static>>> {
        if !self.open() {
            return Vec::new();
        }
        let (done, total) = self.progress();
        let current = self.current();
        let mut head = vec![
            Span::styled("☰ ", theme.ask()),
            Span::styled(format!("tasks {done}/{total}"), theme.muted()),
        ];
        if let Some(step) = current {
            head.push(Span::styled("  ", theme.muted()));
            head.push(Span::raw(one_line(&step.content)));
        }
        if folded || max < 2 {
            return vec![head];
        }
        let mut rows = vec![vec![
            Span::styled("☰ ", theme.ask()),
            Span::styled(format!("tasks {done}/{total}"), theme.muted()),
        ]];
        // A window of the list that keeps the current item in sight.
        let room = max - 1;
        let at = current
            .and_then(|c| self.items.iter().position(|t| t.id == c.id))
            .unwrap_or(0);
        let start = at
            .saturating_sub(room / 3)
            .min(self.items.len().saturating_sub(room));
        let end = (start + room).min(self.items.len());
        for item in &self.items[start..end] {
            let indent = "  ".repeat(self.depth(item) + 1);
            let is_current = current.is_some_and(|c| c.id == item.id);
            let (mark_style, text_style) = match item.status {
                TaskStatus::Completed => (theme.ok(), theme.muted()),
                TaskStatus::Cancelled => (theme.muted(), theme.muted()),
                TaskStatus::InProgress => (theme.ask(), Style::default()),
                TaskStatus::Pending if is_current => (theme.ask(), Style::default()),
                TaskStatus::Pending => (theme.muted(), Style::default()),
            };
            rows.push(vec![
                Span::raw(indent),
                Span::styled(format!("{} ", item.status.mark()), mark_style),
                Span::styled(one_line(&item.content), text_style),
            ]);
        }
        let hidden = self.items.len() - (end - start);
        if hidden > 0
            && let Some(last) = rows.last_mut()
        {
            last.push(Span::styled(
                format!("   (+{hidden} more · /todo lists them)"),
                theme.muted(),
            ));
        }
        rows
    }

    /// The whole list as text (`/todo`).
    pub fn listing(&self) -> String {
        if self.items.is_empty() {
            return "No task list in this conversation.".into();
        }
        let (done, total) = self.progress();
        let mut out = format!("Tasks {done}/{total}:\n");
        for item in &self.items {
            out.push_str(&"  ".repeat(self.depth(item) + 1));
            out.push_str(item.status.mark());
            out.push(' ');
            out.push_str(&one_line(&item.content));
            out.push('\n');
        }
        out.trim_end().to_string()
    }
}

fn one_line(text: &str) -> String {
    crate::app::sanitize(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, status: &str, parent: Option<&str>) -> TaskItem {
        TaskItem {
            id: id.into(),
            content: format!("step {id}"),
            status: TaskStatus::parse(status),
            parent: parent.map(str::to_string),
        }
    }

    #[test]
    fn progress_leaves_cancelled_items_out() {
        let list = TaskList {
            items: vec![
                item("1", "completed", None),
                item("2", "cancelled", None),
                item("3", "in_progress", None),
                item("4", "pending", None),
            ],
            revision: 1,
        };
        assert_eq!(list.progress(), (1, 3));
        assert_eq!(list.field().as_deref(), Some("☰ 1/3"));
        assert_eq!(list.current().unwrap().id, "3");
    }

    #[test]
    fn a_subtask_under_way_is_the_current_step() {
        let list = TaskList {
            items: vec![
                item("a", "in_progress", None),
                item("a1", "completed", Some("a")),
                item("a2", "in_progress", Some("a")),
            ],
            revision: 1,
        };
        assert_eq!(list.current().unwrap().id, "a2");
        assert_eq!(list.depth(&list.items[2]), 1);
    }

    #[test]
    fn a_finished_list_shows_nothing() {
        let list = TaskList {
            items: vec![item("1", "done", None), item("2", "cancelled", None)],
            revision: 3,
        };
        assert!(!list.open());
        assert!(list.field().is_none());
        assert!(
            list.dock_rows(&Theme::new(crate::theme::Depth::TrueColor), false, 6)
                .is_empty()
        );
    }

    #[test]
    fn the_dock_keeps_the_current_item_in_sight() {
        let mut items: Vec<TaskItem> = (0..20)
            .map(|i| item(&i.to_string(), "completed", None))
            .collect();
        items[15].status = TaskStatus::InProgress;
        let list = TaskList { items, revision: 1 };
        let rows = list.dock_rows(&Theme::new(crate::theme::Depth::TrueColor), false, 6);
        let text: Vec<String> = rows
            .iter()
            .map(|r| r.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert!(text.iter().any(|t| t.contains("step 15")), "{text:?}");
        assert!(rows.len() <= 6);
    }
}
