//! The loop looking after itself: no turn limit, calls run at the same time,
//! the repeat and stall guards, the empty-reply retry and the intent nudge,
//! a reply the model declined to give, the watchdog and automatic recovery,
//! the cache lifetime, the session line, and context files of
//! subdirectories.

use async_trait::async_trait;
use oscar_core::agent::announces_action;
use oscar_core::{
    Agent, AgentError, AgentEvent, AlwaysAllow, Approver, CacheTtl, Completion, CompletionRequest,
    Decision, DeltaSink, LoopPolicy, MemoryProvider, Message, Provider, ProviderError, Recall,
    Recorder, Role, StopReason, Tool, ToolCall, ToolContext, ToolError, ToolOutput, ToolSpec,
    TurnRecord, Usage,
};
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Reply = Pin<Box<dyn Future<Output = Result<Completion, ProviderError>> + Send>>;
type Step = Box<dyn Fn(&CompletionRequest) -> Reply + Send + Sync>;

/// Answers each request with the next step; records every request.
struct Script {
    steps: Mutex<Vec<Step>>,
    seen: Arc<Mutex<Vec<CompletionRequest>>>,
}

type Seen = Arc<Mutex<Vec<CompletionRequest>>>;

fn script(steps: Vec<Step>) -> (Script, Seen) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    (
        Script {
            steps: Mutex::new(steps),
            seen: seen.clone(),
        },
        seen,
    )
}

#[async_trait]
impl Provider for Script {
    fn name(&self) -> &str {
        "script"
    }

    async fn complete(
        &self,
        request: CompletionRequest,
        _sink: DeltaSink,
    ) -> Result<Completion, ProviderError> {
        self.seen.lock().unwrap().push(request.clone());
        let step = {
            let mut steps = self.steps.lock().unwrap();
            if steps.is_empty() {
                return Err(ProviderError::Decode {
                    provider: "script".into(),
                    message: "the script ran out".into(),
                });
            }
            steps.remove(0)
        };
        step(&request).await
    }
}

fn done(message: Message) -> Completion {
    let stop = if message.tool_calls.is_empty() {
        StopReason::EndTurn
    } else {
        StopReason::ToolUse
    };
    Completion {
        message,
        usage: Usage {
            prompt_tokens: 10,
            completion_tokens: 1,
            ..Usage::default()
        },
        stop,
    }
}

fn say(text: &'static str) -> Step {
    Box::new(move |_| Box::pin(async move { Ok(done(Message::assistant(text, Vec::new()))) }))
}

fn calls(list: Vec<(&'static str, &'static str, Value)>) -> Step {
    Box::new(move |_| {
        let calls: Vec<ToolCall> = list
            .iter()
            .map(|(id, name, args)| ToolCall {
                id: (*id).into(),
                name: (*name).into(),
                arguments: args.clone(),
            })
            .collect();
        Box::pin(async move { Ok(done(Message::assistant("", calls))) })
    })
}

fn call(id: &'static str, name: &'static str, args: Value) -> Step {
    calls(vec![(id, name, args)])
}

fn fail(error: impl Fn() -> ProviderError + Send + Sync + 'static) -> Step {
    Box::new(move |_| {
        let e = error();
        Box::pin(async move { Err(e) })
    })
}

/// A read that takes a while and counts how many run at once.
struct SlowRead {
    name: &'static str,
    safe: bool,
    running: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for SlowRead {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.into(),
            description: "reads slowly".into(),
            parameters: json!({"type": "object"}),
            needs_approval: false,
        }
    }

    fn parallel_safe(&self, _args: &Value) -> bool {
        self.safe
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(300)).await;
        self.running.fetch_sub(1, Ordering::SeqCst);
        Ok(ToolOutput::ok(format!("read {}", args["n"])))
    }
}

/// Returns the same text every time (or a fresh one with `fresh`).
struct Same {
    name: &'static str,
    count: Arc<AtomicUsize>,
    fresh: bool,
}

#[async_trait]
impl Tool for Same {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.into(),
            description: "same".into(),
            parameters: json!({"type": "object"}),
            needs_approval: false,
        }
    }

    async fn run(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let n = self.count.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutput::ok(if self.fresh {
            format!("result {n}")
        } else {
            "no change".to_string()
        }))
    }
}

#[derive(Clone, Default)]
struct Tape(Arc<Mutex<Vec<Message>>>);

impl Recorder for Tape {
    fn record(&self, msg: &Message) {
        self.0.lock().unwrap().push(msg.clone());
    }
}

fn events() -> (
    Option<tokio::sync::mpsc::UnboundedSender<AgentEvent>>,
    tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    (Some(tx), rx)
}

fn drain(rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentEvent>) -> Vec<AgentEvent> {
    let mut out = Vec::new();
    while let Ok(e) = rx.try_recv() {
        out.push(e);
    }
    out
}

fn build<A: Approver>(
    provider: Script,
    tools: oscar_core::tool::Registry,
    approver: A,
) -> Agent<Script, oscar_core::tool::Registry, A> {
    Agent::new(
        provider,
        tools,
        approver,
        "m",
        "You are Oscar.",
        ToolContext::new(std::env::temp_dir()),
    )
}

fn results(history: &[Message]) -> Vec<(String, String)> {
    history
        .iter()
        .filter(|m| m.role == Role::Tool)
        .map(|m| {
            (
                m.tool_call_id.clone().unwrap_or_default(),
                m.content.clone(),
            )
        })
        .collect()
}

