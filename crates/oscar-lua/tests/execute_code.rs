//! `execute_code`: scripts call tools through the same gate and approver as
//! direct calls, within their limits.

use async_trait::async_trait;
use oscar_core::{
    Agent, ApprovalPrompt, Approver, Completion, Decision, Message, StopReason, Tool, ToolCall,
    ToolContext, ToolError, ToolOutput, ToolSpec, Toolbox, Usage,
};
use oscar_lua::ExecuteCode;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A tool that records its calls and answers with a fixed behaviour.
struct Fake {
    name: &'static str,
    needs_approval: bool,
    parameters: Value,
    behaviour: Behaviour,
    runs: Arc<Mutex<Vec<Value>>>,
}

#[derive(Clone)]
enum Behaviour {
    Echo,
    Fail(&'static str),
    Sleep(Duration),
}

impl Fake {
    fn new(name: &'static str, behaviour: Behaviour) -> Self {
        Self {
            name,
            needs_approval: false,
            parameters: json!({"type": "object"}),
            behaviour,
            runs: Arc::default(),
        }
    }

    fn asking(mut self) -> Self {
        self.needs_approval = true;
        self
    }

    fn with_parameters(mut self, parameters: Value) -> Self {
        self.parameters = parameters;
        self
    }
}

#[async_trait]
impl Tool for Fake {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.into(),
            description: "test tool".into(),
            parameters: self.parameters.clone(),
            needs_approval: self.needs_approval,
        }
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        self.runs.lock().unwrap().push(args.clone());
        match &self.behaviour {
            Behaviour::Echo => Ok(ToolOutput::ok(format!(
                "{} ran with {}",
                self.name,
                args.get("text").and_then(Value::as_str).unwrap_or("")
            ))),
            Behaviour::Fail(message) => Ok(ToolOutput::error(*message)),
            Behaviour::Sleep(d) => {
                tokio::time::sleep(*d).await;
                Ok(ToolOutput::ok("slept"))
            }
        }
    }
}

/// Records every prompt and answers with a fixed decision, optionally after
/// a delay (a human taking their time).
struct Recorder {
    decision: Decision,
    delay: Duration,
    prompts: Mutex<Vec<ApprovalPrompt>>,
}

impl Recorder {
    fn new(decision: Decision) -> Arc<Self> {
        Arc::new(Self {
            decision,
            delay: Duration::ZERO,
            prompts: Mutex::default(),
        })
    }

    fn slow(decision: Decision, delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            decision,
            delay,
            prompts: Mutex::default(),
        })
    }

    fn prompts(&self) -> Vec<ApprovalPrompt> {
        self.prompts.lock().unwrap().clone()
    }
}

#[async_trait]
impl Approver for Recorder {
    async fn ask(&self, prompt: &ApprovalPrompt) -> Decision {
        self.prompts.lock().unwrap().push(prompt.clone());
        tokio::time::sleep(self.delay).await;
        self.decision.clone()
    }
}

struct Kit {
    toolbox: Arc<dyn Toolbox>,
    bash_runs: Arc<Mutex<Vec<Value>>>,
    echo_runs: Arc<Mutex<Vec<Value>>>,
    write_runs: Arc<Mutex<Vec<Value>>>,
}

