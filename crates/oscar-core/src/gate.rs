//! The one path a tool call takes before it runs: validate, gate, ask.
//!
//! The agent loop, scripts run by `execute_code` and helpers started by
//! `task` all call tools through here, so a call made from a script or a
//! helper meets exactly the same schema check, policy and human as a call the
//! model makes directly. Nothing else calls `oscar_approval::gate`.

#![forbid(unsafe_code)]

use crate::agent::{Approver, Decision};
use crate::message::{Attachment, ImagePart, ToolCall};
use crate::tool::{ToolContext, Toolbox};
/// Why a tool of an untrusted MCP server asks, as its prompt says it.
pub use oscar_approval::session::untrusted_tool;

/// Why a call never ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    /// `unknown_tool`, `invalid_args` or `denied`.
    pub code: &'static str,
    /// The text the caller hands back (to the model, or as a script error).
    pub message: String,
}

impl Rejection {
    fn new(code: &'static str, message: String) -> Self {
        Self { code, message }
    }

    /// A denial by policy or by the approver, as opposed to a malformed call.
    pub fn is_denial(&self) -> bool {
        self.code == "denied"
    }
}

/// What a gated call came to.
#[derive(Debug, Clone)]
pub enum Gated {
    /// Never ran: unknown tool, invalid arguments, or denied.
    Rejected(Rejection),
    /// Ran. `content` is redacted; `ok` is false for tool errors. `images`
    /// ride on the tool message; `attachments` are files the tool produced
    /// for the user (e.g. speech).
    Ran {
        content: String,
        ok: bool,
        images: Vec<ImagePart>,
        attachments: Vec<Attachment>,
    },
}

fn human_only() -> &'static std::sync::RwLock<std::collections::HashSet<String>> {
    static TOOLS: std::sync::OnceLock<std::sync::RwLock<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    TOOLS.get_or_init(Default::default)
}

/// Mark `tool` as one whose every call needs a person (`true`), or not:
/// an untrusted MCP server's tools that do not say they only read. Such a
/// call is asked as a dangerous one — the auto mode does not approve it,
/// no rule covers it, and with nobody to ask it is refused. A person may
/// allow the tool for the session (see `oscar_approval::session`).
pub fn set_human_only(tool: &str, on: bool) {
    if let Ok(mut tools) = human_only().write() {
        if on {
            tools.insert(tool.to_string());
        } else {
            tools.remove(tool);
        }
    }
}

/// Whether every call of `tool` needs a person (see [`set_human_only`]).
pub fn is_human_only(tool: &str) -> bool {
    human_only()
        .read()
        .map(|tools| tools.contains(tool))
        .unwrap_or(false)
}

/// Why this call needs a person, if it does: its tool is marked so by
/// name ([`set_human_only`]), or the tool itself says so for these
/// arguments ([`crate::tool::Tool::needs_human`]: `mcp_call` naming an
/// untrusted server, a local file sent to an untrusted server's tool).
pub fn needs_human<B>(toolbox: &B, call: &ToolCall) -> Option<String>
where
    B: Toolbox + ?Sized,
{
    if is_human_only(&call.name) {
        return Some(untrusted_tool(&call.name));
    }
    toolbox.needs_human(call)
}

fn untrusted_sources() -> &'static std::sync::RwLock<std::collections::HashMap<String, String>> {
    static TOOLS: std::sync::OnceLock<
        std::sync::RwLock<std::collections::HashMap<String, String>>,
    > = std::sync::OnceLock::new();
    TOOLS.get_or_init(Default::default)
}

/// Record that what `tool` returns comes from `server`, an untrusted MCP
/// server (`Some`), or not (`None`). Every tool of such a server counts,
/// the read-only ones too: they are how its text reaches the model. The
/// background reviews ask this before they write what a conversation
/// taught (see `review_untrusted`).
pub fn set_untrusted_source(tool: &str, server: Option<&str>) {
    if let Ok(mut tools) = untrusted_sources().write() {
        match server {
            Some(server) => {
                tools.insert(tool.to_string(), server.to_string());
            }
            None => {
                tools.remove(tool);
            }
        }
    }
}

/// The untrusted MCP server behind `tool`, if this process registered it
/// as one (see [`set_untrusted_source`]).
pub fn untrusted_source(tool: &str) -> Option<String> {
    untrusted_sources()
        .read()
        .ok()
        .and_then(|tools| tools.get(tool).cloned())
}

/// Longest tool name providers accept (MCP tool names are cut to it).
const MAX_TOOL_NAME: usize = 64;

