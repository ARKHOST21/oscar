//! Learning and reviewing through the real binary: `oscar learn` and
//! `/learn` (knowledge-base skills from large sources, direct writes),
//! `/curator`, `/bundle` and `/review` in the line chat, the background
//! review settings, what helpers get (and a helper that runs out of time),
//! and `!learn`, `!curator`, `!bundle` in a chat gateway.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

use fake_homeserver::FakeHomeserver;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Seen = Arc<Mutex<Vec<Value>>>;

/// An OpenAI-compatible server, one thread per connection (a helper may
/// hang while the main agent waits); every request body is kept.
fn serve<F>(script: F) -> (String, Seen)
where
    F: Fn(&Value) -> Vec<Value> + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let seen: Seen = Arc::default();
    let kept = seen.clone();
    let script = Arc::new(script);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (kept, script) = (kept.clone(), script.clone());
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 65536];
                loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = find(&buf, b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        if buf.len() >= pos + 4 + len {
                            break;
                        }
                    }
                }
                let pos = find(&buf, b"\r\n\r\n").unwrap_or(0);
                let body: Value =
                    serde_json::from_slice(&buf[(pos + 4).min(buf.len())..]).unwrap_or(Value::Null);
                kept.lock().unwrap().push(body.clone());
                let deltas = script(&body);
                let mut out = String::from(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                );
                for delta in deltas {
                    out.push_str(&format!(
                        "data: {}\n\n",
                        json!({"choices":[{"delta": delta}]})
                    ));
                }
                out.push_str("data: [DONE]\n\n");
                let _ = stream.write_all(out.as_bytes());
                let _ = stream.flush();
            });
        }
    });
    (addr, seen)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn system(body: &Value) -> String {
    body["messages"][0]["content"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

fn tools(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|t| {
            t.iter()
                .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn all_text(body: &Value) -> String {
    body["messages"].to_string()
}

fn tool_done(body: &Value) -> bool {
    body["messages"]
        .as_array()
        .is_some_and(|m| m.iter().any(|m| m["role"] == "tool"))
}

fn say(text: &str) -> Vec<Value> {
    vec![json!({"content": text})]
}

fn call(name: &str, args: Value) -> Vec<Value> {
    vec![json!({"tool_calls":[{"index":0,"id":"c1","function":{
        "name": name, "arguments": args.to_string()}}]})]
}

/// The learn prompts' answers; otherwise "ok".
fn teacher(body: &Value) -> Option<Vec<Value>> {
    let sys = system(body);
    let reply = if sys.contains("You distill one section") {
        json!({"title": "Chapter", "slug": "chapter", "summary": "rules", "content": "- a rule"})
    } else if sys.contains("You write the SKILL.md of a knowledge-base skill") {
        json!({"name": "big-handbook", "description": "Answer questions from the handbook.",
               "body": "# Handbook\n\n## When to Use\n\n- handbook questions"})
    } else if sys.contains("You turn source material into one reusable skill") {
        json!({"name": "expense-filing", "description": "File an expense through the portal.",
               "body": "# Expenses\n\n## When to Use\n\n- filing an expense"})
    } else {
        return None;
    };
    Some(say(&reply.to_string()))
}

fn root(name: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("learnrev-{name}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home/skills")).unwrap();
    dir
}

fn base(dir: &Path, url: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "sk-test-key-not-real")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "main-model")
        .env("OSCAR_WEB_KEYLESS", "off")
        .args(["--workspace", dir.join("ws").to_str().unwrap()]);
    cmd
}

fn oscar(dir: &Path, url: &str, args: &[&str]) -> (bool, String, String) {
    let out = base(dir, url)
        .env("OSCAR_REVIEW", "0")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn proposal_id(text: &str) -> String {
    let at = text.find("Proposed as ").expect(text) + "Proposed as ".len();
    text[at..]
        .split(|c: char| c == ':' || c.is_whitespace())
        .next()
        .unwrap()
        .to_string()
}

#[test]
fn oscar_learn_makes_a_knowledge_base_from_a_large_file_and_writes_directly_when_asked() {
    let dir = root("learn");
    let (url, seen) = serve(|body| teacher(body).unwrap_or_else(|| say("ok")));
    let paragraph = "A paragraph of the handbook with facts and rules. ".repeat(40);
    std::fs::write(
        dir.join("ws/handbook.md"),
        vec![paragraph.as_str(); 30].join("\n\n"),
    )
    .unwrap();
    // Proposals first (writing at once is the default, below).
    std::fs::write(
        dir.join("home/config.toml"),
        "skill_review_apply = \"propose\"\n",
    )
    .unwrap();
    let (ok, out, err) = oscar(&dir, &url, &["learn", "handbook.md", "the rules"]);
    assert!(ok, "{out}{err}");
    assert!(out.contains("a new skill `big-handbook`"), "{out}");
    assert!(out.contains("reference file(s)"), "{out}");
    let distilled = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|b| system(b).contains("You distill one section"))
        .count();
    assert!(distilled >= 2, "{distilled}");
    let id = proposal_id(&out);
    let (ok, out, err) = oscar(&dir, &url, &["proposals", "accept", &id]);
    assert!(ok, "{out}{err}");
    let skill = dir.join("home/skills/big-handbook");
    assert!(skill.join("references/chapter.md").is_file());
    let text = std::fs::read_to_string(skill.join("SKILL.md")).unwrap();
    assert!(text.contains("references/chapter.md"), "{text}");

    // Paths outside the workspace are fine on the terminal, Oscar's home not.
    let (ok, out, _) = oscar(&dir, &url, &["learn", dir.join("home").to_str().unwrap()]);
    assert!(!ok && !out.contains("Learned"), "{out}");

    std::fs::write(
        dir.join("home/config.toml"),
        "skill_review_apply = \"direct\"\n",
    )
    .unwrap();
    let (ok, out, err) = oscar(
        &dir,
        &url,
        &[
            "learn",
            "open the portal, New > Expense, attach the receipt, submit",
        ],
    );
    assert!(ok, "{out}{err}");
    assert!(out.contains("Written at once"), "{out}");
    assert!(dir.join("home/skills/expense-filing/SKILL.md").is_file());
    let (_, history, _) = oscar(&dir, &url, &["skills", "history", "expense-filing"]);
    assert!(
        history.contains("create") && history.contains("learn"),
        "{history}"
    );

    // Nothing set: written at once too, here as an update of the agent's
    // own skill, in the ledger, and rolled back from there.
    std::fs::remove_file(dir.join("home/config.toml")).unwrap();
    let (ok, out, err) = oscar(
        &dir,
        &url,
        &["learn", "expenses over 500 need a second approver"],
    );
    assert!(ok, "{out}{err}");
    assert!(out.contains("an update to `expense-filing`"), "{out}");
    assert!(out.contains("Written at once"), "{out}");
    assert!(!out.contains("Proposed as"), "{out}");
    let (_, history, _) = oscar(&dir, &url, &["skills", "history", "expense-filing"]);
    assert!(history.contains("edit"), "{history}");
    let (ok, out, err) = oscar(&dir, &url, &["skills", "rollback", "expense-filing"]);
    assert!(ok, "{out}{err}");
    assert!(dir.join("home/skills/expense-filing/SKILL.md").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_line_chat_learns_curates_loads_bundles_and_starts_a_reviewer() {
    let dir = root("line");
    let (url, seen) = serve(|body| {
        if let Some(reply) = teacher(body) {
            return reply;
        }
        if system(body).contains("You are an independent reviewer") {
            return say("FINDINGS-42: src/lib.rs line 3 forgets the empty case.");
        }
        say("ok")
    });
    let skills = dir.join("home/skills");
    std::fs::create_dir_all(skills.join("everywhere")).unwrap();
    std::fs::write(
        skills.join("everywhere/SKILL.md"),
        "---\nname: everywhere\ndescription: Use it anywhere at all.\nauthor: Oscar\n---\n# x\n\n## When to Use\n\nSKILL-TEXT-7\n",
    )
    .unwrap();
    // `/learn` proposes here (writing at once is the default).
    std::fs::write(
        dir.join("home/config.toml"),
        "skill_review_apply = \"propose\"\n[bundles.ship]\nskills = [\"everywhere\"]\n",
    )
    .unwrap();
    let mut child = base(&dir, &url)
        .env("OSCAR_REVIEW", "0")
        .args(["--line", "chat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "/learn filing an expense: open the portal and submit"
        )
        .unwrap();
        writeln!(stdin, "/curator").unwrap();
        writeln!(stdin, "/bundle ship hello there").unwrap();
        writeln!(stdin, "/review the error handling").unwrap();
    }
    // The reviewer's report comes back into the conversation by itself.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let back = seen.lock().unwrap().iter().any(|b| {
            !system(b).contains("independent reviewer") && all_text(b).contains("FINDINGS-42")
        });
        if back {
            break;
        }
        assert!(Instant::now() < deadline, "the review never came back");
        std::thread::sleep(Duration::from_millis(200));
    }
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("a new skill `expense-filing`"),
        "{stdout}{stderr}"
    );
    assert!(stdout.contains("/accept p-"), "{stdout}");
    assert!(stdout.contains("Curator: on"), "{stdout}");
    assert!(stderr.contains("Review started as helper"), "{stderr}");
    let seen = seen.lock().unwrap();
    assert!(
        seen.iter()
            .any(|b| all_text(b).contains("SKILL-TEXT-7") && all_text(b).contains("hello there")),
        "the bundle's skill went with the message"
    );
    let reviewer = seen
        .iter()
        .find(|b| system(b).contains("independent reviewer"))
        .unwrap();
    for tool in tools(reviewer) {
        assert!(
            [
                "read_file",
                "search_files",
                "skill_view",
                "skills_list",
                "web_search"
            ]
            .contains(&tool.as_str()),
            "the reviewer only reads: {tool}"
        );
    }
    assert!(all_text(reviewer).contains("focus on: the error handling"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn review_settings_set_the_cadence_the_model_and_the_notice() {
    let dir = root("settings");
    let (url, seen) = serve(|body| {
        let sys = system(body);
        if sys.contains("belongs in Oscar's long-term memory") {
            if tool_done(body) {
                return say("Saved.");
            }
            return call(
                "memory",
                json!({"action":"add","scope":"user","text":"Deploys on Fridays are banned."}),
            );
        }
        say("ok")
    });
    std::fs::write(
        dir.join("home/config.toml"),
        "review_memory_every = \"2\"\nreview_skill_after = \"0\"\nreview_notice = \"verbose\"\nreview_model = \"cheap-review\"\n",
    )
    .unwrap();
    let mut child = base(&dir, &url)
        .args(["--line", "chat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "hello").unwrap();
        writeln!(stdin, "we never deploy on Fridays").unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    while !dir.join("home/USER.md").exists() {
        assert!(Instant::now() < deadline, "no memory review");
        std::thread::sleep(Duration::from_millis(200));
    }
    std::thread::sleep(Duration::from_millis(500));
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("added to USER.md: Deploys on Fridays are banned."),
        "verbose notice: {stderr}"
    );
    let seen = seen.lock().unwrap();
    let review = seen
        .iter()
        .find(|b| system(b).contains("long-term memory"))
        .unwrap();
    assert_eq!(review["model"], "cheap-review");
    assert!(
        !seen
            .iter()
            .any(|b| system(b).contains("decide whether a reusable skill")),
        "review_skill_after = 0: no skill review"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn helpers_lack_the_withheld_tools_and_a_slow_one_is_stopped_with_its_partial_work() {
    let dir = root("helpers");
    let (url, seen) = serve(|body| {
        let sys = system(body);
        if sys.contains("You are a helper handling one delegated task") {
            if all_text(body).contains("hang please") && tool_done(body) {
                std::thread::sleep(Duration::from_secs(25));
                return say("too late");
            }
            if all_text(body).contains("hang please") {
                return vec![
                    json!({"content": "Half way: the config looks fine."}),
                    json!({"tool_calls":[{"index":0,"id":"h1","function":{
                        "name":"search_files","arguments":"{\"pattern\":\"x\"}"}}]}),
                ];
            }
            return say("helper done");
        }
        if tool_done(body) {
            return say("all done");
        }
        let task = if all_text(body).contains("slow job") {
            "hang please"
        } else {
            "look around"
        };
        call("task", json!({"task": task}))
    });
    let (ok, out, err) = oscar(&dir, &url, &["run", "delegate it"]);
    assert!(ok, "{out}{err}");
    let helper_tools = |seen: &Seen| -> Vec<String> {
        seen.lock()
            .unwrap()
            .iter()
            .find(|b| system(b).contains("helper handling one delegated task"))
            .map(tools)
            .unwrap_or_default()
    };
    let main_tools = tools(&seen.lock().unwrap()[0]);
    assert!(main_tools.contains(&"memory".to_string()), "{main_tools:?}");
    let got = helper_tools(&seen);
    assert!(!got.is_empty());
    for withheld in ["memory", "clarify", "send_message", "cronjob"] {
        assert!(
            !got.contains(&withheld.to_string()),
            "{withheld} in {got:?}"
        );
    }

    // `helper_allowed_tools` gives one back.
    std::fs::write(
        dir.join("home/config.toml"),
        "helper_allowed_tools = \"memory\"\nhelper_timeout = \"5\"\n",
    )
    .unwrap();
    seen.lock().unwrap().clear();
    let (ok, out, err) = oscar(&dir, &url, &["run", "delegate it"]);
    assert!(ok, "{out}{err}");
    assert!(helper_tools(&seen).contains(&"memory".to_string()));

    // A helper past helper_timeout: stopped, its partial work returned.
    seen.lock().unwrap().clear();
    let started = Instant::now();
    let (ok, out, err) = oscar(&dir, &url, &["run", "delegate the slow job"]);
    assert!(ok, "{out}{err}");
    assert!(
        started.elapsed() < Duration::from_secs(24),
        "it did not wait"
    );
    let seen = seen.lock().unwrap();
    let after = seen
        .iter()
        .filter(|b| !system(b).contains("helper handling"))
        .find(|b| tool_done(b))
        .expect("the main agent got the helper's report");
    let text = all_text(after);
    assert!(text.contains("helper_timeout (5s)"), "{text}");
    assert!(text.contains("\\\"status\\\":\\\"timeout\\\""), "{text}");
    assert!(text.contains("Half way: the config looks fine."), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

const ROOM: &str = "!room:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

fn reply(hs: &FakeHomeserver, text: &str, log: &Path) -> String {
    let replies = || {
        hs.timeline(ROOM)
            .iter()
            .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
            .filter_map(|e| e["content"]["body"].as_str().map(str::to_string))
            .collect::<Vec<_>>()
    };
    let before = replies().len();
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": text}),
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let now = replies();
        if now.len() > before {
            return now[before..].join("\n---\n");
        }
        assert!(
            Instant::now() < deadline,
            "no reply to {text:?}; log:\n{}",
            std::fs::read_to_string(log).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(150));
    }
}

#[test]
fn a_chat_gateway_learns_loads_bundles_and_keeps_the_curator_for_admins() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = root("gateway");
    let (url, seen) = serve(|body| teacher(body).unwrap_or_else(|| say("ok")));
    let skills = dir.join("home/skills");
    std::fs::create_dir_all(skills.join("everywhere")).unwrap();
    std::fs::write(
        skills.join("everywhere/SKILL.md"),
        "---\nname: everywhere\ndescription: Use it anywhere at all.\nauthor: Oscar\n---\n# x\n\n## When to Use\n\nSKILL-TEXT-9\n",
    )
    .unwrap();
    // With proposals anyone allowed may `!learn`.
    let bundles = "[bundles.ship]\nskills = [\"everywhere\"]\n";
    std::fs::write(
        dir.join("home/config.toml"),
        format!("skill_review_apply = \"propose\"\n{bundles}"),
    )
    .unwrap();
    let token = hs.login(OSCAR, "OSCARDEV");
    let log = dir.join("serve.log");
    let mut child = base(&dir, &url)
        .env("OSCAR_REVIEW", "0")
        .env("MATRIX_HOMESERVER", &hs.url)
        .env("MATRIX_ACCESS_TOKEN", token)
        .env("MATRIX_ALLOWED_USERS", YURI)
        .env("MATRIX_ADMINS", "@boss:test")
        .args(["matrix", "serve"])
        .stdout(Stdio::null())
        .stderr(Stdio::from(std::fs::File::create(&log).unwrap()))
        .spawn()
        .unwrap();
    let learned = reply(
        &hs,
        "!learn filing an expense: open the portal and submit",
        &log,
    );
    let curator = reply(&hs, "!curator", &log);
    let bundle = reply(&hs, "!bundle ship hello there", &log);
    let outside = reply(&hs, "!learn /etc/hostname", &log);
    // Writing at once (the default) makes `!learn` an admin's.
    std::fs::write(dir.join("home/config.toml"), bundles).unwrap();
    let direct = reply(&hs, "!learn filing an expense: attach the receipt", &log);
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        direct.starts_with("!learn writes skills at once here") && direct.contains("admins"),
        "{direct}"
    );
    assert!(!dir.join("home/skills/expense-filing").exists());
    assert!(
        learned.contains("a new skill `expense-filing`"),
        "{learned}"
    );
    assert!(learned.contains("!accept p-"), "{learned}");
    assert!(curator.contains("is for admins"), "{curator}");
    assert_eq!(bundle, "ok");
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|b| all_text(b).contains("SKILL-TEXT-9") && all_text(b).contains("hello there"))
    );
    assert!(
        outside.contains("inside the workspace") || outside.contains("Nothing learned"),
        "{outside}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn accepting_several_goes_on_past_one_that_fails_and_a_description_can_be_given() {
    let dir = root("accept-many");
    let queue = dir.join("home/skills/.proposals");
    std::fs::create_dir_all(&queue).unwrap();
    let proposal = |id: &str, name: &str, description: &str| {
        let body = format!(
            "# {name}\n\n## When to Use\n\n- before any {name}\n\n## Procedure\n\n1. Check it.\n"
        );
        let p = json!({
            "id": id, "kind": "Create", "name": name, "description": description,
            "body": body, "diff": "+ (new skill)\n",
            "scores": {"reusability": 4, "generality": 4, "verifiability": 4, "novelty": 4},
            "rationale": "comes back", "created_at": "2026-11-26T05:00:00Z",
            "files": [], "source": "review"
        });
        std::fs::write(queue.join(format!("{id}.json")), p.to_string()).unwrap();
    };
    // 69 characters: more than the index shows. Only its form is off, so it
    // is fitted when accepted (and says so).
    proposal(
        "p-long",
        "stale-sessions",
        "Flush stale PHP session files when gc is off and the save_path is custom.",
    );
    // A marketing word: what the words say is a person's to change.
    proposal(
        "p-market",
        "php-sessions",
        "A powerful way to clean PHP session files.",
    );
    proposal(
        "p-fine",
        "night-banners",
        "Crop and scale pixel art for banners.",
    );
    let url = "http://127.0.0.1:9";
    let (ok, out, err) = oscar(
        &dir,
        url,
        &["proposals", "accept", "p-long", "p-market", "p-fine"],
    );
    assert!(!ok, "one failed: {out}{err}");
    assert!(
        out.contains("applied") && out.contains("night-banners") && out.contains("stale-sessions"),
        "{out}"
    );
    assert!(
        out.contains("p-long: description fitted to the skill index: \"Flush stale PHP session files when gc is off.\""),
        "{out}"
    );
    let text = std::fs::read_to_string(dir.join("home/skills/stale-sessions/SKILL.md")).unwrap();
    assert!(
        text.contains("description: Flush stale PHP session files when gc is off."),
        "{text}"
    );
    assert!(
        err.contains("could not accept p-market") && err.contains("marketing word 'powerful'"),
        "{err}"
    );
    assert!(dir.join("home/skills/night-banners/SKILL.md").is_file());
    assert!(!dir.join("home/skills/php-sessions").exists());
    // Only with one id.
    let (ok, _, err) = oscar(
        &dir,
        url,
        &[
            "proposals",
            "accept",
            "p-market",
            "p-fine",
            "--description",
            "X.",
        ],
    );
    assert!(!ok && err.contains("one proposal id"), "{err}");
    // A description of the person's own, chosen when accepting.
    let (ok, out, err) = oscar(
        &dir,
        url,
        &[
            "proposals",
            "accept",
            "p-market",
            "--description",
            "Clean PHP session files when gc is off.",
        ],
    );
    assert!(ok, "{out}{err}");
    let text = std::fs::read_to_string(dir.join("home/skills/php-sessions/SKILL.md")).unwrap();
    assert!(
        text.contains("Clean PHP session files when gc is off."),
        "{text}"
    );
}
