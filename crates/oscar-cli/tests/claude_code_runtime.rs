//! The `claude-code` provider end to end: the real Oscar binary drives a
//! stand-in for Claude Code that speaks its print-mode protocol (stream-json
//! in and out) and starts the MCP server it is given, the way `claude` does.
//! Oscar's tools run through Oscar's own approval gate; the stand-in only
//! asks for them. Nothing leaves the machine.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

use chat_support::{echo_model, fresh_dir, run, scripted, spawn};
use fake_bot_api::{FakeBotApi, Sent};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A stand-in for Claude Code in print mode: it starts the MCP server named
/// in `--mcp-config`, calls Oscar's `read_file` or `write_file` when asked,
/// and counts its turns (one process per conversation).
const FAKE_CLAUDE: &str = r#"#!/bin/bash
D=$(cd "$(dirname "$0")" && pwd)
printf '%s\n' "$@" > "$D/claude-args.log"
env | cut -d= -f1 | sort > "$D/claude-env.log"
cfg=""; model=""
while [ $# -gt 0 ]; do
  case "$1" in
    --mcp-config) cfg="$2"; shift ;;
    --model) model="$2"; shift ;;
  esac
  shift
done
echo "$$" >> "$D/claude-pids.log"
emit() { printf '%s\n' "$1"; printf 'OUT %s\n' "$1" >> "$D/claude-trace.log"; }
emit '{"type":"system","subtype":"init","model":"'"$model"'","apiKeySource":"none"}'
if [ -n "$cfg" ]; then
  json=$(cat "$cfg")
  cmd=$(printf '%s' "$json" | sed -E 's/.*"command":"([^"]*)".*/\1/')
  a1=$(printf '%s' "$json" | sed -E 's/.*"args":\["([^"]*)","([^"]*)"\].*/\1/')
  a2=$(printf '%s' "$json" | sed -E 's/.*"args":\["([^"]*)","([^"]*)"\].*/\2/')
  coproc MCP { "$cmd" "$a1" "$a2"; }
  printf '%s\n' '{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"fake-claude","version":"0"}}}' >&"${MCP[1]}"
  read -r line <&"${MCP[0]}"
  printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/initialized"}' >&"${MCP[1]}"
  printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' >&"${MCP[1]}"
  read -r tools <&"${MCP[0]}"
  printf '%s\n' "$tools" > "$D/claude-tools.log"
fi
turn=0; id=10
say() {
  emit '{"type":"stream_event","event":{"type":"message_start"}}'
  emit '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"'"$1"'"}}}'
  emit '{"type":"assistant","message":{"content":[{"type":"text","text":"'"$1"'"}]}}'
  emit '{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":3,"cache_read_input_tokens":10,"cache_creation_input_tokens":0,"output_tokens":5}}}'
  emit '{"type":"stream_event","event":{"type":"message_stop"}}'
  emit '{"type":"result","subtype":"success","is_error":false,"result":"'"$1"'"}'
}
call() {
  id=$((id+1)); tid="toolu_$id"
  emit '{"type":"stream_event","event":{"type":"message_start"}}'
  emit '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"'"$tid"'","name":"mcp__oscar__'"$1"'","input":'"$2"'}]}}'
  # Like Claude Code: the tool runs as soon as its call has streamed in,
  # before the step ends.
  printf '%s\n' '{"jsonrpc":"2.0","id":'"$id"',"method":"tools/call","params":{"name":"'"$1"'","arguments":'"$2"',"_meta":{"claudecode/toolUseId":"'"$tid"'"}}}' >&"${MCP[1]}"
  sleep 0.2
  emit '{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"input_tokens":3,"output_tokens":5}}}'
  emit '{"type":"stream_event","event":{"type":"message_stop"}}'
  read -r answer <&"${MCP[0]}"
  got=$(printf '%s' "$answer" | sed -E 's/.*"text":"(([^"\\]|\\.)*)".*/\1/' | tr -d '\\"' | head -c 300)
  # Like Claude Code: a user message sent while the tool ran joins this turn.
  if read -t 0.5 -r extra; then
    printf 'IN  %s\n' "$extra" >> "$D/claude-trace.log"
    case "$extra" in
      *'"control_request"'*)
        rid=$(printf '%s' "$extra" | sed -E 's/.*"request_id":"([^"]*)".*/\1/')
        emit '{"type":"control_response","response":{"subtype":"success","request_id":"'"$rid"'","response":{"still_queued":[]}}}' ;;
      *) got="$got / also: $(printf '%s' "$extra" | sed -E 's/.*"content":"(([^"\\]|\\.)*)".*/\1/' | tr -d '\\"' | tail -c 80)" ;;
    esac
  fi
}
while read -r line; do
  printf 'IN  %s\n' "$line" >> "$D/claude-trace.log"
  case "$line" in
    *'"control_request"'*)
      # Like Claude Code when no turn runs: an answer, no result.
      rid=$(printf '%s' "$line" | sed -E 's/.*"request_id":"([^"]*)".*/\1/')
      emit '{"type":"control_response","response":{"subtype":"success","request_id":"'"$rid"'","response":{"still_queued":[]}}}'
      continue ;;
  esac
  turn=$((turn+1))
  text=$(printf '%s' "$line" | sed -E 's/.*"content":"(([^"\\]|\\.)*)".*/\1/' | tr -d '\\"')
  case "$text" in
    *"read the file"*) call read_file '{"path":"a.txt"}'; say "turn $turn, the file says: $got" ;;
    *"write the file"*) call write_file '{"path":"b.txt","content":"x"}'; say "turn $turn, writing said: $got" ;;
    *"run the slow command"*) call bash '{"command":"sleep 20; echo slow-done"}'; say "turn $turn, slow said: $got" ;;
    *"hit the limit"*)
      emit '{"type":"assistant","message":{"content":[{"type":"text","text":"You have hit your limit · resets 5pm"}]},"error":"rate_limit"}'
      emit '{"type":"result","subtype":"success","is_error":true,"result":"You have hit your limit · resets 5pm"}' ;;
    *"not signed in"*)
      emit '{"type":"assistant","message":{"content":[{"type":"text","text":"Not logged in · Please run /login"}]},"error":"authentication_failed"}'
      emit '{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login"}' ;;
    *) say "turn $turn, process $$: $(printf '%s' "$text" | tail -c 60)" ;;
  esac
