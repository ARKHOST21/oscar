//! Scheduled jobs, `send_message` and the board, end to end: the real
//! binary against the fake Bot API and scripted models. No network.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{Proc, echo_model, fresh_dir, last_user, run, scripted, spawn};
use fake_bot_api::{FakeBotApi, Sent};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const TOKEN: &str = "424242:fake-telegram-token-cron";
/// Allowed, and talks to Oscar.
const YURI: i64 = 5;
/// Allowed, never talked to Oscar.
const SEVEN: i64 = 7;
/// Not allowed.
const NINE: i64 = 9;
const WAIT: Duration = Duration::from_secs(30);

/// Tool results that came after the last user message.
fn tool_results(body: &Value) -> Vec<String> {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let last_user = messages
        .iter()
        .rposition(|m| m["role"] == "user")
        .unwrap_or(0);
    messages[last_user..]
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap_or("").to_string())
        .collect()
}

fn call(id: &str, name: &str, args: Value) -> Value {
    json!({"tool_calls": [{"index": 0, "id": id, "function": {
        "name": name, "arguments": args.to_string()}}]})
}

/// - a job's run answers "job says hi";
/// - "schedule it" creates a job (every 2h), runs it now, says "scheduled";
/// - "tell seven" / "tell nine" sends a message there and repeats what the
///   tool said;
/// - anything else is echoed.
fn jobs_model() -> String {
    scripted(|body| {
        let user = last_user(body);
        let tools = tool_results(body);
        if user.starts_with("[Scheduled job") {
            return json!({"content": "job says hi"});
        }
        // The board worker's turn: comment, then answer (leaving the card
        // in doing).
        if let Some(rest) = user.strip_prefix("[Board card #") {
            let id: i64 = rest
                .split(' ')
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            return match tools.len() {
                0 => call(
                    "k2",
                    "kanban",
                    json!({"action": "comment", "card_id": id, "text": "working on it"}),
                ),
                _ => json!({"content": "notes tidied"}),
            };
        }
        if user.contains("add a card") {
            return match tools.len() {
                0 => call(
                    "k1",
                    "kanban",
                    json!({"action": "create", "title": "Tidy the notes",
                           "assignee": "agent", "status": "ready"}),
                ),
                _ => json!({"content": "card added"}),
            };
        }
        if user.contains("schedule it") {
            return match tools.len() {
                0 => call(
                    "c1",
                    "cronjob",
                    json!({"action": "create", "name": "Greeter",
                           "schedule": "every 2h", "prompt": "Say hi to Yuri."}),
                ),
                1 => {
                    let created: Value = serde_json::from_str(&tools[0]).unwrap_or_default();
                    let id = created["created"]["id"].as_str().unwrap_or("none");
                    call("c2", "cronjob", json!({"action": "run", "job_id": id}))
                }
                _ => json!({"content": "scheduled"}),
            };
        }
        for (word, chat) in [("tell seven", "telegram:7"), ("tell nine", "telegram:9")] {
            if user.contains(word) {
                return match tools.first() {
                    None => call(
                        "s1",
                        "send_message",
                        json!({"target": chat, "message": format!("hello from {word}")}),
                    ),
                    Some(result) => json!({"content": format!("tool said: {result}")}),
                };
            }
        }
        json!({"content": format!("echo: {user}")})
    })
}

fn replies(api: &FakeBotApi, chat: i64) -> Vec<Sent> {
    api.sent_to(chat)
        .into_iter()
        .filter(|s| !s.silent)
        .collect()
}

