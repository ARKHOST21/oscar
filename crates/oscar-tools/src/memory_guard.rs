//! What sits between Oscar and an external memory provider.
//!
//! - [`Scrubbed`]: every text sent to the provider — the recall query, each
//!   exchange, a conversation at its end or before compression, a mirrored
//!   memory entry, and the arguments of the provider's own tools — loses
//!   its invisible and direction-changing characters and goes through the
//!   redactor (`oscar_core::redact`), so a secret typed into a chat or
//!   printed by a tool does not end up in someone else's memory store.
//! - The provider's write tools (`hindsight_retain`, `mem0_add`, … see
//!   [`WRITE_TOOLS`]) get the built-in memory's screen first
//!   ([`crate::memory::screen`]): an entry that looks like a credential,
//!   hides text in invisible characters, steers the model, deceives, sends
//!   data away, runs remote code or is obfuscated is refused before
//!   anything is sent, with the same message the `memory` tool gives.
//!   What a provider extracts on its own side from the exchanges it is sent
//!   (its own model reading the conversation) is not scanned by Oscar.
//! - [`MirroredMemory`]: the built-in `memory` tool, with each successful
//!   add, replace and remove passed on to the provider (`memory_mirror`, on
//!   by default when a provider is active), in the background.

#![forbid(unsafe_code)]

use crate::memory_kit::ExternalMemory;
use async_trait::async_trait;
use oscar_approval::content::strip_invisible;
use oscar_core::memory_provider::{MemoryProvider, Recall};
use oscar_core::{Message, Tool, ToolContext, ToolError, ToolOutput, ToolSpec, redact};
use serde_json::Value;
use std::sync::Arc;

/// Every memory provider tool that stores text Oscar hands it, and the
/// arguments that carry that text (strings, lists of strings or objects
/// of them). Tools not listed only read, delete or report.
pub const WRITE_TOOLS: &[(&str, &[&str])] = &[
    ("hindsight_retain", &["content", "context", "tags"]),
    ("mem0_add", &["content"]),
    ("mem0_update", &["text"]),
    ("honcho_profile", &["card"]),
    ("honcho_conclude", &["conclusion"]),
    ("supermemory_store", &["content", "metadata"]),
    ("retaindb_remember", &["content"]),
    ("brv_curate", &["content"]),
    ("cognee_remember", &["content"]),
    ("viking_remember", &["content"]),
    ("local_memory_add", &["fact"]),
    ("mnemosyne_remember", &["content", "source", "metadata"]),
    ("mnemosyne_update", &["content"]),
    ("mnemosyne_validate", &["new_content", "note"]),
    ("mnemosyne_batch", &["operations"]),
    (
        "mnemosyne_remember_canonical",
        &["category", "name", "body", "source"],
    ),
    (
        "mnemosyne_triple_add",
        &["subject", "predicate", "object", "source"],
    ),
    ("mnemosyne_graph_link", &["relationship"]),
    ("mnemosyne_scratchpad_write", &["content"]),
    (
        "mnemosyne_shared_remember",
        &["content", "kind", "metadata"],
    ),
];

/// Whether the model can store something with `provider` itself: it has one
/// of the [`WRITE_TOOLS`] as it is set up now.
pub fn stores_by_tool(provider: &Arc<dyn ExternalMemory>) -> bool {
    provider.clone().tools().iter().any(|tool| {
        let name = tool.spec().name;
        WRITE_TOOLS.iter().any(|(write, _)| *write == name)
    })
}

