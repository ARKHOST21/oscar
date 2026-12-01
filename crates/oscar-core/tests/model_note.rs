//! The model is told which model it runs on, so "which model are you?" has
//! a true answer on every surface.

use async_trait::async_trait;
use oscar_core::{
    Agent, AlwaysAllow, Completion, CompletionRequest, DeltaSink, Message, Provider, ProviderError,
    StopReason, ToolContext, Usage,
};
use std::sync::{Arc, Mutex};

struct Capture(Arc<Mutex<String>>);

#[async_trait]
impl Provider for Capture {
    fn name(&self) -> &str {
        "capture"
    }
    async fn complete(
        &self,
        r: CompletionRequest,
        _s: DeltaSink,
    ) -> Result<Completion, ProviderError> {
        *self.0.lock().unwrap() = r.messages[0].content.clone();
        Ok(Completion {
            message: Message::assistant("ok", Vec::new()),
            usage: Usage::default(),
            stop: StopReason::EndTurn,
        })
    }
}

#[tokio::test]
async fn the_system_prompt_names_the_model_and_provider() {
    let seen = Arc::new(Mutex::new(String::new()));
    let mut agent = Agent::new(
        Capture(seen.clone()),
        oscar_core::tool::Registry::new(),
        AlwaysAllow,
        "deepseek-v4.1-flash",
        "You are Oscar.",
        ToolContext::new(std::env::temp_dir()),
    )
    .with_provider_label("opencode-go");
    agent.run("which model are you?", None).await.unwrap();
    let system = seen.lock().unwrap().clone();
    assert!(system.starts_with("You are Oscar."), "{system}");
    assert!(
        system.contains("running on the model `deepseek-v4.1-flash` via opencode-go"),
        "{system}"
    );
}

/// A tool with nothing to it but its name.
struct Named(&'static str);

#[async_trait]
impl oscar_core::Tool for Named {
    fn spec(&self) -> oscar_core::ToolSpec {
        oscar_core::ToolSpec {
            name: self.0.into(),
            description: "x".into(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
            needs_approval: false,
        }
    }
    async fn run(
        &self,
        _args: serde_json::Value,
        _ctx: &ToolContext,
    ) -> Result<oscar_core::ToolOutput, oscar_core::ToolError> {
        Ok(oscar_core::ToolOutput::ok("ran"))
    }
}

async fn system_with(tools: impl oscar_core::Toolbox + 'static) -> String {
    let seen = Arc::new(Mutex::new(String::new()));
    let mut agent = Agent::new(
        Capture(seen.clone()),
        tools,
        AlwaysAllow,
        "some-model",
        "You are Oscar.",
        ToolContext::new(std::env::temp_dir()),
    );
    agent.run("hello", None).await.unwrap();
    seen.lock().unwrap().clone()
}

/// A note that goes with a tool is in the system prompt when that tool is
/// offered, once however many tools carry it, and not otherwise — also
/// behind a toolbox that narrows what is offered.
#[tokio::test]
async fn a_tools_note_is_in_the_prompt_only_while_the_tool_is_offered() {
    const NOTE: &str = "Notes test: write `ref:<path>` to pass a file.";
    const OTHER: &str = "Notes test: another thing to know.";
    oscar_core::tool::set_tool_note("notes_test_a", Some(NOTE));
    oscar_core::tool::set_tool_note("notes_test_b", Some(NOTE));
    oscar_core::tool::set_tool_note("notes_test_c", Some(OTHER));
    let registry = || {
        oscar_core::tool::Registry::new()
            .with(Named("notes_test_a"))
            .with(Named("notes_test_b"))
            .with(Named("notes_test_c"))
            .with(Named("notes_test_plain"))
    };

    let system = system_with(registry()).await;
    assert_eq!(system.matches(NOTE).count(), 1, "{system}");
    assert_eq!(system.matches(OTHER).count(), 1, "{system}");
    assert!(
        system.starts_with(&format!(
            "You are Oscar.\n\n{NOTE}\n\n{OTHER}\n\nYou are running"
        )),
        "{system}"
    );

    // Without the tools: no note.
    let plain = oscar_core::tool::Registry::new().with(Named("notes_test_plain"));
    let system = system_with(plain).await;
    assert!(!system.contains("Notes test"), "{system}");
    let system = system_with(oscar_core::tool::Registry::new()).await;
    assert!(!system.contains("Notes test"), "{system}");

    // A helper given part of the tools gets the notes of that part.
    let only = |names: &[&str]| {
        oscar_core::Only::new(
            Arc::new(registry()) as Arc<dyn oscar_core::Toolbox>,
            names.iter().copied(),
        )
    };
    let system = system_with(only(&["notes_test_b", "notes_test_plain"])).await;
    assert_eq!(system.matches(NOTE).count(), 1, "{system}");
    assert!(!system.contains(OTHER), "{system}");
    let system = system_with(only(&["notes_test_plain"])).await;
    assert!(!system.contains("Notes test"), "{system}");
    let without = oscar_core::Without::new(
        Arc::new(registry()) as Arc<dyn oscar_core::Toolbox>,
        ["notes_test_a", "notes_test_b"],
    );
    let system = system_with(without).await;
    assert!(!system.contains(NOTE), "{system}");
    assert!(system.contains(OTHER), "{system}");

    // Taken back: gone from the next request.
    oscar_core::tool::set_tool_note("notes_test_a", None);
    oscar_core::tool::set_tool_note("notes_test_b", None);
    let system = system_with(registry()).await;
    assert!(!system.contains(NOTE), "{system}");
    assert_eq!(
        oscar_core::tool::tool_notes(["notes_test_a", "notes_test_c", "notes_test_c"]),
        [OTHER]
    );
}