fn until<T>(what: &str, gw: &Proc, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = probe() {
            return found;
        }
        assert!(Instant::now() < deadline, "no {what}; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Send `text` and wait for a reply containing `wanted`.
fn ask_for(api: &FakeBotApi, gw: &Proc, text: &str, wanted: &str) -> String {
    let before = replies(api, YURI).len();
    api.push_text(YURI, YURI, text);
    until(&format!("reply with {wanted:?} to {text:?}"), gw, || {
        replies(api, YURI)
            .into_iter()
            .skip(before)
            .map(|s| s.text)
            .find(|t| t.contains(wanted))
    })
}

fn telegram_env(api: &FakeBotApi) -> Vec<(&'static str, String)> {
    vec![
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", format!("{YURI},{SEVEN}")),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
        ("OSCAR_TIMEZONE", "UTC".to_string()),
        ("OSCAR_CRON_POLL", "1".to_string()),
    ]
}

#[test]
fn a_job_made_in_a_chat_reports_there_and_is_managed_there() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("cron-gateway");
    let mut env = telegram_env(&api);
    // Approvals under auto: what is not dangerous runs and is audited.
    env.push(("OSCAR_APPROVE", "auto".to_string()));
    let gw = spawn(&dir, &jobs_model(), &env, &["gateway", "serve"]);
    until("the scheduler", &gw, || {
        gw.log().contains("cron: scheduler on").then_some(())
    });

    assert_eq!(ask_for(&api, &gw, "hello", "echo:"), "echo: hello");
    ask_for(&api, &gw, "schedule it", "scheduled");
    // The job ran at once (woken in-process) and its result came here.
    let report = until("the job's report", &gw, || {
        replies(&api, YURI)
            .into_iter()
            .map(|s| s.text)
            .find(|t| t.contains("job says hi"))
    });
    assert!(report.contains("Greeter"), "{report}");
    assert!(report.contains("/cron remove j"), "{report}");
    let id = report
        .split("/cron remove ")
        .nth(1)
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_alphanumeric()).next())
        .unwrap()
        .to_string();

    // `/cron` here lists it; another chat would not.
    let listed = ask_for(&api, &gw, "/cron", "Greeter");
    assert!(listed.contains(&id), "{listed}");
    assert!(listed.contains("every 2 hours"), "{listed}");

    // The run is recorded, in a conversation of its own.
    let (ok, out, err) = run(&dir, &env, &["cron", "runs"]);
    assert!(ok, "{err}");
    assert!(out.contains(&id) && out.contains(" ok "), "{out}");
    assert!(out.contains("delivery: sent"), "{out}");
    let (ok, out, _) = run(&dir, &env, &["cron", "list"]);
    assert!(ok);
    assert!(out.contains("a scheduler is running"), "{out}");

    let removed = ask_for(&api, &gw, &format!("/cron remove {id}"), "Removed");
    assert!(removed.contains(&id), "{removed}");
    let (_, out, _) = run(&dir, &env, &["cron", "list"]);
    assert!(out.contains("No scheduled jobs"), "{out}");

    // Creating the job was approved by auto mode, with an audit line.
    let audit = std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap();
    assert!(audit.contains("\"tool\":\"cronjob\""), "{audit}");
}

#[test]
fn the_board_from_the_chat_watches_and_a_reply_to_a_result_carries_it() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("kanban-chat");
    let mut env = telegram_env(&api);
    env.push(("OSCAR_APPROVE", "auto".to_string()));
    let gw = spawn(&dir, &jobs_model(), &env, &["gateway", "serve"]);
    until("the scheduler", &gw, || {
        gw.log().contains("cron: scheduler on").then_some(())
    });
    // The board from the chat, no model turn.
    let added = ask_for(&api, &gw, "/kanban add Ship it", "Added");
    assert!(added.contains("#1 Ship it"), "{added}");
    ask_for(&api, &gw, "/kanban watch", "every board");
    ask_for(&api, &gw, "/kanban move #1 done", "now in done");
    let notice = until("the watch notice", &gw, || {
        api.sent_to(YURI)
            .into_iter()
            .map(|s| s.text)
            .find(|t| t.contains("is finished"))
    });
    assert!(notice.contains("Ship it"), "{notice}");
    let (_, out, _) = run(&dir, &env, &["kanban", "show", "1"]);
    assert!(out.contains("moved todo → done"), "{out}");

    // A job's result, then a reply to it: the result goes with the reply.
    ask_for(&api, &gw, "schedule it", "scheduled");
    let report = until("the job's report", &gw, || {
        replies(&api, YURI)
            .into_iter()
            .find(|s| s.text.contains("job says hi"))
    });
    let before = replies(&api, YURI).len();
    api.push_message(
        YURI,
        YURI,
        json!({"text": "why so?", "reply_to_message": {
            "message_id": report.id, "from": {"id": 1, "is_bot": true}}}),
    );
    let answer = until("the answer to the reply", &gw, || {
        replies(&api, YURI)
            .into_iter()
            .skip(before)
            .map(|s| s.text)
            .find(|t| t.contains("echo:"))
    });
    assert!(
        answer.contains("replying to the result of the scheduled job"),
        "{answer}"
    );
    assert!(
        answer.contains("job says hi") && answer.contains("why so?"),
        "{answer}"
    );
}

