//! Terminal extras through the real binary with scripted models: loops and
//! heartbeats kept across a restart of the chat, the settings commands of
//! the line chat (`/version`, `/history`, `/config`, `/debug`, `/toolsets`,
//! `/skills`), `oscar sessions list --origin/--since`, `export --all`,
//! `prune --keep`, `-r <title> --create-if-missing`, `-r` going back to the
//! session's folder (and `--here`), and `oscar run --run-budget`. Nothing
//! leaves the machine.

mod chat_support;

use chat_support::{fresh_dir, last_user, scripted};
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Stdio};

fn model() -> String {
    scripted(|body| json!({"content": format!("echo: {}", last_user(body))}))
}

fn oscar(dir: &Path, model: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_oscar"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", model)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_SESSION_TITLES", "off");
    command
}

/// `oscar --line chat <args>` fed `lines`: (stdout, stderr).
fn line_chat(dir: &Path, model: &str, args: &[&str], lines: &[&str]) -> (String, String) {
    let mut child = oscar(dir, model)
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .args(["--line", "chat"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for line in lines {
            writeln!(stdin, "{line}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// `oscar run` in `cwd` (no workspace set: the folder is the workspace).
fn run_in(dir: &Path, cwd: &Path, model: &str, args: &[&str]) -> (i32, String, String) {
    let out = oscar(dir, model)
        .current_dir(cwd)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn loops_and_heartbeats_come_back_when_the_session_is_resumed() {
    let dir = fresh_dir("h2-standing");
    let model = model();
    let (out, err) = line_chat(
        &dir,
        &model,
        &["--new-session-id", "s-h2loop"],
        &[
            "/loop 5m check the build --until all green",
            "/heartbeat every 30m",
            "/exit",
        ],
    );
    let both = format!("{out}{err}");
    assert!(
        both.contains("until a reply contains \"all green\""),
        "{both}"
    );
    // A new process on the same session: they are back.
    let (out, err) = line_chat(&dir, &model, &["-r", "s-h2loop"], &["/loop", "/exit"]);
    let both = format!("{out}{err}");
    assert!(both.contains("Loop kept from before"), "{both}");
    assert!(both.contains("Heartbeat kept from before"), "{both}");
    assert!(
        both.contains("Loop: every 5m") && both.contains("(until \"all green\")"),
        "{both}"
    );
    // Stopped, it stays stopped.
    line_chat(&dir, &model, &["-r", "s-h2loop"], &["/loop stop", "/exit"]);
    let (out, err) = line_chat(&dir, &model, &["-r", "s-h2loop"], &["/loop", "/exit"]);
    let both = format!("{out}{err}");
    assert!(!both.contains("Loop kept from before"), "{both}");
    assert!(both.contains("No loop is set"), "{both}");
}

/// `/skills` in a terminal chat: each skill with where it comes from, the
/// filters, turning skills off and on (as `oscar skills disable | enable`),
/// a turned-off skill still listed (marked, no longer a command), and the
/// categories.
#[test]
fn the_line_chat_lists_skills_by_source_and_turns_them_off_and_on() {
    let dir = fresh_dir("h2-skills");
    let model = model();
    let mine = dir.join("home/skills/my-notes");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(
        mine.join("SKILL.md"),
        "---\nname: my-notes\ndescription: Keeps notes for tests.\n---\n# my-notes\n",
    )
    .unwrap();
    let (out, err) = line_chat(
        &dir,
        &model,
        &[],
        &[
            "/skills custom",
            "/skills disable my-notes pdf",
            "/my-notes hi",
            "/skills off",
            "/skills list nope",
            "/skills OFF",
            "/skills enable pdf",
            "/skills disable no-such-skill",
            "/skills categories",
            "/skills disable pdf --on cli",
            "/skills bundled",
            "/skills enable my-notes",
            "/my-notes hi",
            "/exit",
        ],
    );
    let both = format!("{out}{err}");
    assert!(both.contains("1 of "), "{both}");
    assert!(both.contains("skills (custom):"), "{both}");
    assert!(
        both.contains("  /my-notes  Keeps notes for tests."),
        "{both}"
    );
    assert!(
        both.contains("turned off everywhere (skills_disabled): my-notes, pdf"),
        "{both}"
    );
    // Turned off: no longer a command in this chat, at once.
    assert!(both.contains("unknown command /my-notes"), "{both}");
    // Off: listed without the slash, marked.
    assert!(both.contains("skills (off):"), "{both}");
    assert!(
        both.contains("  my-notes  Keeps notes for tests. [off]"),
        "{both}"
    );
    assert!(both.contains("[bundled, read-only] [off]"), "{both}");
    assert!(both.contains("usage: /skills list [bundled"), "{both}");
    // The words are lower case, as the other subcommands.
    assert!(both.contains("usage: /skills [list] [bundled"), "{both}");
    assert!(both.contains("on again everywhere: pdf"), "{both}");
    assert!(
        both.contains("no skill or category named no-such-skill (`/skills list`"),
        "{both}"
    );
    assert!(
        both.contains("`/skills disable <category>` turns one off"),
        "{both}"
    );
    // Off on this chat's own surface: no slash here either.
    assert!(
        both.contains("turned off on cli (skills_disabled_cli): pdf"),
        "{both}"
    );
    assert!(both.contains("[bundled, read-only] [off on cli]"), "{both}");
    assert!(
        both.lines()
            .any(|l| l.starts_with("  pdf  ") && l.ends_with("[off on cli]")),
        "{both}"
    );
    // On again: a command again, at once.
    assert!(
        both.contains("skill loaded for this turn: my-notes"),
        "{both}"
    );
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap_or_default();
    assert!(config.contains("skills_disabled_cli = \"pdf\""), "{config}");
    assert!(!config.contains("skills_disabled ="), "{config}");
}

#[test]
fn the_line_chat_shows_versions_history_settings_and_tools() {
    let dir = fresh_dir("h2-commands");
    let model = model();
    let (out, err) = line_chat(
        &dir,
        &model,
        &[],
        &[
            "first question",
            "/history",
            "/version",
            "/config theme gruvbox",
            "/config theme",
            "/config SOME_SERVICE_API_KEY sk-not-shown-0123456789abcdef",
            "/config",
            "/debug",
            "/toolsets",
            "/skills show no-such-skill",
            "/focus",
            "/moa deep hello",
            "/exit",
        ],
    );
    let both = format!("{out}{err}");
    assert!(both.contains("you: first question"), "{both}");
    assert!(both.contains("Oscar Agent "), "{both}");
    assert!(both.contains("theme = gruvbox"), "{both}");
    assert!(both.contains("SOME_SERVICE_API_KEY saved to"), "{both}");
    assert!(
        !both.contains("sk-not-shown"),
        "a secret is never shown: {both}"
    );
    assert!(both.contains("SOME_SERVICE_API_KEY = ********"), "{both}");
    assert!(both.contains("keys set (values never shown)"), "{both}");
    assert!(both.contains("Groups:"), "{both}");
    assert!(both.contains("no skill `no-such-skill`"), "{both}");
    assert!(
        both.contains("/focus is for the full-screen chat"),
        "{both}"
    );
    // `/moa` runs in the line chat too: a preset that is not configured is
    // said so, and nothing is switched.
    assert!(
        both.contains("model not switched:") && both.contains("deep"),
        "{both}"
    );
    // The secret went to credentials.env, never config.toml, and not into
    // the input history.
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap_or_default();
    assert!(config.contains("gruvbox") && !config.contains("sk-not-shown"));
    let creds = std::fs::read_to_string(dir.join("home/credentials.env")).unwrap();
    assert!(creds.contains("SOME_SERVICE_API_KEY"));
    for name in ["history", "line_history"] {
        let kept = std::fs::read_to_string(dir.join("home").join(name)).unwrap_or_default();
        assert!(!kept.contains("sk-not-shown"), "{name}: {kept}");
    }
}

#[test]
fn the_line_chat_runs_one_turn_on_another_model_then_goes_back() {
    let dir = fresh_dir("r1-once");
    // Each reply says which model wrote it.
    let model = scripted(|body| {
        json!({"content": format!(
            "echo({}): {}",
            body["model"].as_str().unwrap_or("?"),
            last_user(body)
        )})
    });
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        "[moa.pair]\naggregator = \"openai-compatible:agg\"\nreferences = [\"openai-compatible:ref\"]\n",
    )
    .unwrap();
    let (out, err) = line_chat(
        &dir,
        &model,
        &[],
        &[
            "/model --once other-model",
            "one",
            "two",
            "/moa pair three",
            "four",
            "/moa pair",
            "/model --once",
            "/exit",
        ],
    );
    let both = format!("{out}{err}");
    assert!(
        both.contains("for one turn only: then back on fake"),
        "{both}"
    );
    assert!(both.contains("echo(other-model): one"), "{both}");
    assert!(both.contains("back on "), "{both}");
    assert!(both.contains("echo(fake): two"), "{both}");
    // `/moa`: the prompt runs at once through the mixture, then back.
    assert!(both.contains("echo(agg): "), "{both}");
    assert!(both.contains("echo(fake): four"), "{both}");
    assert!(both.contains("usage: /moa <preset> <prompt>"), "{both}");
    assert!(both.contains("usage: /model --once <model>"), "{both}");
}

#[test]
fn sessions_list_filters_export_all_and_prune_keep() {
    let dir = fresh_dir("h2-sessions");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let model = model();
    let ws = dir.join("ws");
    for id in ["telegram-a1", "telegram-a2", "telegram-a3", "s-local1"] {
        let (code, _, err) = run_in(&dir, &ws, &model, &["run", "--new-session-id", id, "hi"]);
        assert_eq!(code, 0, "{err}");
    }
    let list = |args: &[&str]| {
        let (code, out, err) = run_in(&dir, &ws, &model, &[&["sessions", "list"], args].concat());
        assert_eq!(code, 0, "{err}");
        out
    };
    let telegram = list(&["--origin", "telegram"]);
    assert!(
        telegram.contains("telegram-a1") && !telegram.contains("s-local1"),
        "{telegram}"
    );
    assert!(list(&["--since", "1h"]).contains("s-local1"));
    assert!(list(&["--since", "2999-01-01"]).contains("no sessions"));
    assert!(list(&["--workspace", "."]).contains("s-local1"));
    let (code, _, err) = run_in(&dir, &ws, &model, &["sessions", "list", "--origin", "mars"]);
    assert_ne!(code, 0);
    assert!(err.contains("one of terminal"), "{err}");

    let out_dir = dir.join("exported");
    let (code, out, err) = run_in(
        &dir,
        &ws,
        &model,
        &[
            "sessions",
            "export",
            "--all",
            "--out",
            out_dir.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("wrote 4 session(s)"), "{out}");
    assert!(out_dir.join("telegram-a2.md").is_file());

    let (code, out, err) = run_in(
        &dir,
        &ws,
        &model,
        &[
            "sessions", "prune", "--keep", "1", "--origin", "telegram", "--yes",
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("deleted 2 session(s) beyond the 1 most recent, from telegram"),
        "{out}"
    );
    let left = list(&["--all"]);
    assert!(
        left.contains("telegram-a3") && left.contains("s-local1"),
        "{left}"
    );
    assert!(!left.contains("telegram-a1"), "{left}");
}

#[test]
fn resume_goes_back_to_the_sessions_folder_unless_here_and_can_create_by_title() {
    let dir = fresh_dir("h2-resume");
    let (a, b) = (dir.join("project-a"), dir.join("project-b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let model = model();
    let (code, _, err) = run_in(
        &dir,
        &a,
        &model,
        &["run", "--new-session-id", "s-place", "hi"],
    );
    assert_eq!(code, 0, "{err}");
    let (code, _, err) = run_in(&dir, &b, &model, &["-r", "s-place", "run", "again"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        err.contains("working in") && err.contains("project-a"),
        "{err}"
    );
    let (code, _, err) = run_in(
        &dir,
        &b,
        &model,
        &["-r", "s-place", "--here", "run", "here"],
    );
    assert_eq!(code, 0, "{err}");
    assert!(!err.contains("working in"), "{err}");
    // A title that matches nothing: an error, or a new session with it.
    let (code, _, err) = run_in(&dir, &b, &model, &["-r", "Walrus plan", "run", "x"]);
    assert_ne!(code, 0);
    assert!(err.contains("no session matches"), "{err}");
    let (code, _, err) = run_in(
        &dir,
        &b,
        &model,
        &["-r", "Walrus plan", "--create-if-missing", "run", "x"],
    );
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("started session"), "{err}");
    let (code, out, _) = run_in(
        &dir,
        &b,
        &model,
        &["sessions", "list", "--search", "Walrus"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("Walrus plan"), "{out}");
}

/// A model that answers once and reports 600 tokens spent.
fn costly_model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 65536];
            loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if buf.len() >= p + 4 + len {
                        break;
                    }
                }
            }
            let text = json!({"choices": [{"delta": {"content": "done"}}]});
            let usage =
                json!({"choices": [], "usage": {"prompt_tokens": 500, "completion_tokens": 100}});
            let out = format!("data: {text}\n\ndata: {usage}\n\ndata: [DONE]\n\n");
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                    out.len()
                )
                .as_bytes(),
            );
        }
    });
    url
}

#[test]
fn a_run_budget_stops_with_a_summary() {
    let dir = fresh_dir("h2-budget");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let model = costly_model();
    let ws = dir.join("ws");
    let (code, _, err) = run_in(&dir, &ws, &model, &["run", "--run-budget", "100", "go"]);
    assert_eq!(code, 3, "{err}");
    assert!(err.contains("run budget reached (100 tokens)"), "{err}");
    assert!(err.contains("stopped after 600 tokens"), "{err}");
    let (code, _, err) = run_in(&dir, &ws, &model, &["run", "--run-budget", "100k", "go"]);
    assert_eq!(code, 0, "{err}");
    let (code, _, err) = run_in(&dir, &ws, &model, &["run", "--run-budget", "$0.10", "go"]);
    assert_ne!(code, 0);
    assert!(err.contains("needs the price"), "{err}");
    let (code, _, err) = run_in(&dir, &ws, &model, &["run", "--run-budget", "lots", "go"]);
    assert_ne!(code, 0);
    assert!(err.contains("--run-budget"), "{err}");
}

#[test]
fn a_profile_clone_takes_skills_and_memory_but_no_secrets() {
    let dir = fresh_dir("h2-clone");
    let work = dir.join(".oscar/profiles/work");
    let w = |rel: &str, text: &str| {
        let p = work.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    w("config.toml", "model = \"m-work\"\n");
    w(
        "skills/deploy/SKILL.md",
        "---\nname: deploy\ndescription: d\n---\nbody\n",
    );
    w("memories/MEMORY.md", "likes tea\n");
    w(
        "credentials.env",
        "OPENAI_API_KEY=sk-clone-0123456789abcdef\n",
    );
    w(
        "mcp.json",
        r#"{"servers":{"fs":{"command":"srv","trust":"trusted"}}}"#,
    );
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_oscar"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &*dir)
            .current_dir(dir.join("ws"))
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let out = run(&["profile", "clone", "work", "play"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("secrets left out: credentials.env"), "{text}");
    let play = dir.join(".oscar/profiles/play");
    assert!(play.join("skills/deploy/SKILL.md").is_file());
    assert!(play.join("memories/MEMORY.md").is_file());
    assert!(!play.join("credentials.env").exists());
    let mcp = std::fs::read_to_string(play.join("mcp.json")).unwrap();
    assert!(mcp.contains("\"untrusted\""), "{mcp}");
    // Not over an existing profile.
    let again = run(&["profile", "clone", "work", "play"]);
    assert!(!again.status.success());
}