#[tokio::test]
async fn no_limit_means_no_wrap_up() {
    let mut steps: Vec<Step> = (0..12)
        .map(|i| {
            let id: &'static str = Box::leak(format!("c{i}").into_boxed_str());
            let n = i;
            Box::new(move |_r: &CompletionRequest| -> Reply {
                let call = ToolCall {
                    id: id.into(),
                    name: "same".into(),
                    arguments: json!({"n": n}),
                };
                Box::pin(async move { Ok(done(Message::assistant("", vec![call]))) })
            }) as Step
        })
        .collect();
    steps.push(say("all twelve done"));
    let (provider, seen) = script(steps);
    let tools = oscar_core::tool::Registry::new().with(Same {
        name: "same",
        count: Arc::default(),
        fresh: true,
    });
    let mut agent = build(provider, tools, AlwaysAllow).with_max_turns(oscar_core::NO_TURN_LIMIT);
    let (tx, mut rx) = events();
    let out = agent.run("go", tx).await.unwrap();
    assert_eq!(out.text, "all twelve done");
    assert!(!out.stopped_at_limit);
    assert_eq!(out.turns, 13);
    assert!(
        !drain(&mut rx)
            .iter()
            .any(|e| matches!(e, AgentEvent::TurnBudget { .. })),
        "no budget, no warning"
    );
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|r| !r.no_tools && !r.messages.iter().any(|m| m.content.contains("are left"))),
        "no wrap-up note"
    );
}

#[tokio::test]
async fn safe_reads_run_at_the_same_time_and_report_in_order() {
    let (running, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (provider, _) = script(vec![
        calls(vec![
            ("a", "read", json!({"n": 1})),
            ("b", "read", json!({"n": 2})),
            ("c", "read", json!({"n": 3})),
            ("d", "read", json!({"n": 4})),
        ]),
        say("read four"),
    ]);
    let tools = oscar_core::tool::Registry::new().with(SlowRead {
        name: "read",
        safe: true,
        running: running.clone(),
        peak: peak.clone(),
    });
    let mut agent = build(provider, tools, AlwaysAllow);
    let (tx, mut rx) = events();
    let started = Instant::now();
    let out = agent.run("read them", tx).await.unwrap();
    let took = started.elapsed();
    assert_eq!(out.text, "read four");
    assert!(peak.load(Ordering::SeqCst) >= 2, "they ran together");
    assert!(took < Duration::from_millis(1000), "took {took:?}");
    // Results in the order the model made the calls.
    let got = results(agent.history());
    let ids: Vec<&str> = got.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c", "d"]);
    assert_eq!(got[2].1, "read 3");
    // Each call starts and finishes in turn for the surfaces.
    let order: Vec<String> = drain(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            AgentEvent::ToolCall { .. } => Some("call".to_string()),
            AgentEvent::ToolResult { .. } => Some("result".to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(
        order,
        [
            "call", "result", "call", "result", "call", "result", "call", "result"
        ]
    );
}

#[tokio::test]
async fn calls_that_are_not_safe_together_run_one_at_a_time() {
    let (running, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (provider, _) = script(vec![
        calls(vec![
            ("a", "write", json!({"n": 1})),
            ("b", "write", json!({"n": 2})),
            ("c", "write", json!({"n": 3})),
        ]),
        say("wrote"),
    ]);
    let tools = oscar_core::tool::Registry::new().with(SlowRead {
        name: "write",
        safe: false,
        running: running.clone(),
        peak: peak.clone(),
    });
    let mut agent = build(provider, tools, AlwaysAllow);
    agent.run("write", None).await.unwrap();
    assert_eq!(peak.load(Ordering::SeqCst), 1);

    // And with parallel calls turned off, safe ones wait their turn too.
    let (running, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (provider, _) = script(vec![
        calls(vec![
            ("a", "read", json!({"n": 1})),
            ("b", "read", json!({"n": 2})),
        ]),
        say("read"),
    ]);
    let tools = oscar_core::tool::Registry::new().with(SlowRead {
        name: "read",
        safe: true,
        running,
        peak: peak.clone(),
    });
    let mut agent = build(provider, tools, AlwaysAllow).with_loop_policy(LoopPolicy {
        parallel: 1,
        ..LoopPolicy::default()
    });
    agent.run("read", None).await.unwrap();
    assert_eq!(peak.load(Ordering::SeqCst), 1);
}

/// Refuses the call whose `n` is 2; counts the questions.
struct RefuseTwo(Arc<AtomicUsize>);

#[async_trait]
impl Approver for RefuseTwo {
    async fn ask(&self, prompt: &oscar_core::ApprovalPrompt) -> Decision {
        self.0.fetch_add(1, Ordering::SeqCst);
        if prompt.detail.contains("\"n\":2") {
            Decision::Deny("not that one".into())
        } else {
            Decision::Allow
        }
    }
}

/// A read that needs approval (like `web_fetch`).
struct GatedRead;

#[async_trait]
impl Tool for GatedRead {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "fetch".into(),
            description: "fetch".into(),
            parameters: json!({"type": "object"}),
            needs_approval: true,
        }
    }

    fn parallel_safe(&self, _args: &Value) -> bool {
        true
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::ok(format!("fetched {}", args["n"])))
    }
}

#[tokio::test]
async fn calls_run_together_are_gated_first_and_a_refusal_stays_in_its_place() {
    let asked = Arc::new(AtomicUsize::new(0));
    let (provider, _) = script(vec![
        calls(vec![
            ("a", "fetch", json!({"n": 1})),
            ("b", "fetch", json!({"n": 2})),
            ("c", "fetch", json!({"n": 3})),
        ]),
        say("two of three"),
    ]);
    let tools = oscar_core::tool::Registry::new().with(GatedRead);
    let mut agent = build(provider, tools, RefuseTwo(asked.clone()));
    let (tx, mut rx) = events();
    agent.run("fetch", tx).await.unwrap();
    assert_eq!(
        asked.load(Ordering::SeqCst),
        3,
        "every call was asked about"
    );
    let got = results(agent.history());
    assert_eq!(got[0].1, "fetched 1");
    assert!(got[1].1.contains("denied"), "{}", got[1].1);
    assert_eq!(got[2].1, "fetched 3");
    let events = drain(&mut rx);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ToolRejected { code, .. } if code == "denied"))
    );
}

