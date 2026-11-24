//! The dashboard's operations pages through the real binary, against a
//! real home: sign-in with a dashboard user (`oscar dashboard user add`),
//! analytics, skills on/off and a hub install that must match its preview,
//! MCP servers, chat platforms with write-only secrets, pairing, the
//! gateway service (a fake systemctl), hooks, a plugin's sandboxed page and
//! its exec command through the approval gate, and another profile shown
//! read-only. Local fakes and ephemeral ports only; every test has its own
//! HOME and OSCAR_HOME.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

const PASSWORD: &str = "a long dashboard password";
const BOT_TOKEN: &str = "123456:fake-telegram-token-never-shown";

type Routes = Arc<Mutex<HashMap<String, Vec<u8>>>>;

/// A fake HTTP server answering GETs from `routes` (404 otherwise).
fn fake_web() -> (String, Routes) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let routes: Routes = Arc::default();
    let r = routes.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            let target = head.split_whitespace().nth(1).unwrap_or("/").to_string();
            let (status, body) = match r.lock().unwrap().get(&target) {
                Some(b) => ("200 OK", b.clone()),
                None => ("404 Not Found", b"not found".to_vec()),
            };
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            );
            let _ = stream.write_all(&body);
        }
    });
    (url, routes)
}

/// The model: always a short answer (chat here only runs plugin commands).
fn model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 65536];
            let _ = stream.read(&mut buf);
            let out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
                 data: {}\n\ndata: [DONE]\n\n",
                json!({"choices": [{"delta": {"content": "ok"}}]})
            );
            let _ = stream.write_all(out.as_bytes());
        }
    });
    url
}

struct Env {
    root: oscar_testkit::TempDir,
    home: PathBuf,
    web: String,
    routes: Routes,
}

impl Env {
    fn new(tag: &str) -> Self {
        let root = oscar_testkit::TempDir::new(&format!("dash-ops-{tag}"));
        for dir in [
            "ws",
            "home",
            "bin",
            "units",
            ".oscar/profiles/work/skills/beta",
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(
            root.join(".oscar/profiles/work/skills/beta/SKILL.md"),
            "---\nname: beta\ndescription: The work profile's skill.\n---\n# beta\n",
        )
        .unwrap();
        let (web, routes) = fake_web();
        Self {
            home: root.join("home"),
            root,
            web,
            routes,
        }
    }

    fn oscar(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.root)
            .env("OSCAR_HOME", &self.home)
            .env("OPENAI_API_KEY", "sk-model-key-never-shown-0123456789")
            .env("OSCAR_MODEL", "fake")
            .env("OSCAR_REVIEW", "0")
            .env("OSCAR_WEB_KEYLESS", "off")
            .env("OSCAR_APPROVE", "auto")
            .env("OSCAR_SYSTEMCTL", self.root.join("bin/systemctl"))
            .env("OSCAR_SYSTEMD_UNIT_DIR", self.root.join("units"))
            .env("OSCAR_GITHUB_API_URL", format!("{}/api", self.web))
            .env("OSCAR_GITHUB_RAW_URL", format!("{}/raw", self.web))
            .args(["--workspace", self.root.join("ws").to_str().unwrap()])
            .args(args)
            .stdin(Stdio::null());
        cmd
    }

    fn route(&self, path: &str, body: &str) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.to_string(), body.as_bytes().to_vec());
    }
}

