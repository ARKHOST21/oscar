//! What sits between Oscar and an external memory provider.
//!
//! - [`Scrubbed`]: every text sent to the provider — the recall query, each
//!   exchange, a conversation at its end or before compression, a mirrored
//!   memory entry, and the arguments of the provider's own tools — goes
//!   through the redactor first (`oscar_core::redact`), so a secret typed
//!   into a chat or printed by a tool does not end up in someone else's
//!   memory store.
//! - [`MirroredMemory`]: the built-in `memory` tool, with each successful
//!   add, replace and remove passed on to the provider (`memory_mirror`, on
//!   by default when a provider is active), in the background.

#![forbid(unsafe_code)]

use crate::memory_kit::ExternalMemory;
use async_trait::async_trait;
use oscar_core::memory_provider::{MemoryProvider, Recall};
use oscar_core::{Message, Tool, ToolContext, ToolError, ToolOutput, ToolSpec, redact};
use serde_json::Value;
use std::sync::Arc;

/// A provider whose every input is scrubbed of secrets.
pub struct Scrubbed {
    inner: Arc<dyn ExternalMemory>,
}

impl Scrubbed {
    pub fn new(inner: Arc<dyn ExternalMemory>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

/// `messages` with their text redacted.
pub fn scrub_messages(messages: &[Message]) -> Vec<Message> {
    messages
        .iter()
        .map(|m| {
            let mut m = m.clone();
            m.content = redact(&m.content);
            m
        })
        .collect()
}

/// Every string in `value`, redacted.
pub fn scrub_value(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact(s)),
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
        self.inner.prefetch(&redact(query), session).await
    }

    async fn sync_turn(
        &self,
        user: &str,
        assistant: &str,
        session: Option<&str>,
    ) -> Result<(), String> {
        self.inner
            .sync_turn(&redact(user), &redact(assistant), session)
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
        self.inner.mirror(action, scope, &redact(text)).await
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

/// A provider tool whose arguments are scrubbed before it runs.
struct ScrubArgs(Box<dyn Tool>);

#[async_trait]
impl Tool for ScrubArgs {
    fn spec(&self) -> ToolSpec {
        self.0.spec()
    }

    fn parallel_safe(&self, args: &Value) -> bool {
        self.0.parallel_safe(args)
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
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
