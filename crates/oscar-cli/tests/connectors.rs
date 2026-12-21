//! Optional components through the real binary: registered only when
//! configured, reported by `doctor`, and (for a memory provider) used on
//! every turn. No real network: the model and Hindsight are local fakes.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};

type Log = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

/// A tiny HTTP server: records (request line, JSON body) and answers with
/// `respond(line, body) -> (content type, body)`.
fn serve<F>(respond: F) -> (String, Log)
where
    F: Fn(&str, &serde_json::Value) -> (&'static str, String) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let log: Log = Arc::default();
    let seen = log.clone();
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
            let start = find(&buf, b"\r\n\r\n").map(|p| p + 4).unwrap_or(0);
            let line = String::from_utf8_lossy(&buf)
                .lines()
                .next()
                .unwrap_or("")
                .to_string();
            let body: serde_json::Value =
                serde_json::from_slice(&buf[start..]).unwrap_or(serde_json::Value::Null);
            let (kind, payload) = respond(&line, &body);
            seen.lock().unwrap().push((line, body));
            let out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.flush();
        }
    });
    (addr, log)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// A model that answers every request with plain text.
fn model() -> (String, Log) {
    serve(|_, _| {
        let delta = serde_json::json!({"choices":[{"delta":{"content":"done"}}]});
        (
            "text/event-stream",
            format!("data: {delta}\n\ndata: [DONE]\n\n"),
        )
    })
}

fn setup(tag: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("connectors-{tag}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    dir
}

fn oscar(
    dir: &std::path::Path,
    url: &str,
    env: &[(&str, &str)],
    args: &[&str],
) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .args(["--workspace", dir.join("ws").to_str().unwrap()]);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.args(args).output().unwrap()
}

/// The description of the tool `name` in a request body ("" when absent).
fn description(body: &serde_json::Value, name: &str) -> String {
    body["tools"]
        .as_array()
        .and_then(|tools| {
            tools
                .iter()
                .find(|t| t["function"]["name"] == name)
                .and_then(|t| t["function"]["description"].as_str())
        })
        .unwrap_or_default()
        .to_string()
}