/// The texts of a write tool's call: every string under its stored
/// arguments, one piece each (a card's facts, a batch's operations each
/// their own).
fn pieces(fields: &[&str], args: &Value) -> Vec<String> {
    fn strings(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::String(s) if !s.trim().is_empty() => out.push(s.clone()),
            Value::Array(items) => items.iter().for_each(|v| strings(v, out)),
            Value::Object(map) => map.values().for_each(|v| strings(v, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for field in fields {
        if let Some(value) = args.get(*field) {
            strings(value, &mut out);
        }
    }
    out
}

/// Refuse a provider write tool's call whose text the built-in memory
/// would refuse for its content ([`crate::memory::screen`], the same
/// messages); `Ok` for every other tool. The built-in memory's size limit
/// does not apply: a provider stores longer texts and sets its own limits.
/// Each piece is checked whole, and the pieces together once more (a
/// sentence split over a card's lines, a triple's parts).
pub fn screen_write(tool: &str, args: &Value) -> Result<(), ToolError> {
    let Some((_, fields)) = WRITE_TOOLS.iter().find(|(name, _)| *name == tool) else {
        return Ok(());
    };
    let pieces = pieces(fields, args);
    for piece in &pieces {
        crate::memory::screen(piece)?;
    }
    if pieces.len() > 1 {
        crate::memory::screen(&pieces.join(" "))?;
    }
    Ok(())
}

/// Text on its way to a provider: no invisible or direction-changing
/// characters (they could also hide a secret from the redactor), secrets
/// redacted.
pub fn clean(text: &str) -> String {
    redact(&strip_invisible(text))
}

/// A provider whose every input is scrubbed of secrets.
pub struct Scrubbed {
    inner: Arc<dyn ExternalMemory>,
}

impl Scrubbed {
    pub fn new(inner: Arc<dyn ExternalMemory>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

/// `messages` with their text cleaned ([`clean`]).
pub fn scrub_messages(messages: &[Message]) -> Vec<Message> {
    messages
        .iter()
        .map(|m| {
            let mut m = m.clone();
            m.content = clean(&m.content);
            m
        })
        .collect()
}

/// Every string in `value`, cleaned ([`clean`]).
pub fn scrub_value(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(clean(s)),
        Value::Array(items) => Value::Array(items.iter().map(scrub_value).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), scrub_value(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[async_trait]
impl MemoryProvider for Scrubbed {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn system_prompt_block(&self) -> String {
        self.inner.system_prompt_block()
    }

    async fn prefetch(&self, query: &str, session: Option<&str>) -> Result<Recall, String> {
        self.inner.prefetch(&clean(query), session).await
    }

    fn saves_exchanges(&self) -> bool {
        self.inner.saves_exchanges()
    }

    async fn sync_turn(
        &self,
        user: &str,
        assistant: &str,
        session: Option<&str>,
    ) -> Result<(), String> {
        self.inner
            .sync_turn(&clean(user), &clean(assistant), session)
            .await
    }

    async fn end_session(&self, messages: &[Message], session: Option<&str>) -> Result<(), String> {
        self.inner
            .end_session(&scrub_messages(messages), session)
            .await
    }

    async fn before_compress(
        &self,
        messages: &[Message],
        session: Option<&str>,
    ) -> Result<(), String> {
        self.inner
            .before_compress(&scrub_messages(messages), session)
            .await
    }

    async fn mirror(&self, action: &str, scope: &str, text: &str) -> Result<(), String> {
        self.inner.mirror(action, scope, &clean(text)).await
    }
}

#[async_trait]
impl ExternalMemory for Scrubbed {
    fn tools(self: Arc<Self>) -> Vec<Box<dyn Tool>> {
        self.inner
            .clone()
            .tools()
            .into_iter()
            .map(|tool| Box::new(ScrubArgs(tool)) as Box<dyn Tool>)
            .collect()
    }

    fn describe(&self) -> String {
        self.inner.describe()
    }

    async fn probe(&self) -> Result<String, String> {
        self.inner.probe().await
    }
}

/// A provider tool whose arguments are screened (write tools) and scrubbed
/// before it runs.
struct ScrubArgs(Box<dyn Tool>);

#[async_trait]
impl Tool for ScrubArgs {
    fn spec(&self) -> ToolSpec {
        self.0.spec()
    }

    fn parallel_safe(&self, args: &Value) -> bool {
        self.0.parallel_safe(args)
    }

    fn needs_human(&self, args: &Value) -> Option<String> {
        self.0.needs_human(args)
    }

    fn refuses(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        self.0.refuses(args, ctx)
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        // On the arguments as the model wrote them: a credential is
        // refused like in the built-in memory, not stored redacted.
        if let Err(e) = screen_write(&self.0.spec().name, &args) {
            return Ok(ToolOutput::error(format!(
                "{e}\nNothing was sent to the memory provider."
            )));
        }
        self.0.run(scrub_value(&args), ctx).await
    }
}

/// The built-in `memory` tool, mirrored to a provider.
pub struct MirroredMemory {
    inner: Box<dyn Tool>,
    provider: Arc<dyn MemoryProvider>,
}

impl MirroredMemory {
    pub fn new(inner: Box<dyn Tool>, provider: Arc<dyn MemoryProvider>) -> Self {
        Self { inner, provider }
    }
}

#[async_trait]
impl Tool for MirroredMemory {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    fn parallel_safe(&self, args: &Value) -> bool {
        self.inner.parallel_safe(args)
    }

    fn needs_human(&self, args: &Value) -> Option<String> {
        self.inner.needs_human(args)
    }

    fn refuses(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        self.inner.refuses(args, ctx)
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        if args.get("action").and_then(Value::as_str) == Some("list") {
            return self.inner.run(args, ctx).await;
        }
        // What changed is read from the entries before and after, whatever
        // the call looked like (one edit, a batch, edits by text); a write
        // that waits for the user's approval changes nothing yet.
        let before = self.entries(ctx).await;
        let out = self.inner.run(args, ctx).await?;
        if out.is_error {
            return Ok(out);
        }
        let after = self.entries(ctx).await;
        let changes = changes(&before, &after);
        if !changes.is_empty()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let provider = self.provider.clone();
            // A provider that is down misses the entry; the built-in memory
            // has it, and the next exchange reaches the provider anyway.
            runtime.spawn(async move {
                for (action, scope, text) in changes {
                    let _ = provider.mirror(action, scope, &text).await;
                }
            });
        }
        Ok(out)
    }
}

/// The memory scopes, as the tool names them.
const SCOPES: [&str; 2] = ["memory", "user"];

impl MirroredMemory {
    /// Every entry, by scope, as the tool lists them (`N. text`).
    async fn entries(&self, ctx: &ToolContext) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        for scope in SCOPES {
            let listed = self
                .inner
                .run(serde_json::json!({"action": "list", "scope": scope}), ctx)
                .await;
            let Ok(listed) = listed else { continue };
            if listed.is_error {
                continue;
            }
            for line in listed.content.lines() {
                let Some((number, text)) = line.split_once(". ") else {
                    continue;
                };
                if number.trim().chars().all(|c| c.is_ascii_digit()) && !text.trim().is_empty() {
                    out.push((scope, text.trim().to_string()));
                }
            }
        }
        out
    }
}

/// What to mirror for a change from `before` to `after`: each entry gone is
/// a `remove`; each new one an `add`, or a `replace` when its scope also
/// lost one.
fn changes(
    before: &[(&'static str, String)],
    after: &[(&'static str, String)],
) -> Vec<(&'static str, &'static str, String)> {
    let mut out = Vec::new();
    for scope in SCOPES {
        let old: Vec<&String> = before
            .iter()
            .filter(|(s, _)| *s == scope)
            .map(|(_, t)| t)
            .collect();
        let new: Vec<&String> = after
            .iter()
            .filter(|(s, _)| *s == scope)
            .map(|(_, t)| t)
            .collect();
        let gone: Vec<&String> = old.iter().filter(|t| !new.contains(t)).copied().collect();
        for text in &gone {
            out.push(("remove", scope, (*text).clone()));
        }
        for text in new.iter().filter(|t| !old.contains(t)) {
            let action = if gone.is_empty() { "add" } else { "replace" };
            out.push((action, scope, (*text).clone()));
        }
    }
    out
}
