//! Agent events turned into `session/update` notifications, and the tool
//! call items an editor shows (pending, running, done, failed).
//!
//! An approval and the call it approves are one item: the item appears
//! (`pending`) when the editor is asked, turns `in_progress` when the call
//! runs and `completed` or `failed` when it ends. Calls made inside another
//! call (a script's, a helper's) get their own item for the question.

#![forbid(unsafe_code)]

use oscar_core::{AgentEvent, Usage};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The editor's kind for a tool (it picks the icon).
pub fn kind(tool: &str) -> &'static str {
    match tool {
        "read_file" | "skill_view" | "vision_analyze" => "read",
        "write_file" | "edit_file" | "memory" | "skill_create" => "edit",
        "bash" | "process_manage" | "execute_code" => "execute",
        "web_search" | "session_search" | "source_query" | "mcp_list" => "search",
        "video_analyze" => "read",
        "web_fetch" | "browser" => "fetch",
        "task" => "think",
        _ => "other",
    }
}

/// One line, at most `max` characters, control characters dropped, known
/// secrets masked: for titles. A cut line ends in "…", and so does a first
/// line that more lines follow (" …"), so a title never passes for all of a
/// command.
pub fn one_line(text: &str, max: usize) -> String {
    let line = oscar_core::redact(text.lines().next().unwrap_or(""));
    let mut out: String = line.chars().filter(|c| !c.is_control()).take(max).collect();
    if line.chars().count() > max {
        out.push('…');
    } else if text.trim_end().lines().nth(1).is_some() {
        out.push_str(" …");
    }
    out
}

/// Characters of a command a permission request shows: all of it (secrets
/// masked) up to this; past it, it says it is cut and how long the whole is.
const PERMISSION_DETAIL: usize = 64_000;

