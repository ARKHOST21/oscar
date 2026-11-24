//! Host mode (the default) through the real binary: the machine is
//! reachable, Oscar's own home is not; the workspace sandbox still confines.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;

/// Minimal OpenAI-compatible SSE responder. `script(n)` returns the JSON
/// `choices[0].delta` for request n.
fn serve<F>(script: F) -> (String, std::thread::JoinHandle<()>)
where
    F: Fn(usize, &serde_json::Value) -> Vec<serde_json::Value> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let mut count = 0usize;
        for stream in listener.incoming() {
            let mut stream = match stream {
                Ok(s) => s,
                Err(_) => break,
            };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            // Read headers + body (Content-Length is enough for our client).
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
            let body_start = find(&buf, b"\r\n\r\n").map(|p| p + 4).unwrap_or(0);
            let body: serde_json::Value =
                serde_json::from_slice(&buf[body_start..]).unwrap_or(serde_json::Value::Null);
            count += 1;

            let mut out =
                String::from("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n");
            for delta in script(count, &body) {
                out.push_str(&format!(
                    "data: {}\n\n",
                    serde_json::json!({"choices":[{"delta": delta}]})
                ));
            }
            out.push_str("data: [DONE]\n\n");
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.flush();
        }
    });
    (addr, handle)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// One tool call, then echo the tool result as the answer.
fn one_call(name: &'static str, arguments: String) -> String {
    let (url, _h) = serve(move |n, body| {
        if n == 1 {
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name": name, "arguments": arguments.clone()}}]}),
            ]
        } else {
            let last = body["messages"].as_array().unwrap().last().unwrap().clone();
            vec![serde_json::json!({"content": last["content"].as_str().unwrap_or("")})]
        }
    });
    std::mem::forget(_h);
    url
}

struct Dirs {
    root: oscar_testkit::TempDir,
    ws: std::path::PathBuf,
    home: std::path::PathBuf,
    outside: std::path::PathBuf,
}

fn dirs(tag: &str) -> Dirs {
    let root = oscar_testkit::TempDir::new(&format!("hostmode-{tag}"));
    let d = Dirs {
        ws: root.join("ws"),
        home: root.join("home"),
        outside: root.join("elsewhere"),
        root,
    };
    for p in [&d.ws, &d.home, &d.outside] {
        std::fs::create_dir_all(p).unwrap();
    }
    std::fs::write(d.outside.join("notes.txt"), "reachable from host mode").unwrap();
    std::fs::write(
        d.home.join("credentials.env"),
        "OPENROUTER_API_KEY=sk-or-v1-NOTFORTHEMODEL",
    )
    .unwrap();
    d
}

fn run(d: &Dirs, url: &str, extra: &[&str]) -> String {
    let mut args = vec![
        "run",
        "go",
        "--json",
        "--workspace",
        d.ws.to_str().unwrap(),
        "--approve",
        "never",
    ];
    args.extend_from_slice(extra);
    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &d.root)
        .env("OSCAR_HOME", &d.home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .args(&args)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|_| {
        panic!(
            "stdout: {stdout}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    v["text"].as_str().unwrap_or_default().to_string()
}

#[test]
fn host_mode_reads_outside_the_workspace_and_audits_the_command() {
    let d = dirs("read");
    let cmd = format!("cat {}", d.outside.join("notes.txt").display());
    let url = one_call("bash", serde_json::json!({"command": cmd}).to_string());
    let text = run(&d, &url, &[]);
    assert!(text.contains("reachable from host mode"), "{text}");
    let audit = std::fs::read_to_string(d.home.join("audit/commands.jsonl")).unwrap();
    assert!(audit.contains("notes.txt"), "{audit}");
}

#[test]
fn host_mode_never_hands_oscars_own_keys_to_the_model() {
    let d = dirs("keys");
    let path = d.home.join("credentials.env");
    for (tool, args) in [
        (
            "read_file",
            serde_json::json!({"path": path.display().to_string()}),
        ),
        (
            "bash",
            serde_json::json!({"command": format!("cat {}", path.display())}),
        ),
    ] {
        let url = one_call(tool, args.to_string());
        let text = run(&d, &url, &[]);
        assert!(
            !text.contains("NOTFORTHEMODEL"),
            "{tool} leaked the key: {text}"
        );
        assert!(text.contains("Oscar's own data"), "{tool}: {text}");
    }
}

#[test]
fn the_workspace_sandbox_still_confines() {
    let d = dirs("strict");
    let cmd = format!("cat {}", d.outside.join("notes.txt").display());
    let url = one_call("bash", serde_json::json!({"command": cmd}).to_string());
    let text = run(&d, &url, &["--sandbox", "workspace"]);
    assert!(!text.contains("reachable from host mode"), "{text}");
}

#[test]
fn the_model_is_told_about_the_bundled_skills() {
    let d = dirs("skills");
    // Answers with the system prompt it was given.
    let (url, _h) = serve(|_, body| {
        let system = body["messages"][0]["content"]
            .as_str()
            .unwrap_or("")
            .to_string();
        vec![serde_json::json!({"content": system})]
    });
    std::mem::forget(_h);
    let text = run(&d, &url, &[]);
    assert!(
        text.contains("- arxiv:"),
        "a bundled skill is in the index: {text}"
    );
}

/// Started from the folder that holds Oscar's data (the home directory),
/// Oscar's keys stay out of reach by relative path too.
#[test]
fn started_above_oscars_home_its_keys_stay_out_of_reach() {
    let d = dirs("above");
    for (tool, args) in [
        (
            "read_file",
            serde_json::json!({"path": "home/credentials.env"}),
        ),
        (
            "bash",
            serde_json::json!({"command": "cat home/credentials.env"}),
        ),
        ("bash", serde_json::json!({"command": "ls home"})),
    ] {
        let url = one_call(tool, args.to_string());
        let root = d.root.to_str().unwrap().to_string();
        let text = run_in(&d, &url, &root);
        assert!(
            !text.contains("NOTFORTHEMODEL"),
            "{tool} leaked the key: {text}"
        );
        assert!(text.contains("Oscar's own data"), "{tool}: {text}");
    }
}

/// `run` with the workspace set to `ws` (here: the folder above Oscar's home).
fn run_in(d: &Dirs, url: &str, ws: &str) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &d.root)
        .env("OSCAR_HOME", &d.home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .args([
            "run",
            "go",
            "--json",
            "--workspace",
            ws,
            "--approve",
            "never",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|_| {
        panic!(
            "stdout: {stdout}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    v["text"].as_str().unwrap_or_default().to_string()
}
