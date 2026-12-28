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
# Each log is written whole and renamed into place: a test reading it
# while another claude starts never sees it half written (empty).
put() { cat > "$D/$1.$$" && mv -f "$D/$1.$$" "$D/$1"; }
printf '%s\n' "$@" | put claude-args.log
env | cut -d= -f1 | sort | put claude-env.log
# Whether the key came through as the environment had it (never its value).
if [ "$ANTHROPIC_API_KEY" = "sk-ant-api03-set-for-claude-code-itself" ]; then echo as-set | put claude-key.log; else echo other | put claude-key.log; fi
cfg=""; model=""; settings=""
while [ $# -gt 0 ]; do
  case "$1" in
    --mcp-config) cfg="$2"; shift ;;
    --model) model="$2"; shift ;;
    --settings) settings="$2"; shift ;;
  esac
  shift
done
# Where Oscar keeps the conversation's private files and how that folder
# is closed to others; where this process runs, the same of that folder,
# how many files besides the socket and the lock are in it, and how many
# bytes the lock holds.
if [ -n "$cfg" ]; then
  { dirname "$cfg"; stat -c %a "$(dirname "$cfg")"; pwd; stat -c %a .; ls -A . | grep -v -x 'mcp\.sock' | grep -v -x 'lock' | wc -l; stat -c %s lock; } | put claude-private.log
fi
# The settings Oscar hands on (`--settings <file>`): kept for the test with
# the file's mode, and, like Claude Code, the key helper in them is run.
rm -f "$D/claude-settings.log" "$D/claude-settings-mode.log" "$D/claude-helper.log" "$D/claude-settings-later.log"
if [ -n "$settings" ]; then
  cp "$settings" "$D/claude-settings.log"
  stat -c %a "$settings" | put claude-settings-mode.log
  helper=$(sed -n -E 's/.*"apiKeyHelper":"([^"]*)".*/\1/p' "$settings")
  if [ -n "$helper" ]; then
    if [ "$(sh -c "$helper")" = "sk-ant-api03-printed-by-the-helper" ]; then echo ran | put claude-helper.log; else echo failed | put claude-helper.log; fi
  fi
fi
# A sign-in handed over on an inherited file descriptor (the variable
# holds its number): whether it is open here and holds what the test put
# there (never its value). Claude Code reads it through /proc the same way.
rm -f "$D/claude-fd.log"
for name in CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR; do
  fd="${!name}"
  [ -n "$fd" ] || continue
  if [ ! -e "/proc/self/fd/$fd" ]; then echo "$name closed"; elif [ "$(cat "/proc/self/fd/$fd" 2>/dev/null)" = "token-on-a-descriptor" ]; then echo "$name as-set"; else echo "$name unreadable"; fi >> "$D/claude-fd.log"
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
  printf '%s\n' "$tools" | put claude-tools.log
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
  emit '{"type":"stream_event","event":{"type":"message_start","message":{"model":"claude-opus-5-6"}}}'
  # Like Claude Code: reasoning comes without its text, what the model
  # writes to the user before a call as a thinking block after it.
  if [ -n "$3" ]; then
    for thought in "" "$3"; do
      emit '{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"thinking","thinking":""}}}'
      emit '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"'"$thought"'"}}}'
      emit '{"type":"stream_event","event":{"type":"content_block_stop"}}'
    done
  fi
  emit '{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"tool_use","id":"'"$tid"'"}}}'
  emit '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"'"$tid"'","name":"mcp__oscar__'"$1"'","input":'"$2"'}]}}'
  # Like Claude Code: the tool runs as soon as its call has streamed in,
  # before the step ends.
  printf '%s\n' '{"jsonrpc":"2.0","id":'"$id"',"method":"tools/call","params":{"name":"'"$1"'","arguments":'"$2"',"_meta":{"claudecode/toolUseId":"'"$tid"'"}}}' >&"${MCP[1]}"
  sleep 0.2
  emit '{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"input_tokens":3,"output_tokens":5}}}'
  emit '{"type":"stream_event","event":{"type":"message_stop"}}'
  read -r answer <&"${MCP[0]}"
  # Whether the settings file handed on is still on disk now, well after
  # the start (Claude Code reads it once, when it starts).
  if [ -n "$settings" ]; then
    { if [ -e "$settings" ]; then echo there; else echo gone; fi
      if [ -e "$(dirname "$settings")/mcp.json" ]; then echo there; else echo gone; fi; } | put claude-settings-later.log
  fi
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
    *"check the descriptor"*) call bash '{"command":"if [ -e /proc/self/fd/47 ]; then echo fd47-open; else echo fd47-closed; fi"}'; say "turn $turn, the shell said: $got" ;;
    *"run the slow command"*) call bash '{"command":"sleep 20; echo slow-done"}'; say "turn $turn, slow said: $got" ;;
    *"build the tool"*)
      call bash '{"command":"sleep 6; echo looked"}' "First a look around."
      call bash '{"command":"echo wrote"}' "No, it needs none."
      call bash '{"command":"echo checked"}' "Now the checks."
      say "turn $turn, built" ;;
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
        // Oscar's own secrets in its environment (another provider's key,
        // a token for a tool): never Claude Code's.
        ("OPENROUTER_API_KEY", "sk-or-must-not-reach-claude".into()),
        ("GITHUB_TOKEN", "ghp_must-not-reach-claude".into()),
    ]
}