#[tokio::test]
async fn polling_a_background_process_is_never_a_repeat() {
    let poll = || {
        call(
            "p",
            "process_manage",
            json!({"action": "poll", "process_id": "1"}),
        )
    };
    let (provider, _) = script(vec![
        poll(),
        poll(),
        poll(),
        poll(),
        poll(),
        poll(),
        say("it finished"),
    ]);
    let tools = oscar_core::tool::Registry::new().with(Same {
        name: "process_manage",
        count: Arc::default(),
        fresh: false,
    });
    // Unattended: the strict guard, which would stop the fourth repeat.
    let mut agent = build(provider, tools, AlwaysAllow);
    let out = agent.run("wait for the build", None).await.unwrap();
    assert_eq!(out.text, "it finished");
}

#[tokio::test]
async fn unattended_runs_still_stop_on_the_fourth_identical_call() {
    let again = || call("x", "same", json!({"q": 1}));
    let (provider, _) = script(vec![again(), again(), again(), again(), say("never")]);
    let tools = oscar_core::tool::Registry::new().with(Same {
        name: "same",
        count: Arc::default(),
        fresh: false,
    });
    let mut agent = build(provider, tools, AlwaysAllow);
    match agent.run("go", None).await {
        Err(AgentError::LoopGuard { count: 4, .. }) => {}
        other => panic!("{:?}", other.map(|o| o.text)),
    }
}

#[tokio::test]
async fn chats_warn_on_the_third_identical_result_and_stop_on_the_sixth() {
    let again = || call("x", "same", json!({"q": 1}));
    let (provider, seen) = script(vec![
        again(),
        again(),
        again(),
        again(),
        again(),
        again(),
        say("never"),
    ]);
    let count = Arc::new(AtomicUsize::new(0));
    let tools = oscar_core::tool::Registry::new().with(Same {
        name: "same",
        count: count.clone(),
        fresh: false,
    });
    let mut agent = build(provider, tools, AlwaysAllow).with_loop_policy(LoopPolicy {
        attended: true,
        ..LoopPolicy::default()
    });
    match agent.run("go", None).await {
        Err(AgentError::LoopGuard { count: 6, .. }) => {}
        other => panic!("{:?}", other.map(|o| o.text)),
    }
    assert_eq!(
        count.load(Ordering::SeqCst),
        6,
        "the guard did not block early"
    );
    let got = results(agent.history());
    assert!(!got[1].1.contains("[Oscar:"));
    assert!(got[2].1.contains("third time in a row"), "{}", got[2].1);
    assert_eq!(seen.lock().unwrap().len(), 6);

    // A repeat whose result changes is progress, not a loop.
    let (provider, _) = script(vec![
        again(),
        again(),
        again(),
        again(),
        again(),
        again(),
        again(),
        say("it changed every time"),
    ]);
    let tools = oscar_core::tool::Registry::new().with(Same {
        name: "same",
        count: Arc::default(),
        fresh: true,
    });
    let mut agent = build(provider, tools, AlwaysAllow).with_loop_policy(LoopPolicy {
        attended: true,
        ..LoopPolicy::default()
    });
    let out = agent.run("go", None).await.unwrap();
    assert_eq!(out.text, "it changed every time");
}

#[tokio::test]
async fn an_empty_reply_is_asked_for_once_more() {
    let (provider, seen) = script(vec![say(""), say("here it is")]);
    let tape = Tape::default();
    let mut agent = build(provider, oscar_core::tool::Registry::new(), AlwaysAllow)
        .with_recorder(Box::new(tape.clone()));
    let out = agent.run("hello", None).await.unwrap();
    assert_eq!(out.text, "here it is");
    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1]
            .messages
            .last()
            .unwrap()
            .content
            .contains("your last reply was empty")
    );
    // The nudge is not kept: the history is the question and the answer.
    assert_eq!(agent.history().len(), 2);
    assert_eq!(tape.0.lock().unwrap().len(), 2);

    // Empty twice: the empty reply stands, after one retry only.
    let (provider, seen) = script(vec![say(""), say(""), say("unused")]);
    let mut agent = build(provider, oscar_core::tool::Registry::new(), AlwaysAllow);
    let out = agent.run("hello", None).await.unwrap();
    assert_eq!(out.text, "");
    assert_eq!(seen.lock().unwrap().len(), 2);
}

/// A reply cut off at the output limit before any of it was written.
fn cut_while_thinking() -> Step {
    Box::new(move |_| {
        Box::pin(async move {
            Ok(Completion {
                stop: StopReason::MaxTokens,
                ..done(Message::assistant("", Vec::new()))
            })
        })
    })
}