fn tool_names(body: &serde_json::Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|t| t["function"]["name"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn web_search_is_on_by_default_and_gone_when_turned_off() {
    let dir = setup("search");
    let (url, log) = model();

    let out = oscar(&dir, &url, &[], &["run", "look something up"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let first = log.lock().unwrap()[0].1.clone();
    assert!(tool_names(&first).contains(&"web_search".to_string()));

    // Environment switch.
    log.lock().unwrap().clear();
    let out = oscar(
        &dir,
        &url,
        &[("OSCAR_WEB_KEYLESS", "off")],
        &["run", "look it up"],
    );
    assert!(out.status.success());
    let body = log.lock().unwrap()[0].1.clone();
    assert!(!tool_names(&body).contains(&"web_search".to_string()));

    // config.toml switch, and doctor says so.
    std::fs::write(dir.join("home/config.toml"), "web_keyless = \"off\"\n").unwrap();
    log.lock().unwrap().clear();
    let out = oscar(&dir, &url, &[], &["run", "look it up"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body = log.lock().unwrap()[0].1.clone();
    assert!(!tool_names(&body).contains(&"web_search".to_string()));
    let doctor = stdout(&oscar(&dir, &url, &[], &["doctor"]));
    assert!(doctor.contains("web_search  off"), "{doctor}");

    // A key (from credentials.env) turns a keyed backend on again.
    std::fs::write(
        dir.join("home/credentials.env"),
        "BRAVE_SEARCH_API_KEY=brv-secret\n",
    )
    .unwrap();
    let doctor = stdout(&oscar(&dir, &url, &[], &["doctor"]));
    assert!(doctor.contains("web_search  on: brave"), "{doctor}");
    assert!(!doctor.contains("brv-secret"));
}

#[test]
fn doctor_names_the_web_fetch_backend() {
    let dir = setup("fetch-backend");
    let (url, _) = model();
    let line = |out: &std::process::Output| {
        stdout(out)
            .lines()
            .find(|l| l.starts_with("web_fetch "))
            .unwrap_or_default()
            .to_string()
    };

    // Nothing configured: the built-in fetcher.
    let doctor = oscar(&dir, &url, &[], &["doctor"]);
    assert!(
        line(&doctor).contains("backend builtin; public addresses only"),
        "{}",
        stdout(&doctor)
    );

    // A self-hosted Firecrawl (and a key) in credentials.env: auto picks it.
    // doctor does not call it.
    std::fs::write(
        dir.join("home/credentials.env"),
        "FIRECRAWL_API_URL=http://127.0.0.1:9/\nFIRECRAWL_API_KEY=fc-doctor-secret\n",
    )
    .unwrap();
    let doctor = oscar(&dir, &url, &[], &["doctor"]);
    let web = line(&doctor);
    assert!(
        web.contains(
            "backend firecrawl at http://127.0.0.1:9 (FIRECRAWL_API_URL and FIRECRAWL_API_KEY \
             found), the built-in fetcher when it fails"
        ),
        "{web}"
    );
    assert!(!stdout(&doctor).contains("fc-doctor-secret"));

    // The environment chooses builtin.
    let doctor = oscar(
        &dir,
        &url,
        &[("OSCAR_WEB_FETCH_BACKEND", "builtin")],
        &["doctor"],
    );
    assert!(
        line(&doctor).contains("backend builtin (web_fetch_backend)"),
        "{}",
        line(&doctor)
    );

    // `oscar config set` takes the three values and nothing else.
    let out = oscar(
        &dir,
        &url,
        &[],
        &["config", "set", "web_fetch_backend", "scrapy"],
    );
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("auto, builtin, firecrawl"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = oscar(
        &dir,
        &url,
        &[],
        &["config", "set", "web_fetch_backend", "firecrawl"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doctor = oscar(&dir, &url, &[], &["doctor"]);
    assert!(
        line(&doctor).contains("backend firecrawl at http://127.0.0.1:9 (web_fetch_backend)"),
        "{}",
        line(&doctor)
    );
}

#[test]
fn hindsight_recalls_into_the_turn_and_saves_it() {
    let dir = setup("hindsight");
    let (url, model_log) = model();
    let (hs_url, hs_log) = serve(|line, _| {
        let body = if line.contains("/memories/recall") {
            serde_json::json!({"results": [{"id": "1", "text": "The user's server is web-1"}]})
        } else {
            serde_json::json!({"success": true, "bank_id": "t", "items_count": 1, "async": true})
        };
        ("application/json", body.to_string())
    });
    std::fs::create_dir_all(dir.join("home/hindsight")).unwrap();
    std::fs::write(
        dir.join("home/hindsight/config.json"),
        serde_json::json!({"mode": "local_external", "api_url": hs_url, "bank_id": "t"})
            .to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        "memory_provider = \"hindsight\"\n",
    )
    .unwrap();

    let out = oscar(&dir, &url, &[], &["run", "which server do I deploy to?"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let body = model_log.lock().unwrap()[0].1.clone();
    let names = tool_names(&body);
    for tool in ["hindsight_recall", "hindsight_retain", "hindsight_reflect"] {
        assert!(
            names.contains(&tool.to_string()),
            "{tool} missing: {names:?}"
        );
    }
    // The built-in memory is told Hindsight is the long-term memory.
    let memory = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["function"]["name"] == "memory")
        .map(|t| t["function"]["description"].as_str().unwrap().to_string())
        .expect("the memory tool is offered");
    assert!(
        memory.contains("A memory provider, hindsight, is in use and is your long-term memory"),
        "{memory}"
    );
    let messages = body["messages"].as_array().unwrap();
    let system = messages[0]["content"].as_str().unwrap();
    assert!(system.contains("# Hindsight Memory"), "{system}");
    assert!(
        !system.contains("web-1"),
        "recall stays out of the system prompt"
    );
    let user = messages.last().unwrap()["content"].as_str().unwrap();
    assert!(
        user.starts_with("which server do I deploy to?")
            && user.contains("<memory-context>")
            && user.contains("web-1"),
        "{user}"
    );

    // The exchange was saved before the process exited.
    let hs = hs_log.lock().unwrap().clone();
    let save = hs
        .iter()
        .find(|(line, _)| line.starts_with("POST") && line.contains("/banks/t/memories "))
        .unwrap_or_else(|| panic!("no retain call: {hs:?}"));
    let item = &save.1["items"][0];
    assert_eq!(item["update_mode"], "append");
    assert!(item["document_id"].as_str().unwrap().starts_with("s-"));
    assert!(
        item["content"]
            .as_str()
            .unwrap()
            .contains("which server do I deploy to?")
    );
    assert!(
        !item["content"].as_str().unwrap().contains("memory-context"),
        "the saved exchange is what the user typed"
    );

    let doctor = stdout(&oscar(&dir, &url, &[], &["doctor"]));
    assert!(
        doctor.contains("memory      hindsight: local_external"),
        "{doctor}"
    );
}

#[test]
fn a_configured_but_unusable_provider_is_reported_and_left_out() {
    let dir = setup("unusable");
    let (url, log) = model();
    std::fs::write(
        dir.join("home/config.toml"),
        "memory_provider = \"hindsight\"\n",
    )
    .unwrap();

    let doctor = stdout(&oscar(&dir, &url, &[], &["doctor"]));
    assert!(doctor.contains("hindsight: NOT ACTIVE"), "{doctor}");
    assert!(doctor.contains("HINDSIGHT_API_URL"), "{doctor}");

    let out = oscar(&dir, &url, &[], &["run", "hello there, which server?"]);
    assert!(
        out.status.success(),
        "a missing optional component never blocks a turn"
    );
    let body = log.lock().unwrap()[0].1.clone();
    assert!(
        !tool_names(&body)
            .iter()
            .any(|t| t.starts_with("hindsight_"))
    );
}

/// Like [`serve`], but records the whole request head (lower-cased), so
/// headers such as Authorization can be checked.
fn serve_with_head<F>(respond: F) -> (String, Log)
where
    F: Fn(&str, &serde_json::Value) -> (&'static str, String) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let log: Log = Arc::default();
    let seen = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            let mut head = String::new();
            loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = find(&buf, b"\r\n\r\n") {
                    head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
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
            let start = find(&buf, b"\r\n\r\n").map(|p| p + 4).unwrap_or(0);
            let line = head.lines().next().unwrap_or("").to_string();
            let body: serde_json::Value =
                serde_json::from_slice(&buf[start..]).unwrap_or(serde_json::Value::Null);
            let (kind, payload) = respond(&line, &body);
            seen.lock().unwrap().push((head, body));
            let out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.flush();
        }
    });
    (addr, log)
}

const FAKE_MNEMOSYNE: &str = include_str!("../../oscar-tools/tests/fixtures/fake-mnemosyne.sh");

#[test]
fn mnemosyne_recalls_into_the_turn_and_saves_it_over_mcp() {
    let dir = setup("mnemosyne");
    let (url, model_log) = model();
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    let fake = dir.join("bin/mnemosyne");
    oscar_testkit::write_executable(&fake, FAKE_MNEMOSYNE);
    let mcp_log = dir.join("mcp.log");
    std::fs::write(
        dir.join("home/config.toml"),
        "memory_provider = \"mnemosyne\"\n",
    )
    .unwrap();
    let path = format!("{}:/usr/bin:/bin", dir.join("bin").display());
    let log_path = mcp_log.display().to_string();
    // `MNEMOSYNE_*` variables reach the server; nothing else of Oscar's does.
    let env = [
        ("PATH", path.as_str()),
        ("MNEMOSYNE_FAKE_LOG", log_path.as_str()),
    ];

    let out = oscar(&dir, &url, &env, &["run", "which server do I deploy to?"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body = model_log.lock().unwrap()[0].1.clone();
    let names = tool_names(&body);
    for tool in [
        "mnemosyne_recall",
        "mnemosyne_remember",
        "mnemosyne_triple_add",
    ] {
        assert!(names.contains(&tool.to_string()), "{tool}: {names:?}");
    }
    assert!(!names.contains(&"mnemosyne_export".to_string()));
    let messages = body["messages"].as_array().unwrap();
    let system = messages[0]["content"].as_str().unwrap();
    assert!(system.contains("# Mnemosyne Memory"), "{system}");
    let user = messages.last().unwrap()["content"].as_str().unwrap();
    assert!(
        user.starts_with("which server do I deploy to?")
            && user.contains("<memory-context>")
            && user.contains("## Mnemosyne Context")
            && user.contains("web-1 in Frankfurt"),
        "{user}"
    );
    assert!(!user.contains("green tea"), "unrelated memories stay out");

    // The exchange reached the server before the process exited.
    let requests: Vec<serde_json::Value> = std::fs::read_to_string(&mcp_log)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let saved = requests
        .iter()
        .find(|m| m["params"]["name"] == "mnemosyne_remember")
        .unwrap_or_else(|| panic!("no remember call: {requests:?}"));
    assert_eq!(
        saved["params"]["arguments"]["content"],
        "[USER] which server do I deploy to?"
    );
    assert_eq!(saved["params"]["arguments"]["scope"], "global");
    assert_eq!(
        requests
            .iter()
            .filter(|m| m["method"] == "initialize")
            .count(),
        1,
        "one server for recall and save"
    );

    // The database is in Oscar's home unless one is named.
    let doctor = stdout(&oscar(&dir, &url, &env, &["doctor", "--probe"]));
    let default_db = dir.join("home/mnemosyne/data/mnemosyne.db");
    assert!(
        doctor.contains("memory      mnemosyne: `mnemosyne mcp` (MCP over stdio)")
            && doctor.contains(&default_db.display().to_string()),
        "{doctor}"
    );
    assert!(
        doctor.contains("probe       mnemosyne `mnemosyne` answered, 42 memories: ok"),
        "{doctor}"
    );

    // Without the command it is reported and left out; the turn still runs.
    model_log.lock().unwrap().clear();
    let doctor = stdout(&oscar(&dir, &url, &[], &["doctor"]));
    assert!(
        doctor.contains("mnemosyne: NOT ACTIVE: the `mnemosyne` command was not found"),
        "{doctor}"
    );
    let out = oscar(&dir, &url, &[], &["run", "which server do I deploy to?"]);
    assert!(out.status.success());
    let body = model_log.lock().unwrap()[0].1.clone();
    assert!(
        !tool_names(&body)
            .iter()
            .any(|t| t.starts_with("mnemosyne_"))
    );
}

#[test]
fn mem0_recalls_into_the_turn_and_saves_it() {
    let dir = setup("mem0");
    let (url, model_log) = model();
    let (m0_url, m0_log) = serve_with_head(|line, _| {
        let body = if line.contains("/v3/memories/search/") {
            serde_json::json!({"results": [{"id": "a", "memory": "The user's server is web-1", "score": 0.9}]})
        } else {
            serde_json::json!({"event_id": "e1", "status": "PENDING"})
        };
        ("application/json", body.to_string())
    });
    std::fs::create_dir_all(dir.join("home/mem0")).unwrap();
    std::fs::write(
        dir.join("home/mem0/config.json"),
        serde_json::json!({"api_url": m0_url, "user_id": "yuri"}).to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join("home/credentials.env"),
        "MEM0_API_KEY=m0-very-secret\n",
    )
    .unwrap();
    std::fs::write(dir.join("home/config.toml"), "memory_provider = \"mem0\"\n").unwrap();

    let out = oscar(&dir, &url, &[], &["run", "which server do I deploy to?"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body = model_log.lock().unwrap()[0].1.clone();
    let names = tool_names(&body);
    for tool in ["mem0_search", "mem0_add", "mem0_update", "mem0_delete"] {
        assert!(names.contains(&tool.to_string()), "{tool}: {names:?}");
    }
    let messages = body["messages"].as_array().unwrap();
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("# Mem0 Memory")
    );
    let user = messages.last().unwrap()["content"].as_str().unwrap();
    assert!(
        user.contains("<memory-context>") && user.contains("- The user's server is web-1"),
        "{user}"
    );

    let seen = m0_log.lock().unwrap().clone();
    let (search_head, search) = seen
        .iter()
        .find(|(head, _)| head.starts_with("post /v3/memories/search/"))
        .unwrap();
    assert!(search_head.contains("authorization: token m0-very-secret"));
    assert_eq!(search["filters"]["user_id"], "yuri");
    let (_, add) = seen
        .iter()
        .find(|(head, _)| head.starts_with("post /v3/memories/add/"))
        .unwrap_or_else(|| panic!("no add call: {seen:?}"));
    assert_eq!(add["infer"], true);
    assert_eq!(
        add["messages"][0]["content"],
        "which server do I deploy to?"
    );
    assert!(
        !add.to_string().contains("memory-context"),
        "the saved exchange is what the user typed"
    );

    let doctor = stdout(&oscar(&dir, &url, &[], &["doctor"]));
    assert!(
        doctor.contains("memory      mem0: platform at http://127.0.0.1:")
            && doctor.contains("user yuri"),
        "{doctor}"
    );
    assert!(!doctor.contains("m0-very-secret"), "{doctor}");
}

#[test]
fn each_provider_says_why_it_is_not_active() {
    let dir = setup("not-active");
    let (url, _) = model();
    for (provider, expected) in [
        ("honcho", "honcho: NOT ACTIVE: no Honcho settings found"),
        ("mem0", "mem0: NOT ACTIVE: no Mem0 settings found"),
        (
            "supermemory",
            "supermemory: NOT ACTIVE: no Supermemory API key — set SUPERMEMORY_API_KEY",
        ),
        (
            "retaindb",
            "retaindb: NOT ACTIVE: no RetainDB API key — set RETAINDB_API_KEY",
        ),
        (
            "byterover",
            "byterover: NOT ACTIVE: the `brv` command was not found",
        ),
        ("cognee", "cognee: NOT ACTIVE: no Cognee server configured"),
        ("memori", "memori: NOT ACTIVE: no Memori settings found"),
        (
            "zep",
            "zep: NOT ACTIVE: 'zep' is not a memory provider Oscar knows — use one of local, \
             hindsight, mnemosyne, honcho, mem0, supermemory, retaindb, byterover, cognee, \
             openviking, memori",
        ),
    ] {
        // ByteRover is also looked for in /usr/local/bin.
        if provider == "byterover" && std::path::Path::new("/usr/local/bin/brv").exists() {
            continue;
        }
        std::fs::write(
            dir.join("home/config.toml"),
            format!("memory_provider = \"{provider}\"\n"),
        )
        .unwrap();
        let doctor = stdout(&oscar(&dir, &url, &[], &["doctor"]));
        assert!(doctor.contains(expected), "{provider}: {doctor}");
    }

    // A misconfiguration that is not just a missing key.
    std::fs::create_dir_all(dir.join("home/mem0")).unwrap();
    std::fs::write(dir.join("home/mem0/config.json"), "{\"mode\": \"oss\"}").unwrap();
    std::fs::write(dir.join("home/config.toml"), "memory_provider = \"mem0\"\n").unwrap();
    let doctor = stdout(&oscar(&dir, &url, &[], &["doctor"]));
    assert!(
        doctor.contains("mem0: NOT ACTIVE: oss mode runs Mem0's Python library"),
        "{doctor}"
    );

    // The local provider needs nothing: it is active at once, in Oscar's home.
    std::fs::write(
        dir.join("home/config.toml"),
        "memory_provider = \"local\"\nlocal_memory_extract = \"off\"\n",
    )
    .unwrap();
    let doctor = stdout(&oscar(&dir, &url, &[], &["doctor"]));
    assert!(
        doctor.contains("local: ") && doctor.contains("stored on this machine only"),
        "{doctor}"
    );
    assert!(doctor.contains("notes only"), "{doctor}");
    assert!(dir.join("home/memory/local.db").exists());
}

#[test]
fn connector_keys_are_checked_in_config_toml() {
    let dir = setup("keys");
    let (url, _) = model();
    std::fs::write(dir.join("home/config.toml"), "web_backnd = \"tavily\"\n").unwrap();
    let out = oscar(&dir, &url, &[], &["doctor"]);
    let all = format!("{}{}", stdout(&out), String::from_utf8_lossy(&out.stderr));
    assert!(
        all.contains("unknown key `web_backnd`") && all.contains("web_backend"),
        "{all}"
    );
}

#[test]
fn the_browser_is_offered_only_when_a_backend_is_usable() {
    let dir = setup("browser");
    let (url, log) = model();

    // An explicit local executable that exists: offered (nothing is launched
    // until the model uses it).
    let out = oscar(
        &dir,
        &url,
        &[
            ("BROWSER_MODE", "local"),
            ("BROWSER_EXECUTABLE", "/bin/true"),
        ],
        &["run", "open a page"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body = log.lock().unwrap()[0].1.clone();
    assert!(tool_names(&body).contains(&"browser".to_string()));
    // The vault tool rides with the browser, also before anything is saved
    // (a login saved later is read at its call). It waits behind
    // tool_search, every other tool still listed, and the browser's own
    // description points to it for sign-in forms.
    assert!(!dir.join("home/vault").exists());
    let names = tool_names(&body);
    assert!(!names.contains(&"browser_vault".to_string()), "{names:?}");
    assert!(names.contains(&"tool_search".to_string()), "{names:?}");
    assert!(names.contains(&"web_search".to_string()), "{names:?}");
    assert!(description(&body, "tool_search").contains("browser_vault"));
    assert!(
        description(&body, "browser").contains("call browser_vault"),
        "{}",
        description(&body, "browser")
    );

    // tool_search off: everything listed, the vault tool too.
    std::fs::write(dir.join("home/config.toml"), "tool_search = \"off\"\n").unwrap();
    log.lock().unwrap().clear();
    let out = oscar(
        &dir,
        &url,
        &[
            ("BROWSER_MODE", "local"),
            ("BROWSER_EXECUTABLE", "/bin/true"),
        ],
        &["run", "open a page"],
    );
    assert!(out.status.success());
    let body = log.lock().unwrap()[0].1.clone();
    assert!(tool_names(&body).contains(&"browser_vault".to_string()));
    assert!(!tool_names(&body).contains(&"tool_search".to_string()));

    // The vault tool turned off: the browser says nothing about it.
    std::fs::write(dir.join("home/config.toml"), "tools = \"-browser_vault\"\n").unwrap();
    log.lock().unwrap().clear();
    let out = oscar(
        &dir,
        &url,
        &[
            ("BROWSER_MODE", "local"),
            ("BROWSER_EXECUTABLE", "/bin/true"),
        ],
        &["run", "open a page"],
    );
    assert!(out.status.success());
    let body = log.lock().unwrap()[0].1.clone();
    assert!(tool_names(&body).contains(&"browser".to_string()));
    assert!(!tool_names(&body).contains(&"browser_vault".to_string()));
    assert!(!tool_names(&body).contains(&"tool_search".to_string()));
    assert!(!description(&body, "browser").contains("browser_vault"));

    // Off by config, or a missing executable: not offered, and doctor says why.
    std::fs::write(dir.join("home/config.toml"), "browser = \"off\"\n").unwrap();
    log.lock().unwrap().clear();
    let out = oscar(
        &dir,
        &url,
        &[("BROWSER_EXECUTABLE", "/bin/true")],
        &["run", "open a page"],
    );
    assert!(out.status.success());
    let body = log.lock().unwrap()[0].1.clone();
    assert!(!tool_names(&body).contains(&"browser".to_string()));
    assert!(!tool_names(&body).contains(&"browser_vault".to_string()));
    let doctor = stdout(&oscar(&dir, &url, &[], &["doctor"]));
    assert!(doctor.contains("browser     off"), "{doctor}");

    std::fs::write(
        dir.join("home/config.toml"),
        "browser = \"local\"\nbrowser_executable = \"/nonexistent/chromium\"\n",
    )
    .unwrap();
    log.lock().unwrap().clear();
    let out = oscar(&dir, &url, &[], &["run", "open a page"]);
    assert!(
        out.status.success(),
        "a missing browser never blocks a turn"
    );
    let body = log.lock().unwrap()[0].1.clone();
    assert!(!tool_names(&body).contains(&"browser".to_string()));
    let doctor = stdout(&oscar(&dir, &url, &[], &["doctor"]));
    assert!(
        doctor.contains("browser     off:") && doctor.contains("/nonexistent/chromium"),
        "{doctor}"
    );
}

#[test]
fn the_theme_comes_from_config_or_the_environment() {
    let dir = setup("theme");
    let (url, _) = model();
    assert!(stdout(&oscar(&dir, &url, &[], &["doctor"])).contains("theme       oscar"));
    std::fs::write(dir.join("home/config.toml"), "theme = \"gruvbox\"\n").unwrap();
    assert!(stdout(&oscar(&dir, &url, &[], &["doctor"])).contains("theme       gruvbox"));
    let env = stdout(&oscar(
        &dir,
        &url,
        &[("OSCAR_THEME", "tokyo-night")],
        &["doctor"],
    ));
    assert!(
        env.contains("theme       tokyo-night"),
        "the environment wins: {env}"
    );
    std::fs::write(dir.join("home/config.toml"), "theme = \"nonsuch\"\n").unwrap();
    let bad = stdout(&oscar(&dir, &url, &[], &["doctor"]));
    assert!(
        bad.contains("theme       oscar (\"nonsuch\" is not a theme"),
        "{bad}"
    );
}
