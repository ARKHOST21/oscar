use crate::checkpoint::CheckpointStore;
use crate::memory::{MemoryStore, Op, Scope, Target};
use crate::{schema, spec, string_arg, u64_arg};
use async_trait::async_trait;
use oscar_core::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde_json::json;

pub struct MemoryTool {
    store: MemoryStore,
    /// Changes wait for the user's approval (`memory_write_approval = ask`).
    approval: bool,
    /// What the model is told of the memory provider in use
    /// (`memory_provider`); empty without one.
    provider: String,
}

impl MemoryTool {
    pub fn new(store: MemoryStore) -> Self {
        Self {
            store,
            approval: false,
            provider: String::new(),
        }
    }

    /// The memory provider `name` is in use. When the model can store with
    /// its tools (`by_tool`), or it saves each exchange by itself
    /// (`by_itself`), it is the long-term memory, and these files change
    /// only when the user asks. One that does neither only recalls: these
    /// files stay where the model keeps what it learns.
    pub fn with_provider(mut self, name: &str, by_tool: bool, by_itself: bool) -> Self {
        let how = match (by_tool, by_itself) {
            (true, _) => "facts, lessons and details go there (its own tools), never here",
            (false, true) => {
                "it saves each exchange by itself, so facts, lessons and details are not \
                 copied here"
            }
            (false, false) => return self,
        };
        self.provider = format!(
            " A memory provider, {name}, is in use and is your long-term memory: {how}. Change \
             these files only when the user asks you to: a standing rule to have before you in \
             every conversation, a correction, a removal."
        );
        self
    }

    /// Save changes as pending until the user approves them.
    pub fn with_approval(mut self, ask: bool) -> Self {
        self.approval = ask;
        self
    }

    /// The scopes this configuration has.
    fn scopes(&self) -> Vec<&'static str> {
        let limits = self.store.limits();
        [Scope::Memory, Scope::User]
            .into_iter()
            .filter(|s| limits.on(*s))
            .map(Scope::name)
            .collect()
    }
}

fn bad(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs {
        tool: "memory".into(),
        message: message.into(),
    }
}

/// What a call with `replace` hears: the reference memory tool dropped it
/// for `patch`, since a model that names a piece of an entry to change it
/// would otherwise lose the rest of the entry.
const REPLACE_GONE: &str = "replace is not available; use patch: old_text is the exact text to \
change and text is its new text; the rest of the entry is kept. To rewrite a whole entry, set \
old_text to the whole entry. Nothing was written.";

/// One operation from its JSON (`action`, `scope`, `text`, `index`,
/// `old_text`).
fn op_of(value: &serde_json::Value, default_scope: Scope) -> Result<Op, ToolError> {
    let action = value
        .get("action")
        .and_then(|v| v.as_str())
        .ok_or_else(|| bad("each operation needs an action: add, replace or remove"))?;
    let scope = match value.get("scope").and_then(|v| v.as_str()) {
        Some(s) => Scope::parse(s).ok_or_else(|| bad(format!("unknown scope '{s}'")))?,
        None => default_scope,
    };
    let text = || {
        value
            .get("text")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| bad(format!("{action} needs `text`")))
    };
    let target = || {
        if let Some(old) = value.get("old_text").and_then(|v| v.as_str()) {
            Ok(Target::Text(old.to_string()))
        } else if let Some(i) = u64_arg(value, "index") {
            Ok(Target::Index(i as usize))
        } else {
            Err(bad(format!(
                "{action} needs `index` or `old_text` (a piece of the entry's text)"
            )))
        }
    };
    Ok(match action {
        "add" => Op::Add {
            scope,
            text: text()?,
        },
        "patch" => Op::Patch {
            scope,
            old_text: value
                .get("old_text")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .ok_or_else(|| {
                    bad("patch needs `old_text`: the exact text to change, from one entry")
                })?,
            text: text()?,
        },
        "replace" => return Err(bad(REPLACE_GONE)),
        "remove" => Op::Remove {
            scope,
            target: target()?,
        },
        other => return Err(bad(format!("unknown action '{other}'"))),
    })
}