#[tokio::test]
async fn a_reply_that_was_all_thinking_is_asked_for_once_more() {
    let (provider, seen) = script(vec![cut_while_thinking(), say("here it is")]);
    let tape = Tape::default();
    let mut agent = build(provider, oscar_core::tool::Registry::new(), AlwaysAllow)
        .with_recorder(Box::new(tape.clone()));
    let (tx, mut rx) = events();
    let out = agent.run("hello", tx).await.unwrap();
    assert_eq!(out.text, "here it is");
    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let asked = &requests[1].messages.last().unwrap().content;
    assert!(asked.contains("still thinking"), "{asked}");
    let told: Vec<bool> = drain(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            AgentEvent::OutputTruncated { continued, .. } => Some(continued),
            _ => None,
        })
        .collect();
    assert_eq!(told, [true]);
    // Not kept, as with an empty reply.
    assert_eq!(agent.history().len(), 2);
    assert_eq!(tape.0.lock().unwrap().len(), 2);

    // Twice: it stands, and the user is told that it stops there.
    let (provider, seen) = script(vec![
        cut_while_thinking(),
        cut_while_thinking(),
        say("unused"),
    ]);
    let mut agent = build(provider, oscar_core::tool::Registry::new(), AlwaysAllow);
    let (tx, mut rx) = events();
    assert_eq!(agent.run("hello", tx).await.unwrap().text, "");
    assert_eq!(seen.lock().unwrap().len(), 2);
    let last = drain(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            AgentEvent::OutputTruncated { continued, .. } => Some(continued),
            _ => None,
        })
        .next_back();
    assert_eq!(last, Some(false));
}

/// A reply the model declined to give, or to finish (a refusal).
fn declined(text: &'static str, calls: Vec<ToolCall>) -> Step {
    Box::new(move |_| {
        let message = Message::assistant(text, calls.clone());
        Box::pin(async move {
            Ok(Completion {
                stop: StopReason::Refusal,
                ..done(message)
            })
        })
    })
}

#[tokio::test]
async fn a_refusal_ends_the_turn_with_a_plain_note_and_is_not_asked_again() {
    // Nothing said: the note stands where the answer would be, and the
    // request is not sent again.
    let (provider, seen) = script(vec![declined("", Vec::new()), say("fine")]);
    let tape = Tape::default();
    let mut agent = build(provider, oscar_core::tool::Registry::new(), AlwaysAllow)
        .with_recorder(Box::new(tape.clone()));
    let (tx, mut rx) = events();
    let out = agent.run("hello", tx).await.expect("a refusal is no error");
    assert!(
        out.text.starts_with("The model declined to answer"),
        "{:?}",
        out.text
    );
    assert_eq!(seen.lock().unwrap().len(), 1, "not asked again");
    // Shown where the answer would be, and recorded as the reply.
    let shown: String = drain(&mut rx)
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Delta { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(shown, out.text);
    assert_eq!(agent.history().len(), 2);
    assert_eq!(agent.history()[1].content, out.text);
    let recorded = tape.0.lock().unwrap().clone();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[1].content, out.text);
    // The history stays valid for the next request: it carries the note,
    // and no message without content.
    let next = agent.run("something else", None).await.unwrap();
    assert_eq!(next.text, "fine");
    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let sent = &requests[1].messages;
    assert!(
        sent.iter()
            .any(|m| m.role == Role::Assistant && m.content == out.text)
    );
    assert!(sent.iter().all(|m| !m.content.trim().is_empty()));

    // Part of a reply: it is kept, and the note says where it ended, one
    // blank line below it however the part ended. No nudge follows,
    // whatever the part said.
    let (provider, seen) = script(vec![
        declined("Let me check the logs.\n", Vec::new()),
        say("unused"),
    ]);
    let tools = oscar_core::tool::Registry::new().with(Same {
        name: "same",
        count: Arc::default(),
        fresh: true,
    });
    let mut agent = build(provider, tools, AlwaysAllow);
    let (tx, mut rx) = events();
    let out = agent.run("why did the upload fail?", tx).await.unwrap();
    let (part, note) = out
        .text
        .split_once("\n\n")
        .expect("the part, then the note");
    assert_eq!(part, "Let me check the logs.");
    assert!(note.starts_with("The model declined to continue"), "{note}");
    assert_eq!(seen.lock().unwrap().len(), 1, "no nudge");
    // The part was streamed as it came: only the note is added to it.
    assert!(drain(&mut rx).iter().any(
        |e| matches!(e, AgentEvent::Delta { text } if text.trim_start() == note && text != note)
    ));
    assert_eq!(agent.history().last().unwrap().content, out.text);

    // Code was edited and nothing checked it, with verify-on-stop on: it is
    // not asked to verify either.
    let (provider, seen) = script(vec![
        call("c1", "write_file", json!({"path": "src/lib.rs"})),
        declined("I changed src/lib.rs.", Vec::new()),
        say("unused"),
    ]);
    let tools = oscar_core::tool::Registry::new().with(Same {
        name: "write_file",
        count: Arc::default(),
        fresh: true,
    });
    let mut agent = build(provider, tools, AlwaysAllow).with_loop_policy(LoopPolicy {
        verify_on_stop: true,
        ..LoopPolicy::default()
    });
    let out = agent.run("fix it", None).await.unwrap();
    assert!(
        out.text
            .starts_with("I changed src/lib.rs.\n\nThe model declined")
    );
    assert_eq!(seen.lock().unwrap().len(), 2, "not asked to verify");
}