#[test]
fn the_board_worker_picks_up_a_ready_card_once_and_reports_back() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("board-worker");
    let mut env = telegram_env(&api);
    env.push(("OSCAR_KANBAN_WORKER", "on".to_string()));
    let gw = spawn(&dir, &jobs_model(), &env, &["gateway", "serve"]);
    until("the worker", &gw, || {
        gw.log().contains("kanban: board worker on").then_some(())
    });
    // Made in this chat, assigned to the agent, ready: the worker takes it.
    ask_for(&api, &gw, "please add a card", "card added");
    let report = until("the card report", &gw, || {
        replies(&api, YURI)
            .into_iter()
            .map(|s| s.text)
            .find(|t| t.contains("Card #1"))
    });
    assert!(report.contains("Tidy the notes"), "{report}");
    assert!(report.contains("now in review"), "{report}");
    assert!(report.contains("notes tidied"), "{report}");

    let (ok, out, err) = run(&dir, &env, &["kanban", "show", "1"]);
    assert!(ok, "{err}");
    for part in [
        "[main / review] @agent",
        "moved ready → doing",
        "agent: working on it",
        "agent: notes tidied",
        "moved doing → review",
        "links: session card-",
    ] {
        assert!(out.contains(part), "{part}: {out}");
    }
    // Taken once: out of the ready column, it is not worked on again.
    std::thread::sleep(Duration::from_millis(2500));
    let reports = replies(&api, YURI)
        .into_iter()
        .filter(|s| s.text.contains("Card #1"))
        .count();
    assert_eq!(reports, 1);
}

#[test]
fn send_message_reaches_allowed_chats_only() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("send-message");
    let mut env = telegram_env(&api);
    env.push(("OSCAR_APPROVE", "auto".to_string()));
    let gw = spawn(&dir, &jobs_model(), &env, &["telegram", "serve"]);

    // Seven is an allowed user: their private chat can be reached (it
    // asks; auto mode approves and audits).
    let said = ask_for(&api, &gw, "tell seven", "tool said");
    assert!(
        said.contains("sent_to") && said.contains("telegram:7"),
        "{said}"
    );
    let got = until("the message to seven", &gw, || {
        api.sent_to(SEVEN).into_iter().map(|s| s.text).next()
    });
    assert!(got.contains("hello from tell seven"), "{got}");

    // Nine is nobody Oscar knows: refused, nothing sent.
    let said = ask_for(&api, &gw, "tell nine", "tool said");
    assert!(said.contains("not a chat Oscar may post to"), "{said}");
    assert!(api.sent_to(NINE).is_empty());

    let audit = std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap();
    assert!(audit.contains("\"tool\":\"send_message\""), "{audit}");
}

