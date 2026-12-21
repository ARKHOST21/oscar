//! `oscar dashboard` through the real binary: the token (printed once and
//! in a 0600 file), sign-in, every page's API against a real home (config
//! with secrets masked and written write-only, memory within budgets,
//! masked logs, jobs, the board, skills, proposals, sessions with search
//! and export), and the chat: streamed, approvals answered in the page
//! following the approve mode and audited. Local fakes, ephemeral ports.

use futures_util::StreamExt;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

type Bodies = Arc<Mutex<Vec<Value>>>;

/// The model: while the last message is the user's, run `command` with
/// bash; after a tool result, say what it said.
fn model(command: &'static str) -> (String, Bodies) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let bodies: Bodies = Arc::default();
    let seen = bodies.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 16384];
            let body = loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break Value::Null;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if buf.len() >= pos + 4 + len {
                        break serde_json::from_slice(&buf[pos + 4..]).unwrap_or(Value::Null);
                    }
                }
            };
            seen.lock().unwrap().push(body.clone());
            let messages = body["messages"].as_array().cloned().unwrap_or_default();
            let delta = match messages.last() {
                Some(last) if last["role"] == "tool" => json!({"content": format!(
                    "tool said: {}", last["content"].as_str().unwrap_or("")
                )}),
                _ => json!({"tool_calls": [{"index": 0, "id": format!("c{}", messages.len()),
                    "function": {"name": "bash", "arguments": json!({"command": command}).to_string()}}]}),
            };
            let out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
                 data: {}\n\ndata: [DONE]\n\n",
                json!({"choices": [{"delta": delta}]})
            );
            let _ = stream.write_all(out.as_bytes());
        }
    });
    (url, bodies)
}

