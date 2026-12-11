//! Turning skills off through the real binary: by name, by category, every
//! bundled skill at once, everywhere (`skills_disabled`) or on one surface
//! (`skills_disabled_<surface>`); `oscar-agent` always stays on; the list,
//! the categories and the index say where a skill is off; and a run on a
//! surface leaves a skill turned off there out of its prompt and refuses to
//! load it.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<Value>>>;

/// An OpenAI-compatible server answering with `script(body)`'s deltas;
/// every request body is kept.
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
                let mut out =
                    String::from("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n");
                for delta in script(&body) {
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

fn root(name: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("skills-off-{name}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home/skills")).unwrap();
    dir
}

fn oscar(dir: &Path, url: &str, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "sk-test-key-not-real")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "main-model")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_WEB_KEYLESS", "off")
        .args(["--workspace", dir.join("ws").to_str().unwrap()])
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

fn skill(root: &Path, name: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!(
            "---\nname: {name}\ndescription: Does a thing for tests.\nauthor: Oscar\n---\n# \
             {name}\n\n## When to Use\n\n- in tests\n"
        ),
    )
    .unwrap();
}

fn config(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("home/config.toml")).unwrap_or_default()
}

/// The value of `key` in config.toml, as names.
fn listed(dir: &Path, key: &str) -> Vec<String> {
    config(dir)
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == key).then(|| v.trim().trim_matches('"').to_string())
        })
        .map(|v| {
            v.split(',')
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn skills_turn_off_by_name_category_bundled_and_surface() {
    let dir = root("commands");
    let url = "http://127.0.0.1:9";
    // On one surface: only that surface's list.
    let (ok, out, err) = oscar(&dir, url, &["skills", "disable", "pdf", "--on", "telegram"]);
    assert!(ok, "{out}{err}");
    assert!(
        out.contains("turned off on telegram (skills_disabled_telegram): pdf"),
        "{out}"
    );
    assert_eq!(listed(&dir, "skills_disabled_telegram"), vec!["pdf"]);
    assert!(listed(&dir, "skills_disabled").is_empty());
    let (_, list, _) = oscar(&dir, url, &["skills", "list"]);
    let pdf = list.lines().find(|l| l.starts_with("pdf ")).unwrap_or("");
    assert!(pdf.ends_with("[off on telegram]"), "{pdf}");
    let (_, telegram, _) = oscar(&dir, url, &["skills", "index", "--on", "telegram"]);
    let (_, tui, _) = oscar(&dir, url, &["skills", "index", "--on", "tui"]);
    assert!(
        !telegram.contains("- pdf:") && tui.contains("- pdf:"),
        "{telegram}\n---\n{tui}"
    );

    // A category: all its skills, everywhere.
    let (ok, out, err) = oscar(&dir, url, &["skills", "disable", "productivity"]);
    assert!(ok, "{out}{err}");
    let everywhere = listed(&dir, "skills_disabled");
    assert!(everywhere.contains(&"pdf".to_string()), "{everywhere:?}");
    let (_, cats, _) = oscar(&dir, url, &["skills", "categories"]);
    let line = cats
        .lines()
        .find(|l| l.trim_start().starts_with("productivity"))
        .unwrap_or("");
    assert!(line.ends_with("all off"), "{cats}");

    // On again everywhere: still off on telegram, and it says so.
    let (ok, out, _) = oscar(&dir, url, &["skills", "enable", "pdf"]);
    assert!(ok, "{out}");
    assert!(out.contains("on again everywhere: pdf"), "{out}");
    assert!(
        out.contains("pdf is still off on telegram (`oscar skills enable pdf --on telegram`)"),
        "{out}"
    );
    assert!(!listed(&dir, "skills_disabled").contains(&"pdf".to_string()));

    // Every bundled skill, but never oscar-agent.
    let (ok, out, _) = oscar(&dir, url, &["skills", "disable", "--bundled"]);
    assert!(ok, "{out}");
    assert!(
        out.contains("oscar-agent stays on: it is how Oscar knows itself"),
        "{out}"
    );
    let everywhere = listed(&dir, "skills_disabled");
    assert!(everywhere.len() > 20, "{everywhere:?}");
    assert!(!everywhere.contains(&"oscar-agent".to_string()));
    let (_, index, _) = oscar(&dir, url, &["skills", "index"]);
    assert!(
        index.contains("oscar-agent") && !index.contains("- pdf:"),
        "{index}"
    );

    // Naming oscar-agent changes nothing.
    let before = config(&dir);
    let (ok, out, _) = oscar(&dir, url, &["skills", "disable", "oscar-agent"]);
    assert!(ok && out.contains("oscar-agent stays on"), "{out}");
    assert_eq!(config(&dir), before);

    // All on again: the setting goes.
    let (ok, out, _) = oscar(&dir, url, &["skills", "enable", "--bundled"]);
    assert!(ok, "{out}");
    assert!(
        !config(&dir).contains("skills_disabled ="),
        "{}",
        config(&dir)
    );
    assert_eq!(listed(&dir, "skills_disabled_telegram"), vec!["pdf"]);

    // Mistakes are refused, saying what is known.
    let (ok, _, err) = oscar(&dir, url, &["skills", "disable", "no-such-thing"]);
    assert!(
        !ok && err.contains("no skill or category named no-such-thing"),
        "{err}"
    );
    let (ok, _, err) = oscar(&dir, url, &["skills", "disable", "pdf", "--on", "irc"]);
    assert!(!ok && err.contains("--on takes cli, tui, matrix"), "{err}");
    let (ok, _, err) = oscar(&dir, url, &["skills", "disable"]);
    assert!(
        !ok && err.contains("name the skills or categories"),
        "{err}"
    );
    let (ok, _, err) = oscar(&dir, url, &["skills", "toggle"]);
    assert!(!ok && err.contains("needs a terminal"), "{err}");
}

/// `oscar skills list --source … --off`: the skills from one place or
/// several, the custom ones (everything not shipped with Oscar), those
/// turned off; and a filter nothing matches says so.
#[test]
fn the_list_picks_skills_by_where_they_come_from_and_by_being_off() {
    let dir = root("list");
    let url = "http://127.0.0.1:9";
    let skills = dir.join("home/skills");
    skill(&skills, "my-notes");
    std::fs::create_dir_all(skills.join("tidy-up")).unwrap();
    std::fs::write(
        skills.join("tidy-up/SKILL.md"),
        "---\nname: tidy-up\ndescription: Tidies things for tests.\ncreated_by: agent\n---\n# \
         tidy-up\n",
    )
    .unwrap();
    let (ok, out, err) = oscar(&dir, url, &["skills", "disable", "pdf", "my-notes"]);
    assert!(ok, "{out}{err}");
    let list = |args: &[&str]| -> Vec<String> {
        let mut all = vec!["skills", "list"];
        all.extend_from_slice(args);
        let (ok, out, err) = oscar(&dir, url, &all);
        assert!(ok, "{out}{err}");
        out.lines().map(str::to_string).collect()
    };
    let names = |lines: &[String]| -> Vec<String> {
        let mut names: Vec<String> = lines
            .iter()
            .map(|l| l.split("  ").next().unwrap_or("").to_string())
            .collect();
        names.sort();
        names
    };

    let bundled = list(&["--source", "bundled"]);
    assert!(bundled.len() > 20, "{bundled:?}");
    assert!(
        bundled.iter().all(|l| l.contains("[bundled, read-only]")),
        "{bundled:?}"
    );
    assert!(bundled.iter().any(|l| l.starts_with("pdf ")));
    assert_eq!(
        names(&list(&["--source", "custom"])),
        ["my-notes", "tidy-up"]
    );
    assert_eq!(
        names(&list(&["--source", "user,agent"])),
        ["my-notes", "tidy-up"]
    );
    let agent = list(&["--source", "agent"]);
    assert_eq!(names(&agent), ["tidy-up"]);
    assert!(agent[0].ends_with("[agent-managed]"), "{agent:?}");
    let user = list(&["--source", "user"]);
    assert!(
        user[0].starts_with("my-notes ") && user[0].ends_with(") [off]"),
        "{user:?}"
    );
    assert_eq!(names(&list(&["--off"])), ["my-notes", "pdf"]);
    assert_eq!(names(&list(&["--source", "bundled", "--off"])), ["pdf"]);
    assert_eq!(list(&["--source", "project"]), ["no skills: project"]);
    assert_eq!(
        list(&["--source", "plugin", "--off"]),
        ["no skills: plugin, off"]
    );
    let (ok, _, err) = oscar(&dir, url, &["skills", "list", "--source", "nope"]);
    assert!(
        !ok && err.contains("possible values: bundled, custom"),
        "{err}"
    );
}

/// A skill turned off on the CLI is out of `oscar run`'s index, and the
/// model's `skill_view` of it is refused, naming the setting; turned off
/// on another surface only, the run has it as before.
#[test]
fn a_run_leaves_out_and_refuses_a_skill_turned_off_on_its_surface() {
    let run = |key: &str| -> (String, String) {
        let dir = root(&format!("run-{key}"));
        skill(&dir.join("home/skills"), "beta");
        std::fs::write(dir.join("home/config.toml"), format!("{key} = \"beta\"\n")).unwrap();
        let (url, seen) = serve(|body| {
            let tools_done = body["messages"]
                .as_array()
                .is_some_and(|m| m.iter().any(|m| m["role"] == "tool"));
            if tools_done {
                return vec![json!({"content": "done"})];
            }
            vec![json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name": "skill_view",
                "arguments": json!({"name": "beta"}).to_string()}}]})]
        });
        let (ok, out, err) = oscar(&dir, &url, &["run", "use the beta skill"]);
        assert!(ok, "{out}{err}");
        let seen = seen.lock().unwrap();
        let system = seen[0]["messages"][0]["content"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let tool = seen
            .iter()
            .flat_map(|b| b["messages"].as_array().cloned().unwrap_or_default())
            .find(|m| m["role"] == "tool")
            .map(|m| m["content"].to_string())
            .unwrap_or_default();
        (system, tool)
    };
    let (system, tool) = run("skills_disabled_cli");
    assert!(!system.contains("- beta:"), "{system}");
    assert!(
        tool.contains("turned off (skills_disabled_cli)"),
        "the model's skill_view is refused: {tool}"
    );
    let (system, tool) = run("skills_disabled_tui");
    assert!(system.contains("- beta:"), "off on the TUI only: {system}");
    assert!(tool.contains("in tests"), "loads on the CLI: {tool}");
}
