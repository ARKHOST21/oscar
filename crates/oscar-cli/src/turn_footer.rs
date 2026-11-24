//! The footer under each turn in the terminal chats: how long it took, the
//! files it edited (with lines added and removed), the files it read and
//! the commands it ran, then tokens and cost. And the file-change check: a
//! reply that says it changed files when no tool wrote any gets a dim
//! "no files were changed" note.

use oscar_core::AgentEvent;
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

/// What one turn did with files and commands, from its events.
#[derive(Debug, Clone)]
pub struct TurnStats {
    started: Instant,
    /// Files changed: lines added and removed.
    edited: BTreeMap<String, (usize, usize)>,
    read: BTreeSet<String>,
    commands: usize,
    /// A file tool changed something.
    wrote: bool,
    /// A command ran (it may have changed files the stats cannot see).
    shell: bool,
    /// Output tokens and when the first came: for tokens per second.
    first_output: Option<Instant>,
}

impl Default for TurnStats {
    fn default() -> Self {
        Self::start()
    }
}

/// Tools that change files.
const FILE_TOOLS: [&str; 3] = ["write_file", "edit_file", "patch"];
/// Tools that run commands.
const COMMAND_TOOLS: [&str; 3] = ["bash", "execute_code", "process_manage"];

impl TurnStats {
    pub fn start() -> Self {
        Self {
            started: Instant::now(),
            edited: BTreeMap::new(),
            read: BTreeSet::new(),
            commands: 0,
            wrote: false,
            shell: false,
            first_output: None,
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Count what `event` did.
    pub fn observe(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::Delta { .. } if self.first_output.is_none() => {
                self.first_output = Some(Instant::now())
            }
            AgentEvent::ToolCall { name, .. } if COMMAND_TOOLS.contains(&name.as_str()) => {
                self.commands += 1;
                self.shell = true;
            }
            AgentEvent::ToolOutput {
                name,
                ok,
                arguments,
                ..
            } => {
                if !ok {
                    return;
                }
                if FILE_TOOLS.contains(&name.as_str()) {
                    self.wrote = true;
                    let diff = crate::tui_chat::tool_diff(name, arguments);
                    let added = diff
                        .iter()
                        .filter(|l| matches!(l, oscar_tui::DiffLine::Added(_)))
                        .count();
                    let removed = diff
                        .iter()
                        .filter(|l| matches!(l, oscar_tui::DiffLine::Removed(_)))
                        .count();
                    let paths = changed_paths(name, arguments);
                    let share = paths.len().max(1);
                    for path in paths {
                        let entry = self.edited.entry(path).or_default();
                        // Lines of a patch over several files: split evenly
                        // (the footer is a summary, not a diff).
                        entry.0 += added / share;
                        entry.1 += removed / share;
                    }
                } else if name == "read_file"
                    && let Some(path) = arguments.get("path").and_then(|p| p.as_str())
                {
                    self.read.insert(path.to_string());
                }
            }
            _ => {}
        }
    }

    /// Output tokens per second, from the first streamed text to now.
    pub fn tokens_per_sec(&self, output_tokens: u64) -> Option<u32> {
        let since = self.first_output?.elapsed().as_secs_f64();
        (since >= 0.2 && output_tokens > 0).then(|| (output_tokens as f64 / since).round() as u32)
    }

    /// The footer line: `3.2s · edited notes.md +4 −1 · read 2 files · ran
    /// 1 command · 2888 tokens, $0.0123`.
    pub fn footer(&self, tokens: u64, cost: Option<f64>) -> String {
        let mut parts = vec![format!("{:.1}s", self.elapsed().as_secs_f32())];
        match self.edited.len() {
            0 => {}
            1 => {
                let (path, (added, removed)) = self.edited.iter().next().expect("one");
                parts.push(format!("edited {} +{added} −{removed}", short(path)));
            }
            n => {
                let added: usize = self.edited.values().map(|v| v.0).sum();
                let removed: usize = self.edited.values().map(|v| v.1).sum();
                parts.push(format!("edited {n} files +{added} −{removed}"));
            }
        }
        match self.read.len() {
            0 => {}
            1 => parts.push(format!(
                "read {}",
                short(self.read.iter().next().expect("one"))
            )),
            n => parts.push(format!("read {n} files")),
        }
        match self.commands {
            0 => {}
            1 => parts.push("ran 1 command".into()),
            n => parts.push(format!("ran {n} commands")),
        }
        parts.push(match cost {
            Some(c) if c > 0.0 => format!("{tokens} tokens, {}", oscar_core::format_usd(c)),
            _ => format!("{tokens} tokens"),
        });
        format!("─ {}", parts.join(" · "))
    }

    /// The reply claims files were changed, and no tool changed one (and no
    /// command ran that might have): worth a note.
    pub fn unverified_edit(&self, reply: &str) -> bool {
        !self.wrote && !self.shell && claims_edit(reply)
    }
}

/// The note a reply gets when it claims edits that no tool made.
pub const NO_CHANGE_NOTE: &str =
    "no files were changed in this turn (no tool wrote one), whatever the reply says";

/// The paths a file tool changed, from its arguments.
fn changed_paths(name: &str, args: &serde_json::Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(path) = args.get("path").and_then(|p| p.as_str()) {
        out.push(path.to_string());
    }
    if name == "patch" {
        if let Some(patch) = args.get("patch").and_then(|p| p.as_str()) {
            for line in patch.lines() {
                for head in ["*** Update File: ", "*** Add File: ", "*** Delete File: "] {
                    if let Some(path) = line.strip_prefix(head) {
                        out.push(path.trim().to_string());
                    }
                }
                if let Some(path) = line.strip_prefix("+++ ") {
                    let path = path.trim().trim_start_matches("b/");
                    if path != "/dev/null" {
                        out.push(path.to_string());
                    }
                }
            }
        }
        for edit in args
            .get("edits")
            .and_then(|e| e.as_array())
            .into_iter()
            .flatten()
        {
            if let Some(path) = edit.get("path").and_then(|p| p.as_str()) {
                out.push(path.to_string());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// A path for the footer: its last two parts.
fn short(path: &str) -> String {
    let parts: Vec<&str> = path.trim_end_matches('/').rsplit('/').take(2).collect();
    let mut parts = parts;
    parts.reverse();
    let joined = parts.join("/");
    if joined.len() < path.trim_end_matches('/').len() {
        format!("…/{joined}")
    } else {
        joined
    }
}

/// Whether `reply` says, in the first person, that it changed files.
pub fn claims_edit(reply: &str) -> bool {
    let text = reply.to_lowercase().replace('’', "'");
    const VERBS: [&str; 14] = [
        "updated", "edited", "modified", "changed", "written", "wrote", "created", "added",
        "fixed", "applied", "removed", "renamed", "replaced", "saved",
    ];
    let claimed = VERBS.iter().any(|verb| {
        [
            "i've ",
            "i have ",
            "i ",
            "i just ",
            "i've now ",
            "i have now ",
        ]
        .iter()
        .any(|lead| text.contains(&format!("{lead}{verb} ")))
    });
    // About files: a file word, a path, or a file name with an extension.
    let about_files = text.contains("file")
        || text.contains('/')
        || text.split_whitespace().any(|w| {
            let w = w.trim_matches(|c: char| !c.is_alphanumeric() && c != '.' && c != '_');
            w.rsplit_once('.').is_some_and(|(stem, ext)| {
                !stem.is_empty()
                    && (1..=5).contains(&ext.len())
                    && ext.chars().all(|c| c.is_ascii_alphanumeric())
                    && ext.chars().any(|c| c.is_ascii_alphabetic())
            })
        });
    claimed && about_files
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn output(name: &str, args: serde_json::Value) -> AgentEvent {
        AgentEvent::ToolOutput {
            name: name.into(),
            ok: true,
            arguments: args,
            output: "ok".into(),
        }
    }

    #[test]
    fn the_footer_counts_edits_reads_and_commands() {
        let mut stats = TurnStats::start();
        stats.observe(&output(
            "edit_file",
            json!({"path": "src/main.rs", "old": "a\nb", "new": "a\nc\nd"}),
        ));
        let footer = stats.footer(120, None);
        assert!(footer.starts_with("─ "), "{footer}");
        assert!(footer.contains("edited src/main.rs +2 −1"), "{footer}");
        assert!(footer.ends_with("120 tokens"), "{footer}");
        stats.observe(&output(
            "write_file",
            json!({"path": "notes.md", "content": "x\ny\n"}),
        ));
        stats.observe(&output("read_file", json!({"path": "a.rs"})));
        stats.observe(&output("read_file", json!({"path": "b.rs"})));
        stats.observe(&AgentEvent::ToolCall {
            name: "bash".into(),
            summary: "cargo test".into(),
            arguments: serde_json::Value::Null,
        });
        let footer = stats.footer(2888, Some(0.0123));
        assert!(footer.contains("edited 2 files +4 −1"), "{footer}");
        assert!(footer.contains("read 2 files"), "{footer}");
        assert!(footer.contains("ran 1 command"), "{footer}");
        assert!(footer.contains("2888 tokens, $0.01"), "{footer}");
        // A failed call changed nothing.
        let mut failed = TurnStats::start();
        failed.observe(&AgentEvent::ToolOutput {
            name: "write_file".into(),
            ok: false,
            arguments: json!({"path": "x"}),
            output: "denied".into(),
        });
        assert!(!failed.footer(1, None).contains("edited"));
        // A patch over two files names both.
        assert_eq!(
            changed_paths(
                "patch",
                &json!({"patch": "*** Update File: a.rs\n-x\n+y\n*** Add File: deep/b.rs\n+z\n"})
            ),
            ["a.rs", "deep/b.rs"]
        );
        assert_eq!(short("/home/me/project/src/main.rs"), "…/src/main.rs");
        assert_eq!(short("main.rs"), "main.rs");
    }

    #[test]
    fn a_reply_claiming_edits_without_a_write_is_flagged() {
        let mut stats = TurnStats::start();
        assert!(stats.unverified_edit("I've updated src/main.rs to fix the bug."));
        assert!(stats.unverified_edit("Done: I changed the config file as asked."));
        assert!(stats.unverified_edit("I have added a test to parser_tests.rs"));
        assert!(!stats.unverified_edit("Here is how you could update the file."));
        assert!(
            !stats.unverified_edit("I updated my answer: 42."),
            "no file meant"
        );
        assert!(!stats.unverified_edit("The tests pass."));
        stats.observe(&output(
            "edit_file",
            json!({"path": "a", "old": "x", "new": "y"}),
        ));
        assert!(
            !stats.unverified_edit("I've updated src/main.rs."),
            "it did write"
        );
        // A command may have changed files: no claim checked.
        let mut ran = TurnStats::start();
        ran.observe(&AgentEvent::ToolCall {
            name: "bash".into(),
            summary: "sed -i".into(),
            arguments: serde_json::Value::Null,
        });
        assert!(!ran.unverified_edit("I've updated src/main.rs."));
    }
}