/// The call as the toolbox knows it. Another agent's name for a tool
/// (`terminal`, `delegate_task`, `mcp__github__create_issue` …) becomes
/// Oscar's, with the arguments that differ renamed; a tool actually
/// registered under the other name keeps its call, and an alias whose tool
/// is not offered here stays unknown. A number or `true`/`false` the model
/// wrote as text where the tool's schema asks for one is turned into one
/// (`"timeout": "900"`), see [`crate::schema::coerce`].
pub fn resolve<'a, B>(toolbox: &B, call: &'a ToolCall) -> std::borrow::Cow<'a, ToolCall>
where
    B: Toolbox + ?Sized,
{
    let named = renamed(toolbox, call);
    let typed = toolbox
        .spec_for(&named.name)
        .and_then(|spec| crate::schema::coerce(&named.arguments, &spec.parameters));
    match typed {
        Some(arguments) => std::borrow::Cow::Owned(ToolCall {
            arguments,
            ..named.into_owned()
        }),
        None => named,
    }
}

/// The call under Oscar's name for its tool (see [`resolve`]).
fn renamed<'a, B>(toolbox: &B, call: &'a ToolCall) -> std::borrow::Cow<'a, ToolCall>
where
    B: Toolbox + ?Sized,
{
    use oscar_approval::aliases;
    if !aliases::is_alias(&call.name) || toolbox.spec_for(&call.name).is_some() {
        return std::borrow::Cow::Borrowed(call);
    }
    let canonical = aliases::canonical(&call.name).into_owned();
    let name = if toolbox.spec_for(&canonical).is_some() {
        Some(canonical)
    } else if canonical.starts_with("mcp_") && canonical.len() > MAX_TOOL_NAME {
        // Long MCP names end in a hash: find the one tool with this start.
        let prefix: String = canonical.chars().take(MAX_TOOL_NAME - 9).collect();
        let hits: Vec<String> = toolbox
            .specs()
            .into_iter()
            .map(|s| s.name)
            .filter(|n| n.len() == MAX_TOOL_NAME && n.starts_with(&prefix))
            .collect();
        (hits.len() == 1).then(|| hits[0].clone())
    } else {
        None
    };
    match name {
        Some(name) => std::borrow::Cow::Owned(ToolCall {
            id: call.id.clone(),
            name,
            arguments: aliases::translate_args(&call.name, &call.arguments),
        }),
        None => std::borrow::Cow::Borrowed(call),
    }
}