/// A toolbox like the real one in shape: an echo, a failing tool, a tool
/// that asks, a strict schema, a slow tool, and a stand-in `bash` (the gate
/// applies the shell policy by name; this one never executes anything).
/// It also carries `task` and `execute_code` entries, which scripts must
/// refuse even when present.
fn kit() -> Kit {
    let bash = Fake::new("bash", Behaviour::Echo)
        .asking()
        .with_parameters(json!({"type": "object", "properties": {"command": {"type": "string"}}, "required": ["command"]}));
    let echo = Fake::new("echo", Behaviour::Echo);
    let write = Fake::new("write_note", Behaviour::Echo).asking();
    let (bash_runs, echo_runs, write_runs) =
        (bash.runs.clone(), echo.runs.clone(), write.runs.clone());
    let registry = oscar_core::tool::Registry::new()
        .with(bash)
        .with(echo)
        .with(write)
        .with(Fake::new("fail", Behaviour::Fail("disk on fire")))
        .with(Fake::new("strict", Behaviour::Echo).with_parameters(json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"],
            "additionalProperties": false
        })))
        .with(Fake::new(
            "nap",
            Behaviour::Sleep(Duration::from_millis(150)),
        ))
        .with(Fake::new("long", Behaviour::Sleep(Duration::from_secs(30))))
        .with(Fake::new("task", Behaviour::Echo))
        .with(Fake::new("execute_code", Behaviour::Echo));
    Kit {
        toolbox: Arc::new(registry),
        bash_runs,
        echo_runs,
        write_runs,
    }
}

async fn script(tool: &ExecuteCode, code: &str) -> (Value, bool) {
    script_at(tool, code, &ToolContext::new("/tmp")).await
}

async fn script_at(tool: &ExecuteCode, code: &str, ctx: &ToolContext) -> (Value, bool) {
    let out = tool.run(json!({"code": code}), ctx).await.unwrap();
    let body: Value = serde_json::from_str(&out.content)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", out.content));
    (body, out.is_error)
}