/// Text cut to `max` characters, secrets masked: for item content.
fn clip(text: &str, max: usize) -> String {
    let text = oscar_core::redact(text);
    let total = text.chars().count();
    if total <= max {
        return text;
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str(&format!(
        "\n… [cut short: the first {max} of {total} characters]"
    ));
    out
}

/// The state of one session's items, and the notifications they make.
pub struct Tracker {
    session: String,
    cwd: PathBuf,
    /// The call the agent announced and that has not ended: (tool, item).
    running: Option<(String, String)>,
    /// An answered question about the agent's next call: (tool, item). The
    /// call's start or refusal takes the item over.
    asked: Option<(String, String)>,
    next: u64,
    /// Tokens used by the current prompt.
    pub usage: Usage,
    /// Notifications to send, in order.
    out: Vec<Value>,
}

impl Tracker {
    pub fn new(session: &str, cwd: &Path) -> Self {
        Self {
            session: session.to_string(),
            cwd: cwd.to_path_buf(),
            running: None,
            asked: None,
            next: 0,
            usage: Usage::default(),
            out: Vec::new(),
        }
    }

    /// The notifications made since the last call.
    pub fn take(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.out)
    }

    fn id(&mut self) -> String {
        self.next += 1;
        format!("call-{}", self.next)
    }

    fn update(&mut self, update: Value) {
        self.out.push(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"sessionId": self.session, "update": update},
        }));
    }

    /// Where a file tool's path points, for the editor to follow.
    fn locations(&self, tool: &str, summary: &str) -> Option<Value> {
        if !matches!(tool, "read_file" | "write_file" | "edit_file") || summary == tool {
            return None;
        }
        let path = Path::new(summary);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        };
        Some(json!([{"path": path.display().to_string()}]))
    }

    /// A text chunk of the reply.
    pub fn text(&mut self, text: &str) {
        self.update(json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": text},
        }));
    }

    fn thought(&mut self, text: &str) {
        self.update(json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": {"type": "text", "text": text},
        }));
    }

    pub fn event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::Delta { text } if !text.is_empty() => self.text(&text),
            AgentEvent::Delta { .. } => {}
            AgentEvent::ToolCall { name, summary, .. } => {
                let asked = self.asked.take();
                let title = if summary.is_empty() || summary == name {
                    name.clone()
                } else {
                    format!("{name}: {}", one_line(&summary, 120))
                };
                let id = match asked {
                    Some((tool, id)) if tool == name => {
                        self.update(json!({
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": id,
                            "status": "in_progress",
                        }));
                        id
                    }
                    _ => {
                        let id = self.id();
                        let mut item = json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": id,
                            "title": title,
                            "kind": kind(&name),
                            "status": "in_progress",
                        });
                        if let Some(locations) = self.locations(&name, &summary) {
                            item["locations"] = locations;
                        }
                        self.update(item);
                        id
                    }
                };
                self.running = Some((name, id));
            }
            AgentEvent::ToolResult { name, ok } => {
                if let Some((tool, id)) = self.running.take() {
                    if tool != name {
                        self.running = Some((tool, id));
                        return;
                    }
                    self.update(json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": id,
                        "status": if ok { "completed" } else { "failed" },
                    }));
                }
            }
            AgentEvent::ToolRejected { name, code } => {
                let note = json!([{"type": "content", "content": {"type": "text",
                    "text": format!("not run: {}", oscar_core::not_run(&code))}}]);
                match self.asked.take() {
                    Some((tool, id)) if tool == name => self.update(json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": id,
                        "status": "failed",
                        "content": note,
                    })),
                    _ => {
                        let id = self.id();
                        self.update(json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": id,
                            "title": format!("{name} ({})", oscar_core::not_run(&code)),
                            "kind": kind(&name),
                            "status": "failed",
                            "content": note,
                        }));
                    }
                }
            }
            AgentEvent::Attachment { path, mime, .. } => {
                let what = match mime.split('/').next() {
                    Some("image") => "image",
                    Some("audio") => "audio",
                    _ => "file",
                };
                self.text(&format!("\n\n({what} saved to {})\n", path.display()));
            }
            AgentEvent::ImagesRefused { .. } => {
                self.thought("The model did not accept images; they are off for this session.")
            }
            AgentEvent::ContextCompressed { .. } => {
                self.thought("Older parts of the conversation were compressed to fit.")
            }
            // A fallback provider answered (the main one failed): worth a line.
            AgentEvent::ProviderNotice { message } => self.thought(&message),
            // The editor is the user's own screen: reasoning shows as the
            // agent's thoughts, as editors expect.
            AgentEvent::Reasoning { text } if !text.is_empty() => self.thought(&text),
            AgentEvent::Reasoning { .. } => {}
            AgentEvent::OutputTruncated {
                tool_call, limit, ..
            } => self.thought(&if tool_call {
                format!(
                    "A tool call was cut off at the output limit ({limit} tokens); \
                     the model was asked to split the work."
                )
            } else {
                format!("The reply reached the output limit ({limit} tokens); continuing it.")
            }),
            AgentEvent::TurnBudget { used, max, stopped } => {
                if stopped {
                    self.thought(&format!(
                        "Stopped after {used} of {max} model calls (this turn's limit); \
                         say \"continue\" to go on."
                    ))
                }
            }
            AgentEvent::Usage(usage) => self.usage.add(usage),
            AgentEvent::Redirected { .. } => self.thought("Your new message redirected the turn."),
            AgentEvent::Steered { .. } => self.thought("Your message joined the running turn."),
            // A surface's own line (another surface's approver): not this one's.
            AgentEvent::ApprovalRequested { .. }
            | AgentEvent::Note { .. }
            | AgentEvent::MemoryRecalled { .. }
            | AgentEvent::MemoryError { .. }
            | AgentEvent::ToolOutput { .. } => {}
        }
    }

    /// A question is about to be put to the editor: the item for it, and
    /// whether it is about a call inside another call (a script's or a
    /// helper's) rather than the agent's next call.
    pub fn ask(&mut self, tool: &str, phrase: &str, detail: &str, depth: u8) -> (String, bool) {
        let nested = depth > 0 || self.running.is_some();
        let id = self.id();
        let item = self.question(&id, tool, phrase, detail);
        let mut first = item.clone();
        first["sessionUpdate"] = json!("tool_call");
        self.update(first);
        (id, nested)
    }

    /// The `toolCall` of a permission request (and of the item it shows).
    pub fn question(&self, id: &str, tool: &str, phrase: &str, detail: &str) -> Value {
        json!({
            "toolCallId": id,
            "title": format!("{tool}: {}", one_line(detail, 120)),
            "kind": kind(tool),
            "status": "pending",
            "content": [{"type": "content", "content": {"type": "text",
                "text": format!("{}\n\n{}", one_line(phrase, 300), clip(detail, PERMISSION_DETAIL))}}],
            "rawInput": {"tool": tool, "detail": clip(detail, PERMISSION_DETAIL)},
        })
    }

    /// The editor answered. A question about the agent's next call leaves
    /// its item to that call; a nested one is closed here.
    pub fn answered(&mut self, tool: &str, id: &str, nested: bool, allowed: bool) {
        if nested {
            self.update(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "status": if allowed { "completed" } else { "failed" },
            }));
        } else {
            self.asked = Some((tool.to_string(), id.to_string()));
        }
    }

    /// The prompt ended (or was cancelled): items still open are failed, so
    /// the editor does not show them spinning.
    pub fn close_open(&mut self, why: &str) {
        for (_, id) in [self.running.take(), self.asked.take()]
            .into_iter()
            .flatten()
        {
            self.update(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "status": "failed",
                "content": [{"type": "content", "content": {"type": "text", "text": why}}],
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn updates(t: &mut Tracker) -> Vec<Value> {
        t.take()
            .into_iter()
            .map(|n| n["params"]["update"].clone())
            .collect()
    }

    #[test]
    fn a_call_that_needs_no_approval_is_one_item() {
        let mut t = Tracker::new("s", Path::new("/proj"));
        t.event(AgentEvent::Delta { text: "Hi".into() });
        t.event(AgentEvent::ToolCall {
            name: "read_file".into(),
            summary: "src/main.rs".into(),
            arguments: serde_json::Value::Null,
        });
        t.event(AgentEvent::ToolResult {
            name: "read_file".into(),
            ok: true,
        });
        let u = updates(&mut t);
        assert_eq!(u[0]["sessionUpdate"], "agent_message_chunk");
        assert_eq!(u[0]["content"]["text"], "Hi");
        assert_eq!(u[1]["sessionUpdate"], "tool_call");
        assert_eq!(u[1]["kind"], "read");
        assert_eq!(u[1]["status"], "in_progress");
        assert_eq!(u[1]["title"], "read_file: src/main.rs");
        assert_eq!(u[1]["locations"][0]["path"], "/proj/src/main.rs");
        assert_eq!(u[2]["sessionUpdate"], "tool_call_update");
        assert_eq!(u[2]["toolCallId"], u[1]["toolCallId"]);
        assert_eq!(u[2]["status"], "completed");
    }

    #[test]
    fn an_approved_call_keeps_the_item_of_its_question() {
        let mut t = Tracker::new("s", Path::new("/proj"));
        let (id, nested) = t.ask("bash", "shell command requires approval", "mkdir x", 0);
        assert!(!nested);
        t.answered("bash", &id, nested, true);
        t.event(AgentEvent::ToolCall {
            name: "bash".into(),
            summary: "mkdir x".into(),
            arguments: serde_json::Value::Null,
        });
        t.event(AgentEvent::ToolResult {
            name: "bash".into(),
            ok: false,
        });
        let u = updates(&mut t);
        assert_eq!(u.len(), 3);
        assert_eq!(u[0]["sessionUpdate"], "tool_call");
        assert_eq!(u[0]["status"], "pending");
        assert_eq!(u[0]["kind"], "execute");
        assert_eq!(u[1]["toolCallId"], id.as_str());
        assert_eq!(u[1]["status"], "in_progress");
        assert_eq!(u[2]["toolCallId"], id.as_str());
        assert_eq!(u[2]["status"], "failed");
    }

    #[test]
    fn a_refused_call_fails_its_item_and_policy_refusals_get_one() {
        let mut t = Tracker::new("s", Path::new("/proj"));
        let (id, nested) = t.ask("bash", "p", "rm -r x", 0);
        t.answered("bash", &id, nested, false);
        t.event(AgentEvent::ToolRejected {
            name: "bash".into(),
            code: "denied".into(),
        });
        t.event(AgentEvent::ToolRejected {
            name: "bash".into(),
            code: "denied".into(),
        });
        let u = updates(&mut t);
        assert_eq!(u[1]["toolCallId"], id.as_str());
        assert_eq!(u[1]["status"], "failed");
        assert_eq!(u[2]["sessionUpdate"], "tool_call");
        assert_eq!(u[2]["status"], "failed");
        assert_ne!(u[2]["toolCallId"], id.as_str());
    }

    #[test]
    fn questions_inside_a_running_call_are_closed_on_their_own() {
        let mut t = Tracker::new("s", Path::new("/proj"));
        t.event(AgentEvent::ToolCall {
            name: "execute_code".into(),
            summary: "execute_code".into(),
            arguments: serde_json::Value::Null,
        });
        let (id, nested) = t.ask("bash", "p", "ls -la | wc", 0);
        assert!(nested);
        t.answered("bash", &id, nested, true);
        t.event(AgentEvent::ToolResult {
            name: "execute_code".into(),
            ok: true,
        });
        let u = updates(&mut t);
        let statuses: Vec<(&str, &str)> = u
            .iter()
            .map(|x| {
                (
                    x["toolCallId"].as_str().unwrap(),
                    x["status"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            statuses,
            vec![
                ("call-1", "in_progress"),
                ("call-2", "pending"),
                ("call-2", "completed"),
                ("call-1", "completed"),
            ]
        );
        let (_, nested) = t.ask("bash", "p", "x", 1);
        assert!(nested, "a helper's question is nested");
    }

    #[test]
    fn open_items_are_failed_when_a_prompt_ends() {
        let mut t = Tracker::new("s", Path::new("/proj"));
        t.event(AgentEvent::ToolCall {
            name: "bash".into(),
            summary: "sleep 100".into(),
            arguments: serde_json::Value::Null,
        });
        t.take();
        t.close_open("cancelled");
        let u = updates(&mut t);
        assert_eq!(u.len(), 1);
        assert_eq!(u[0]["status"], "failed");
        t.close_open("again");
        assert!(t.take().is_empty());
    }

    #[test]
    fn titles_are_one_clean_line() {
        // More lines follow: the title says so.
        assert_eq!(one_line("echo hi\nrm -rf /", 50), "echo hi …");
        assert_eq!(one_line("echo hi\n", 50), "echo hi");
        assert_eq!(one_line("a\u{1b}[2Jb", 50), "a[2Jb");
        assert_eq!(one_line(&"x".repeat(10), 4), "xxxx…");
    }
}
