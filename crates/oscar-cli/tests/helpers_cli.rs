//! Helpers through the real binary: another model or provider, the models a
//! call may name, a worktree per helper, and `oscar run --worktree`.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// An OpenAI-compatible server: `script(head, body)` gives the SSE deltas;
/// every request (headers and body) is kept.
fn serve<F>(script: F) -> (String, Seen)
where
    F: Fn(&str, &Value) -> Vec<Value> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let seen: Seen = Arc::default();
    let kept = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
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
            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
            let body: Value = serde_json::from_slice(&buf[pos + 4..]).unwrap_or(Value::Null);
            kept.lock().unwrap().push((head.clone(), body.clone()));
            let mut out =
                String::from("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n");
            for delta in script(&head, &body) {
                out.push_str(&format!(
                    "data: {}\n\n",
                    json!({"choices":[{"delta": delta}]})
                ));
            }
            out.push_str("data: [DONE]\n\n");
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.flush();
        }
    });
    (addr, seen)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn say(text: &str) -> Vec<Value> {
    vec![json!({"content": text})]
}

fn call(name: &str, args: Value) -> Vec<Value> {
    vec![json!({"tool_calls":[{"index":0,"id":"c1","function":{
        "name": name, "arguments": args.to_string()}}]})]
}

fn first_user(body: &Value) -> String {
    body["messages"]
        .as_array()
        .and_then(|m| m.iter().find(|m| m["role"] == "user"))
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
        .to_string()
}

fn last_tool(body: &Value) -> Option<String> {
    let last = body["messages"].as_array()?.last()?;
    (last["role"] == "tool").then(|| last["content"].as_str().unwrap_or("").to_string())
}

fn root(name: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("helpers-{name}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    dir
}

fn oscar(dir: &Path, url: &str, env: &[(&str, &str)], args: &[&str]) -> (bool, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "sk-test-key-not-real")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "main-model")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_WEB_KEYLESS", "off")
        .args(["--workspace", dir.join("ws").to_str().unwrap()]);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// The main agent hands `args` to `task` and relays the report; helpers
/// answer with `helper`.
fn delegating(
    args: Value,
    helper: impl Fn(&str, &Value) -> Vec<Value> + Send + 'static,
) -> (String, Seen) {
    serve(move |head, body| {
        if first_user(body) == "delegate it" {
            match last_tool(body) {
                Some(result) => say(&format!("relayed: {result}")),
                None => call("task", args.clone()),
            }
        } else {
            helper(head, body)
        }
    })
}

fn models(seen: &Seen) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .map(|(_, b)| b["model"].as_str().unwrap_or("").to_string())
        .collect()
}