#[tokio::test]
async fn a_call_in_a_refused_reply_does_not_run_and_the_history_stays_whole() {
    let count = Arc::new(AtomicUsize::new(0));
    let tools = oscar_core::tool::Registry::new().with(Same {
        name: "same",
        count: count.clone(),
        fresh: true,
    });
    let refused_call = ToolCall {
        id: "b".into(),
        name: "same".into(),
        arguments: json!({"q": 2}),
    };
    let (provider, seen) = script(vec![
        call("a", "same", json!({"q": 1})),
        declined("", vec![refused_call]),
        say("fine"),
    ]);
    let ends = Ends::default();
    let mut agent = build(provider, tools, AlwaysAllow).with_recorder(Box::new(ends.clone()));
    let out = agent.run("go", None).await.expect("a refusal is no error");
    assert!(
        out.text.starts_with("The model declined to answer"),
        "{:?}",
        out.text
    );
    assert_eq!(count.load(Ordering::SeqCst), 1, "only the first call ran");
    assert_eq!(seen.lock().unwrap().len(), 2);
    // Every call that is kept has its result, and the turn ends on the note.
    let roles: Vec<Role> = agent.history().iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        [Role::User, Role::Assistant, Role::Tool, Role::Assistant]
    );
    assert!(agent.history()[3].tool_calls.is_empty());
    assert_eq!(results(agent.history()).len(), 1);
    assert_eq!(results(agent.history())[0].0, "a");
    // Not an error of Oscar or of the provider.
    assert!(!ends.last().failed());
    assert_eq!((ends.last().model_calls, ends.last().tool_calls), (2, 1));
    // The next turn goes on from there.
    let next = agent.run("and now?", None).await.unwrap();
    assert_eq!(next.text, "fine");
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

/// Keeps what the loop saves to a memory provider.
#[derive(Default)]
struct Saved(Mutex<Vec<String>>);

#[async_trait]
impl MemoryProvider for Saved {
    fn name(&self) -> &str {
        "saved"
    }

    async fn prefetch(&self, _query: &str, _session: Option<&str>) -> Result<Recall, String> {
        Ok(Recall::default())
    }

    async fn sync_turn(
        &self,
        _user: &str,
        assistant: &str,
        _session: Option<&str>,
    ) -> Result<(), String> {
        self.0.lock().unwrap().push(assistant.to_string());
        Ok(())
    }
}

#[tokio::test]
async fn a_refusal_that_answers_a_nudge_ends_the_answer_given_before_it() {
    // Code was edited, the answer came, and the request to verify it was
    // declined: the answer stands, and the note does not say there is none.
    let (provider, seen) = script(vec![
        call("c1", "write_file", json!({"path": "src/lib.rs"})),
        say("I changed src/lib.rs."),
        declined("", Vec::new()),
    ]);
    let tools = oscar_core::tool::Registry::new().with(Same {
        name: "write_file",
        count: Arc::default(),
        fresh: true,
    });
    let memory = Arc::new(Saved::default());
    let tape = Tape::default();
    let mut agent = build(provider, tools, AlwaysAllow)
        .with_loop_policy(LoopPolicy {
            verify_on_stop: true,
            ..LoopPolicy::default()
        })
        .with_memory(memory.clone())
        .with_recorder(Box::new(tape.clone()));
    let (tx, mut rx) = events();
    let out = agent
        .run("fix it", tx)
        .await
        .expect("a refusal is no error");
    assert_eq!(seen.lock().unwrap().len(), 3, "asked to verify once");
    let (answer, note) = out
        .text
        .split_once("\n\n")
        .expect("the answer, then the note");
    assert_eq!(answer, "I changed src/lib.rs.");
    assert!(note.starts_with("The model declined to continue"), "{note}");
    // Shown below the answer, which was streamed before it.
    assert!(drain(&mut rx).iter().any(
        |e| matches!(e, AgentEvent::Delta { text } if text.trim_start() == note && text != note)
    ));
    // The nudge and the note are in the history and the record, in order.
    let roles: Vec<Role> = agent.history().iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        [
            Role::User,
            Role::Assistant,
            Role::Tool,
            Role::Assistant,
            Role::User,
            Role::Assistant
        ]
    );
    assert_eq!(agent.history()[5].content, note);
    let recorded: Vec<Role> = tape.0.lock().unwrap().iter().map(|m| m.role).collect();
    assert_eq!(recorded, roles);
    // The answer is remembered, without the note.
    agent.settle_memory(Duration::from_secs(5)).await;
    assert_eq!(*memory.0.lock().unwrap(), ["I changed src/lib.rs."]);

    // The same after the nudge to act on what was announced.
    let (provider, seen) = script(vec![
        say("Let me check the logs."),
        declined("", Vec::new()),
    ]);
    let tools = oscar_core::tool::Registry::new().with(Same {
        name: "same",
        count: Arc::default(),
        fresh: true,
    });
    let mut agent = build(provider, tools, AlwaysAllow);
    let out = agent.run("why did the upload fail?", None).await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2, "nudged once");
    let (said, note) = out
        .text
        .split_once("\n\n")
        .expect("the text, then the note");
    assert_eq!(said, "Let me check the logs.");
    assert!(note.starts_with("The model declined to continue"), "{note}");
}