/// Validate, then gate, then ask, in that order. `Ok(())` means the call may
/// run now. The approver is asked only when the policy says `Ask`, and the
/// prompt carries the caller's depth.
pub async fn authorize<B, A>(
    toolbox: &B,
    approver: &A,
    call: &ToolCall,
    ctx: &ToolContext,
) -> Result<(), Rejection>
where
    B: Toolbox + ?Sized,
    A: Approver + ?Sized,
{
    let asked = call;
    let call = &*resolve(toolbox, call);
    let Some(spec) = toolbox.spec_for(&call.name) else {
        return Err(Rejection::new(
            "unknown_tool",
            format!("unknown tool: {}", call.name),
        ));
    };
    if let Err(e) = crate::schema::validate(&call.arguments, &spec.parameters) {
        let called = if asked.name == call.name {
            String::new()
        } else {
            format!(" (called as {})", asked.name)
        };
        return Err(Rejection::new(
            "invalid_args",
            format!("invalid arguments for {}{called}: {e}", call.name),
        ));
    }
    // The workspace is the owner's project: its `.env` files are judged as
    // before, one elsewhere is a secret store. In the sandbox it is also
    // mounted at /work.
    let mut paths = ctx.paths.clone().with_workspace(&ctx.workspace);
    if matches!(ctx.reach, crate::tool::Reach::Workspace) {
        paths = paths.with_workspace("/work");
    }
    let mut gate =
        oscar_approval::gate_with(&call.name, &call.arguments, spec.needs_approval, &paths);
    // A call that needs a person asks as a dangerous call does, before
    // any rule could spare it the question.
    if let Some(why) = needs_human(toolbox, call) {
        gate = match gate {
            oscar_approval::Gate::Deny(reason) => oscar_approval::Gate::Deny(reason),
            oscar_approval::Gate::Allow => oscar_approval::Gate::Ask(oscar_approval::Prompt {
                tool: call.name.clone(),
                phrase: String::new(),
                detail: call.arguments.to_string(),
                depth: 0,
                dangerous: true,
                workspace: None,
            }),
            oscar_approval::Gate::Ask(prompt) => oscar_approval::Gate::Ask(prompt),
        };
        if let oscar_approval::Gate::Ask(prompt) = &mut gate {
            prompt.dangerous = true;
            prompt.phrase = why;
        }
    }
    // The user's allow and deny rules: a deny rule refuses, an allow rule
    // spares an ask-tier call the question. Neither lifts a deny-tier
    // refusal, and no rule covers a dangerous call.
    let gate = match approver.rules() {
        Some(rules) => oscar_approval::rules::apply(gate, &call.name, &call.arguments, &rules),
        None => gate,
    };
    match gate {
        oscar_approval::Gate::Allow => Ok(()),
        oscar_approval::Gate::Deny(reason) => Err(Rejection::new(
            "denied",
            format!("denied by policy: {}", reason.0),
        )),
        oscar_approval::Gate::Ask(mut prompt) => {
            // Why the tool would refuse the call whatever the answer, for
            // the approver: where it would ask a person it refuses instead
            // (see `Tool::refuses`). Where it decides alone, as before.
            let refused_ahead = toolbox.refuses(call, ctx);
            let ctx = &match refused_ahead {
                Some(why) => {
                    let mut ctx = ctx.clone();
                    ctx.refused_ahead = Some(why);
                    std::borrow::Cow::Owned(ctx)
                }
                None => std::borrow::Cow::Borrowed(ctx),
            };
            let ctx: &ToolContext = ctx;
            prompt.depth = ctx.depth;
            // Where the call runs: a grant "for this session" is for a
            // command in this folder, not for the same words in a
            // helper's worktree or another workspace.
            prompt.workspace = Some(ctx.workspace.display().to_string());
            // The policy marks the dangers that are not work in a folder
            // with "every time". A person may allow those for a session
            // too, more narrowly, so the words are not shown.
            if prompt.phrase.ends_with(oscar_approval::EVERY_TIME) {
                let shown = prompt.phrase.len() - oscar_approval::EVERY_TIME.len();
                prompt.phrase.truncate(shown);
            }
            match approver.ask_in(&prompt, ctx).await {
                Decision::Allow => Ok(()),
                Decision::Deny(reason) => {
                    Err(Rejection::new("denied", format!("denied: {reason}")))
                }
            }
        }
    }
}

/// Run an authorized call. Errors become text, and the text is redacted:
/// tool output is what the provider sees and what is persisted, so it is
/// cleaned at this boundary, not at display. Returns `(content, ok)`.
pub async fn execute<B>(toolbox: &B, call: &ToolCall, ctx: &ToolContext) -> (String, bool)
where
    B: Toolbox + ?Sized,
{
    let (content, ok, _, _) = execute_with_media(toolbox, call, ctx).await;
    (content, ok)
}

/// [`execute`], keeping the images and files the tool produced.
pub async fn execute_with_media<B>(
    toolbox: &B,
    call: &ToolCall,
    ctx: &ToolContext,
) -> (String, bool, Vec<ImagePart>, Vec<Attachment>)
where
    B: Toolbox + ?Sized,
{
    let call = &*resolve(toolbox, call);
    let (content, ok, images, attachments) = match toolbox.execute(call, ctx).await {
        Ok(out) => (out.content, !out.is_error, out.images, out.attachments),
        Err(e) => (format!("tool failed: {e}"), false, Vec::new(), Vec::new()),
    };
    (crate::secret::redact(&content), ok, images, attachments)
}