done
"#;

fn fake_claude(dir: &Path) -> PathBuf {
    let path = dir.join("bin").join("claude");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    oscar_testkit::write_executable(&path, FAKE_CLAUDE);
    path
}

fn env_for(claude: &Path) -> Vec<(&'static str, String)> {
    vec![
        ("OSCAR_PROVIDER", "claude-code".into()),
        ("OSCAR_MODEL", "sonnet".into()),
        ("OSCAR_CLAUDE_CODE", claude.display().to_string()),
        // Must never reach Claude Code: it would turn the subscription run
        // into a billed API run.
        ("ANTHROPIC_API_KEY", "sk-ant-api03-must-not-leak".into()),
    ]
}

fn log(claude: &Path, name: &str) -> String {
    std::fs::read_to_string(claude.parent().unwrap().join(name)).unwrap_or_default()
}

#[test]
fn a_run_reads_a_file_through_oscars_own_tools_and_keeps_claude_code_clean() {
    let dir = fresh_dir("cc-run");
    std::fs::write(dir.join("ws").join("a.txt"), "hello from the workspace\n").unwrap();
    let claude = fake_claude(&dir);
    let (ok, stdout, stderr) = run(&dir, &env_for(&claude), &["run", "read the file", "--json"]);
    assert!(ok, "stderr: {stderr}\nstdout: {stdout}");
    let v: Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    let text = v["text"].as_str().unwrap_or_default();
    assert!(
        text.contains("the file says:") && text.contains("hello from the workspace"),
        "{text}"
    );

    let args = log(&claude, "claude-args.log");
    let lines: Vec<&str> = args.lines().collect();
    let after = |flag: &str| {
        lines
            .iter()
            .position(|l| *l == flag)
            .and_then(|i| lines.get(i + 1))
            .copied()
            .unwrap_or_else(|| panic!("no {flag} in {args}"))
    };
    assert_eq!(after("--tools"), "", "Claude Code's own tools are off");
    assert_eq!(
        after("--setting-sources"),
        "",
        "no settings, hooks or plugins"
    );
    assert_eq!(after("--model"), "sonnet");
    assert!(lines.contains(&"--strict-mcp-config") && lines.contains(&"--no-session-persistence"));
    assert!(lines.contains(&"--disable-slash-commands"));
    // The system prompt is in a private file, never on the command line.
    let prompt_file = PathBuf::from(after("--system-prompt-file"));
    assert!(!args.contains("You are Oscar"), "{args}");
    assert!(
        !prompt_file.exists(),
        "the private folder is gone after the run"
    );

    let env = log(&claude, "claude-env.log");
    assert!(
        !env.contains("ANTHROPIC_API_KEY") && !env.contains("OPENAI_API_KEY"),
        "{env}"
    );
    assert!(env.contains("MCP_TOOL_TIMEOUT"), "{env}");
    let tools = log(&claude, "claude-tools.log");
    assert!(
        tools.contains("\"read_file\"") && tools.contains("\"write_file\""),
        "{tools}"
    );
}