#[tokio::test]
async fn the_note_of_a_refusal_is_not_saved_to_memory() {
    async fn saved(steps: Vec<Step>) -> Vec<String> {
        let (provider, _) = script(steps);
        let memory = Arc::new(Saved::default());
        let mut agent = build(provider, oscar_core::tool::Registry::new(), AlwaysAllow)
            .with_memory(memory.clone());
        agent.run("how?", None).await.unwrap();
        agent.settle_memory(Duration::from_secs(5)).await;
        memory.0.lock().unwrap().clone()
    }
    // What the model wrote before it declined is saved, and only that.
    assert_eq!(
        saved(vec![declined("The first step is", Vec::new())]).await,
        ["The first step is"]
    );
    // Nothing written, nothing saved.
    assert_eq!(
        saved(vec![declined("", Vec::new())]).await,
        Vec::<String>::new()
    );
    // An answer is saved whole.
    assert_eq!(saved(vec![say("like this")]).await, ["like this"]);
}

#[tokio::test]
async fn a_model_that_says_it_will_act_is_nudged_once() {
    let (provider, seen) = script(vec![
        say("Let me check the logs."),
        call("c1", "same", json!({})),
        say("The logs show a timeout in the uploader."),
    ]);
    let tape = Tape::default();
    let tools = oscar_core::tool::Registry::new().with(Same {
        name: "same",
        count: Arc::default(),
        fresh: true,
    });
    let mut agent = build(provider, tools, AlwaysAllow).with_recorder(Box::new(tape.clone()));
    let out = agent.run("why did the upload fail?", None).await.unwrap();
    assert_eq!(out.text, "The logs show a timeout in the uploader.");
    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 3);
    assert!(
        requests[1]
            .messages
            .last()
            .unwrap()
            .content
            .contains("made no tool call")
    );
    // Recorded in order, so a resumed session replays as the model saw it.
    let roles: Vec<Role> = tape.0.lock().unwrap().iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        [
            Role::User,
            Role::Assistant,
            Role::User,
            Role::Assistant,
            Role::Tool,
            Role::Assistant
        ]
    );

    // A question is an answer: no nudge.
    let (provider, seen) = script(vec![say("Shall I check the logs?"), say("unused")]);
    let tools = oscar_core::tool::Registry::new().with(Same {
        name: "same",
        count: Arc::default(),
        fresh: true,
    });
    let mut agent = build(provider, tools, AlwaysAllow);
    let out = agent.run("upload failed", None).await.unwrap();
    assert_eq!(out.text, "Shall I check the logs?");
    assert_eq!(seen.lock().unwrap().len(), 1);

    // When the nudge's reply fails, the turn ends as it would have.
    let (provider, _) = script(vec![
        say("I'll now update the file."),
        fail(|| ProviderError::http("p", 400, "bad request")),
    ]);
    let tools = oscar_core::tool::Registry::new().with(Same {
        name: "same",
        count: Arc::default(),
        fresh: true,
    });
    let mut agent = build(provider, tools, AlwaysAllow);
    let out = agent.run("fix it", None).await.unwrap();
    assert_eq!(out.text, "I'll now update the file.");
    assert_eq!(agent.history().last().unwrap().role, Role::Assistant);

    // A reply to the nudge with no call joins the first.
    let (provider, _) = script(vec![
        say("Let me run the tests."),
        say("Actually, the tests already passed above."),
    ]);
    let tools = oscar_core::tool::Registry::new().with(Same {
        name: "same",
        count: Arc::default(),
        fresh: true,
    });
    let mut agent = build(provider, tools, AlwaysAllow);
    let out = agent.run("done?", None).await.unwrap();
    assert!(out.text.starts_with("Let me run the tests."));
    assert!(out.text.ends_with("already passed above."));
}

#[test]
fn announcements_are_told_from_answers_and_questions() {
    for yes in [
        "Let me check the logs.",
        "I'll now update the file:",
        "OK, I will run the tests…",
        "Next, I'll look at the config.",
        "Found it.\n\nNow I'll fix the parser.",
        "I'm going to search for the call site.",
    ] {
        assert!(announces_action(yes), "{yes}");
    }
    for no in [
        "Let me know if you need anything else.",
        "Shall I check the logs?",
        "Done: the tests pass.",
        "Let me check the logs? Or would you rather do it?",
        "",
        "I'll be here if you need me.",
        "The fix is in. I'll leave the rest to you.",
    ] {
        assert!(!announces_action(no), "{no}");
    }
    let long = format!("{} Let me check the logs.", "word ".repeat(200));
    assert!(!announces_action(&long), "a long reply is an answer");
}

#[tokio::test]
async fn the_stall_guard_stops_a_model_whose_calls_never_run() {
    let nothing = || call("n", "no_such_tool", json!({}));
    let steps: Vec<Step> = (0..6).map(|_| nothing()).chain([say("never")]).collect();
    let (provider, seen) = script(steps);
    let mut agent = build(provider, oscar_core::tool::Registry::new(), AlwaysAllow)
        .with_loop_policy(LoopPolicy {
            attended: true,
            ..LoopPolicy::default()
        });
    match agent.run("go", None).await {
        Err(AgentError::Stalled { steps: 6 }) => {}
        other => panic!("{:?}", other.map(|o| o.text)),
    }
    assert_eq!(seen.lock().unwrap().len(), 6);
    let got = results(agent.history());
    assert!(
        got[2].1.contains("none of your last 3 steps"),
        "{}",
        got[2].1
    );
    assert_eq!(got.len(), 6, "every call has its result");
}