#[async_trait]
impl Tool for MemoryTool {
    fn spec(&self) -> ToolSpec {
        let limits = self.store.limits();
        let mut files = Vec::new();
        if limits.memory_on {
            files.push(format!(
                "scope \"memory\" (MEMORY.md, your notes: environment facts, conventions, \
                 lessons; {} chars)",
                limits.memory_chars
            ));
        }
        if limits.user_on {
            files.push(format!(
                "\"user\" (USER.md, who the user is: preferences, role, style; {} chars)",
                limits.user_chars
            ));
        }
        let approval = if self.approval {
            " Changes wait for the user's approval (they see them with `memory pending` in their chat)."
        } else {
            ""
        };
        let provider = &self.provider;
        let op_schema = json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["add", "patch", "remove"]},
                "scope": {"type": "string", "enum": self.scopes()},
                "text": {"type": "string"},
                "index": {"type": "integer"},
                "old_text": {"type": "string"}
            },
            "required": ["action"],
            "additionalProperties": false
        });
        spec(
            "memory",
            &format!(
                "Persistent memory: what it holds at the start of a session is in your prompt \
                 (changes are saved at once and show in the prompt from the next session). {}. \
                 Keep entries short and durable, never secrets or one-off task state. \
                 patch changes `old_text`, exact text that occurs once in one entry, to `text` \
                 and keeps the rest of the entry (to rewrite a whole entry, give all of it as \
                 old_text). remove names an entry by `index` or by `old_text`, a piece of its \
                 text only that entry has. `operations` applies several adds, patches and \
                 removes together, all or nothing (e.g. remove two stale entries and add one). \
                 When a file is full, {}{approval}{provider}",
                files.join(" or "),
                crate::memory::MAKING_ROOM
            ),
            schema(
                json!({
                    "action": {"type": "string", "enum": ["list", "add", "patch", "remove", "batch"], "description": "batch: apply `operations`"},
                    "scope": {"type": "string", "enum": self.scopes()},
                    "text": {"type": "string", "description": "add: the new entry; patch: the new text for old_text"},
                    "index": {"type": "integer", "description": "remove: the entry's number"},
                    "old_text": {"type": "string", "description": "patch: the exact text to change, occurring once in one entry; remove: a unique piece of the entry's text, instead of index"},
                    "operations": {"type": "array", "items": op_schema, "description": "several changes applied together"}
                }),
                &[],
            ),
            false,
        )
    }

    /// Listing only reads; adding, replacing and removing run alone.
    fn parallel_safe(&self, args: &serde_json::Value) -> bool {
        args.get("action").and_then(|v| v.as_str()) == Some("list")
    }

    async fn run(
        &self,
        args: serde_json::Value,
        _ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let limits = self.store.limits();
        let default_scope = if limits.memory_on {
            Scope::Memory
        } else {
            Scope::User
        };
        let scope = match args.get("scope").and_then(|v| v.as_str()) {
            Some(s) => Scope::parse(s).ok_or_else(|| bad(format!("unknown scope '{s}'")))?,
            None => default_scope,
        };
        let action = match (
            args.get("action").and_then(|v| v.as_str()),
            args.get("operations"),
        ) {
            (Some(a), _) => a.to_string(),
            (None, Some(_)) => "batch".to_string(),
            (None, None) => return Err(bad("give `action`, or `operations`")),
        };
        let ops: Vec<Op> = match action.as_str() {
            "list" => {
                let entries = self.store.load(scope)?;
                let body = if entries.is_empty() {
                    "(empty)".to_string()
                } else {
                    entries
                        .iter()
                        .enumerate()
                        .map(|(i, e)| format!("{i}. {e}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                return Ok(ToolOutput::ok(format!(
                    "{body}\n\n{}",
                    self.store.usage_now()
                )));
            }
            "batch" => {
                let list = args
                    .get("operations")
                    .and_then(|v| v.as_array())
                    .ok_or_else(|| bad("batch needs `operations`, a list"))?;
                list.iter()
                    .map(|v| op_of(v, scope))
                    .collect::<Result<_, _>>()?
            }
            _ => vec![op_of(&args, scope)?],
        };
        if self.approval {
            return Ok(match self.store.propose(ops.clone()) {
                Ok(id) => ToolOutput::ok(format!(
                    "Saved for the user's approval as {id} (memory writes need their yes \
                     here):\n{}\nIt applies when they approve it: `memory approve {id}` with \
                     their chat's command prefix (`/` in the terminal and Telegram, `!` in \
                     Matrix and Discord), or ✅ on the notice Oscar posts in a chat.",
                    ops.iter().map(Op::describe).collect::<Vec<_>>().join("\n")
                )),
                Err(e) => self.failed(e),
            });
        }
        Ok(match self.store.apply(&ops) {
            // As the reference memory tool does: a write that went through
            // says the update is complete, so the model moves on.
            Ok(done) => ToolOutput::ok(format!(
                "{}\nSaved. This update is complete: do not repeat it; go on with the task. {}",
                done.notes.join("\n"),
                self.store.usage_now()
            )),
            Err(e) => self.failed(e),
        })
    }
}