struct Dashboard {
    child: Child,
    base: String,
    token: String,
    root: oscar_testkit::TempDir,
    /// What the dashboard printed on stderr.
    printed: Arc<Mutex<String>>,
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn root(tag: &str) -> oscar_testkit::TempDir {
    let root = oscar_testkit::TempDir::new(&format!("dash-cli-{tag}"));
    std::fs::create_dir_all(root.join("ws")).unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    root
}

fn command(root: &Path, model_url: &str, approve: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("OSCAR_HOME", root.join("home"))
        .env("OPENAI_API_KEY", "sk-model-key-never-shown-0123456789")
        .env("OPENAI_BASE_URL", model_url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_WEB_KEYLESS", "off")
        .env("OSCAR_APPROVE", approve)
        .args(["--workspace", root.join("ws").to_str().unwrap()])
        .args(args)
        .stdin(Stdio::null());
    cmd
}

fn start_with(
    root: oscar_testkit::TempDir,
    model_url: &str,
    approve: &str,
    env: &[(&str, &str)],
) -> Dashboard {
    let mut cmd = command(
        &root,
        model_url,
        approve,
        &["dashboard", "--listen", "127.0.0.1:0"],
    );
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let printed: Arc<Mutex<String>> = Arc::default();
    let (tx, rx) = std::sync::mpsc::channel();
    let keep = printed.clone();
    std::thread::spawn(move || {
        let mut tx = Some(tx);
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            keep.lock().unwrap().push_str(&format!("{line}\n"));
            if line.contains("Ctrl-C stops it")
                && let Some(tx) = tx.take()
            {
                let _ = tx.send(());
            }
        }
    });
    rx.recv_timeout(std::time::Duration::from_secs(60))
        .expect("the dashboard did not start");
    let text = printed.lock().unwrap().clone();
    let base = text
        .split("Oscar dashboard on ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap()
        .trim_end_matches('/')
        .to_string();
    let token = match env.iter().find(|(k, _)| *k == "OSCAR_DASHBOARD_KEY") {
        Some((_, key)) => key.to_string(),
        None => std::fs::read_to_string(root.join("home/dashboard.token"))
            .unwrap()
            .trim()
            .to_string(),
    };
    Dashboard {
        child,
        base,
        token,
        root,
        printed,
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

impl Dashboard {
    async fn get(&self, path: &str) -> (u16, Value) {
        let r = client()
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    async fn text(&self, path: &str) -> String {
        client()
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let r = client()
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    /// Send a chat message; answer each approval with `choice`. The events.
    async fn chat(&self, session: Option<&str>, text: &str, choice: &str) -> Vec<(String, Value)> {
        let r = client()
            .post(format!("{}/api/chat", self.base))
            .bearer_auth(&self.token)
            .json(&json!({"session": session, "text": text}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let mut stream = r.bytes_stream();
        let mut buf = String::new();
        let mut events = Vec::new();
        while let Some(chunk) = stream.next().await {
            buf.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
            while let Some(end) = buf.find("\n\n") {
                let frame = buf[..end].to_string();
                buf.drain(..end + 2);
                let name = frame
                    .lines()
                    .find_map(|l| l.strip_prefix("event: "))
                    .unwrap_or("");
                let Some(data) = frame.lines().find_map(|l| l.strip_prefix("data: ")) else {
                    continue;
                };
                let data: Value = serde_json::from_str(data).unwrap();
                if name == "approval" {
                    let (status, _) = self
                        .post(
                            "/api/chat/answer",
                            json!({"id": data["id"], "choice": choice}),
                        )
                        .await;
                    assert_eq!(status, 200);
                }
                events.push((name.to_string(), data));
            }
        }
        events
    }
}

/// The inbox page's API: a filed result is listed unread (no full text in
/// the list, the preview masked), read in full (which marks it read, the
/// answer masked), marked unread, all read, removed; the menu has the
/// Inbox link; a job made in the page without a place delivers there.
#[tokio::test]
async fn the_inbox_api_lists_reads_and_sorts_results() {
    use oscar_state::{NewJob, RunFinish, Store};
    let root = root("inbox");
    let secret = "sk-testonlyfakekey0123456789abcdef";
    let id = {
        let store = Store::open(root.join("home/oscar.db")).unwrap();
        store
            .insert_job(&NewJob {
                id: "jdash01".into(),
                name: "Disk report".into(),
                prompt: "Check the disk".into(),
                schedule: "every 1h".into(),
                origin: Some("dashboard".into()),
                deliver: Some("inbox".into()),
                next_run: Some(1_000),
                max_runs: None,
                catch_up: true,
                enabled: true,
                created_session: None,
            })
            .unwrap();
        let run = store
            .claim_job_run("jdash01", 1_000, Some(4_600), 1_000, "cron-jdash01-1000")
            .unwrap()
            .unwrap();
        store
            .finish_job_run(
                run,
                "jdash01",
                1_030,
                &RunFinish {
                    status: "ok".into(),
                    output: format!("Disk at 81% on /var\nThe key in .env is {secret}"),
                    delivery: "none".into(),
                    inbox: true,
                    ..Default::default()
                },
            )
            .unwrap();
        run
    };
    let (url, _) = model("true");
    let d = start_with(root, &url, "auto", &[]);

    let (status, list) = d.get("/api/inbox").await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["unread"], 1);
    let first = &list["items"][0];
    assert_eq!(first["title"], "Disk report");
    assert_eq!(first["unread"], true);
    assert!(first.get("output").is_none(), "the list has previews only");
    assert!(!list.to_string().contains(secret));

    let (status, item) = d.get(&format!("/api/inbox/{id}")).await;
    assert_eq!(status, 200, "{item}");
    let output = item["output"].as_str().unwrap();
    assert!(output.contains("Disk at 81% on /var"), "{output}");
    assert!(!output.contains(secret), "masked: {output}");
    assert_eq!(item["inbox_unread"], 0, "read by opening it");
    assert_eq!(item["conversation"], false, "this run kept none");

    let (_, r) = d.post(&format!("/api/inbox/{id}/unread"), json!({})).await;
    assert_eq!(r["unread"], 1);
    let (_, r) = d.post("/api/inbox/read-all", json!({})).await;
    assert_eq!(r["unread"], 0);
    let (status, _) = d.post(&format!("/api/inbox/{id}/remove"), json!({})).await;
    assert_eq!(status, 200);
    let (status, _) = d.get(&format!("/api/inbox/{id}")).await;
    assert_eq!(status, 404, "removed");
    let (status, _) = d.get("/api/inbox/abc").await;
    assert_eq!(status, 400);

    assert!(d.text("/").await.contains("id=\"inbox-badge\""));
    let (status, job) = d
        .post(
            "/api/jobs",
            json!({"name": "Backups", "schedule": "every 2h", "prompt": "Check the backups"}),
        )
        .await;
    assert_eq!(status, 200, "{job}");
    assert_eq!(job["deliver"], "inbox", "made in the page: to the inbox");
}

#[tokio::test]
async fn the_dashboard_reads_and_changes_oscars_state_without_leaking_secrets() {
    let root = root("state");
    std::fs::write(root.join("home/config.toml"), "theme = \"gruvbox\"\n").unwrap();
    std::fs::write(
        root.join("home/credentials.env"),
        "EXAMPLE_SERVICE_TOKEN=tok-very-secret-value-123\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("home/logs")).unwrap();
    std::fs::write(
        root.join("home/logs/errors.log"),
        "2026-11-23T10:00:00Z gateway failed: TELEGRAM_BOT_TOKEN=123:abcsecretvalue rejected\n",
    )
    .unwrap();
    let d = start_with(root, "http://127.0.0.1:9", "ask", &[]);

    // The token: printed once, in a 0600 file, never in a page.
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(d.root.join("home/dashboard.token"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    let printed = d.printed.lock().unwrap().clone();
    assert_eq!(printed.matches(&d.token).count(), 1, "{printed}");
    assert!(printed.contains("/login#token="), "{printed}");
    let page = d.text("/").await;
    assert!(!page.contains(&d.token) && page.contains("/assets/app.js"));

    let (status, s) = d.get("/api/status").await;
    assert_eq!(status, 200);
    assert_eq!(s["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(s["approve"], "ask");
    assert_eq!(s["errors"].as_array().unwrap().len(), 1);
    let all = s.to_string();
    assert!(!all.contains("abcsecretvalue"), "{all}");

    // Config: values masked, secrets by name only.
    let (_, c) = d.get("/api/config").await;
    let body = c.to_string();
    assert!(
        !body.contains("tok-very-secret-value-123") && !body.contains("sk-model-key"),
        "{body}"
    );
    let theme = c["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["key"] == "theme")
        .unwrap();
    assert_eq!(theme["value"], "gruvbox");
    let cred = c["credentials"].as_array().unwrap();
    assert!(
        cred.iter()
            .any(|x| x["name"] == "EXAMPLE_SERVICE_TOKEN" && x["set"] == true)
    );
    let (status, _) = d
        .post(
            "/api/config",
            json!({"key": "theme", "value": "catppuccin"}),
        )
        .await;
    assert_eq!(status, 200);
    let config = std::fs::read_to_string(d.root.join("home/config.toml")).unwrap();
    assert!(config.contains("theme = \"catppuccin\""), "{config}");
    let (status, e) = d
        .post("/api/config", json!({"key": "approve", "value": "always"}))
        .await;
    assert_eq!(status, 400, "{e}");
    let (status, _) = d
        .post(
            "/api/config",
            json!({"key": "model", "value": "sk-abcdefghijklmnopqrstuvwxyz0123"}),
        )
        .await;
    assert_eq!(status, 400, "a key never goes into config.toml");
    let (status, _) = d
        .post(
            "/api/config",
            json!({"key": "OPENAI_API_KEY", "value": "x"}),
        )
        .await;
    assert_eq!(status, 400);

    // Secrets: written, never read back.
    let (status, r) = d
        .post(
            "/api/config/secret",
            json!({"name": "NEW_SERVICE_API_KEY", "value": "v-written-only-42"}),
        )
        .await;
    assert_eq!(status, 200);
    assert!(!r.to_string().contains("v-written-only-42"));
    let creds = std::fs::read_to_string(d.root.join("home/credentials.env")).unwrap();
    assert!(creds.contains("NEW_SERVICE_API_KEY=v-written-only-42"));
    let cmode = std::fs::metadata(d.root.join("home/credentials.env"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(cmode & 0o777, 0o600);
    assert!(
        !d.get("/api/config")
            .await
            .1
            .to_string()
            .contains("v-written-only-42")
    );
    let (status, _) = d
        .post(
            "/api/config/secret",
            json!({"name": "OSCAR_THEME", "value": "x"}),
        )
        .await;
    assert_eq!(status, 400, "a setting is not a secret");

    // Memory within its budget.
    let (status, m) = d
        .post(
            "/api/memory/memory",
            json!({"action": "add", "text": "Prefers short answers."}),
        )
        .await;
    assert_eq!(status, 200, "{m}");
    assert_eq!(m["entries"], json!(["Prefers short answers."]));
    let (_, m) = d
        .post(
            "/api/memory/memory",
            json!({"action": "replace", "index": 0, "text": "Prefers terse answers."}),
        )
        .await;
    assert_eq!(m["entries"], json!(["Prefers terse answers."]));
    let (status, _) = d
        .post(
            "/api/memory/user",
            json!({"action": "add", "text": "x".repeat(3000)}),
        )
        .await;
    assert_eq!(status, 400, "over the budget");
    let (_, m) = d
        .post(
            "/api/memory/memory",
            json!({"action": "remove", "index": 0}),
        )
        .await;
    assert_eq!(m["entries"], json!([]));
    let (_, both) = d.get("/api/memory").await;
    assert_eq!(both["user"]["limit"], 1375);

    // Logs, masked.
    let (_, logs) = d.get("/api/logs?source=errors&lines=10").await;
    let lines = logs["lines"].to_string();
    assert!(
        lines.contains("gateway failed") && !lines.contains("abcsecretvalue"),
        "{lines}"
    );

    // Scheduled jobs: create, pause, resume, remove.
    let (status, job) = d
        .post(
            "/api/jobs",
            json!({"name": "inbox", "schedule": "every 2h", "prompt": "Check the inbox."}),
        )
        .await;
    assert_eq!(status, 200, "{job}");
    let id = job["id"].as_str().unwrap().to_string();
    let (_, paused) = d.post(&format!("/api/jobs/{id}/pause"), json!({})).await;
    assert_eq!(paused["state"], "paused");
    let (_, resumed) = d.post(&format!("/api/jobs/{id}/resume"), json!({})).await;
    assert_eq!(resumed["state"], "scheduled");
    let (_, jobs) = d.get("/api/jobs").await;
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 1);
    let (status, _) = d
        .post("/api/jobs", json!({"schedule": "whenever", "prompt": "x"}))
        .await;
    assert_eq!(status, 400);
    d.post(&format!("/api/jobs/{id}/remove"), json!({})).await;
    assert_eq!(d.get("/api/jobs").await.1["jobs"], json!([]));

    // The board: a card made in the terminal, moved in the page.
    let made = command(
        &d.root,
        "http://127.0.0.1:9",
        "ask",
        &["kanban", "add", "Write the docs"],
    )
    .output()
    .unwrap();
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let (_, board) = d.get("/api/kanban").await;
    let card = board["cards"][0].clone();
    assert_eq!(card["title"], "Write the docs");
    let (status, moved) = d
        .post(
            &format!("/api/kanban/cards/{}/move", card["id"]),
            json!({"column": "doing"}),
        )
        .await;
    assert_eq!(status, 200, "{moved}");
    assert_eq!(d.get("/api/kanban").await.1["cards"][0]["status"], "doing");
    let (status, _) = d
        .post(
            &format!("/api/kanban/cards/{}/move", card["id"]),
            json!({"column": "nowhere"}),
        )
        .await;
    assert_eq!(status, 400);

    // Skills and proposals.
    let (_, skills) = d.get("/api/skills").await;
    assert!(
        skills["skills"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "oscar-agent" && s["origin"] == "bundled"),
        "{skills}"
    );
    let (status, skill) = d.get("/api/skills/oscar-agent").await;
    assert_eq!(status, 200);
    assert!(skill["body"].as_str().unwrap().contains("## When to Use"));
    assert_eq!(d.get("/api/proposals").await.1["proposals"], json!([]));
    let (status, _) = d.post("/api/proposals/nope/accept", json!({})).await;
    assert_eq!(status, 400);
    // A new skill's proposal comes with all it would write (its text and
    // files), why, the read-only skill it is close to, and scores in words.
    let waiting = oscar_learn::Proposal {
        id: "p-20261127-120000-002".into(),
        kind: oscar_learn::Kind::Create,
        name: "sandbox-notes".into(),
        description: "Notes on sandboxed services.".into(),
        body: "## When to Use\n\n- a sandboxed service fails\n\nEND-OF-THE-SKILL".into(),
        diff: "+ (new skill)\n".into(),
        scores: oscar_learn::Scores {
            reusability: 4,
            generality: 4,
            verifiability: 5,
            novelty: 3,
        },
        rationale: "Close to the read-only skill `oscar-agent` (…). a fix that recurs".into(),
        created_at: chrono::Utc::now(),
        files: vec![oscar_learn::ProposalFile {
            path: "references/units.md".into(),
            content: "ProtectSystem=strict needs PrivateTmp=yes".into(),
        }],
        source: Some("review".into()),
        overlaps: Some("oscar-agent".into()),
        joined: Vec::new(),
    };
    oscar_learn::ProposalStore::new(d.root.join("home/skills/.proposals"))
        .save(&waiting)
        .unwrap();
    let (_, listed) = d.get("/api/proposals").await;
    assert_eq!(
        listed["proposals"][0]["scores"],
        "reusability 4 · generality 4 · verifiability 5 · novelty 3 (of 5)"
    );
    let (status, shown) = d.get("/api/proposals/p-20261127-120000-002").await;
    assert_eq!(status, 200, "{shown}");
    assert!(
        shown["body"]
            .as_str()
            .unwrap()
            .ends_with("END-OF-THE-SKILL"),
        "{shown}"
    );
    assert_eq!(
        shown["files"],
        json!([{"path": "references/units.md", "content": "ProtectSystem=strict needs PrivateTmp=yes"}])
    );
    assert_eq!(shown["overlaps"], "oscar-agent");
    assert!(
        shown["rationale"]
            .as_str()
            .unwrap()
            .ends_with("a fix that recurs")
    );
    let (status, _) = d
        .post("/api/proposals/p-20261127-120000-002/reject", json!({}))
        .await;
    assert_eq!(status, 200);
    assert_eq!(d.get("/api/proposals").await.1["proposals"], json!([]));
    // A bundled skill's local notes show with it.
    let lib = oscar_skills::Library::with_bundled(
        d.root.join("home/skills-bundled"),
        d.root.join("home/skills"),
    );
    let base = oscar_skills::notes::fingerprint(&lib.get("oscar-agent").unwrap());
    lib.add_notes(
        "oscar-agent",
        "- the gateway runs as a service here",
        &base,
        "accept",
        "",
    )
    .unwrap();
    let (status, skill) = d.get("/api/skills/oscar-agent").await;
    assert_eq!(status, 200);
    assert_eq!(skill["notes"], "- the gateway runs as a service here");
    assert_eq!(skill["notes_stale"], false);

    // Signing in with the form gives a cookie that works.
    let r = client()
        .post(format!("{}/login", d.base))
        .header("origin", &d.base)
        .body(format!("token={}", d.token))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 303);
    let cookie = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let r = client()
        .get(format!("{}/api/status", d.base))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let _ = std::fs::remove_dir_all(&d.root);
}

#[tokio::test]
async fn chat_in_the_page_follows_the_approve_mode_and_audits_the_answers() {
    let root = root("chat");
    let (url, _bodies) = model("mkdir made-by-dashboard");
    let d = start_with(root, &url, "ask", &[]);

    let events = d.chat(None, "make a folder", "once").await;
    let names: Vec<&str> = events.iter().map(|(n, _)| n.as_str()).collect();
    assert!(
        names.contains(&"approval") && names.last() == Some(&"done"),
        "{events:?}"
    );
    let approval = &events.iter().find(|(n, _)| n == "approval").unwrap().1;
    assert_eq!(approval["tool"], "bash");
    assert!(
        approval["detail"]
            .as_str()
            .unwrap()
            .contains("mkdir made-by-dashboard")
    );
    assert!(
        d.root.join("ws/made-by-dashboard").is_dir(),
        "approved in the page, so it ran"
    );
    let done = &events.last().unwrap().1;
    let session = done["session"].as_str().unwrap().to_string();
    assert!(session.starts_with("dash-"), "{session}");
    assert!(
        done["text"].as_str().unwrap().contains("tool said"),
        "{done}"
    );
    let audit = std::fs::read_to_string(d.root.join("home/audit/approvals.jsonl")).unwrap();
    assert!(
        audit.contains("dashboard_approved") && audit.contains("mkdir made-by-dashboard"),
        "{audit}"
    );

    // The same session, a denial: nothing runs, and it is audited.
    std::fs::remove_dir(d.root.join("ws/made-by-dashboard")).unwrap();
    let events = d.chat(Some(&session), "again", "deny").await;
    assert_eq!(events.last().unwrap().0, "done", "{events:?}");
    assert!(!d.root.join("ws/made-by-dashboard").exists());
    let audit = std::fs::read_to_string(d.root.join("home/audit/approvals.jsonl")).unwrap();
    assert!(audit.contains("dashboard_denied"), "{audit}");
    let (_, logs) = d.get("/api/logs?source=audit").await;
    assert!(
        logs["lines"].to_string().contains("in the dashboard"),
        "{logs}"
    );

    // Sessions: listed, searched, shown, exported.
    let (_, list) = d.get("/api/sessions").await;
    assert!(
        list["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == session.as_str()),
        "{list}"
    );
    let (_, t) = d.get(&format!("/api/sessions/{session}")).await;
    let messages = t["messages"].as_array().unwrap();
    assert_eq!(messages[0]["content"], "make a folder");
    assert!(messages.iter().any(|m| m["tools"][0]["name"] == "bash"));
    let (_, hits) = d.get("/api/sessions/search?q=folder").await;
    assert!(
        hits["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["session"] == session.as_str()),
        "{hits}"
    );
    let md = d
        .text(&format!("/api/sessions/{session}/export?format=md"))
        .await;
    assert!(
        md.contains("## You") && md.contains("make a folder"),
        "{md}"
    );
    let (status, _) = d.get("/api/sessions/no-such-session").await;
    assert_eq!(status, 404);
    // The exports are `oscar sessions export`'s: HTML too.
    let html = d
        .text(&format!("/api/sessions/{session}/export?format=html"))
        .await;
    assert!(
        html.starts_with("<!DOCTYPE html>") && html.contains("make a folder"),
        "{html}"
    );
    // Archived sessions leave the list and come back.
    let (status, _) = d
        .post(&format!("/api/sessions/{session}/archive"), json!({}))
        .await;
    assert_eq!(status, 200);
    let listed = |list: &Value| {
        list["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == session.as_str())
    };
    let (_, list) = d.get("/api/sessions").await;
    assert!(!listed(&list), "{list}");
    let (_, list) = d.get("/api/sessions?archived=1").await;
    assert!(listed(&list), "{list}");
    assert_eq!(list["sessions"][0]["origin"], "dashboard");
    d.post(&format!("/api/sessions/{session}/unarchive"), json!({}))
        .await;
    let (_, t) = d.get(&format!("/api/sessions/{session}")).await;
    assert_eq!(t["archived"], false, "{t}");

    // An unknown session cannot be continued; a plugin-free slash command
    // answers as a notice.
    let r = client()
        .post(format!("{}/api/chat", d.base))
        .bearer_auth(&d.token)
        .json(&json!({"session": "nope", "text": "hi"}))
        .send()
        .await
        .unwrap();
    assert!(r.text().await.unwrap().contains("no session nope"));
    let events = d.chat(Some(&session), "/cost", "deny").await;
    assert!(
        events
            .iter()
            .any(|(n, v)| n == "notice" && v["text"].as_str().unwrap().contains("prompt")),
        "{events:?}"
    );
    let _ = std::fs::remove_dir_all(&d.root);
}

#[tokio::test]
async fn never_mode_refuses_without_asking_and_a_chosen_key_replaces_the_token() {
    let root = root("never");
    let (url, _) = model("mkdir should-not-exist");
    let key = "a-long-dashboard-key-chosen-by-me";
    let d = start_with(root, &url, "never", &[("OSCAR_DASHBOARD_KEY", key)]);
    assert!(
        !d.root.join("home/dashboard.token").exists(),
        "no token file with a chosen key"
    );
    assert!(!d.printed.lock().unwrap().contains(key));
    let events = d.chat(None, "make it", "once").await;
    assert!(!events.iter().any(|(n, _)| n == "approval"), "{events:?}");
    assert!(
        events
            .iter()
            .any(|(n, v)| n == "notice" && v["text"].as_str().unwrap().contains("approve:never"))
    );
    assert!(!d.root.join("ws/should-not-exist").exists());
    let _ = std::fs::remove_dir_all(&d.root);
}

#[test]
fn listening_beyond_loopback_needs_public_and_a_key() {
    let root = root("public");
    let o = command(
        &root,
        "http://127.0.0.1:9",
        "ask",
        &["dashboard", "--listen", "0.0.0.0:0"],
    )
    .output()
    .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("--public"));
    let o = command(
        &root,
        "http://127.0.0.1:9",
        "ask",
        &["dashboard", "--listen", "0.0.0.0:0", "--public"],
    )
    .output()
    .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("OSCAR_DASHBOARD_KEY"));
    let _ = std::fs::remove_dir_all(&root);
}