#[test]
fn helpers_run_on_the_configured_cheaper_model() {
    let dir = root("model");
    let (url, seen) = delegating(json!({"task": "greet"}), |_, _| say("helper says hi"));
    let (ok, out, err) = oscar(
        &dir,
        &url,
        &[("OSCAR_HELPER_MODEL", "cheap-helper")],
        &["run", "delegate it", "--approve", "auto"],
    );
    assert!(ok, "{err}");
    assert!(out.contains("helper says hi"), "{out}");
    assert!(
        out.contains("model openai-compatible:cheap-helper"),
        "{out}"
    );
    let used = models(&seen);
    assert!(used.contains(&"cheap-helper".to_string()), "{used:?}");
    assert_eq!(
        used.iter().filter(|m| *m == "main-model").count(),
        2,
        "{used:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn helpers_reach_another_provider_with_its_own_key() {
    let dir = root("provider");
    let (other, other_seen) = serve(|head, _| {
        if head
            .to_lowercase()
            .contains("authorization: bearer or-helper-key")
        {
            say("answered by the other provider")
        } else {
            say("no key")
        }
    });
    let (url, seen) = delegating(json!({"task": "look it up"}), |_, _| say("wrong place"));
    let (ok, out, err) = oscar(
        &dir,
        &url,
        &[
            ("OSCAR_HELPER_PROVIDER", "openrouter"),
            ("OSCAR_HELPER_MODEL", "vendor/small-model"),
            ("OPENROUTER_API_KEY", "or-helper-key"),
            ("OPENROUTER_BASE_URL", &other),
        ],
        &["run", "delegate it", "--approve", "auto"],
    );
    assert!(ok, "{err}");
    assert!(out.contains("answered by the other provider"), "{out}");
    assert!(out.contains("model openrouter:vendor/small-model"), "{out}");
    assert_eq!(models(&other_seen), vec!["vendor/small-model"]);
    assert!(!models(&seen).contains(&"vendor/small-model".to_string()));
    // The doctor says where helpers run.
    let (_, out, _) = oscar(
        &dir,
        &url,
        &[
            ("OSCAR_HELPER_PROVIDER", "openrouter"),
            ("OSCAR_HELPER_MODEL", "vendor/small-model"),
            ("OPENROUTER_API_KEY", "or-helper-key"),
            ("OPENROUTER_BASE_URL", &other),
        ],
        &["doctor"],
    );
    assert!(
        out.contains("helpers     helpers run on openrouter:vendor/small-model (helper_model)"),
        "{out}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_call_may_name_only_the_allowed_models() {
    let dir = root("allowed");
    let env = [("OSCAR_HELPER_MODELS", "cheap-a, cheap-b")];
    let (url, seen) = delegating(json!({"task": "x", "model": "cheap-b"}), |_, _| {
        say("done cheaply")
    });
    let (ok, out, err) = oscar(
        &dir,
        &url,
        &env,
        &["run", "delegate it", "--approve", "auto"],
    );
    assert!(ok, "{err}");
    assert!(out.contains("model openai-compatible:cheap-b"), "{out}");
    assert!(models(&seen).contains(&"cheap-b".to_string()));
    // The tool offers the choice to the model.
    let offered = seen.lock().unwrap()[0].1["tools"].to_string();
    assert!(offered.contains("cheap-a, cheap-b"), "{offered}");

    let (url, seen) = delegating(json!({"task": "x", "model": "gpt-enormous"}), |_, _| {
        say("should not run")
    });
    let (ok, out, err) = oscar(
        &dir,
        &url,
        &env,
        &["run", "delegate it", "--approve", "auto"],
    );
    assert!(ok, "{err}");
    assert!(
        out.contains("not allowed for helpers; allowed: cheap-a, cheap-b"),
        "{out}"
    );
    assert!(!models(&seen).contains(&"gpt-enormous".to_string()));
    let _ = std::fs::remove_dir_all(&dir);
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("HOME", dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn repo(dir: &Path) {
    let ws = dir.join("ws");
    git(&ws, &["init", "-q", "-b", "main"]);
    git(&ws, &["config", "user.email", "t@example.com"]);
    git(&ws, &["config", "user.name", "T"]);
    std::fs::write(ws.join("README.md"), "hello\n").unwrap();
    git(&ws, &["add", "."]);
    git(&ws, &["commit", "-q", "-m", "first"]);
}

/// A helper (asked "write notes") writes notes.txt, then reports.
fn writing_helper(_: &str, body: &Value) -> Vec<Value> {
    match last_tool(body) {
        Some(result) => say(&format!("helper done: {result}")),
        None => call(
            "write_file",
            json!({"path": "notes.txt", "content": "from the helper\n"}),
        ),
    }
}

#[test]
fn a_helper_in_a_worktree_leaves_the_checkout_alone_and_reports_its_branch() {
    let dir = root("worktree");
    repo(&dir);
    let ws = dir.join("ws");
    let (url, seen) = delegating(
        json!({"task": "write notes", "worktree": true}),
        writing_helper,
    );
    let (ok, out, err) = oscar(
        &dir,
        &url,
        &[],
        &["run", "delegate it", "--approve", "auto"],
    );
    assert!(ok, "{err}");
    // The option is offered in a git repository.
    let offered = seen.lock().unwrap()[0].1["tools"].to_string();
    assert!(offered.contains("worktree"), "{offered}");
    assert!(!ws.join("notes.txt").exists(), "{out}");
    assert!(
        out.contains("[worktree] branch oscar/write-notes-"),
        "{out}"
    );
    assert!(out.contains("notes.txt (new)"), "{out}");
    // The checkout: same branch, clean, nothing new.
    assert_eq!(git(&ws, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
    assert_eq!(git(&ws, &["status", "--porcelain"]), "");
    // The worktree is kept, with the helper's file in it.
    let kept: Vec<PathBuf> = std::fs::read_dir(ws.join(".oscar/worktrees"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(
        std::fs::read_to_string(kept[0].join("notes.txt")).unwrap(),
        "from the helper\n"
    );
    let branches = git(&ws, &["branch", "--list", "oscar/*"]);
    assert!(branches.contains("oscar/write-notes-"), "{branches}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn automatic_worktrees_go_to_code_changes_and_unchanged_ones_are_removed() {
    let dir = root("auto");
    repo(&dir);
    let ws = dir.join("ws");
    let (url, _) = delegating(json!({"task": "fix the readme typo"}), |_, _| {
        say("nothing needed fixing")
    });
    let (ok, out, err) = oscar(
        &dir,
        &url,
        &[("OSCAR_HELPER_WORKTREE", "auto")],
        &["run", "delegate it", "--approve", "auto"],
    );
    assert!(ok, "{err}");
    assert!(
        out.contains("no changes; the worktree and branch oscar/fix-the-readme-typo-"),
        "{out}"
    );
    assert_eq!(git(&ws, &["branch", "--list", "oscar/*"]), "");
    let left: Vec<_> = std::fs::read_dir(ws.join(".oscar/worktrees"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_dir())
        .collect();
    assert!(left.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn run_with_worktree_works_on_a_branch_and_says_what_became_of_it() {
    let dir = root("run-worktree");
    repo(&dir);
    let ws = dir.join("ws");
    let (url, _) = serve(|_, body| match last_tool(body) {
        Some(_) => say("planned"),
        None => call(
            "write_file",
            json!({"path": "plan.md", "content": "steps\n"}),
        ),
    });
    let (ok, out, err) = oscar(
        &dir,
        &url,
        &[],
        &["run", "write a plan", "--worktree", "--approve", "auto"],
    );
    assert!(ok, "{err}");
    assert!(err.contains("[worktree] working in"), "{err}");
    assert!(
        err.contains("[worktree] branch oscar/write-a-plan-"),
        "{err}"
    );
    assert!(err.contains("plan.md (new)"), "{err}");
    assert!(out.contains("planned"), "{out}");
    assert!(!ws.join("plan.md").exists());
    assert_eq!(git(&ws, &["status", "--porcelain"]), "");

    // Nothing changed: removed.
    let (url, _) = serve(|_, _| say("nothing to do"));
    let (ok, _, err) = oscar(&dir, &url, &[], &["run", "look only", "--worktree"]);
    assert!(ok, "{err}");
    assert!(err.contains("no changes; the worktree and branch"), "{err}");

    // Not a repository: refused before anything runs.
    let plain = root("run-plain");
    let (ok, _, err) = oscar(&plain, &url, &[], &["run", "x", "--worktree"]);
    assert!(!ok);
    assert!(err.contains("not inside a git repository"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&plain);
}

#[test]
fn in_the_workspace_sandbox_a_worktree_helper_is_confined_to_its_worktree() {
    let dir = root("sandboxed");
    repo(&dir);
    let ws = dir.join("ws");
    // The helper lists its folder and tries git, then writes a file.
    let (url, _) = delegating(json!({"task": "tidy up", "worktree": true}), |_, body| {
        let results: Vec<String> = body["messages"]
            .as_array()
            .map(|m| {
                m.iter()
                    .filter(|m| m["role"] == "tool")
                    .map(|m| m["content"].as_str().unwrap_or("").replace('\n', " "))
                    .collect()
            })
            .unwrap_or_default();
        match results.len() {
            0 => call("bash", json!({"command": "ls; git status 2>&1 | head -1"})),
            1 => call(
                "write_file",
                json!({"path": "tidy.txt", "content": "tidied\n"}),
            ),
            _ => say(&format!("helper saw: {}", results[0])),
        }
    });
    let (ok, out, err) = oscar(
        &dir,
        &url,
        &[],
        &[
            "run",
            "delegate it",
            "--approve",
            "auto",
            "--sandbox",
            "workspace",
        ],
    );
    assert!(ok, "{err}");
    // Commands ran inside the worktree, where git itself cannot reach the
    // repository (or the sandbox is unavailable on this machine).
    assert!(
        (out.contains("helper saw: README.md") && out.contains("not a git repository"))
            || out.contains("unavailable"),
        "{out}"
    );
    assert!(!ws.join("tidy.txt").exists(), "{out}");
    assert!(out.contains("tidy.txt (new)"), "{out}");
    assert_eq!(git(&ws, &["status", "--porcelain"]), "");
    let _ = std::fs::remove_dir_all(&dir);
}