#[test]
fn send_message_from_a_terminal_uses_the_platform_api() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("send-message-direct");
    let mut env = telegram_env(&api);
    env.push(("OPENAI_BASE_URL", jobs_model()));
    env.push(("OSCAR_REVIEW", "0".to_string()));
    // No gateway is running: `oscar run` calls the Bot API itself.
    let (ok, out, err) = run(&dir, &env, &["run", "tell seven", "--approve", "auto"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("sent_to") && out.contains("telegram:7"),
        "{out}"
    );
    let sent: Vec<String> = api.sent_to(SEVEN).into_iter().map(|s| s.text).collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("hello from tell seven"), "{sent:?}");
    // Asking, without a person to approve (no terminal), it is refused,
    // and the run's exit code (2) says so.
    let (ok, out, _) = run(&dir, &env, &["run", "tell seven", "--approve", "ask"]);
    assert!(!ok);
    assert!(out.contains("denied"), "{out}");
    assert_eq!(api.sent_to(SEVEN).len(), 1);
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OSCAR_MODEL", "fake")
        .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
        .args(["run", "tell seven", "--approve", "ask"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap()
        .status;
    assert_eq!(status.code(), Some(2));
    assert_eq!(api.sent_to(SEVEN).len(), 1);
}

#[test]
fn send_message_needs_a_person_when_approvals_ask() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("send-message-ask");
    let mut env = telegram_env(&api);
    env.push(("OSCAR_APPROVE", "ask".to_string()));
    let gw = spawn(&dir, &jobs_model(), &env, &["telegram", "serve"]);
    let before = api.sent_to(YURI).len();
    api.push_text(YURI, YURI, "tell seven");
    // The approval is asked in the chat, with buttons; deny it.
    let prompt = until("the approval prompt", &gw, || {
        api.sent_to(YURI)
            .into_iter()
            .skip(before)
            .find(|s| !s.buttons().is_empty())
    });
    assert!(prompt.text.contains("telegram:7"), "{}", prompt.text);
    let deny = prompt
        .buttons()
        .into_iter()
        .find(|(label, _)| label.contains("Deny"))
        .unwrap();
    api.press(YURI, &prompt, &deny.1);
    let said = until("the reply", &gw, || {
        replies(&api, YURI)
            .into_iter()
            .map(|s| s.text)
            .find(|t| t.contains("tool said"))
    });
    assert!(said.contains("denied"), "{said}");
    assert!(api.sent_to(SEVEN).is_empty());
}