#[test]
fn a_write_still_needs_oscars_approval() {
    let dir = fresh_dir("cc-approval");
    let claude = fake_claude(&dir);
    let mut env = env_for(&claude);
    env.push(("OSCAR_APPROVE", "ask".into()));
    let (_, stdout, stderr) = run(&dir, &env, &["run", "write the file", "--json"]);
    assert!(
        !dir.join("ws").join("b.txt").exists(),
        "nobody approved the write: {stdout} {stderr}"
    );
    let v: Value = serde_json::from_str(stdout.trim()).unwrap_or_default();
    let text = v["text"].as_str().unwrap_or_default().to_ascii_lowercase();
    assert!(
        text.contains("writing said:"),
        "the refusal went back to Claude: {stdout}"
    );
}

#[test]
fn not_signed_in_and_not_installed_say_what_to_do() {
    let dir = fresh_dir("cc-signin");
    let claude = fake_claude(&dir);
    let (ok, stdout, stderr) = run(&dir, &env_for(&claude), &["run", "not signed in", "--json"]);
    assert!(!ok);
    let all = format!("{stdout}{stderr}");
    assert!(
        all.contains("not signed in") && all.contains("/login"),
        "{all}"
    );

    let mut env = env_for(&claude);
    env[2].1 = dir.join("no-such-claude").display().to_string();
    let (ok, stdout, stderr) = run(&dir, &env, &["run", "hello", "--json"]);
    assert!(!ok);
    let all = format!("{stdout}{stderr}");
    assert!(all.contains("not installed"), "{all}");
}

const TOKEN: &str = "424242:fake-telegram-token-xyz";
const YURI: i64 = 5;
const BLAKE: i64 = 7;
const WAIT: Duration = Duration::from_secs(30);

fn replies(api: &FakeBotApi, chat: i64) -> Vec<Sent> {
    api.sent_to(chat)
        .into_iter()
        .filter(|s| !s.silent)
        .collect()
}