struct Dashboard {
    child: Child,
    base: String,
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start(env: &Env, model_url: &str) -> Dashboard {
    let mut child = env
        .oscar(&["dashboard", "--listen", "127.0.0.1:0"])
        .env("OPENAI_BASE_URL", model_url)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let printed: Arc<Mutex<String>> = Arc::default();
    let keep = printed.clone();
    let (tx, rx) = std::sync::mpsc::channel();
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
    assert!(text.contains("1 dashboard user(s)"), "{text}");
    let base = text
        .split("Oscar dashboard on ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap()
        .trim_end_matches('/')
        .to_string();
    Dashboard { child, base }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

struct Session<'a> {
    d: &'a Dashboard,
    cookie: String,
    csrf: String,
}

impl Session<'_> {
    async fn get(&self, path: &str) -> (u16, Value) {
        let r = client()
            .get(format!("{}{path}", self.d.base))
            .header("cookie", &self.cookie)
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let r = client()
            .post(format!("{}{path}", self.d.base))
            .header("cookie", &self.cookie)
            .header("origin", &self.d.base)
            .header("x-csrf-token", &self.csrf)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    /// A chat message; every event the stream carried, as text.
    async fn chat(&self, text: &str) -> String {
        client()
            .post(format!("{}/api/chat", self.d.base))
            .header("cookie", &self.cookie)
            .header("origin", &self.d.base)
            .header("x-csrf-token", &self.csrf)
            .json(&json!({"text": text}))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    }
}

async fn sign_in(d: &Dashboard) -> Session<'_> {
    let r = client()
        .post(format!("{}/login", d.base))
        .header("origin", &d.base)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!("user=ana&password={}", PASSWORD.replace(' ', "+")))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 303);
    assert_eq!(r.headers()["location"], "/");
    let cookie = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let session: Value = client()
        .get(format!("{}/api/session", d.base))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session["user"], "ana");
    Session {
        d,
        cookie,
        csrf: session["csrf"].as_str().unwrap().to_string(),
    }
}