#[test]
fn cron_and_kanban_on_the_command_line() {
    let dir = fresh_dir("cron-cli");
    let env = vec![
        ("OSCAR_TIMEZONE", "Europe/Berlin".to_string()),
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
    ];
    let (ok, out, err) = run(
        &dir,
        &env,
        &[
            "cron",
            "add",
            "every 2h",
            "Check the disk space",
            "--name",
            "Disk",
        ],
    );
    assert!(ok, "{err}");
    assert!(out.contains("Added j") && out.contains("Disk"), "{out}");
    assert!(out.contains("no scheduler has run yet"), "{out}");
    let id = out
        .split_whitespace()
        .find(|w| w.starts_with('j') && w.len() == 7)
        .unwrap()
        .to_string();

    // The shortest gap between runs is a minute by default.
    let (ok, _, err) = run(&dir, &env, &["cron", "add", "every 30s", "x"]);
    assert!(!ok && err.contains("cron_min_interval"), "{err}");
    // A bare duration repeats (`in 30m` would run once).
    let (ok, out, err) = run(&dir, &env, &["cron", "add", "30m", "x", "--name", "Bare"]);
    assert!(ok && out.contains("every 30 minutes"), "{out}{err}");
    let (ok, _, _) = run(&dir, &env, &["cron", "remove", "Bare"]);
    assert!(ok);
    let (ok, _, err) = run(
        &dir,
        &env,
        &["cron", "add", "every 2h", "x", "--deliver", "telegram:6"],
    );
    assert!(!ok && err.contains("not a chat Oscar may post to"), "{err}");
    let (ok, out, err) = run(
        &dir,
        &env,
        &[
            "cron",
            "add",
            "weekdays at 8:30",
            "Plan the day",
            "--deliver",
            "telegram:5",
        ],
    );
    assert!(ok, "{err}");
    assert!(
        out.contains("→ telegram:5") && out.contains("Europe/Berlin"),
        "{out}"
    );

    let (_, out, _) = run(&dir, &env, &["cron", "list"]);
    assert!(out.contains("Time zone: Europe/Berlin"), "{out}");
    assert!(out.contains(&id) && out.contains("every 2 hours"), "{out}");
    let (_, doctor, _) = run(&dir, &env, &["doctor"]);
    assert!(
        doctor.contains("jobs        2 (2 scheduled), time zone Europe/Berlin"),
        "{doctor}"
    );
    let (ok, out, _) = run(&dir, &env, &["cron", "pause", &id]);
    assert!(ok && out.contains("Paused"), "{out}");
    let (_, out, _) = run(&dir, &env, &["cron", "list"]);
    assert!(out.contains("paused"), "{out}");
    let (ok, _, err) = run(&dir, &env, &["cron", "run", &id]);
    assert!(!ok && err.contains("paused"), "{err}");
    let (ok, _, _) = run(&dir, &env, &["cron", "resume", "disk"]);
    assert!(ok);
    let (ok, out, _) = run(&dir, &env, &["cron", "run", &id]);
    assert!(ok && out.contains("due now"), "{out}");
    let (_, out, _) = run(&dir, &env, &["cron", "show", "Disk"]);
    assert!(out.contains("Check the disk space"), "{out}");
    let (ok, out, _) = run(&dir, &env, &["cron", "remove", "Disk"]);
    assert!(ok && out.contains(&id), "{out}");
    let (ok, _, err) = run(&dir, &env, &["cron", "show", &id]);
    assert!(!ok && err.contains("no job"), "{err}");

    // A script job with its own settings; editing; all at once; status.
    let (ok, out, err) = run(
        &dir,
        &env,
        &[
            "cron",
            "add",
            "1h",
            "--name",
            "Df",
            "--script",
            "echo disk fine",
            "--wrap",
            "off",
            "--timezone",
            "Asia/Tokyo",
        ],
    );
    assert!(ok, "{err}");
    assert!(
        out.contains("(script)") && out.contains("script: echo disk fine"),
        "{out}"
    );
    assert!(
        out.contains("wrap: off") && out.contains("timezone: Asia/Tokyo"),
        "{out}"
    );
    let (ok, out, err) = run(
        &dir,
        &env,
        &[
            "cron",
            "edit",
            "Df",
            "--schedule",
            "every 3h",
            "--reasoning",
            "low",
            "--clear",
            "wrap",
        ],
    );
    assert!(ok, "{err}");
    assert!(
        out.contains("every 3 hours") && out.contains("reasoning: low"),
        "{out}"
    );
    assert!(!out.contains("wrap: off"), "{out}");
    // A folder tools may not reach is refused: outside the workspace (or,
    // in host mode, inside Oscar's own data).
    let home = dir.join("home").display().to_string();
    let (ok, _, err) = run(&dir, &env, &["cron", "edit", "Df", "--workdir", &home]);
    assert!(
        !ok && (err.contains("outside the workspace") || err.contains("Oscar's own data")),
        "{err}"
    );
    let (ok, _, err) = run(&dir, &env, &["cron", "edit", "Df", "--model", "two words"]);
    assert!(!ok && err.contains("spaces"), "{err}");
    let (ok, out, _) = run(&dir, &env, &["cron", "pause-all"]);
    assert!(ok && out.contains("Paused 2 job(s)"), "{out}");
    let (ok, out, _) = run(&dir, &env, &["cron", "resume-all"]);
    assert!(ok && out.contains("Resumed 2 job(s)"), "{out}");
    let (ok, out, _) = run(&dir, &env, &["cron", "status"]);
    assert!(ok, "{out}");
    assert!(out.contains("Scheduler: has never run"), "{out}");
    assert!(
        out.contains("Next runs:") && out.contains("Failures: none."),
        "{out}"
    );
    let (ok, _, err) = run(&dir, &env, &["cron", "cancel", "Df"]);
    assert!(!ok && err.contains("not running"), "{err}");
    // Run here: the script, without a model; its output is the result.
    let (ok, out, err) = run(&dir, &env, &["cron", "run", "Df", "--here"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("disk fine") || err.contains("(error;"),
        "{out}{err}"
    );
    let (_, out, _) = run(&dir, &env, &["cron", "runs", "Df"]);
    assert!(out.contains("(run by hand)"), "{out}");
    let (ok, _, _) = run(&dir, &env, &["cron", "remove", "Df"]);
    assert!(ok);

    // The board.
    let (ok, out, err) = run(
        &dir,
        &env,
        &[
            "kanban",
            "add",
            "Write the docs",
            "--assignee",
            "agent",
            "--priority",
            "3",
        ],
    );
    assert!(ok, "{err}");
    assert!(out.contains("#1 Write the docs @agent (p3)"), "{out}");
    let (ok, _, _) = run(&dir, &env, &["kanban", "move", "1", "doing"]);
    assert!(ok);
    let (ok, _, _) = run(&dir, &env, &["kanban", "comment", "#1", "Halfway there"]);
    assert!(ok);
    let (ok, _, err) = run(&dir, &env, &["kanban", "move", "1", "nowhere"]);
    assert!(!ok && err.contains("no column"), "{err}");
    let (_, out, _) = run(&dir, &env, &["kanban", "show", "1"]);
    assert!(out.contains("moved todo → doing"), "{out}");
    assert!(out.contains("user: Halfway there"), "{out}");
    let (_, out, _) = run(&dir, &env, &["kanban", "list"]);
    assert!(
        out.contains("main / doing") && out.contains("#1 Write the docs"),
        "{out}"
    );
    let (ok, out, err) = run(
        &dir,
        &env,
        &["kanban", "new-board", "home", "--columns", "later,now,done"],
    );
    assert!(ok, "{err}");
    assert!(out.contains("later, now, done"), "{out}");
    let (_, out, _) = run(&dir, &env, &["kanban", "boards"]);
    assert!(out.contains("main") && out.contains("home"), "{out}");
}

/// A job's run that tries to write a file, and the answer it gets.
fn job_writes_model() -> String {
    scripted(|body| {
        let user = last_user(body);
        if !user.starts_with("[Scheduled job") {
            return json!({"content": "?"});
        }
        match tool_results(body).first() {
            None => call(
                "w1",
                "write_file",
                json!({"path": "report.txt", "content": "x"}),
            ),
            Some(result) => json!({"content": format!("could not write: {result}")}),
        }
    })
}

#[test]
fn an_unattended_run_refuses_what_needs_approval_and_says_so() {
    let dir = fresh_dir("cron-here");
    let model = job_writes_model();
    let env = vec![
        ("OPENAI_BASE_URL", model.clone()),
        ("OSCAR_REVIEW", "0".to_string()),
    ];
    let (ok, out, err) = run(&dir, &env, &["cron", "add", "every 1h", "Write the report"]);
    assert!(ok, "{err}");
    let id = out
        .split_whitespace()
        .find(|w| w.starts_with('j') && w.len() == 7)
        .unwrap()
        .to_string();
    // Approvals ask (the default): nobody is there, so the write is refused
    // at once and listed; nothing waits.
    let started = Instant::now();
    let (ok, out, err) = run(&dir, &env, &["cron", "run", &id, "--here"]);
    assert!(ok, "{err}");
    assert!(started.elapsed() < WAIT);
    assert!(out.contains("could not write"), "{out}");
    assert!(out.contains("nobody is attached"), "{out}");
    assert!(
        out.contains("Refused (nobody to approve):\nwrite_file"),
        "{out}"
    );
    assert!(!dir.join("ws/report.txt").exists());
    let (_, out, _) = run(&dir, &env, &["cron", "runs", &id]);
    assert!(out.contains(" ok, 1 refused"), "{out}");
    assert!(out.contains("delivery: none"), "{out}");
}

/// "remind me" creates a job from the terminal; then "ok".
fn terminal_model() -> String {
    scripted(|body| {
        let user = last_user(body);
        if user.contains("remind me") && tool_results(body).is_empty() {
            return call(
                "t1",
                "cronjob",
                json!({"action": "create", "name": "Stretch", "schedule": "every 3h",
                       "prompt": "Remind me to stretch."}),
            );
        }
        json!({"content": "ok"})
    })
}

#[test]
fn the_terminal_chat_makes_stored_jobs_and_lists_them_with_slash_commands() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let dir = fresh_dir("cron-terminal");
    let mut child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", terminal_model())
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_TIMEZONE", "UTC")
        .args(["--line", "chat", "--approve", "auto"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "remind me every few hours").unwrap();
        writeln!(stdin, "/cron").unwrap();
        writeln!(stdin, "/kanban").unwrap();
    }
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    // Made in a terminal: stored, not sent anywhere.
    assert!(
        stdout.contains("Stretch — every 3 hours"),
        "{stdout}\n{stderr}"
    );
    assert!(stdout.contains("→ stored"), "{stdout}");
    assert!(stdout.contains("no scheduler has run yet"), "{stdout}");
    assert!(stdout.contains("Board Main (0 open cards)"), "{stdout}");
    let (_, list, _) = run(&dir, &[], &["cron", "list"]);
    assert!(list.contains("Stretch"), "{list}");
}