impl MemoryTool {
    /// An error with the entries as they are, so the next call can name the
    /// right one.
    fn failed(&self, e: ToolError) -> ToolOutput {
        ToolOutput::error(format!(
            "{e}\n\nMemory now (nothing was changed):\n{}",
            self.store.listing()
        ))
    }
}

/// Where a checkpoint's file goes back to: as the file tools resolve a
/// write, a folder that is gone by now included (a command may have removed
/// it).
fn restore_place(
    ctx: &ToolContext,
    path: &std::path::Path,
) -> Result<std::path::PathBuf, ToolError> {
    let path = path.display().to_string();
    crate::resolve_for(ctx, &path)
        .or_else(|_| crate::resolve_for_write(ctx, &path).map(|target| target.path))
}

pub struct CheckpointTool {
    store: CheckpointStore,
}

impl CheckpointTool {
    pub fn new(store: CheckpointStore) -> Self {
        Self { store }
    }
}

#[async_trait]
impl Tool for CheckpointTool {
    fn spec(&self) -> ToolSpec {
        spec(
            "checkpoint",
            "Snapshot or restore workspace files. Restore verifies hashes first and refuses a corrupt checkpoint whole. \
             Automatic checkpoints (auto-…) hold the files changed in one turn, as they were before it; \
             restoring one puts them back (and saves the current state first). For automatic checkpoints, \
             `files` restores only those files, and `ids` restores several in the order given (newest first).",
            schema(
                json!({
                    "action": {"type": "string", "enum": ["list", "create", "restore"]},
                    "id": {"type": "string", "description": "checkpoint name"},
                    "files": {"type": "array", "items": {"type": "string"}, "description": "automatic checkpoints: only these files (paths as listed, or relative to the workspace)"},
                    "ids": {"type": "array", "items": {"type": "string"}, "description": "automatic checkpoints: restore each of these, in this order (newest first)"}
                }),
                &["action"],
            ),
            true,
        )
    }

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let action = string_arg("checkpoint", &args, "action")?;
        match action.as_str() {
            "list" => {
                let infos = self.store.recent(usize::MAX)?;
                let ids = self.store.list()?;
                Ok(ToolOutput::ok(if ids.is_empty() {
                    "(none)".to_string()
                } else if infos.len() == ids.len() {
                    let workspace = ctx
                        .workspace
                        .canonicalize()
                        .unwrap_or_else(|_| ctx.workspace.clone());
                    infos
                        .iter()
                        .map(|i| i.line(&workspace))
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    ids.join("\n")
                }))
            }
            // Several automatic checkpoints, newest first: every turn since
            // the oldest of them taken back, as one approved call.
            "restore" if args.get("ids").is_some_and(|v| v.is_array()) => {
                let ids: Vec<String> = args["ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
                if ids.is_empty() {
                    return Err(ToolError::InvalidArgs {
                        tool: "checkpoint".into(),
                        message: "`ids` is empty".into(),
                    });
                }
                if let Some(manual) = ids.iter().find(|id| !self.store.is_auto(id)) {
                    return Err(ToolError::InvalidArgs {
                        tool: "checkpoint".into(),
                        message: format!("'{manual}' is not an automatic checkpoint"),
                    });
                }
                let mut done = Vec::new();
                for id in &ids {
                    let report = self
                        .store
                        .restore_auto(id, &|p: &std::path::Path| restore_place(ctx, p))?;
                    done.push(report.describe(id));
                }
                Ok(ToolOutput::ok(done.join("\n")))
            }
            "restore" if self.store.is_auto(args["id"].as_str().unwrap_or_default()) => {
                let id = string_arg("checkpoint", &args, "id")?;
                let only: Vec<String> = args
                    .get("files")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
                let report = self.store.restore_auto_only(
                    &id,
                    &|p: &std::path::Path| restore_place(ctx, p),
                    &only,
                )?;
                Ok(ToolOutput::ok(report.describe(&id)))
            }
            "create" => {
                let id = string_arg("checkpoint", &args, "id")?;
                let n = self.store.create(&id, &ctx.workspace)?;
                Ok(ToolOutput::ok(format!(
                    "checkpoint '{id}' created ({n} files)"
                )))
            }
            "restore" => {
                let id = string_arg("checkpoint", &args, "id")?;
                let n = self.store.restore(&id, &ctx.workspace)?;
                Ok(ToolOutput::ok(format!("restored {n} files from '{id}'")))
            }
            other => Err(ToolError::InvalidArgs {
                tool: "checkpoint".into(),
                message: format!("unknown action '{other}'"),
            }),
        }
    }
}