fn prepare(env: &Env) {
    let home = &env.home;
    std::fs::create_dir_all(home.join("skills/alpha")).unwrap();
    std::fs::write(
        home.join("skills/alpha/SKILL.md"),
        "---\nname: alpha\ndescription: A skill to turn off.\n---\n# alpha\n",
    )
    .unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[[hooks]]\nevent = \"turn_end\"\ncommand = \"true\"\n",
    )
    .unwrap();
    std::fs::write(
        home.join("mcp.json"),
        r#"{"servers": {"docs": {"url": "https://mcp.example.invalid/mcp"}}}"#,
    )
    .unwrap();
    // A gateway unit (in a folder of its own) and a systemctl that only
    // writes down what it was asked.
    std::fs::write(env.root.join("units/oscar-gateway.service"), "[Service]\n").unwrap();
    let log = env.root.join("systemctl.log");
    write_exec(
        &env.root.join("bin/systemctl"),
        &format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\necho active\n",
            log.display()
        ),
    );
    // A plugin with a dashboard page and an exec command.
    let plugin = home.join("plugins/word-tools");
    std::fs::create_dir_all(plugin.join("bin")).unwrap();
    std::fs::create_dir_all(plugin.join("dashboard")).unwrap();
    std::fs::write(
        plugin.join("plugin.toml"),
        "name = \"word-tools\"\nversion = \"1.0.0\"\ndescription = \"Count words.\"\n\
         [permissions]\ncommands = [\"bin/report\"]\ndashboard = true\n\
         [[commands]]\nname = \"report\"\ndescription = \"A report\"\ntype = \"exec\"\n\
         command = \"bin/report\"\nargs = [\"{args}\"]\n\
         [[pages]]\ntitle = \"Words\"\nfile = \"index.html\"\n",
    )
    .unwrap();
    write_exec(
        &plugin.join("bin/report"),
        "#!/bin/sh\necho \"report for $1\"\n",
    );
    std::fs::write(
        plugin.join("dashboard/index.html"),
        "<!doctype html><title>Words</title><script src=\"app.js\"></script>",
    )
    .unwrap();
    std::fs::write(plugin.join("dashboard/app.js"), "document.title = 'w';\n").unwrap();
    let out = env
        .oscar(&["plugins", "enable", "word-tools", "--yes"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The dashboard user.
    let mut child = env
        .oscar(&["dashboard", "user", "add", "ana", "--password-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{PASSWORD}\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let users = std::fs::read_to_string(home.join("dashboard-users.json")).unwrap();
    assert!(users.contains("$argon2id$") && !users.contains(PASSWORD));
}

fn write_exec(path: &Path, text: &str) {
    oscar_testkit::write_executable(path, text);
}

#[tokio::test]
async fn operations_pages_change_a_real_home_through_the_same_checks() {
    let env = Env::new("pages");
    prepare(&env);
    let d = start(&env, &model());
    let s = sign_in(&d).await;
    let home = &env.home;

    // Analytics.
    let (status, a) = s.get("/api/analytics?days=30").await;
    assert_eq!(status, 200, "{a}");
    assert!(a["sessions"].is_object() && a["days"] == 30, "{a}");

    // Skills: off and on again, through skills_disabled.
    let (status, r) = s.post("/api/skills/alpha/disable", json!({})).await;
    assert_eq!(status, 200, "{r}");
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(config.contains("skills_disabled = \"alpha\""), "{config}");
    let (_, skills) = s.get("/api/skills").await;
    let alpha = skills["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["name"] == "alpha")
        .cloned()
        .unwrap();
    assert_eq!(alpha["enabled"], false);
    let (status, _) = s.post("/api/skills/alpha/enable", json!({})).await;
    assert_eq!(status, 200);
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(!config.contains("skills_disabled"), "{config}");
    let (status, _) = s.post("/api/skills/no-such-skill/disable", json!({})).await;
    assert_eq!(status, 404);

    // A job with a skill of its own; a skill that is not there is refused.
    let (status, job) = s
        .post(
            "/api/jobs",
            json!({"schedule": "every 2h", "prompt": "check things", "skills": "alpha"}),
        )
        .await;
    assert_eq!(status, 200, "{job}");
    assert_eq!(job["skills"][0], "alpha", "{job}");
    let id = job["id"].as_str().unwrap().to_string();
    let (status, _) = s
        .post(
            &format!("/api/jobs/{id}"),
            json!({"skills": "no-such-skill"}),
        )
        .await;
    assert_eq!(status, 400);
    let (status, job) = s
        .post(
            &format!("/api/jobs/{id}"),
            json!({"schedule": "every 3h", "skills": ""}),
        )
        .await;
    assert_eq!(status, 200, "{job}");
    assert!(job["skills"].is_null(), "{job}");
    let (status, runs) = s.get(&format!("/api/jobs/{id}/runs")).await;
    assert_eq!(status, 200);
    assert_eq!(runs["runs"], json!([]));
    let (status, r) = s.post(&format!("/api/jobs/{id}/run"), json!({})).await;
    assert_eq!(status, 200, "{r}");
    assert!(
        r["message"]
            .as_str()
            .unwrap()
            .contains("no gateway is running"),
        "{r}"
    );

    // The hub: an install must be the content the preview showed.
    let sha = "b".repeat(40);
    let skill = "---\nname: pdf-tools\ndescription: Read, split and merge PDF files with qpdf.\nversion: 1.0.0\nauthor: Someone\n---\n# PDF\n\n## When to Use\nWhen a PDF needs reading.\n";
    env.route("/api/repos/o/r", r#"{"default_branch":"main"}"#);
    env.route(
        "/api/repos/o/r/commits/main",
        &format!(r#"{{"sha":"{sha}"}}"#),
    );
    env.route(
        &format!("/api/repos/o/r/git/trees/{sha}?recursive=1"),
        &json!({"truncated": false, "tree": [{"path": "SKILL.md", "type": "blob", "mode": "100644", "size": skill.len()}]}).to_string(),
    );
    env.route(&format!("/raw/o/r/{sha}/SKILL.md"), skill);
    let (status, preview) = s.post("/api/hub/preview", json!({"source": "o/r"})).await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["name"], "pdf-tools");
    assert!(
        !home.join("skills/pdf-tools").exists(),
        "a preview installs nothing"
    );
    let (status, _) = s
        .post(
            "/api/hub/install",
            json!({"source": "o/r", "confirm": "sha256:other"}),
        )
        .await;
    assert_eq!(status, 409, "a hash that does not match");
    let (status, r) = s
        .post(
            "/api/hub/install",
            json!({"source": "o/r", "confirm": preview["hash"]}),
        )
        .await;
    assert_eq!(status, 200, "{r}");
    assert!(home.join("skills/pdf-tools/SKILL.md").is_file());

    // MCP: off, on, a custom server, a literal secret refused, removed.
    let (_, mcp) = s.get("/api/mcp").await;
    assert_eq!(mcp["servers"][0]["name"], "docs", "{mcp}");
    let (status, _) = s.post("/api/mcp/docs/disable", json!({})).await;
    assert_eq!(status, 200);
    let raw: Value =
        serde_json::from_str(&std::fs::read_to_string(home.join("mcp.json")).unwrap()).unwrap();
    assert_eq!(raw["servers"]["docs"]["enabled"], false, "{raw}");
    let (_, mcp) = s.get("/api/mcp").await;
    assert_eq!(mcp["servers"][0]["enabled"], false, "{mcp}");
    let (status, _) = s.post("/api/mcp/docs/enable", json!({})).await;
    assert_eq!(status, 200);
    let raw: Value =
        serde_json::from_str(&std::fs::read_to_string(home.join("mcp.json")).unwrap()).unwrap();
    assert!(raw["servers"]["docs"]["enabled"].is_null(), "{raw}");
    let (status, r) = s
        .post(
            "/api/mcp",
            json!({"name": "local", "command": "/bin/true", "args": ["--x"]}),
        )
        .await;
    assert_eq!(status, 200, "{r}");
    let (status, r) = s
        .post(
            "/api/mcp",
            json!({"name": "leaky", "command": "/bin/true", "env": {"API_KEY": "sk-abcdefghijklmnopqrstuvwxyz0123456789"}}),
        )
        .await;
    assert_eq!(status, 400, "{r}");
    let (status, _) = s.post("/api/mcp/local/remove", json!({})).await;
    assert_eq!(status, 200);
    let raw = std::fs::read_to_string(home.join("mcp.json")).unwrap();
    assert!(
        raw.contains("docs") && !raw.contains("local") && !raw.contains("leaky"),
        "{raw}"
    );

    // Channels: a setting, a write-only secret, refusals.
    let (status, r) = s
        .post(
            "/api/channels/telegram",
            json!({"key": "admins", "value": "12345"}),
        )
        .await;
    assert_eq!(status, 200, "{r}");
    assert!(
        std::fs::read_to_string(home.join("config.toml"))
            .unwrap()
            .contains("telegram_admins = \"12345\"")
    );
    let (status, _) = s
        .post(
            "/api/channels/telegram",
            json!({"key": "progress", "value": "loud"}),
        )
        .await;
    assert_eq!(status, 400);
    let (status, r) = s
        .post(
            "/api/channels/telegram/secret",
            json!({"name": "TELEGRAM_BOT_TOKEN", "value": BOT_TOKEN}),
        )
        .await;
    assert_eq!(status, 200, "{r}");
    let (status, _) = s
        .post(
            "/api/channels/telegram/secret",
            json!({"name": "OPENAI_API_KEY", "value": "sk-x"}),
        )
        .await;
    assert_eq!(status, 400, "only the platform's own secrets");
    let creds = home.join("credentials.env");
    assert!(std::fs::read_to_string(&creds).unwrap().contains(BOT_TOKEN));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&creds).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let (_, channels) = s.get("/api/channels").await;
    let text = channels.to_string();
    assert!(!text.contains("never-shown"), "a secret came back: {text}");
    let telegram = channels["platforms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["platform"] == "telegram")
        .cloned()
        .unwrap();
    assert_eq!(telegram["secrets"][0]["set"], true, "{telegram}");
    let (status, _) = s.post("/api/pairing/ZZZZ-9999/deny", json!({})).await;
    assert_eq!(status, 400, "no such code");

    // The gateway service, through a systemctl that only writes down.
    let (_, gw) = s.get("/api/gateway").await;
    assert_eq!(gw["installed"], true, "{gw}");
    let (status, r) = s.post("/api/gateway/restart", json!({})).await;
    assert_eq!(status, 200, "{r}");
    let asked = std::fs::read_to_string(env.root.join("systemctl.log")).unwrap();
    assert!(asked.contains("restart oscar-gateway.service"), "{asked}");

    // Hooks: listed and tried.
    let (_, hooks) = s.get("/api/hooks").await;
    assert_eq!(hooks["hooks"][0]["event"], "turn_end", "{hooks}");
    let (status, tried) = s
        .post("/api/hooks/test", json!({"event": "turn_end"}))
        .await;
    assert_eq!(status, 200, "{tried}");
    assert_eq!(tried["results"][0]["broken"], false, "{tried}");

    // The plugin's page, sandboxed, and its exec command through the gate.
    let (_, plugins) = s.get("/api/plugins").await;
    let url = plugins["pages"][0]["url"].as_str().unwrap().to_string();
    let r = client()
        .get(format!("{}{url}", d.base))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(
        r.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .ends_with("sandbox allow-scripts")
    );
    assert!(r.text().await.unwrap().contains("app.js"));
    let events = s.chat("/report alpha beta").await;
    assert!(events.contains("report for alpha beta"), "{events}");
    let audit = std::fs::read_to_string(home.join("audit/approvals.jsonl")).unwrap();
    assert!(
        audit.contains("plugin_command"),
        "audited like any call: {audit}"
    );

    // Another profile: read-only until its name is typed again.
    let (_, profiles) = s.get("/api/profiles").await;
    assert_eq!(profiles["started"], "started", "{profiles}");
    let names: Vec<&str> = profiles["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert!(names.contains(&"work"), "{profiles}");
    let (status, _) = s
        .post("/api/profiles/switch", json!({"name": "work"}))
        .await;
    assert_eq!(status, 200);
    let (_, skills) = s.get("/api/skills").await;
    assert!(skills.to_string().contains("beta"), "shows work's skills");
    let (status, r) = s.post("/api/skills/beta/disable", json!({})).await;
    assert_eq!(status, 403, "{r}");
    assert_eq!(r["read_only"], true);
    let chat = s.chat("hello").await;
    assert!(chat.contains("read-only"), "{chat}");
    let (status, _) = s
        .post(
            "/api/profiles/switch",
            json!({"name": "work", "write": true, "confirm": "work"}),
        )
        .await;
    assert_eq!(status, 200);
    let (status, r) = s.post("/api/skills/beta/disable", json!({})).await;
    assert_eq!(status, 200, "{r}");
    let work_config =
        std::fs::read_to_string(env.root.join(".oscar/profiles/work/config.toml")).unwrap();
    assert!(
        work_config.contains("skills_disabled = \"beta\""),
        "{work_config}"
    );
    assert!(
        !std::fs::read_to_string(home.join("config.toml"))
            .unwrap()
            .contains("beta")
    );
    let (status, _) = s
        .post("/api/profiles/switch", json!({"name": "started"}))
        .await;
    assert_eq!(status, 200);
    let (_, profiles) = s.get("/api/profiles").await;
    assert_eq!(profiles["other"], false);
}

#[test]
fn dashboard_users_are_managed_from_the_command_line() {
    let env = Env::new("users");
    let add = |name: &str, password: &str| {
        let mut child = env
            .oscar(&["dashboard", "user", "add", name, "--password-stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{password}\n").as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let out = add("ana", "short");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("12"));
    assert!(add("ana", PASSWORD).status.success());
    assert!(!add("ana", PASSWORD).status.success(), "exists");
    let out = env.oscar(&["dashboard", "user", "list"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ana");
    let out = env
        .oscar(&["dashboard", "user", "remove", "ana"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let out = env
        .oscar(&["dashboard", "user", "remove", "ana"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    // Without a terminal and without --password-stdin, nothing is asked.
    let out = env
        .oscar(&["dashboard", "user", "add", "bo"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--password-stdin"));
}