#[test]
fn the_echo_model_is_unchanged_for_plain_chat() {
    // Guard: the new tools do not change an ordinary reply.
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("cron-plain");
    let gw = spawn(
        &dir,
        &echo_model(),
        &telegram_env(&api),
        &["telegram", "serve"],
    );
    assert_eq!(ask_for(&api, &gw, "plain", "echo:"), "echo: plain");
    let help = ask_for(&api, &gw, "/help", "/cron");
    assert!(help.contains("/kanban"), "{help}");
    let board = ask_for(&api, &gw, "/kanban", "Board");
    assert!(board.contains("todo (0)"), "{board}");
}

#[test]
fn a_blueprint_is_filled_in_shown_and_created_only_when_confirmed() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let dir = fresh_dir("blueprint-terminal");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        "automation_suggestions = \"on\"\n",
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", echo_model())
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_TIMEZONE", "UTC")
        .args(["--line", "chat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "/blueprint").unwrap();
        writeln!(stdin, "/blueprint daily-digest").unwrap();
        writeln!(
            stdin,
            "/blueprint daily-digest topics=\"Rust releases\" time=07:30"
        )
        .unwrap();
        writeln!(stdin, "/blueprint confirm").unwrap();
        writeln!(
            stdin,
            "/blueprint price-watch url=https://shop.example.com/x"
        )
        .unwrap();
        writeln!(stdin, "/blueprint cancel").unwrap();
        writeln!(stdin, "/blueprint confirm").unwrap();
        writeln!(stdin, "/suggestions").unwrap();
    }
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stdout.contains("price-watch"), "{stdout}");
    assert!(stdout.contains("topics: Which topics?"), "{stdout}");
    // Shown before it is created.
    assert!(
        stdout.contains("nothing is scheduled until you confirm"),
        "{stdout}"
    );
    assert!(stdout.contains("Daily digest: Rust releases"), "{stdout}");
    assert!(stdout.contains("Scheduled j"), "{stdout}");
    assert!(stdout.contains("Dropped the price-watch job"), "{stdout}");
    assert!(stdout.contains("No blueprint job is waiting"), "{stdout}");
    assert!(
        stdout.contains("Nothing to suggest") || stdout.contains("Automations you might want"),
        "{stdout}"
    );
    let (_, list, _) = run(&dir, &[], &["cron", "list"]);
    assert!(list.contains("Daily digest: Rust releases"), "{list}");
    assert!(list.contains("07:30"), "{list}");
    assert!(!list.contains("Price watch"), "{list}");
}

#[test]
fn a_blueprint_from_a_chat_delivers_there() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("blueprint-chat");
    let gw = spawn(
        &dir,
        &echo_model(),
        &telegram_env(&api),
        &["telegram", "serve"],
    );
    let shown = ask_for(
        &api,
        &gw,
        "/blueprint news-monitor query=\"oscar agent\" every=6h",
        "nothing is scheduled",
    );
    assert!(shown.contains("this chat"), "{shown}");
    let (_, list, _) = run(&dir, &telegram_env(&api), &["cron", "list"]);
    assert!(list.contains("No scheduled jobs"), "{list}");
    let created = ask_for(&api, &gw, "/blueprint confirm", "Scheduled");
    assert!(created.contains("/cron remove"), "{created}");
    let listed = ask_for(&api, &gw, "/cron", "News: oscar agent");
    assert!(listed.contains("every 6 hours"), "{listed}");
}