#[tokio::test]
async fn the_watchdog_gives_up_on_a_silent_request_and_recovery_tries_again() {
    let silent: Step = Box::new(|_| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(done(Message::assistant("too late", Vec::new())))
        })
    });
    let (provider, seen) = script(vec![silent, say("back again")]);
    let mut agent = build(provider, oscar_core::tool::Registry::new(), AlwaysAllow)
        .with_loop_policy(LoopPolicy {
            watchdog: Some(Duration::from_millis(200)),
            recovery: vec![Duration::from_millis(10)],
            ..LoopPolicy::default()
        });
    let (tx, mut rx) = events();
    let started = Instant::now();
    let out = agent.run("hi", tx).await.unwrap();
    assert_eq!(out.text, "back again");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(seen.lock().unwrap().len(), 2);
    let notices: Vec<String> = drain(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            AgentEvent::ProviderNotice { message } => Some(message),
            _ => None,
        })
        .collect();
    assert!(
        notices
            .iter()
            .any(|n| n.contains("the reply stalled") && n.contains("retrying automatically in")),
        "{notices:?}"
    );
}

#[tokio::test]
async fn recovery_retries_what_may_pass_and_honours_retry_after() {
    let busy = || {
        fail(|| ProviderError::Http {
            provider: "p".into(),
            status: 529,
            body: "overloaded".into(),
            retry_after: Some(1),
        })
    };
    let (provider, seen) = script(vec![busy(), say("served")]);
    let mut agent = build(provider, oscar_core::tool::Registry::new(), AlwaysAllow)
        .with_loop_policy(LoopPolicy {
            recovery: vec![Duration::from_millis(5), Duration::from_millis(5)],
            ..LoopPolicy::default()
        });
    let (tx, mut rx) = events();
    let started = Instant::now();
    let out = agent.run("hi", tx).await.unwrap();
    assert_eq!(out.text, "served");
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "Retry-After won"
    );
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert!(drain(&mut rx).iter().any(|e| matches!(
        e,
        AgentEvent::ProviderNotice { message } if message.contains("HTTP 529") && message.contains("attempt 1 of 2")
    )));

    // A refused key never passes by waiting.
    let (provider, seen) = script(vec![
        fail(|| ProviderError::http("p", 401, "bad key")),
        say("unused"),
    ]);
    let mut agent = build(provider, oscar_core::tool::Registry::new(), AlwaysAllow)
        .with_loop_policy(LoopPolicy {
            recovery: vec![Duration::from_millis(5)],
            ..LoopPolicy::default()
        });
    assert!(agent.run("hi", None).await.is_err());
    assert_eq!(seen.lock().unwrap().len(), 1);

    // Out of attempts: the error stands.
    let down = || fail(|| ProviderError::http("p", 503, "down"));
    let (provider, seen) = script(vec![down(), down(), down(), say("unused")]);
    let mut agent = build(provider, oscar_core::tool::Registry::new(), AlwaysAllow)
        .with_loop_policy(LoopPolicy {
            recovery: vec![Duration::from_millis(5), Duration::from_millis(5)],
            ..LoopPolicy::default()
        });
    assert!(agent.run("hi", None).await.is_err());
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_stop_ends_the_recovery_wait() {
    let down = || fail(|| ProviderError::http("p", 503, "down"));
    let (provider, _) = script(vec![down(), down()]);
    let mut agent = build(provider, oscar_core::tool::Registry::new(), AlwaysAllow)
        .with_loop_policy(LoopPolicy {
            recovery: vec![Duration::from_secs(60)],
            ..LoopPolicy::default()
        });
    let control = agent.control();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        control.stop();
    });
    let started = Instant::now();
    match agent.run("hi", None).await {
        Err(AgentError::Stopped) => {}
        other => panic!("{:?}", other.map(|o| o.text)),
    }
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn requests_carry_the_cache_lifetime_and_the_session() {
    let (provider, seen) = script(vec![say("hi")]);
    let mut agent = build(provider, oscar_core::tool::Registry::new(), AlwaysAllow)
        .with_cache_ttl(CacheTtl::Long)
        .with_conversation("s-20261123-140501");
    agent.run("hello", None).await.unwrap();
    let request = seen.lock().unwrap()[0].clone();
    assert_eq!(request.cache_ttl, CacheTtl::Long);
    assert!(
        request.messages[0]
            .content
            .contains("session `s-20261123-140501`")
    );
}

/// Reads a file under the workspace (just echoes the path).
struct ReadPath;

#[async_trait]
impl Tool for ReadPath {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_file".into(),
            description: "read".into(),
            parameters: json!({"type": "object"}),
            needs_approval: false,
        }
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::ok(format!("contents of {}", args["path"])))
    }
}

#[tokio::test]
async fn a_subdirectory_s_context_file_comes_with_the_first_result_there() {
    let ws = oscar_testkit::TempDir::new("loop-discover");
    std::fs::create_dir_all(ws.join("app/src")).unwrap();
    std::fs::write(ws.join("app/AGENTS.md"), "In app/: run `make app-test`.").unwrap();
    std::fs::write(ws.join("app/src/main.rs"), "fn main() {}").unwrap();
    let (provider, _) = script(vec![
        call("r1", "read_file", json!({"path": "app/src/main.rs"})),
        call("r2", "read_file", json!({"path": "app/src/main.rs"})),
        say("read"),
    ]);
    let mut agent = Agent::new(
        provider,
        oscar_core::tool::Registry::new().with(ReadPath),
        AlwaysAllow,
        "m",
        "You are Oscar.",
        ToolContext::new(&ws),
    )
    .with_context_discovery(oscar_core::Discovery::new(20_000));
    agent.run("look at main", None).await.unwrap();
    let got = results(agent.history());
    assert!(got[0].1.contains("make app-test"), "{}", got[0].1);
    assert!(got[0].1.contains("app/AGENTS.md"));
    assert!(!got[1].1.contains("make app-test"), "once per folder");
    let _ = std::fs::remove_dir_all(&ws);
}