fn ask(api: &FakeBotApi, chat: i64, from: i64, text: &str) -> String {
    let before = replies(api, chat).len();
    api.push_text(chat, from, text);
    let deadline = Instant::now() + WAIT;
    loop {
        let now = replies(api, chat);
        if now.len() > before {
            return now[before].text.clone();
        }
        assert!(Instant::now() < deadline, "no reply to {text:?} in {chat}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn telegram_keeps_one_claude_code_process_per_chat_and_answers_only_its_owner() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("cc-telegram");
    std::fs::write(dir.join("ws").join("a.txt"), "hello from the workspace\n").unwrap();
    let claude = fake_claude(&dir);
    let mut env = env_for(&claude);
    env.extend([
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", format!("{YURI},{BLAKE}")),
        ("TELEGRAM_ADMINS", YURI.to_string()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
    ]);
    let _gw = spawn(
        &dir,
        "http://127.0.0.1:9/unused",
        &env,
        &["telegram", "serve"],
    );

    let first = ask(&api, YURI, YURI, "hello");
    assert!(first.starts_with("turn 1, process"), "{first}");
    let pid = first
        .split("process ")
        .nth(1)
        .unwrap()
        .split(':')
        .next()
        .unwrap()
        .to_string();
    let second = ask(&api, YURI, YURI, "again");
    assert!(
        second.starts_with(&format!("turn 2, process {pid}:")),
        "the same Claude Code process carries the chat: {first} / {second}"
    );
    let file = ask(&api, YURI, YURI, "read the file");
    assert!(
        file.contains("turn 3, the file says:") && file.contains("hello from the workspace"),
        "{file}"
    );

    // Someone else allowed in: the owner's subscription is not theirs.
    let other = ask(&api, BLAKE, BLAKE, "hello");
    assert!(other.contains("subscription"), "{other}");
    assert!(!other.starts_with("turn"), "{other}");
}

/// The same chat with the real, signed-in Claude Code (a few messages on
/// its plan): `OSCAR_REAL_CLAUDE=/path/to/claude cargo test -p oscar-cli
/// --test claude_code_runtime -- --ignored`.
#[test]
#[ignore = "drives the real, signed-in Claude Code (set OSCAR_REAL_CLAUDE)"]
fn real_claude_code_in_telegram() {
    let Ok(real) = std::env::var("OSCAR_REAL_CLAUDE") else {
        return;
    };
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("cc-real-telegram");
    std::fs::write(dir.join("ws").join("a.txt"), "hello from the workspace\n").unwrap();
    let env = vec![
        ("OSCAR_PROVIDER", "claude-code".to_string()),
        ("OSCAR_MODEL", "haiku".to_string()),
        ("OSCAR_CLAUDE_CODE", real),
        // Where Claude Code keeps its own sign-in.
        (
            "HOME",
            std::env::var("HOME").unwrap_or_else(|_| "/root".into()),
        ),
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", format!("{YURI},{BLAKE}")),
        ("TELEGRAM_ADMINS", YURI.to_string()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
        ("OSCAR_APPROVE", "ask".to_string()),
    ];
    let gw = spawn(&dir, &echo_model(), &env, &["telegram", "serve"]);
    let long = Duration::from_secs(120);
    let reply_after = |before: usize, what: &str| -> String {
        let deadline = Instant::now() + long;
        loop {
            let now = replies(&api, YURI);
            if now.len() > before {
                return now[before].text.clone();
            }
            assert!(Instant::now() < deadline, "no reply: {what}\n{}", gw.log());
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    let say = |text: &str| -> String {
        let before = replies(&api, YURI).len();
        api.push_text(YURI, YURI, text);
        let reply = reply_after(before, text);
        eprintln!("you: {text}\noscar: {reply}\n");
        reply
    };

    let ok = say("The code word is MANGO-7. Reply with just OK.");
    assert!(ok.to_ascii_uppercase().contains("OK"), "{ok}");
    let word = say("What is the code word? Reply with just the word.");
    assert!(word.contains("MANGO-7"), "memory across messages: {word}");
    let quote = say("Read a.txt with your file tool and quote its text exactly.");
    assert!(quote.contains("hello from the workspace"), "{quote}");

    // A write asks first, with buttons; allowed once, it happens.
    let before = replies(&api, YURI).len();
    api.push_text(
        YURI,
        YURI,
        "Create the file b.txt containing just the word ahoy.",
    );
    let prompt = api.wait_sent("approval prompt", long, &|| gw.log(), |s| {
        s.text.starts_with("Approval needed for write_file") && s.markup.is_some()
    });
    let once = prompt
        .buttons()
        .into_iter()
        .find(|(l, _)| l.contains("once"))
        .map(|(_, d)| d)
        .unwrap();
    api.press(YURI, &prompt, &once);
    let done = reply_after(before, "after the approval");
    eprintln!("(approved once)\noscar: {done}\n");
    let written = std::fs::read_to_string(dir.join("ws").join("b.txt")).unwrap_or_default();
    assert!(
        written.contains("ahoy"),
        "written after approval: {written:?} / {done}"
    );

    // Someone else allowed in: not on the owner's subscription.
    let other = ask(&api, BLAKE, BLAKE, "hello");
    eprintln!("someone else: hello\noscar: {other}\n");
    assert!(other.contains("subscription"), "{other}");

    // A stop cuts a long answer short; the chat carries on.
    api.push_text(
        YURI,
        YURI,
        "Write a 700-word story about a lighthouse keeper.",
    );
    std::thread::sleep(Duration::from_secs(3));
    let stopped = say("/stop");
    assert!(stopped.contains("Stopped"), "{stopped}");
    let after = say("Reply with just the word READY.");
    assert!(after.to_ascii_uppercase().contains("READY"), "{after}");
    let again = say("And the code word from before? Just the word.");
    assert!(again.contains("MANGO-7"), "memory survives a stop: {again}");

    // Another Claude model, another provider, and back: the conversation
    // follows (a new process takes it as a transcript).
    let switched = say("/model claude-code:sonnet");
    assert!(switched.contains("claude-code:sonnet"), "{switched}");
    let sonnet = say("Which code word did I give you? Just the word.");
    assert!(
        sonnet.contains("MANGO-7"),
        "after switching to sonnet: {sonnet}"
    );
    let other_provider = say("/model openai-compatible:fake");
    assert!(
        other_provider.contains("openai-compatible:fake"),
        "{other_provider}"
    );
    let echoed = say("ping");
    assert!(
        echoed.contains("echo: ping"),
        "another provider answers: {echoed}"
    );
    let back = say("/model claude-code:haiku");
    assert!(back.contains("claude-code:haiku"), "{back}");
    let remembered = say("And the code word, once more? Just the word.");
    assert!(
        remembered.contains("MANGO-7"),
        "back on Claude Code: {remembered}"
    );
}

#[test]
fn a_plan_limit_hands_the_turn_to_the_fallback_without_retrying() {
    let dir = fresh_dir("cc-limit");
    let claude = fake_claude(&dir);
    let mut env = env_for(&claude);
    env.push(("OSCAR_FALLBACK", "openai-compatible:fake".into()));
    env.push(("OPENAI_BASE_URL", echo_model()));
    let started = Instant::now();
    let (ok, stdout, stderr) = run(&dir, &env, &["run", "hit the limit", "--json"]);
    assert!(ok, "stderr: {stderr}\nstdout: {stdout}");
    let v: Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    assert!(
        v["text"]
            .as_str()
            .unwrap_or_default()
            .contains("echo: hit the limit"),
        "the fallback answered: {stdout}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "no retry loop on a plan limit"
    );
}

#[test]
fn the_api_server_refuses_claude_code() {
    let dir = fresh_dir("cc-api");
    let claude = fake_claude(&dir);
    let (ok, stdout, stderr) = run(
        &dir,
        &env_for(&claude),
        &["api", "serve", "--listen", "127.0.0.1:0", "--no-key"],
    );
    assert!(!ok);
    let all = format!("{stdout}{stderr}");
    assert!(all.contains("for your own chats"), "{all}");
}

/// The main model is an ordinary provider that asks `bash` to run
/// `claude -p` (the claude-code skill's delegation).
fn delegating(body: &Value) -> Value {
    let results: Vec<&Value> = body["messages"]
        .as_array()
        .map(|m| m.iter().filter(|x| x["role"] == "tool").collect())
        .unwrap_or_default();
    match results.last() {
        None => serde_json::json!({"tool_calls": [{"index": 0, "id": "b1", "function": {
            "name": "bash", "arguments": "{\"command\":\"./bin/claude -p 'fix the bug'\"}"}}]}),
        Some(r) => {
            serde_json::json!({"content": format!("done: {}", r["content"].as_str().unwrap_or(""))})
        }
    }
}

#[test]
fn delegating_to_claude_code_through_bash_is_untouched() {
    // Chatting with another model and handing coding to Claude Code with
    // `claude -p` keeps working as it was: the claude-code provider plays
    // no part in it.
    let dir = fresh_dir("cc-delegate");
    let ws_claude = dir.join("ws").join("bin").join("claude");
    std::fs::create_dir_all(ws_claude.parent().unwrap()).unwrap();
    oscar_testkit::write_executable(&ws_claude, "#!/bin/sh\necho \"delegated: $2\"\n");
    let model = scripted(delegating);
    let (ok, stdout, stderr) = run(
        &dir,
        &[("OPENAI_BASE_URL", model)],
        &[
            "run",
            "have Claude Code fix it",
            "--json",
            "--approve",
            "auto",
        ],
    );
    assert!(ok, "stderr: {stderr}\nstdout: {stdout}");
    let v: Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    let text = v["text"].as_str().unwrap_or_default();
    assert!(text.contains("delegated: fix the bug"), "{text}");
}

#[test]
fn a_replaced_oscar_binary_still_gives_new_conversations_their_tools() {
    // `oscar update` replaces the file under a running Oscar; its path then
    // reads `… (deleted)`. A conversation started after that (a new chat, a
    // model switch) must still reach Oscar's tools.
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("cc-replaced");
    std::fs::write(dir.join("ws").join("a.txt"), "hello from the workspace\n").unwrap();
    let claude = fake_claude(&dir);
    let copy = dir.join("bin").join("oscar");
    oscar_testkit::write_executable(&copy, std::fs::read(env!("CARGO_BIN_EXE_oscar")).unwrap());
    let mut command = std::process::Command::new(&copy);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OSCAR_REVIEW", "0");
    for (k, v) in env_for(&claude) {
        command.env(k, v);
    }
    command
        .env("TELEGRAM_BOT_TOKEN", TOKEN)
        .env("TELEGRAM_API_URL", &api.url)
        .env("TELEGRAM_ALLOWED_USERS", YURI.to_string())
        .env("TELEGRAM_POLL_TIMEOUT", "1")
        .args(["telegram", "serve"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = command.spawn().unwrap();
    let first = ask(&api, YURI, YURI, "hello");
    assert!(first.starts_with("turn 1"), "{first}");
    // Replaced the way an update does: a new file renamed over the old one.
    let fresh = dir.join("bin").join("oscar.new");
    std::fs::copy(env!("CARGO_BIN_EXE_oscar"), &fresh).unwrap();
    std::fs::rename(&fresh, &copy).unwrap();
    let _ = std::fs::remove_file(dir.join("bin").join("claude-tools.log"));
    let switched = ask(&api, YURI, YURI, "/model claude-code:opus");
    assert!(switched.contains("claude-code:opus"), "{switched}");
    let file = ask(&api, YURI, YURI, "read the file");
    let _ = child.kill();
    let _ = child.wait();
    assert!(file.contains("the file says:"), "{file}");
    assert!(!file.contains("No result"), "{file}");
    let tools = log(&claude, "claude-tools.log");
    assert!(
        tools.contains("\"read_file\""),
        "the new process got the tools: {tools}"
    );
}

const ROOM: &str = "!room:test";
const OSCAR: &str = "@oscar:test";
const MX_YURI: &str = "@yuri:test";

struct MatrixGateway(std::process::Child, PathBuf);

impl Drop for MatrixGateway {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn matrix_gateway(
    hs: &fake_homeserver::FakeHomeserver,
    dir: &Path,
    env: &[(&str, String)],
) -> MatrixGateway {
    let token = hs.login(OSCAR, "OSCARDEV");
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OSCAR_REVIEW", "0")
        .env("OPENAI_API_KEY", "test")
        .env("MATRIX_HOMESERVER", &hs.url)
        .env("MATRIX_ACCESS_TOKEN", token)
        // Only one allowed user and no admins: that user owns the plan.
        .env("MATRIX_ALLOWED_USERS", MX_YURI)
        .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
        .args(["matrix", "serve"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(
            std::fs::File::create(dir.join("serve.log")).unwrap(),
        ))
        .spawn()
        .unwrap();
    MatrixGateway(child, dir.to_path_buf())
}

fn matrix_say(
    hs: &fake_homeserver::FakeHomeserver,
    gw: &MatrixGateway,
    text: &str,
    wait: Duration,
) -> String {
    let mine = |hs: &fake_homeserver::FakeHomeserver| -> Vec<String> {
        hs.timeline(ROOM)
            .iter()
            .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
            .filter(|e| e["content"]["msgtype"] != "m.notice")
            .filter_map(|e| e["content"]["body"].as_str().map(str::to_string))
            .collect()
    };
    let before = mine(hs).len();
    hs.inject(
        ROOM,
        MX_YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": text}),
    );
    let deadline = Instant::now() + wait;
    loop {
        let now = mine(hs);
        if now.len() > before {
            return now[before].clone();
        }
        assert!(
            Instant::now() < deadline,
            "no reply to {text:?}; log:\n{}",
            std::fs::read_to_string(gw.1.join("serve.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(150));
    }
}

#[test]
fn matrix_runs_on_claude_code_for_its_one_allowed_user() {
    let hs = fake_homeserver::FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, MX_YURI], false);
    let dir = fresh_dir("cc-matrix");
    std::fs::write(dir.join("ws").join("a.txt"), "hello from the workspace\n").unwrap();
    let claude = fake_claude(&dir);
    let gw = matrix_gateway(&hs, &dir, &env_for(&claude));
    let wait = Duration::from_secs(30);
    let first = matrix_say(&hs, &gw, "hello", wait);
    assert!(first.starts_with("turn 1, process"), "{first}");
    let second = matrix_say(&hs, &gw, "again", wait);
    assert!(second.starts_with("turn 2, process"), "{second}");
    let file = matrix_say(&hs, &gw, "read the file", wait);
    assert!(file.contains("hello from the workspace"), "{file}");
}

#[test]
#[ignore = "drives the real, signed-in Claude Code (set OSCAR_REAL_CLAUDE)"]
fn real_claude_code_in_matrix() {
    let Ok(real) = std::env::var("OSCAR_REAL_CLAUDE") else {
        return;
    };
    let hs = fake_homeserver::FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, MX_YURI], false);
    let dir = fresh_dir("cc-real-matrix");
    std::fs::write(dir.join("ws").join("a.txt"), "hello from the workspace\n").unwrap();
    let env = vec![
        ("OSCAR_PROVIDER", "claude-code".to_string()),
        ("OSCAR_MODEL", "haiku".to_string()),
        ("OSCAR_CLAUDE_CODE", real),
        (
            "HOME",
            std::env::var("HOME").unwrap_or_else(|_| "/root".into()),
        ),
        ("OSCAR_APPROVE", "auto".to_string()),
    ];
    let gw = matrix_gateway(&hs, &dir, &env);
    let wait = Duration::from_secs(120);
    let say = |text: &str| {
        let reply = matrix_say(&hs, &gw, text, wait);
        eprintln!("you: {text}\noscar: {reply}\n");
        reply
    };
    assert!(
        say("The code word is KIWI-3. Reply with just OK.")
            .to_ascii_uppercase()
            .contains("OK")
    );
    assert!(
        say("Read a.txt with your file tool and quote it exactly.")
            .contains("hello from the workspace")
    );
    assert!(say("!model claude-code:sonnet").contains("claude-code:sonnet"));
    assert!(say("What was the code word? Just the word.").contains("KIWI-3"));
}

#[test]
fn a_message_after_a_stop_reaches_claude_as_the_users_own() {
    // After /stop cut a running tool, the next message must start a new turn
    // as the user's message, never ride inside the stopped tool's result
    // (Claude rightly ignores instructions found in tool output).
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("cc-stop-then");
    let claude = fake_claude(&dir);
    let mut env = env_for(&claude);
    env.extend([
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
        ("OSCAR_APPROVE", "auto".to_string()),
    ]);
    let gw = spawn(
        &dir,
        "http://127.0.0.1:9/unused",
        &env,
        &["telegram", "serve"],
    );
    let first = ask(&api, YURI, YURI, "hello");
    let pid = first
        .split("process ")
        .nth(1)
        .unwrap()
        .split(':')
        .next()
        .unwrap()
        .to_string();
    api.push_text(YURI, YURI, "run the slow command");
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(ask(&api, YURI, YURI, "/stop"), "Stopped.");
    let before = replies(&api, YURI).len();
    api.push_text(YURI, YURI, "Say ALIVE.");
    let deadline = Instant::now() + WAIT;
    let after = loop {
        let now = replies(&api, YURI);
        if now.len() > before {
            break now[before].text.clone();
        }
        assert!(
            Instant::now() < deadline,
            "no reply after the stop; log:\n{}\ntrace:\n{}",
            gw.log(),
            log(&claude, "claude-trace.log")
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        after.starts_with(&format!("turn 3, process {pid}: Say ALIVE")),
        "a new turn with the user's own words, in the same process: {after}"
    );
}

#[test]
fn a_steer_joins_the_running_turn_as_the_users_own_message() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("cc-steer");
    let claude = fake_claude(&dir);
    let mut env = env_for(&claude);
    env.extend([
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
        ("OSCAR_APPROVE", "auto".to_string()),
    ]);
    let gw = spawn(
        &dir,
        "http://127.0.0.1:9/unused",
        &env,
        &["telegram", "serve"],
    );
    let before = replies(&api, YURI).len();
    api.push_text(YURI, YURI, "run the slow command");
    std::thread::sleep(Duration::from_secs(3));
    api.push_text(YURI, YURI, "/steer also say STEER-OK");
    let deadline = Instant::now() + Duration::from_secs(60);
    let reply = loop {
        let now: Vec<String> = replies(&api, YURI)
            .into_iter()
            .skip(before)
            .map(|s| s.text)
            .filter(|t| t.starts_with("turn"))
            .collect();
        if let Some(r) = now.first() {
            break r.clone();
        }
        assert!(
            Instant::now() < deadline,
            "no reply; log:\n{}\ntrace:\n{}",
            gw.log(),
            log(&claude, "claude-trace.log")
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    assert!(
        reply.contains("STEER-OK"),
        "the steer reached Claude as a user message in the same turn: {reply}\ntrace:\n{}",
        log(&claude, "claude-trace.log")
    );
}