fn output(body: &Value) -> &str {
    body["output"].as_str().unwrap_or("")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_calls_tools_and_prints() {
    let kit = kit();
    let tool = ExecuteCode::new(kit.toolbox.clone(), Recorder::new(Decision::Allow));
    let (body, is_error) = script(
        &tool,
        r#"
        local seen = {}
        for _, word in ipairs({"alpha", "beta", "gamma"}) do
          seen[#seen + 1] = tools.echo{text = word}
        end
        print(#seen, seen[2])
        return oscar.json.encode({count = #seen})
        "#,
    )
    .await;
    assert!(!is_error, "{body}");
    assert_eq!(body["status"], "success");
    assert_eq!(body["tool_calls_made"], 3);
    assert!(output(&body).contains("3\techo ran with beta"), "{body}");
    assert!(output(&body).contains("{\"count\":3}"), "{body}");
    assert_eq!(kit.echo_runs.lock().unwrap().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_error_is_raised_in_lua() {
    let kit = kit();
    let tool = ExecuteCode::new(kit.toolbox.clone(), Recorder::new(Decision::Allow));

    // Caught: pcall sees the tool's message.
    let (body, _) = script(
        &tool,
        r#"local ok, err = pcall(tools.fail, {}) print(ok, err) return "after""#,
    )
    .await;
    assert_eq!(body["status"], "success", "{body}");
    assert!(output(&body).contains("false"), "{body}");
    assert!(output(&body).contains("disk on fire"), "{body}");
    assert!(output(&body).contains("after"), "{body}");

    // Uncaught: the script fails with the message and the script line.
    let (body, is_error) = script(
        &tool,
        "print('before')\nlocal x = tools.fail{}\nprint('never')",
    )
    .await;
    assert!(is_error);
    assert_eq!(body["status"], "error");
    let error = body["error"].as_str().unwrap();
    assert!(error.contains("disk on fire"), "{error}");
    assert!(error.contains("script:2"), "{error}");
    assert!(output(&body).contains("before"));
    assert!(!output(&body).contains("never"));

    // A Lua error of the script's own.
    let (body, _) = script(&tool, "error('my own failure')").await;
    assert!(
        body["error"].as_str().unwrap().contains("my own failure"),
        "{body}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn scripts_cannot_reach_task_execute_code_or_unknown_tools() {
    let kit = kit();
    let tool = ExecuteCode::new(kit.toolbox.clone(), Recorder::new(Decision::Allow));
    for (code, expect) in [
        ("tools.task{task = 'x'}", "cannot be called from a script"),
        (
            "tools.execute_code{code = '1'}",
            "cannot be called from a script",
        ),
        ("tools.nope{}", "no tool named 'nope'"),
        ("tools.echo = nil", "read-only"),
        ("tools.echo('not a table')", "must be a table"),
    ] {
        let (body, is_error) = script(&tool, code).await;
        assert!(is_error, "{code}: {body}");
        assert!(
            body["error"].as_str().unwrap().contains(expect),
            "{code}: {body}"
        );
    }
    // The description does not offer them either.
    let spec = tool.spec();
    assert!(spec.needs_approval);
    assert!(spec.description.contains("echo"));
    assert!(!spec.description.contains("task,") && !spec.description.contains(", task"));
}

#[tokio::test(flavor = "multi_thread")]
async fn arguments_are_validated_against_the_schema() {
    let kit = kit();
    let tool = ExecuteCode::new(kit.toolbox.clone(), Recorder::new(Decision::Allow));
    let (body, _) = script(
        &tool,
        r#"
        print(pcall(tools.strict, {}))
        print(pcall(tools.strict, {path = "a", extra = 1}))
        print(tools.strict{path = "a"})
        "#,
    )
    .await;
    let out = output(&body);
    assert!(out.contains("missing required field 'path'"), "{out}");
    assert!(out.contains("unexpected field 'extra'"), "{out}");
    assert!(out.contains("strict ran"), "{out}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dangerous_command_in_a_script_reaches_the_approver_and_a_denial_stops_it() {
    let kit = kit();
    let approver = Recorder::new(Decision::Deny("not on my machine".into()));
    let tool = ExecuteCode::new(kit.toolbox.clone(), approver.clone());
    let (body, is_error) = script(
        &tool,
        r#"
        local ok, err = pcall(tools.bash, {command = "rm -rf ./node_modules"})
        print("caught", ok, err)
        tools.echo{text = "after the denial"}
        print("still going")
        "#,
    )
    .await;

    let prompts = approver.prompts();
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert_eq!(prompts[0].tool, "bash");
    assert!(prompts[0].dangerous, "{prompts:?}");
    assert_eq!(prompts[0].detail, "rm -rf ./node_modules");

    assert!(is_error);
    assert_eq!(body["status"], "denied", "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("not on my machine"),
        "{body}"
    );
    assert!(
        kit.bash_runs.lock().unwrap().is_empty(),
        "denied command ran"
    );
    assert!(
        kit.echo_runs.lock().unwrap().is_empty(),
        "the script went on calling tools after a denial"
    );
    assert!(!output(&body).contains("still going"), "{body}");
}

#[tokio::test(flavor = "multi_thread")]
async fn policy_denials_stop_the_script_without_asking() {
    let kit = kit();
    let approver = Recorder::new(Decision::Allow);
    let tool = ExecuteCode::new(kit.toolbox.clone(), approver.clone());
    let (body, _) = script(&tool, r#"tools.bash{command = "rm -rf /"}"#).await;
    assert_eq!(body["status"], "denied", "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("denied by policy"),
        "{body}"
    );
    assert!(approver.prompts().is_empty());
    assert!(kit.bash_runs.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn every_call_that_asks_is_asked_with_the_callers_depth() {
    let kit = kit();
    let approver = Recorder::new(Decision::Allow);
    let tool = ExecuteCode::new(kit.toolbox.clone(), approver.clone());
    let helper = ToolContext::new("/tmp").child();
    let (body, _) = script_at(
        &tool,
        r#"
        for i = 1, 3 do tools.write_note{text = tostring(i)} end
        tools.echo{text = "no approval needed"}
        print(tools.bash{command = "ls"})
        "#,
        &helper,
    )
    .await;
    assert_eq!(body["status"], "success", "{body}");
    let prompts = approver.prompts();
    assert_eq!(
        prompts.len(),
        3,
        "write_note asks each time; echo and ls do not: {prompts:?}"
    );
    assert!(
        prompts
            .iter()
            .all(|p| p.tool == "write_note" && p.depth == 1)
    );
    assert_eq!(kit.write_runs.lock().unwrap().len(), 3);
    assert_eq!(kit.bash_runs.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tool_call_cap_holds() {
    let kit = kit();
    let tool = ExecuteCode::new(kit.toolbox.clone(), Recorder::new(Decision::Allow))
        .with_max_tool_calls(3);
    let (body, _) = script(
        &tool,
        r#"
        for i = 1, 5 do
          local ok, err = pcall(tools.echo, {text = tostring(i)})
          print(i, ok, ok and "" or err)
        end
        "#,
    )
    .await;
    let out = output(&body);
    assert!(out.contains("3\ttrue"), "{out}");
    assert!(out.contains("4\tfalse\ttool call limit reached"), "{out}");
    assert_eq!(kit.echo_runs.lock().unwrap().len(), 3);
    assert_eq!(body["tool_calls_made"], 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_instruction_budget_and_sandbox_hold() {
    let kit = kit();
    let tool = ExecuteCode::new(kit.toolbox.clone(), Recorder::new(Decision::Allow));
    let (body, _) = script(&tool, "while true do end").await;
    assert_eq!(body["status"], "error");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("instruction limit"),
        "{body}"
    );

    let (body, _) = script(
        &tool,
        "print(io, os, require, load, dofile, debug, package, string.dump)",
    )
    .await;
    assert_eq!(
        output(&body).trim(),
        "nil\tnil\tnil\tnil\tnil\tnil\tnil\tnil"
    );

    // A fresh VM per script: nothing carries over.
    script(&tool, "leftover = 42").await;
    let (body, _) = script(&tool, "print(leftover)").await;
    assert_eq!(output(&body).trim(), "nil");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_script_times_out_between_calls_and_during_a_call() {
    let kit = kit();
    let tool = ExecuteCode::new(kit.toolbox.clone(), Recorder::new(Decision::Allow))
        .with_timeout(Duration::from_millis(400));

    // Many short calls: the budget runs out between them.
    let started = std::time::Instant::now();
    let (body, _) = script(&tool, "for i = 1, 20 do tools.nap{} print(i) end").await;
    assert_eq!(body["status"], "timeout", "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("timed out"),
        "{body}"
    );
    assert!(output(&body).contains("1"), "{body}");
    assert!(started.elapsed() < Duration::from_secs(3));

    // One call that would run for 30 s is cut off at the budget.
    let started = std::time::Instant::now();
    let (body, _) = script(&tool, "tools.long{}").await;
    assert_eq!(body["status"], "timeout", "{body}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );

    // Pure Lua past the deadline stops too (before the instruction budget).
    let slow = ExecuteCode::new(kit.toolbox.clone(), Recorder::new(Decision::Allow))
        .with_timeout(Duration::from_millis(1));
    let (body, _) = script(&slow, "local x = 0 for i = 1, 40000000 do x = x + i end").await;
    assert_eq!(body["status"], "timeout", "{body}");
}

#[tokio::test(flavor = "multi_thread")]
async fn time_spent_waiting_for_a_human_is_not_charged() {
    let kit = kit();
    let approver = Recorder::slow(Decision::Allow, Duration::from_millis(500));
    let tool = ExecuteCode::new(kit.toolbox.clone(), approver.clone())
        .with_timeout(Duration::from_millis(300));
    let (body, _) = script(&tool, "tools.write_note{text = 'a'} print('written')").await;
    assert_eq!(body["status"], "success", "{body}");
    assert!(output(&body).contains("written"));
    assert_eq!(approver.prompts().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn output_is_capped_head_and_tail() {
    let kit = kit();
    let tool = ExecuteCode::new(kit.toolbox.clone(), Recorder::new(Decision::Allow))
        .with_output_limit(1_000);
    // Long lines then short ones: the head and the true tail survive, in
    // order, however much was printed in between.
    let (body, _) = script(
        &tool,
        r#"
        print("FIRST")
        for i = 1, 20000 do print(string.rep("x", 50)) end
        for i = 1, 3 do print("tail " .. i) end
        "#,
    )
    .await;
    assert_eq!(body["status"], "success");
    assert_eq!(body["output_truncated"], true);
    let out = output(&body);
    assert!(out.len() < 1_200, "{}", out.len());
    assert!(out.starts_with("FIRST"), "{out}");
    assert!(out.trim_end().ends_with("tail 1\ntail 2\ntail 3"), "{out}");
    assert!(out.contains("left out"), "{out}");

    // Under the limit nothing is cut.
    let (body, _) = script(&tool, "for i = 1, 10 do print(i) end").await;
    assert!(body.get("output_truncated").is_none(), "{body}");
    assert_eq!(output(&body).lines().count(), 10);
}

/// Plays the model: one call to execute_code, then a final answer.
struct ScriptedModel {
    replies: Mutex<Vec<Completion>>,
}

#[async_trait]
impl oscar_core::Provider for ScriptedModel {
    fn name(&self) -> &str {
        "scripted"
    }

    async fn complete(
        &self,
        _request: oscar_core::CompletionRequest,
        _sink: oscar_core::DeltaSink,
    ) -> Result<Completion, oscar_core::ProviderError> {
        Ok(self.replies.lock().unwrap().remove(0))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn through_the_agent_the_script_is_approved_then_each_call_is() {
    let kit = kit();
    let approver = Recorder::new(Decision::Allow);
    let scripts: Arc<dyn Toolbox> = Arc::new(
        oscar_core::tool::Registry::new()
            .with(ExecuteCode::new(kit.toolbox.clone(), approver.clone())),
    );
    // The kit's stand-in `execute_code` and `task` would shadow the real one.
    let base: Arc<dyn Toolbox> = Arc::new(oscar_core::Without::new(
        kit.toolbox.clone(),
        ["execute_code", "task"],
    ));
    let toolbox = oscar_core::CompositeToolbox::new(vec![base, scripts]);
    let model = ScriptedModel {
        replies: Mutex::new(vec![
            Completion {
                message: Message::assistant(
                    "",
                    vec![ToolCall {
                        id: "c1".into(),
                        name: "execute_code".into(),
                        arguments: json!({"code": "tools.write_note{text = 'x'} print(tools.bash{command = 'rm -rf ./node_modules'})"}),
                    }],
                ),
                usage: Usage::default(),
                stop: StopReason::ToolUse,
            },
            Completion {
                message: Message::assistant("done", Vec::new()),
                usage: Usage::default(),
                stop: StopReason::EndTurn,
            },
        ]),
    };
    let mut agent = Agent::new(
        model,
        toolbox,
        approver.clone(),
        "m",
        "",
        ToolContext::new("/tmp"),
    );
    let outcome = agent.run("clean up", None).await.unwrap();
    assert_eq!(outcome.text, "done");

    let asked: Vec<(String, bool)> = approver
        .prompts()
        .iter()
        .map(|p| (p.tool.clone(), p.dangerous))
        .collect();
    assert_eq!(
        asked,
        vec![
            ("execute_code".to_string(), false),
            ("write_note".to_string(), false),
            ("bash".to_string(), true),
        ]
    );
    // The human reads the script as written, not as escaped JSON.
    assert_eq!(
        approver.prompts()[0].detail,
        "tools.write_note{text = 'x'} print(tools.bash{command = 'rm -rf ./node_modules'})"
    );
    let result = &outcome.messages[2];
    assert!(
        result.content.contains("\"status\":\"success\""),
        "{}",
        result.content
    );
    assert_eq!(kit.bash_runs.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn scripts_can_run_side_by_side() {
    let kit = kit();
    let tool = Arc::new(ExecuteCode::new(
        kit.toolbox.clone(),
        Recorder::new(Decision::Allow),
    ));
    let done = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for i in 0..4 {
        let (tool, done) = (tool.clone(), done.clone());
        handles.push(tokio::spawn(async move {
            let (body, _) = script(&tool, &format!("tools.nap{{}} print({i})")).await;
            assert_eq!(body["status"], "success", "{body}");
            done.fetch_add(1, Ordering::Relaxed);
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    assert_eq!(done.load(Ordering::Relaxed), 4);
}