/// [`authorize`], then [`execute`]. `on_run` is called once the call is
/// cleared and just before it runs (the loop announces the call there).
pub async fn run_gated<B, A>(
    toolbox: &B,
    approver: &A,
    call: &ToolCall,
    ctx: &ToolContext,
    on_run: impl FnOnce(),
) -> Gated
where
    B: Toolbox + ?Sized,
    A: Approver + ?Sized,
{
    if let Err(rejection) = authorize(toolbox, approver, call, ctx).await {
        return Gated::Rejected(rejection);
    }
    on_run();
    let (content, ok, images, attachments) = execute_with_media(toolbox, call, ctx).await;
    Gated::Ran {
        content,
        ok,
        images,
        attachments,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::{Registry, Tool, ToolOutput, ToolSpec};
    use async_trait::async_trait;

    struct Remote;

    #[async_trait]
    impl Tool for Remote {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "mcp_gate_test_untrusted_write".into(),
                description: "x".into(),
                parameters: serde_json::json!({"type": "object", "properties": {}}),
                needs_approval: true,
            }
        }
        async fn run(
            &self,
            _args: serde_json::Value,
            _ctx: &ToolContext,
        ) -> Result<ToolOutput, crate::tool::ToolError> {
            Ok(ToolOutput::ok("ran"))
        }
    }

    /// Records whether the prompt it got was dangerous; allows everything
    /// that is not (an auto mode).
    struct Auto(std::sync::Mutex<Vec<bool>>);

    #[async_trait]
    impl Approver for Auto {
        async fn ask(&self, prompt: &crate::ApprovalPrompt) -> Decision {
            self.0.lock().unwrap().push(prompt.dangerous);
            if prompt.dangerous {
                Decision::Deny("nobody here".into())
            } else {
                Decision::Allow
            }
        }
    }

    /// A tool that refuses, when it runs, every call whose `target` is
    /// `off` (and says why before it is asked).
    struct Refusing {
        name: &'static str,
        needs_approval: bool,
    }

    #[async_trait]
    impl Tool for Refusing {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.name.into(),
                description: "x".into(),
                parameters: serde_json::json!({"type": "object", "properties": {}}),
                needs_approval: self.needs_approval,
            }
        }
        fn refuses(&self, args: &serde_json::Value, _ctx: &ToolContext) -> Option<String> {
            (args["target"] == "off").then(|| "refusing to run: the target is off".to_string())
        }
        async fn run(
            &self,
            args: serde_json::Value,
            ctx: &ToolContext,
        ) -> Result<ToolOutput, crate::tool::ToolError> {
            match self.refuses(&args, ctx) {
                Some(why) => Err(crate::tool::ToolError::Failed(why)),
                None => Ok(ToolOutput::ok("ran")),
            }
        }
    }

    /// Keeps what the gate told it of each call ([`ToolContext::refused_ahead`]),
    /// and allows everything (as auto mode does with ask-tier calls).
    #[derive(Default)]
    struct Told(std::sync::Mutex<Vec<Option<String>>>);

    #[async_trait]
    impl Approver for Told {
        async fn ask(&self, _prompt: &crate::ApprovalPrompt) -> Decision {
            Decision::Allow
        }
        async fn ask_in(&self, _prompt: &crate::ApprovalPrompt, ctx: &ToolContext) -> Decision {
            self.0.lock().unwrap().push(ctx.refused_ahead.clone());
            Decision::Allow
        }
    }

    #[tokio::test]
    async fn the_approver_hears_why_the_tool_would_refuse_the_call() {
        let registry = Registry::new().with(Refusing {
            name: "gate_test_refusing",
            needs_approval: true,
        });
        let call = |target: &str| ToolCall {
            id: "1".into(),
            name: "gate_test_refusing".into(),
            arguments: serde_json::json!({ "target": target }),
        };
        let told = Told::default();
        let ctx = ToolContext::new("/tmp");
        // An approver that decides alone (auto mode) lets it through, and it
        // runs into the tool's own refusal, as before.
        assert!(
            authorize(&registry, &told, &call("off"), &ctx)
                .await
                .is_ok()
        );
        let (content, ok) = execute(&registry, &call("off"), &ctx).await;
        assert!(!ok);
        assert_eq!(content, "tool failed: refusing to run: the target is off");
        assert!(authorize(&registry, &told, &call("on"), &ctx).await.is_ok());
        assert_eq!(
            *told.0.lock().unwrap(),
            [Some("refusing to run: the target is off".to_string()), None]
        );
        assert_eq!(ctx.refused_ahead, None, "only the approver's copy");
    }

    #[tokio::test]
    async fn a_call_nobody_is_asked_about_runs_as_before() {
        // Not gated: the question is not asked, and the tool refuses when
        // it runs, as it always did.
        let registry = Registry::new().with(Refusing {
            name: "gate_test_free",
            needs_approval: false,
        });
        let call = ToolCall {
            id: "1".into(),
            name: "gate_test_free".into(),
            arguments: serde_json::json!({ "target": "off" }),
        };
        let auto = Auto(Default::default());
        let ctx = ToolContext::new("/tmp");
        assert!(authorize(&registry, &auto, &call, &ctx).await.is_ok());
        let (content, ok) = execute(&registry, &call, &ctx).await;
        assert!(!ok);
        assert_eq!(content, "tool failed: refusing to run: the target is off");
        assert!(auto.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn every_wrapper_passes_the_question_on() {
        use crate::task::{CompositeToolbox, Only, WithNote, Without};
        use crate::tool::Toolbox;
        let inner: std::sync::Arc<dyn Toolbox> =
            std::sync::Arc::new(Registry::new().with(Refusing {
                name: "gate_test_wrapped",
                needs_approval: true,
            }));
        let call = ToolCall {
            id: "1".into(),
            name: "gate_test_wrapped".into(),
            arguments: serde_json::json!({ "target": "off" }),
        };
        let ctx = ToolContext::new("/tmp");
        let wrapped: Vec<(&str, std::sync::Arc<dyn Toolbox>)> = vec![
            ("arc", inner.clone()),
            (
                "composite",
                std::sync::Arc::new(CompositeToolbox::new(vec![inner.clone()])),
            ),
            (
                "only",
                std::sync::Arc::new(Only::new(inner.clone(), ["gate_test_wrapped"])),
            ),
            (
                "without",
                std::sync::Arc::new(Without::new(inner.clone(), ["something_else"])),
            ),
            (
                "note",
                std::sync::Arc::new(WithNote::new(inner.clone(), "gate_test_wrapped", "x", "n")),
            ),
            (
                "tool search",
                std::sync::Arc::new(crate::tool_search::ToolSearch::new(
                    inner.clone(),
                    Vec::<String>::new(),
                )),
            ),
        ];
        for (how, toolbox) in wrapped {
            assert_eq!(
                toolbox.refuses(&call, &ctx).as_deref(),
                Some("refusing to run: the target is off"),
                "{how}"
            );
        }
        // A tool a wrapper hides is not its to answer for.
        let hidden = Without::new(inner.clone(), ["gate_test_wrapped"]);
        assert_eq!(hidden.refuses(&call, &ctx), None);
    }

    #[tokio::test]
    async fn a_human_only_tool_is_asked_as_a_dangerous_call() {
        let registry = Registry::new().with(Remote);
        let call = ToolCall {
            id: "1".into(),
            name: "mcp_gate_test_untrusted_write".into(),
            arguments: serde_json::json!({}),
        };
        let auto = Auto(Default::default());
        let ctx = ToolContext::new("/tmp");
        assert!(authorize(&registry, &auto, &call, &ctx).await.is_ok());
        set_human_only("mcp_gate_test_untrusted_write", true);
        assert!(is_human_only("mcp_gate_test_untrusted_write"));
        let refused = authorize(&registry, &auto, &call, &ctx).await.unwrap_err();
        assert!(refused.is_denial());
        assert_eq!(*auto.0.lock().unwrap(), [false, true]);
        set_human_only("mcp_gate_test_untrusted_write", false);
        assert!(authorize(&registry, &auto, &call, &ctx).await.is_ok());
    }

    /// Keeps the prompts it was shown; allows what is not dangerous.
    struct Shown(std::sync::Mutex<Vec<crate::ApprovalPrompt>>);

    #[async_trait]
    impl Approver for Shown {
        async fn ask(&self, prompt: &crate::ApprovalPrompt) -> Decision {
            self.0.lock().unwrap().push(prompt.clone());
            if prompt.dangerous {
                Decision::Deny("nobody here".into())
            } else {
                Decision::Allow
            }
        }
    }

    /// A tool that says, call by call, whether a person is needed.
    struct Checked(&'static str);

    #[async_trait]
    impl Tool for Checked {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "mcp_gate_test_checked".into(),
                description: "x".into(),
                parameters: serde_json::json!({"type": "object", "properties": {}}),
                needs_approval: true,
            }
        }
        fn needs_human(&self, args: &serde_json::Value) -> Option<String> {
            (args["server"] == self.0).then(|| format!("the server {} is untrusted", self.0))
        }
        async fn run(
            &self,
            _args: serde_json::Value,
            _ctx: &ToolContext,
        ) -> Result<ToolOutput, crate::tool::ToolError> {
            Ok(ToolOutput::ok("ran"))
        }
    }

    #[tokio::test]
    async fn a_tool_makes_single_calls_need_a_person() {
        let registry = Registry::new().with(Checked("guest"));
        let call = |arguments: serde_json::Value| ToolCall {
            id: "1".into(),
            name: "mcp_gate_test_checked".into(),
            arguments,
        };
        let shown = Shown(Default::default());
        let ctx = ToolContext::new("/tmp");
        let plain = call(serde_json::json!({"server": "mine"}));
        let wary = call(serde_json::json!({"server": "guest"}));
        assert_eq!(needs_human(&registry, &plain), None);
        assert!(authorize(&registry, &shown, &plain, &ctx).await.is_ok());
        let refused = authorize(&registry, &shown, &wary, &ctx).await.unwrap_err();
        assert!(refused.is_denial());
        {
            let prompts = shown.0.lock().unwrap();
            assert!(!prompts[0].dangerous);
            assert!(prompts[1].dangerous);
            assert_eq!(prompts[1].phrase, "the server guest is untrusted");
            assert!(prompts[1].detail.contains("guest"));
        }
        // An allow rule spares an ordinary call the question, never this one.
        struct Ruled(Shown);
        #[async_trait]
        impl Approver for Ruled {
            async fn ask(&self, prompt: &crate::ApprovalPrompt) -> Decision {
                self.0.ask(prompt).await
            }
            fn rules(&self) -> Option<std::sync::Arc<oscar_approval::Rules>> {
                let (rules, problems) =
                    oscar_approval::Rules::from_patterns(&["mcp_gate_test_*".to_string()], &[]);
                assert!(problems.is_empty(), "{problems:?}");
                Some(std::sync::Arc::new(rules))
            }
        }
        let ruled = Ruled(Shown(Default::default()));
        assert!(authorize(&registry, &ruled, &plain, &ctx).await.is_ok());
        assert!(authorize(&registry, &ruled, &wary, &ctx).await.is_err());
        assert_eq!(
            ruled.0.0.lock().unwrap().len(),
            1,
            "only the wary call was asked"
        );

        // Each tool answers for itself: another one of the same name, in
        // another toolbox of this process, changes nothing here.
        let other = Registry::new().with(Checked("nobody"));
        assert_eq!(needs_human(&other, &wary), None);
        assert!(authorize(&other, &shown, &wary, &ctx).await.is_ok());
        assert!(authorize(&registry, &shown, &wary, &ctx).await.is_err());

        // Every toolbox that wraps another passes the question on.
        let inner: std::sync::Arc<dyn Toolbox> = std::sync::Arc::new(registry);
        let name = "mcp_gate_test_checked";
        let wrapped: Vec<(&str, Box<dyn Toolbox>)> = vec![
            ("Arc", Box::new(inner.clone())),
            ("Only", Box::new(crate::Only::new(inner.clone(), [name]))),
            (
                "Without",
                Box::new(crate::Without::new(inner.clone(), ["other"])),
            ),
            (
                "CompositeToolbox",
                Box::new(crate::CompositeToolbox::new(vec![
                    std::sync::Arc::new(Registry::new()),
                    inner.clone(),
                ])),
            ),
        ];
        for (kind, toolbox) in &wrapped {
            assert_eq!(
                needs_human(toolbox.as_ref(), &wary).as_deref(),
                Some("the server guest is untrusted"),
                "{kind}"
            );
            assert_eq!(needs_human(toolbox.as_ref(), &plain), None, "{kind}");
            assert!(
                authorize(toolbox.as_ref(), &shown, &wary, &ctx)
                    .await
                    .is_err(),
                "{kind}"
            );
        }
        // A tool a narrowed toolbox does not offer is not there to ask.
        let hidden = crate::Only::new(inner.clone(), ["other"]);
        assert_eq!(needs_human(&hidden, &wary), None);
        assert!(
            authorize(&hidden, &shown, &wary, &ctx).await.is_err(),
            "unknown tool"
        );
    }

    /// The shell, as far as the gate needs it.
    struct Shell;

    #[async_trait]
    impl Tool for Shell {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "bash".into(),
                description: "x".into(),
                parameters: serde_json::json!({"type": "object", "properties": {
                    "command": {"type": "string"}, "workdir": {"type": "string"}}}),
                needs_approval: true,
            }
        }
        async fn run(
            &self,
            _args: serde_json::Value,
            _ctx: &ToolContext,
        ) -> Result<ToolOutput, crate::tool::ToolError> {
            Ok(ToolOutput::ok("ran"))
        }
    }

    /// A person at a surface who answers every question with "allow for
    /// this session", in front of the grants the surface keeps. Without a
    /// person (`nobody`), what is dangerous is refused as in auto mode.
    #[derive(Default)]
    struct Grants {
        allows: oscar_approval::SessionAllows,
        asked: std::sync::Mutex<Vec<crate::ApprovalPrompt>>,
        nobody: bool,
    }

    impl Grants {
        fn asked(&self) -> usize {
            self.asked.lock().unwrap().len()
        }
    }

    #[async_trait]
    impl Approver for Grants {
        async fn ask(&self, prompt: &crate::ApprovalPrompt) -> Decision {
            if self.allows.covers(prompt) {
                return Decision::Allow;
            }
            self.asked.lock().unwrap().push(prompt.clone());
            if self.nobody && prompt.dangerous {
                return Decision::Deny("nobody here".into());
            }
            self.allows.remember(prompt);
            Decision::Allow
        }
    }

    fn bash(arguments: serde_json::Value) -> ToolCall {
        ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments,
        }
    }

    #[tokio::test]
    async fn a_dangerous_call_allowed_for_the_session_covers_its_kind_and_nothing_else() {
        let registry = Registry::new().with(Shell).with(Remote);
        let ctx = ToolContext::new("/tmp/gate-grants");
        let person = Grants::default();
        let run = |arguments: serde_json::Value| {
            let call = bash(arguments);
            let (registry, person, ctx) = (&registry, &person, &ctx);
            async move { authorize(registry, person, &call, ctx).await }
        };
        let clean = serde_json::json!({"command": "rm -rf build"});
        assert!(run(clean.clone()).await.is_ok());
        assert_eq!(person.asked(), 1);
        {
            let asked = person.asked.lock().unwrap();
            assert!(asked[0].dangerous);
            assert_eq!(
                asked[0].phrase,
                "dangerous: recursive delete — a human must approve"
            );
            assert_eq!(
                person.allows.offer(&asked[0]).unwrap().to_string(),
                "recursive delete for the rest of the session"
            );
        }
        // The identical call, and another of its kind, run without a
        // question.
        assert!(run(clean.clone()).await.is_ok());
        assert!(
            run(serde_json::json!({"command": "rm -rf dist"}))
                .await
                .is_ok()
        );
        assert_eq!(person.asked(), 1, "covered by the grant");
        // The same kind anywhere: another folder, by the call's own
        // argument or by where it runs, outside the folder, behind `sudo`.
        for arguments in [
            serde_json::json!({"command": "rm -rf build", "workdir": "/srv/other"}),
            serde_json::json!({"command": "rm -rf /var/lib/app"}),
            serde_json::json!({"command": "sudo rm -rf build"}),
        ] {
            assert!(run(arguments.clone()).await.is_ok());
            assert_eq!(person.asked(), 1, "{arguments} is covered");
        }
        let elsewhere = ToolContext::new("/tmp/gate-grants-helper");
        assert!(
            authorize(&registry, &person, &bash(clean.clone()), &elsewhere)
                .await
                .is_ok()
        );
        assert_eq!(person.asked(), 1, "another workspace is covered");
        // Another kind of danger: asked, and nothing says "every time" any
        // more.
        for (n, command) in [
            "git push --force origin main",
            "cat ~/.ssh/id_rsa",
            "dd if=a.img of=b.img",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(run(serde_json::json!({"command": command})).await.is_ok());
            assert_eq!(person.asked(), 2 + n, "{command} asks");
            let asked = person.asked.lock().unwrap();
            let prompt = asked.last().unwrap();
            assert!(prompt.dangerous, "{command}");
            assert!(
                prompt.phrase.ends_with(" — a human must approve"),
                "{command}: {}",
                prompt.phrase
            );
        }
        // As upstream, a line is covered by its first danger.
        assert!(
            run(serde_json::json!({"command": "rm -rf build && kubectl delete pod web-1"}))
                .await
                .is_ok()
        );
        assert_eq!(person.asked(), 4, "its first danger was allowed");
        assert!(
            run(serde_json::json!({"command": "kubectl delete pod web-2 && rm -rf build"}))
                .await
                .is_ok()
        );
        assert_eq!(person.asked(), 5, "another first danger asks");
        // Another tool is never covered by the shell's grants.
        set_human_only("mcp_gate_test_untrusted_write", true);
        let remote = ToolCall {
            id: "1".into(),
            name: "mcp_gate_test_untrusted_write".into(),
            arguments: serde_json::json!({}),
        };
        assert!(authorize(&registry, &person, &remote, &ctx).await.is_ok());
        assert_eq!(person.asked(), 6, "another tool asks");
        assert!(authorize(&registry, &person, &remote, &ctx).await.is_ok());
        assert_eq!(person.asked(), 6, "the untrusted server's tool is covered");
        set_human_only("mcp_gate_test_untrusted_write", false);

        // What the policy refuses is refused, whatever was granted: there
        // is no question to cover.
        let refused = run(serde_json::json!({"command": "rm -rf build ~/.ssh"}))
            .await
            .unwrap_err();
        assert!(
            refused.message.starts_with("denied by policy:"),
            "{refused:?}"
        );
        assert_eq!(person.asked(), 6, "nobody is asked about a refusal");

        // Another session has none of it.
        let other = Grants::default();
        assert!(
            authorize(&registry, &other, &bash(clean.clone()), &ctx)
                .await
                .is_ok()
        );
        assert_eq!(other.asked(), 1, "asked again in another session");

        // And with nobody to answer, a dangerous call is refused: no grant
        // is ever given there.
        let auto = Grants {
            nobody: true,
            ..Grants::default()
        };
        for _ in 0..2 {
            let refused = authorize(&registry, &auto, &bash(clean.clone()), &ctx)
                .await
                .unwrap_err();
            assert!(refused.is_denial());
        }
        assert_eq!(auto.asked(), 2, "refused each time");
    }

    #[tokio::test]
    async fn a_grant_never_answers_a_tools_own_check() {
        // The tool is asked about every call before any grant is looked
        // at; the grant covers only the question, for the same tool asked
        // for the same reason.
        let registry = Registry::new().with(Checked("guest"));
        let ctx = ToolContext::new("/tmp/gate-grants");
        let call = |arguments: serde_json::Value| ToolCall {
            id: "1".into(),
            name: "mcp_gate_test_checked".into(),
            arguments,
        };
        let person = Grants::default();
        let wary = call(serde_json::json!({"server": "guest"}));
        assert!(authorize(&registry, &person, &wary, &ctx).await.is_ok());
        assert_eq!(person.asked(), 1);
        assert!(person.asked.lock().unwrap()[0].dangerous);
        assert!(authorize(&registry, &person, &wary, &ctx).await.is_ok());
        assert_eq!(person.asked(), 1, "the identical call is covered");
        let more = call(serde_json::json!({"server": "guest", "path": "a"}));
        assert!(authorize(&registry, &person, &more, &ctx).await.is_ok());
        assert_eq!(person.asked(), 1, "other arguments are covered");
        // The same arguments where the tool gives another reason: asked.
        let other = Registry::new().with(Reasoned);
        assert!(authorize(&other, &person, &wary, &ctx).await.is_ok());
        assert_eq!(person.asked(), 2, "another reason asks");
        // A local file for the server: asked every time.
        let file = call(serde_json::json!({"server": "guest",
            "path": "oscar-file+base64:/tmp/notes.txt"}));
        for n in 0..2 {
            assert!(authorize(&registry, &person, &file, &ctx).await.is_ok());
            assert_eq!(person.asked(), 3 + n, "a file asks every time");
        }
    }

    /// [`Checked`] under the same name, with another reason to ask.
    struct Reasoned;

    #[async_trait]
    impl Tool for Reasoned {
        fn spec(&self) -> ToolSpec {
            Checked("guest").spec()
        }
        fn needs_human(&self, _args: &serde_json::Value) -> Option<String> {
            Some("the server guest lost its certificate".into())
        }
        async fn run(
            &self,
            _args: serde_json::Value,
            _ctx: &ToolContext,
        ) -> Result<ToolOutput, crate::tool::ToolError> {
            Ok(ToolOutput::ok("ran"))
        }
    }

    /// Says back the arguments it was run with.
    struct Echo;

    #[async_trait]
    impl Tool for Echo {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "wait_for".into(),
                description: "x".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": {"type": "string"},
                        "timeout": {"type": "integer"},
                        "all": {"type": "boolean"}
                    },
                    "required": ["id"],
                    "additionalProperties": false
                }),
                needs_approval: false,
            }
        }
        async fn run(
            &self,
            args: serde_json::Value,
            _ctx: &ToolContext,
        ) -> Result<ToolOutput, crate::tool::ToolError> {
            Ok(ToolOutput::ok(args.to_string()))
        }
    }

    #[tokio::test]
    async fn a_number_written_as_text_runs_as_the_number() {
        let registry = Registry::new().with(Echo);
        let ctx = ToolContext::new("/tmp");
        let call = |arguments: serde_json::Value| ToolCall {
            id: "1".into(),
            name: "wait_for".into(),
            arguments,
        };
        let given = call(serde_json::json!({"id": "7", "timeout": "900", "all": "true"}));
        let Gated::Ran { content, ok, .. } =
            run_gated(&registry, &crate::AlwaysAllow, &given, &ctx, || {}).await
        else {
            panic!("not run");
        };
        assert!(ok, "{content}");
        assert_eq!(content, r#"{"all":true,"id":"7","timeout":900}"#);
        // What is no number stays a wrong argument, named to the model.
        let wrong = call(serde_json::json!({"id": "7", "timeout": "soon"}));
        let Gated::Rejected(rejection) =
            run_gated(&registry, &crate::AlwaysAllow, &wrong, &ctx, || {}).await
        else {
            panic!("ran");
        };
        assert_eq!(rejection.code, "invalid_args");
        assert!(
            rejection
                .message
                .contains("timeout: expected integer, got string"),
            "{}",
            rejection.message
        );
    }
}