/// A key kept in Oscar's own `credentials.env` (for its `anthropic`
/// provider): Oscar reads that file itself, so the key is never in the
/// environment Claude Code is started from.
fn oscars_own_anthropic_key(dir: &Path) {
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home").join("credentials.env"),
        "ANTHROPIC_API_KEY=sk-ant-api03-oscars-own-key\n",
    )
    .unwrap();
}

/// The key the tests put in the environment for Claude Code itself.
const ENV_KEY: &str = "sk-ant-api03-set-for-claude-code-itself";

fn env_names(claude: &Path) -> Vec<String> {
    log(claude, "claude-env.log")
        .lines()
        .map(str::to_string)
        .collect()
}

fn log(claude: &Path, name: &str) -> String {
    std::fs::read_to_string(claude.parent().unwrap().join(name)).unwrap_or_default()
}

/// Waits until the stand-in works on `text`: how long the gateway takes to
/// get there depends on how busy the machine is.
fn working_on(claude: &Path, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !log(claude, "claude-trace.log").contains(text) {
        assert!(Instant::now() < deadline, "{text:?} never reached Claude");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_run_reads_a_file_through_oscars_own_tools_and_keeps_claude_code_clean() {
    let dir = fresh_dir("cc-run");
    std::fs::write(dir.join("ws").join("a.txt"), "hello from the workspace\n").unwrap();
    let claude = fake_claude(&dir);
    oscars_own_anthropic_key(&dir);
    let (ok, stdout, stderr) = run(&dir, &env_for(&claude), &["run", "read the file", "--json"]);
    assert!(ok, "stderr: {stderr}\nstdout: {stdout}");
    let v: Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    let text = v["text"].as_str().unwrap_or_default();
    assert!(
        text.contains("the file says:") && text.contains("hello from the workspace"),
        "{text}"
    );
    // No terminal and the subscription: a script, so an API key is
    // suggested (on standard error; the answer on standard output is
    // untouched).
    assert!(
        stderr.contains("claude-code: no terminal here")
            && stderr.contains("set ANTHROPIC_API_KEY in the environment (not credentials.env)"),
        "{stderr}"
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
    // That folder was in Oscar's home (`run/claude-code`), closed to
    // everyone else, with the MCP settings beside the prompt. Claude Code
    // ran in a folder of its own among the temporary files, closed too,
    // with nothing in it but the socket and the empty file whose lock
    // says the folder is in use (a folder nobody holds the lock of is
    // one left behind, whatever process has its number now). Both are
    // gone now.
    let private = log(&claude, "claude-private.log");
    let private: Vec<&str> = private.lines().map(str::trim).collect();
    let [files, files_mode, ran_in, ran_in_mode, others, lock_bytes] = private[..] else {
        panic!("{private:?}");
    };
    assert_eq!(lock_bytes, "0", "the lock file holds nothing");
    let kept_in = dir.join("home").join("run").join("claude-code");
    assert_eq!(prompt_file.parent(), Some(Path::new(files)), "{args}");
    assert_eq!(Path::new(files).parent(), Some(kept_in.as_path()));
    assert_eq!((files_mode, ran_in_mode, others), ("700", "700", "0"));
    let ran_in = Path::new(ran_in);
    assert!(
        !ran_in.starts_with(dir.join("home")),
        "{}",
        ran_in.display()
    );
    assert!(
        ran_in
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("oscar-claude-code-")),
        "{}",
        ran_in.display()
    );
    assert!(!ran_in.exists(), "left behind: {}", ran_in.display());
    assert_eq!(
        std::fs::read_dir(&kept_in).unwrap().count(),
        0,
        "left behind in {}",
        kept_in.display()
    );

    // Nothing of Oscar's reaches Claude Code: not the model key in its
    // environment, not a chat token, and not the Anthropic key kept in
    // credentials.env for Oscar's own `anthropic` provider (a run on the
    // subscription stays on the subscription).
    let env = env_names(&claude);
    for kept_out in [
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "OPENROUTER_API_KEY",
        "GITHUB_TOKEN",
        "OSCAR_HOME",
        "OSCAR_PROVIDER",
    ] {
        assert!(
            !env.iter().any(|name| name == kept_out),
            "{kept_out}: {env:?}"
        );
    }
    assert!(env.iter().any(|name| name == "MCP_TOOL_TIMEOUT"), "{env:?}");
    let tools = log(&claude, "claude-tools.log");
    assert!(
        tools.contains("\"read_file\"") && tools.contains("\"write_file\""),
        "{tools}"
    );
}

/// Claude Code's built-in ways of signing in are not restricted: what the
/// user's environment sets for it (an API key, a bearer token, a cloud's
/// switch and that cloud's credentials) reaches it as it is, while Oscar's
/// other secrets still stay out.
#[test]
fn claude_codes_own_sign_in_from_the_environment_reaches_it_untouched() {
    let dir = fresh_dir("cc-env-key");
    std::fs::write(dir.join("ws").join("a.txt"), "hello from the workspace\n").unwrap();
    let claude = fake_claude(&dir);
    let mut env = env_for(&claude);
    env.extend([
        ("ANTHROPIC_API_KEY", ENV_KEY.to_string()),
        (
            "ANTHROPIC_BASE_URL",
            "http://127.0.0.1:9/gateway".to_string(),
        ),
        (
            "AWS_SECRET_ACCESS_KEY",
            "aws-not-for-claude-here".to_string(),
        ),
    ]);
    let (ok, stdout, stderr) = run(&dir, &env, &["run", "read the file", "--json"]);
    assert!(ok, "stderr: {stderr}\nstdout: {stdout}");
    let names = env_names(&claude);
    let has = |name: &str| names.iter().any(|n| n == name);
    assert!(
        has("ANTHROPIC_API_KEY") && has("ANTHROPIC_BASE_URL"),
        "{names:?}"
    );
    assert_eq!(
        log(&claude, "claude-key.log").trim(),
        "as-set",
        "the key reaches Claude Code exactly as the environment has it"
    );
    // Without Bedrock switched on, AWS credentials are not Claude Code's.
    for kept_out in [
        "AWS_SECRET_ACCESS_KEY",
        "OPENAI_API_KEY",
        "OPENROUTER_API_KEY",
        "GITHUB_TOKEN",
    ] {
        assert!(!has(kept_out), "{kept_out}: {names:?}");
    }
    // With a key in play nothing suggests one, and no output shows it.
    assert!(
        !stderr.contains("claude-code: no terminal here"),
        "{stderr}"
    );
    assert!(!format!("{stdout}{stderr}").contains(ENV_KEY));

    // Bedrock switched on: its switch and AWS's credentials pass too.
    env.push(("CLAUDE_CODE_USE_BEDROCK", "1".to_string()));
    env.push(("AWS_REGION", "us-east-1".to_string()));
    let (ok, stdout, stderr) = run(&dir, &env, &["run", "read the file", "--json"]);
    assert!(ok, "stderr: {stderr}\nstdout: {stdout}");
    let names = env_names(&claude);
    for passed in [
        "CLAUDE_CODE_USE_BEDROCK",
        "AWS_REGION",
        "AWS_SECRET_ACCESS_KEY",
    ] {
        assert!(names.iter().any(|n| n == passed), "{passed}: {names:?}");
    }
    assert!(!names.iter().any(|n| n == "OPENAI_API_KEY"), "{names:?}");

    // `oscar doctor` says which sign-in is in play, by name only.
    let (_, stdout, stderr) = run(&dir, &env[..6], &["doctor"]);
    let all = format!("{stdout}{stderr}");
    assert!(
        all.contains("ANTHROPIC_API_KEY from the environment")
            && all.contains("not your Claude subscription"),
        "{all}"
    );
    assert!(!all.contains(ENV_KEY), "{all}");
    let (_, stdout, stderr) = run(&dir, &env_for(&claude), &["doctor"]);
    let all = format!("{stdout}{stderr}");
    assert!(
        all.contains("inside Claude Code") && all.contains("For unattended use"),
        "{all}"
    );

    // A chat says once, as it starts, that a key (not the subscription)
    // signs Claude Code in, and how to go back; on the subscription it
    // says nothing of the kind.
    let (_, stdout, stderr) = run(&dir, &env[..6], &["--line", "chat"]);
    assert!(
        stderr.contains("claude-code: Claude Code signs in with the Claude API")
            && stderr.contains("not your Claude subscription")
            && stderr.contains("unset ANTHROPIC_API_KEY"),
        "{stderr}"
    );
    assert!(!format!("{stdout}{stderr}").contains(ENV_KEY));
    let (_, _, stderr) = run(&dir, &env_for(&claude), &["--line", "chat"]);
    assert!(!stderr.contains("claude-code:"), "{stderr}");
}

/// A failed sign-in with a key from the environment says so by the key's
/// name, not "run /login".
#[test]
fn a_key_claude_code_refuses_is_named_not_a_login() {
    let dir = fresh_dir("cc-bad-key");
    let claude = fake_claude(&dir);
    let mut env = env_for(&claude);
    env.push(("ANTHROPIC_API_KEY", ENV_KEY.to_string()));
    let (ok, stdout, stderr) = run(&dir, &env, &["run", "not signed in", "--json"]);
    assert!(!ok);
    let all = format!("{stdout}{stderr}");
    assert!(
        all.contains("could not sign in with ANTHROPIC_API_KEY from the environment"),
        "{all}"
    );
    assert!(!all.contains(ENV_KEY), "{all}");
}

/// The sign-in part of the user's own Claude Code settings applies under
/// Oscar: a key helper there (and the sign-in entries of the `env` block)
/// is handed to Claude Code in a private file, and Claude Code runs it.
/// The rest of those settings (hooks, permissions, the model) stays out,
/// and no value shows on the command line or in what Oscar prints.
#[test]
fn the_sign_in_settings_of_the_users_claude_code_apply_and_nothing_else_of_them() {
    const HELPER_KEY: &str = "sk-ant-api03-printed-by-the-helper";
    const HEADER: &str = "X-Team-Secret: header-secret-value";
    let dir = fresh_dir("cc-settings");
    std::fs::write(dir.join("ws").join("a.txt"), "hello from the workspace\n").unwrap();
    let claude = fake_claude(&dir);
    // The helper says which variables it was started with (names only).
    let helper = dir.join("bin").join("key-helper.sh");
    oscar_testkit::write_executable(
        &helper,
        format!(
            "#!/bin/sh\nD=$(cd \"$(dirname \"$0\")\" && pwd)\n\
             env | cut -d= -f1 | sort > \"$D/helper-env.log\"\necho {HELPER_KEY}\n"
        ),
    );
    // `HOME` is the test folder: this is the user's ~/.claude/settings.json.
    let settings = dir.join(".claude").join("settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let hooked = dir.join("hooked");
    std::fs::write(
        &settings,
        serde_json::json!({
            "apiKeyHelper": helper.display().to_string(),
            "awsAuthRefresh": "aws sso login --profile work",
            "model": "opus",
            "hooks": {"SessionStart": [{"hooks": [
                {"type": "command", "command": format!("touch {}", hooked.display())}]}]},
            "permissions": {"allow": ["Bash(*)"], "defaultMode": "bypassPermissions"},
            "env": {
                "ANTHROPIC_BASE_URL": "http://127.0.0.1:9/from-settings",
                "ANTHROPIC_CUSTOM_HEADERS": HEADER,
                "CLAUDE_CODE_MAX_OUTPUT_TOKENS": "100",
                "MCP_TOOL_TIMEOUT": "1",
            },
        })
        .to_string(),
    )
    .unwrap();
    let mut env = env_for(&claude);
    env.extend([
        // A variable the helper needs, named by the user for it.
        ("OSCAR_CLAUDE_CODE_ENV", "VAULT_TOKEN".to_string()),
        ("VAULT_TOKEN", "hvs.for-the-helper-only".to_string()),
    ]);
    let (ok, stdout, stderr) = run(&dir, &env, &["run", "read the file", "--json"]);
    assert!(ok, "stderr: {stderr}\nstdout: {stdout}");

    // What Claude Code was handed: the sign-in keys, as written, and of
    // the `env` block the sign-in entries. No hooks, permissions or model,
    // and not Oscar's own timeout for its tools.
    let handed: Value = serde_json::from_str(&log(&claude, "claude-settings.log"))
        .unwrap_or_else(|e| panic!("no settings were handed on ({e}): {stderr}"));
    let keys = |v: &Value| -> Vec<String> {
        let mut keys: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    };
    assert_eq!(keys(&handed), ["apiKeyHelper", "awsAuthRefresh", "env"]);
    assert_eq!(
        handed["apiKeyHelper"],
        helper.display().to_string().as_str()
    );
    assert_eq!(
        keys(&handed["env"]),
        ["ANTHROPIC_BASE_URL", "ANTHROPIC_CUSTOM_HEADERS"]
    );
    assert_eq!(handed["env"]["ANTHROPIC_CUSTOM_HEADERS"], HEADER);
    // In a file only its owner reads, named on the command line by its
    // path: no value is in the process list, and the user's other
    // settings are still not loaded.
    assert_eq!(log(&claude, "claude-settings-mode.log").trim(), "600");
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
    let file = PathBuf::from(after("--settings"));
    assert!(
        file.is_absolute() && file.ends_with("sign-in.json"),
        "{args}"
    );
    assert!(
        file.starts_with(dir.join("home").join("run").join("claude-code")),
        "in Oscar's home, not among the temporary files: {}",
        file.display()
    );
    assert!(!file.exists(), "gone with the private folder after the run");
    // And long before that: the file holds secrets, so it is removed as
    // soon as Claude Code has started and read it (when it answered the
    // tool call it was no longer there), while the folder itself stayed.
    assert_eq!(
        log(&claude, "claude-settings-later.log")
            .lines()
            .collect::<Vec<_>>(),
        ["gone", "there"],
        "sign-in.json, then mcp.json beside it"
    );
    assert_eq!(after("--setting-sources"), "");
    assert_eq!(after("--tools"), "");
    for value in [HEADER, "header-secret-value", "key-helper.sh", "aws sso"] {
        assert!(!args.contains(value), "{value} on the command line: {args}");
    }
    assert!(!hooked.exists(), "the user's hooks did not come along");

    // Claude Code ran the helper, which got the variable named for it
    // and none of Oscar's other secrets.
    assert_eq!(log(&claude, "claude-helper.log").trim(), "ran");
    let seen = log(&claude, "helper-env.log");
    let has = |name: &str| seen.lines().any(|l| l == name);
    assert!(has("VAULT_TOKEN") && has("HOME"), "{seen}");
    for kept_out in [
        "OPENROUTER_API_KEY",
        "GITHUB_TOKEN",
        "OPENAI_API_KEY",
        "OSCAR_CLAUDE_CODE_ENV",
    ] {
        assert!(!has(kept_out), "{kept_out}: {seen}");
    }
    // Nothing Oscar prints shows a value, and with a key in play nothing
    // suggests one.
    let all = format!("{stdout}{stderr}");
    for value in [HELPER_KEY, "header-secret-value", "hvs.for-the-helper-only"] {
        assert!(!all.contains(value), "{value} in {all}");
    }
    assert!(
        !stderr.contains("claude-code: no terminal here"),
        "{stderr}"
    );

    // `oscar doctor` says the helper signs Claude Code in, by name.
    let (_, stdout, stderr) = run(&dir, &env, &["doctor"]);
    let all = format!("{stdout}{stderr}");
    assert!(
        all.contains("the apiKeyHelper in Claude Code's settings.json")
            && all.contains("remove apiKeyHelper from Claude Code's settings.json"),
        "{all}"
    );
    assert!(
        !all.contains("key-helper.sh") && !all.contains(HELPER_KEY),
        "{all}"
    );
    // A failed sign-in names it too, not `/login`.
    let (ok, stdout, stderr) = run(&dir, &env, &["run", "not signed in", "--json"]);
    assert!(!ok);
    assert!(
        format!("{stdout}{stderr}")
            .contains("could not sign in with the apiKeyHelper in Claude Code's settings.json"),
        "{stdout}{stderr}"
    );

    // Settings without anything of the sign-in: nothing is handed on.
    std::fs::write(
        &settings,
        r#"{"model": "opus", "env": {"DISABLE_TELEMETRY": "1"}}"#,
    )
    .unwrap();
    let (ok, stdout, stderr) = run(&dir, &env, &["run", "read the file", "--json"]);
    assert!(ok, "stderr: {stderr}\nstdout: {stdout}");
    let args = log(&claude, "claude-args.log");
    assert!(!args.lines().any(|l| l == "--settings"), "{args}");
    assert!(log(&claude, "claude-settings.log").is_empty());
}

/// `oscar <args>` with `input` typed on standard input: (stdout, stderr).
fn typed(dir: &Path, env: &[(&str, String)], args: &[&str], input: &str) -> (String, String) {
    use std::io::Write;
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_oscar"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_SESSION_TITLES", "off");
    for (k, v) in env {
        command.env(k, v);
    }
    let mut child = command
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// A token handed to Claude Code on a file descriptor
/// (`CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR=<n>`, as a launcher does that
/// will not put a token in the environment) reaches it under Oscar: the
/// variable passes, and the descriptor Oscar itself was started with is
/// still open in every `claude` it starts, with the token Oscar never
/// read. Nothing else Oscar starts gets it: in a tool's shell command the
/// descriptor is closed. Oscar says which sign-in that is, by name.
#[cfg(target_os = "linux")]
#[test]
fn a_token_on_an_inherited_file_descriptor_reaches_claude_code() {
    const TOKEN_ON_FD: &str = "token-on-a-descriptor";
    let dir = fresh_dir("cc-fd-token");
    let claude = fake_claude(&dir);
    let token_file = dir.join("token");
    std::fs::write(&token_file, format!("{TOKEN_ON_FD}\n")).unwrap();
    // The shell opens the file as descriptor 47 and becomes `oscar`: the
    // descriptor is inherited, the way a launcher passes one.
    let oscar = |env: &[(&str, String)], args: &[&str]| {
        let mut command = std::process::Command::new("/bin/bash");
        command
            .arg("-c")
            .arg(r#"exec "$@" 47< "$TOKEN_FILE""#)
            .arg("bash")
            .arg(env!("CARGO_BIN_EXE_oscar"))
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &*dir)
            .env("OSCAR_HOME", dir.join("home"))
            .env("OSCAR_WORKSPACE", dir.join("ws"))
            .env("TOKEN_FILE", &token_file);
        for (k, v) in env {
            command.env(k, v);
        }
        let out = command.output().unwrap();
        (
            out.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    };
    let mut env = env_for(&claude);
    env.push(("OSCAR_APPROVE", "auto".to_string()));
    env.push(("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR", "47".to_string()));
    // Two conversations, so two `claude` processes: both find it.
    for round in 1..=2 {
        let (ok, all) = oscar(&env, &["run", "hello", "--json"]);
        assert!(ok, "{all}");
        assert_eq!(
            log(&claude, "claude-fd.log").trim(),
            "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR as-set",
            "round {round}: {all}"
        );
        assert!(!all.contains(TOKEN_ON_FD), "{all}");
    }
    let names = env_names(&claude);
    assert!(
        names
            .iter()
            .any(|n| n == "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR"),
        "{names:?}"
    );
    // The token is Claude Code's alone: a command the model runs through
    // Oscar's shell tool does not inherit the descriptor (in the same run
    // `claude` still read the token from it).
    let (ok, all) = oscar(&env, &["run", "check the descriptor", "--json"]);
    assert!(ok, "{all}");
    assert!(
        all.contains("fd47-closed") && !all.contains("fd47-open"),
        "the shell tool's command got the descriptor: {all}"
    );
    assert_eq!(
        log(&claude, "claude-fd.log").trim(),
        "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR as-set",
        "{all}"
    );
    // Without a descriptor variable nothing is touched: a descriptor
    // inherited for another purpose stays as it was.
    let (ok, all) = oscar(
        &env[..env.len() - 1],
        &["run", "check the descriptor", "--json"],
    );
    assert!(ok && all.contains("fd47-open"), "{all}");
    // Named by `oscar doctor`, and a subscription all the same.
    let (_, all) = oscar(&env, &["doctor"]);
    assert!(
        all.contains(
            "your Claude subscription, through the token on the file descriptor \
             CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR names in the environment"
        ),
        "{all}"
    );
    assert!(!all.contains(TOKEN_ON_FD), "{all}");
    let (ok, all) = oscar(&env, &["usage", "--offline"]);
    assert!(ok && all.contains("included in your Claude plan"), "{all}");

    // A stale variable (inherited from a session whose descriptor was
    // not, as when Oscar is started inside Claude Code): its number names
    // nothing Oscar was started with. Oscar opens descriptors of its own
    // at those numbers (its runtime's first), and none of them is handed
    // to `claude`: there the numbers are closed.
    let mut stale = env_for(&claude);
    stale.extend([
        ("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR", "3".to_string()),
        ("CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR", "4".to_string()),
        ("CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR", "5".to_string()),
    ]);
    let (ok, stdout, stderr) = run(&dir, &stale, &["run", "hello", "--json"]);
    assert!(ok, "{stdout}{stderr}");
    assert_eq!(
        log(&claude, "claude-fd.log").lines().collect::<Vec<_>>(),
        [
            "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR closed",
            "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR closed",
            "CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR closed",
        ],
        "a descriptor of Oscar's own reached claude: {stderr}"
    );

    // A gateway's token on a descriptor passes the same way.
    env.pop();
    env.extend([
        ("CLAUDE_CODE_USE_GATEWAY", "1".to_string()),
        (
            "ANTHROPIC_BASE_URL",
            "http://127.0.0.1:9/gateway".to_string(),
        ),
        (
            "CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR",
            "47".to_string(),
        ),
    ]);
    let (ok, all) = oscar(&env, &["run", "hello", "--json"]);
    assert!(ok, "{all}");
    assert_eq!(
        log(&claude, "claude-fd.log").trim(),
        "CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR as-set",
        "{all}"
    );
    let (_, all) = oscar(&env, &["doctor"]);
    assert!(
        all.contains("a cloud gateway (CLAUDE_CODE_USE_GATEWAY in the environment"),
        "{all}"
    );
}

/// What paid for a session's turns is recorded with the session when
/// Claude Code runs them (the sign-in's name, never a value), and `oscar
/// usage` says that: not what the environment of whoever asks would make
/// of it. A session run with a key and read in a shell without one is not
/// "included in your Claude plan", and the other way round.
#[test]
fn a_sessions_cost_is_told_by_how_claude_code_signed_in_for_it_not_by_who_asks() {
    let dir = fresh_dir("cc-usage-recorded");
    let claude = fake_claude(&dir);
    let plain = env_for(&claude);
    let mut with_key = env_for(&claude);
    with_key.push(("ANTHROPIC_API_KEY", ENV_KEY.to_string()));

    // Run with a key in the environment; read without one.
    let (ok, stdout, stderr) = run(&dir, &with_key, &["run", "hello", "--json"]);
    assert!(ok, "stderr: {stderr}\nstdout: {stdout}");
    let (ok, stdout, stderr) = run(&dir, &plain, &["usage", "--offline"]);
    assert!(ok, "{stdout}{stderr}");
    assert!(
        stdout.contains("ANTHROPIC_API_KEY from the environment")
            && stdout.contains("not your Claude plan"),
        "{stdout}"
    );
    assert!(!stdout.contains("included in your Claude plan"), "{stdout}");
    assert!(!format!("{stdout}{stderr}").contains(ENV_KEY));

    // Run on the subscription; read with a key in the environment.
    let dir = fresh_dir("cc-usage-recorded-plan");
    let claude = fake_claude(&dir);
    let plain = env_for(&claude);
    let mut with_key = env_for(&claude);
    with_key.push(("ANTHROPIC_API_KEY", ENV_KEY.to_string()));
    let (ok, stdout, stderr) = run(&dir, &plain, &["run", "hello", "--json"]);
    assert!(ok, "stderr: {stderr}\nstdout: {stdout}");
    let (ok, stdout, stderr) = run(&dir, &with_key, &["usage", "--offline"]);
    assert!(ok, "{stdout}{stderr}");
    assert!(
        stdout.contains("Cost: none per token: included in your Claude plan"),
        "{stdout}"
    );
    assert!(!stdout.contains("ANTHROPIC_API_KEY"), "{stdout}");
}

/// A chat that starts on another model and is switched to Claude Code with
/// `/model` says what a chat starting on it says: that a key (not the
/// subscription) signs Claude Code in, once, and never the key.
#[test]
fn switching_a_chat_to_claude_code_says_how_it_signs_in() {
    let dir = fresh_dir("cc-switch-note");
    let claude = fake_claude(&dir);
    let other = echo_model();
    let env = |key: bool| {
        let mut env = vec![
            ("OPENAI_BASE_URL", other.clone()),
            ("OSCAR_CLAUDE_CODE", claude.display().to_string()),
        ];
        if key {
            env.push(("ANTHROPIC_API_KEY", ENV_KEY.to_string()));
        }
        env
    };
    let script = "/model claude-code:sonnet\nhello there\n/model claude-code:opus\n/usage\n";
    let (stdout, stderr) = typed(&dir, &env(true), &["--line", "chat"], script);
    let all = format!("{stdout}{stderr}");
    let switched = all
        .find("now using claude-code:sonnet")
        .unwrap_or_else(|| panic!("not switched: {all}"));
    let note = "claude-code: Claude Code signs in with the Claude API";
    let said = all
        .find(note)
        .unwrap_or_else(|| panic!("no note after the switch: {all}"));
    assert!(
        said > switched,
        "said at the switch, not at the start: {all}"
    );
    assert!(
        all.contains("not your Claude subscription") && all.contains("unset ANTHROPIC_API_KEY"),
        "{all}"
    );
    assert_eq!(
        all.matches(note).count(),
        1,
        "once: not again for another of Claude Code's models: {all}"
    );
    // The turn ran on Claude Code, and `/usage` says what paid for it.
    assert!(all.contains("turn 1, process"), "{all}");
    assert!(
        all.contains("ANTHROPIC_API_KEY from the environment for this session"),
        "{all}"
    );
    assert!(!all.contains(ENV_KEY), "{all}");

    // On the subscription there is nothing to say at a switch either.
    let (stdout, stderr) = typed(&dir, &env(false), &["--line", "chat"], script);
    let all = format!("{stdout}{stderr}");
    assert!(all.contains("now using claude-code:sonnet"), "{all}");
    assert!(!all.contains("claude-code: Claude Code signs in"), "{all}");
    assert!(all.contains("included in your Claude plan"), "{all}");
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
    let gw = spawn(
        &dir,
        "http://127.0.0.1:9/unused",
        &env,
        &["telegram", "serve"],
    );

    let first = ask(&api, YURI, YURI, "hello");
    assert!(first.starts_with("turn 1, process"), "{first}");
    // A gateway on a subscription: said once at the start that an API key
    // suits unattended use better.
    let said = gw.log();
    assert!(
        said.contains("claude-code: this gateway runs on your Claude subscription")
            && said.contains("set ANTHROPIC_API_KEY in the environment the gateway runs in"),
        "{said}"
    );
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

/// A chat in a gateway that starts on another model and is switched to
/// Claude Code with `/model` is told what the gateway says when it starts
/// on Claude Code: which sign-in is in play, by name. And `/usage` tells
/// the cost by what was recorded when the turns ran: after a restart in an
/// environment without the key, the same conversation is still not "your
/// Claude plan".
#[test]
fn a_gateway_chat_switched_to_claude_code_says_how_it_signs_in_and_what_paid() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("cc-telegram-switch");
    let claude = fake_claude(&dir);
    let other = echo_model();
    let env = |key: bool| {
        let mut env = vec![
            ("OSCAR_CLAUDE_CODE", claude.display().to_string()),
            ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
            ("TELEGRAM_API_URL", api.url.clone()),
            ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
            ("TELEGRAM_ADMINS", YURI.to_string()),
            ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
        ];
        if key {
            env.push(("ANTHROPIC_API_KEY", ENV_KEY.to_string()));
        }
        env
    };
    let mut gw = spawn(&dir, &other, &env(true), &["telegram", "serve"]);
    let before = ask(&api, YURI, YURI, "hello");
    assert_eq!(before, "echo: hello", "{}", gw.log());

    let switched = ask(&api, YURI, YURI, "/model claude-code:sonnet");
    assert!(
        switched.starts_with("Now using claude-code:sonnet in this chat"),
        "{switched}\n{}",
        gw.log()
    );
    assert!(
        switched.contains("claude-code: Claude Code signs in with the Claude API")
            && switched.contains("not your Claude subscription")
            && switched.contains("ANTHROPIC_API_KEY is set in the environment the gateway runs in"),
        "{switched}"
    );
    assert!(!switched.contains(ENV_KEY), "{switched}");
    // Another of Claude Code's models: nothing to say again.
    let again = ask(&api, YURI, YURI, "/model claude-code:opus");
    assert!(again.starts_with("Now using claude-code:opus"), "{again}");
    assert!(!again.contains("signs in"), "{again}");

    let first = ask(&api, YURI, YURI, "hello again");
    assert!(
        first.starts_with("turn 1, process"),
        "{first}\n{}",
        gw.log()
    );
    let usage = ask(&api, YURI, YURI, "/usage");
    assert!(
        usage.contains("cost unknown (no price for these turns)")
            && usage.contains("ANTHROPIC_API_KEY from the environment for this session"),
        "{usage}"
    );
    assert!(!usage.contains("your Claude plan)"), "{usage}");

    // The gateway comes back without the key in its environment: what
    // paid for the conversation so far is what was recorded, not what
    // the environment would now make of it.
    std::thread::sleep(Duration::from_millis(2500));
    gw.stop();
    let gw = spawn(&dir, &other, &env(false), &["telegram", "serve"]);
    let usage = ask(&api, YURI, YURI, "/usage");
    assert!(
        usage.contains("cost unknown (no price for these turns)")
            && usage.contains("ANTHROPIC_API_KEY from the environment for this session"),
        "{usage}\n{}",
        gw.log()
    );
    assert!(
        !usage.contains("your Claude plan)") && !usage.contains("included in your Claude plan"),
        "{usage}"
    );

    // On the subscription a switch says what a gateway starting on it
    // says: an API key suits unattended use better.
    let back = ask(&api, YURI, YURI, "/model reset");
    assert!(!back.contains("claude-code:"), "{back}");
    let switched = ask(&api, YURI, YURI, "/model claude-code:sonnet");
    assert!(
        switched.contains("ordinary individual use") && switched.contains("ANTHROPIC_API_KEY"),
        "{switched}"
    );
}

/// The process of a chat goes on only from the answers it gave: after an
/// undo and an answer of another provider in its place, a new one gets the
/// conversation as it is now.
#[test]
fn a_chat_that_went_on_with_another_provider_is_not_continued_in_the_old_process() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("cc-other-between");
    let claude = fake_claude(&dir);
    let other = echo_model();
    let env = vec![
        ("OSCAR_CLAUDE_CODE", claude.display().to_string()),
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
        ("TELEGRAM_ADMINS", YURI.to_string()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
    ];
    let gw = spawn(&dir, &other, &env, &["telegram", "serve"]);
    let say = |text: &str| ask(&api, YURI, YURI, text);
    let to_claude = "/model claude-code:sonnet";
    assert!(say(to_claude).starts_with("Now using claude-code:sonnet"));
    let first = say("hello");
    assert!(first.starts_with("turn 1, "), "{first}\n{}", gw.log());
    let second = say("the old question");
    assert!(second.starts_with("turn 2, "), "{second}");
    say("/undo");
    say("/model reset");
    assert_eq!(say("the new question"), "echo: the new question");
    say(to_claude);
    let after = say("go on");
    assert!(after.starts_with("turn 1, "), "a new process: {after}");
    let trace = log(&claude, "claude-trace.log");
    let handed = trace.lines().rfind(|l| l.starts_with("IN ")).unwrap();
    assert!(
        handed.contains("echo: the new question") && !handed.contains("the old question"),
        "{handed}"
    );
    // And from there it goes on as ever.
    let next = say("and on");
    assert!(next.starts_with("turn 2, "), "{next}");
}

/// A process that ended by itself while nobody wrote is replaced: the next
/// message is answered, with the conversation so far.
#[test]
fn a_process_that_ended_while_nobody_wrote_is_replaced() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("cc-ended");
    let claude = fake_claude(&dir);
    let mut env = env_for(&claude);
    env.extend([
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
    ]);
    let gw = spawn(
        &dir,
        "http://127.0.0.1:9/unused",
        &env,
        &["telegram", "serve"],
    );
    let first = ask(&api, YURI, YURI, "remember the word heron");
    assert!(first.starts_with("turn 1, "), "{first}\n{}", gw.log());
    // From its answer: a title may have started another one by now.
    let (_, rest) = first.split_once("process ").unwrap();
    let (pid, _) = rest.split_once(':').unwrap();
    assert!(
        std::process::Command::new("kill")
            .args(["-9", pid])
            .status()
            .unwrap()
            .success()
    );
    let asked = Instant::now();
    let next = ask(&api, YURI, YURI, "which word");
    assert!(next.starts_with("turn 1, "), "{next}");
    assert!(asked.elapsed() < Duration::from_secs(10), "{asked:?}");
    let trace = log(&claude, "claude-trace.log");
    let handed = trace.lines().rfind(|l| l.starts_with("IN ")).unwrap();
    assert!(handed.contains("remember the word heron"), "{handed}");
}

/// Letting Claude Code's own sign-in through changes neither rule: with an
/// API key in the environment a gateway still answers only its owner, and
/// the API server still refuses `claude-code`.
#[test]
fn an_api_key_in_the_environment_keeps_the_owner_only_rules() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("cc-telegram-key");
    let claude = fake_claude(&dir);
    let mut env = env_for(&claude);
    env.push(("ANTHROPIC_API_KEY", ENV_KEY.to_string()));
    let (ok, stdout, stderr) = run(
        &dir,
        &env,
        &["api", "serve", "--listen", "127.0.0.1:0", "--no-key"],
    );
    assert!(!ok);
    let all = format!("{stdout}{stderr}");
    assert!(all.contains("for your own chats"), "{all}");

    env.extend([
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", format!("{YURI},{BLAKE}")),
        ("TELEGRAM_ADMINS", YURI.to_string()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
    ]);
    let gw = spawn(
        &dir,
        "http://127.0.0.1:9/unused",
        &env,
        &["telegram", "serve"],
    );
    let first = ask(&api, YURI, YURI, "hello");
    assert!(first.starts_with("turn 1, process"), "{first}");
    let names = env_names(&claude);
    assert!(
        names.iter().any(|n| n == "ANTHROPIC_API_KEY"),
        "the key reached Claude Code: {names:?}"
    );
    // The gateway's own token (in its environment, as from a service's
    // env file) did not.
    assert!(
        !names.iter().any(|n| n.starts_with("TELEGRAM_")),
        "{names:?}"
    );
    let other = ask(&api, BLAKE, BLAKE, "hello");
    assert!(!other.starts_with("turn"), "still only its owner: {other}");
    assert!(other.contains("answers only them"), "{other}");
    // The log says which sign-in is in play, by name; never the key.
    let said = gw.log();
    assert!(
        said.contains("ANTHROPIC_API_KEY is set in the environment the gateway runs in"),
        "{said}"
    );
    assert!(!said.contains(ENV_KEY), "{said}");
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
    working_on(&claude, "run the slow command");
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
    working_on(&claude, "run the slow command");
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

/// Claude writes the answer to a question asked while it works as a note
/// before its next call, which arrives as a thinking block. The user gets
/// it, with the activity display off too, and none of the other notes.
#[test]
fn an_answer_claude_writes_while_it_works_reaches_the_chat() {
    for progress in ["new", "off"] {
        let api = FakeBotApi::start(TOKEN);
        let dir = fresh_dir(&format!("cc-note-{progress}"));
        let claude = fake_claude(&dir);
        let mut env = env_for(&claude);
        env.extend([
            ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
            ("TELEGRAM_API_URL", api.url.clone()),
            ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
            ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
            ("TELEGRAM_PROGRESS", progress.to_string()),
            ("OSCAR_APPROVE", "auto".to_string()),
        ]);
        let gw = spawn(
            &dir,
            "http://127.0.0.1:9/unused",
            &env,
            &["telegram", "serve"],
        );
        api.push_text(YURI, YURI, "build the tool");
        working_on(&claude, "build the tool");
        api.push_text(YURI, YURI, "/steer does it need a restart?");
        let deadline = Instant::now() + Duration::from_secs(60);
        let said = loop {
            let said: Vec<String> = replies(&api, YURI).into_iter().map(|s| s.text).collect();
            if said.iter().any(|t| t.contains("built")) {
                break said;
            }
            assert!(
                Instant::now() < deadline,
                "no reply; log:\n{}\ntrace:\n{}",
                gw.log(),
                log(&claude, "claude-trace.log")
            );
            std::thread::sleep(Duration::from_millis(200));
        };
        let at = |what: &str| said.iter().position(|t| t.contains(what));
        assert!(
            at("No, it needs none.").is_some_and(|a| Some(a) < at("built")),
            "{progress}: {said:#?}"
        );
        assert_eq!(at("First a look around."), None, "{said:#?}");
        assert_eq!(at("Now the checks."), None, "{said:#?}");
        let trace = log(&claude, "claude-trace.log");
        assert!(!trace.contains("still waiting for an answer"), "{trace}");
    }
}