/// Keeps how each turn ended.
#[derive(Clone, Default)]
struct Ends(Arc<Mutex<Vec<TurnRecord>>>);

impl Recorder for Ends {
    fn record(&self, _msg: &Message) {}

    fn turn_ended(&self, turn: &TurnRecord) {
        self.0.lock().unwrap().push(turn.clone());
    }
}

impl Ends {
    fn last(&self) -> TurnRecord {
        let ends = self.0.lock().unwrap();
        ends.last().cloned().expect("a turn ended")
    }
}

#[tokio::test]
async fn every_turn_tells_its_recorder_how_it_ended_and_what_it_spent() {
    let same = || {
        oscar_core::tool::Registry::new().with(Same {
            name: "same",
            count: Arc::default(),
            fresh: true,
        })
    };
    let spent = |calls: u64| Usage {
        prompt_tokens: 10 * calls,
        completion_tokens: calls,
        ..Usage::default()
    };

    // An answer after two calls of a tool: three requests, two results.
    let ends = Ends::default();
    let (provider, _) = script(vec![
        call("a", "same", json!({"q": 1})),
        call("b", "same", json!({"q": 2})),
        say("done"),
        say("again"),
    ]);
    let mut agent = build(provider, same(), AlwaysAllow).with_recorder(Box::new(ends.clone()));
    let out = agent.run("go", None).await.unwrap();
    let end = ends.last();
    assert_eq!(end.end, TurnRecord::ANSWERED);
    assert!(!end.failed() && end.error.is_none());
    assert_eq!(end.model, "m");
    assert_eq!((end.model_calls, end.tool_calls), (3, 2));
    assert_eq!((end.compactions, end.redirects), (0, 0));
    assert_eq!(end.usage, spent(3));
    assert_eq!(end.usage, out.usage, "the same the outcome says");

    // The next turn of that agent counts from nothing.
    agent.run("one", None).await.unwrap();
    assert_eq!((ends.last().model_calls, ends.last().tool_calls), (1, 0));
    assert_eq!(ends.last().usage, spent(1));
    assert_eq!(ends.0.lock().unwrap().len(), 2);

    // A provider error after work was done: no outcome comes back, and the
    // record alone says what the turn spent.
    let ends = Ends::default();
    let (provider, _) = script(vec![
        call("a", "same", json!({"q": 1})),
        fail(|| ProviderError::http("p", 401, "bad key")),
    ]);
    let mut agent = build(provider, same(), AlwaysAllow).with_recorder(Box::new(ends.clone()));
    assert!(agent.run("go", None).await.is_err());
    let end = ends.last();
    assert_eq!(end.end, "provider_error");
    assert!(end.failed());
    assert!(end.error.as_deref().unwrap().contains("401"), "{end:?}");
    assert_eq!((end.model_calls, end.tool_calls), (1, 1));
    assert_eq!(end.usage, spent(1));

    // The repeat guard.
    let ends = Ends::default();
    let again = || call("x", "same", json!({"q": 1}));
    let (provider, _) = script(vec![again(), again(), again(), again(), say("never")]);
    let tools = oscar_core::tool::Registry::new().with(Same {
        name: "same",
        count: Arc::default(),
        fresh: false,
    });
    let mut agent = build(provider, tools, AlwaysAllow).with_recorder(Box::new(ends.clone()));
    assert!(agent.run("go", None).await.is_err());
    let end = ends.last();
    assert_eq!(end.end, "loop_guard");
    assert_eq!(end.usage, spent(4));

    // A stop by the user.
    let ends = Ends::default();
    let down = || fail(|| ProviderError::http("p", 503, "down"));
    let (provider, _) = script(vec![down(), down()]);
    let mut agent = build(provider, oscar_core::tool::Registry::new(), AlwaysAllow)
        .with_loop_policy(LoopPolicy {
            recovery: vec![Duration::from_secs(60)],
            ..LoopPolicy::default()
        })
        .with_recorder(Box::new(ends.clone()));
    let control = agent.control();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        control.stop();
    });
    assert!(matches!(
        agent.run("hi", None).await,
        Err(AgentError::Stopped)
    ));
    let end = ends.last();
    assert_eq!(end.end, "stopped");
    assert!(end.seconds >= 0.2 && end.seconds < 10.0, "{end:?}");

    // A budget of model calls used up: a summary, told apart from an answer.
    let ends = Ends::default();
    let (provider, _) = script(vec![
        call("a", "same", json!({"q": 1})),
        call("b", "same", json!({"q": 2})),
        say("where it stopped"),
    ]);
    let mut agent = build(provider, same(), AlwaysAllow)
        .with_max_turns(2)
        .with_recorder(Box::new(ends.clone()));
    let out = agent.run("go", None).await.unwrap();
    assert!(out.stopped_at_limit);
    let end = ends.last();
    assert_eq!(end.end, TurnRecord::AT_LIMIT);
    assert!(!end.failed());
    assert_eq!(end.usage, out.usage);
    // Two steps and the summary: every reply that was paid for.
    assert_eq!(end.model_calls, 3);
    assert_eq!(end.usage, spent(3));
}
