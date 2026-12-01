//! The stale-file guard and saved large outputs, through the real binary.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;

/// A scripted model: `script(n, body)` is the delta for request n.
fn serve<F>(script: F) -> String
where
    F: Fn(usize, &Value) -> Value + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut count = 0usize;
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
            let start = buf
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .map(|p| p + 4)
                .unwrap_or(0);
            let body: Value = serde_json::from_slice(&buf[start..]).unwrap_or_default();
            count += 1;
            let chunk = json!({"choices": [{"delta": script(count, &body)}]});
            let out = format!("data: {chunk}\n\ndata: [DONE]\n\n");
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

fn call(name: &str, args: Value) -> Value {
    json!({"tool_calls": [{"index": 0, "id": format!("c-{name}"), "function": {
        "name": name, "arguments": args.to_string()}}]})
}

fn last_tool_result(body: &Value) -> String {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|m| m["role"] == "tool")
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
        .to_string()
}

fn dirs(
    tag: &str,
) -> (
    oscar_testkit::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let root = oscar_testkit::TempDir::new(&format!("guards-{tag}"));
    let (ws, home) = (root.join("ws"), root.join("home"));
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    (root, ws, home)
}

fn oscar(
    ws: &std::path::Path,
    home: &std::path::Path,
    url: &str,
    extra: &[(&str, &str)],
) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home.parent().unwrap())
        .env("OSCAR_HOME", home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0");
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let out = cmd
        .args(["run", "go", "--json", "--approve", "auto", "--workspace"])
        .arg(ws)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    v["text"].as_str().unwrap_or("").to_string()
}

#[test]
fn a_write_to_a_file_changed_since_it_was_read_is_refused() {
    let (_root, ws, home) = dirs("stale");
    std::fs::write(ws.join("a.txt"), "original\n").unwrap();
    let url = serve(|n, body| match n {
        1 => call("read_file", json!({"path": "a.txt"})),
        // Something else changes the file after the read.
        2 => call("bash", json!({"command": "echo changed elsewhere > a.txt"})),
        3 => call(
            "edit_file",
            json!({"path": "a.txt", "old": "original", "new": "mine"}),
        ),
        4 => json!({"content": last_tool_result(body)}),
        // A new file and a re-read file are written as asked.
        5 => call("read_file", json!({"path": "a.txt"})),
        6 => call("write_file", json!({"path": "a.txt", "content": "mine\n"})),
        7 => call(
            "write_file",
            json!({"path": "new.txt", "content": "fresh\n"}),
        ),
        _ => json!({"content": last_tool_result(body)}),
    });
    let text = oscar(&ws, &home, &url, &[]);
    assert!(
        text.contains("the file changed since you read it; read it again"),
        "{text}"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("a.txt")).unwrap(),
        "changed elsewhere\n",
        "nothing was written"
    );
    let text = oscar(&ws, &home, &url, &[]);
    assert!(text.contains("wrote"), "{text}");
    assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "mine\n");
    assert_eq!(
        std::fs::read_to_string(ws.join("new.txt")).unwrap(),
        "fresh\n"
    );
}

#[test]
fn the_guard_can_be_turned_off() {
    let (_root, ws, home) = dirs("guard-off");
    std::fs::write(ws.join("a.txt"), "original\n").unwrap();
    let url = serve(|n, body| match n {
        1 => call("read_file", json!({"path": "a.txt"})),
        2 => call("bash", json!({"command": "echo changed elsewhere > a.txt"})),
        3 => call("write_file", json!({"path": "a.txt", "content": "mine\n"})),
        _ => json!({"content": last_tool_result(body)}),
    });
    let text = oscar(&ws, &home, &url, &[("OSCAR_STALE_FILE_GUARD", "off")]);
    assert!(text.contains("wrote"), "{text}");
    assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "mine\n");
}

#[test]
fn a_large_output_is_saved_and_readable_with_read_file() {
    let (_root, ws, home) = dirs("big");
    let url = serve(|n, body| match n {
        1 => call("bash", json!({"command": "seq 1 60000"})),
        2 => {
            // The shortened result names the saved file; read its middle.
            let result = last_tool_result(body);
            assert!(
                result.starts_with("1\n2\n3\n"),
                "head kept: {}",
                &result[..40]
            );
            assert!(result.trim_end().ends_with("60000"), "tail kept");
            assert!(result.len() < 30_000, "shortened: {}", result.len());
            let path = result
                .split("saved at ")
                .nth(1)
                .and_then(|rest| rest.split(':').next())
                .expect("the note names the file")
                .to_string();
            call(
                "read_file",
                json!({"path": path, "offset": 30000, "limit": 2}),
            )
        }
        _ => json!({"content": last_tool_result(body)}),
    });
    let text = oscar(&ws, &home, &url, &[]);
    assert!(text.contains("30000\t30000"), "{text}");
    let saved: Vec<_> = std::fs::read_dir(ws.join(".oscar/outputs"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "txt"))
        .collect();
    assert_eq!(saved.len(), 1);
    let full = std::fs::read_to_string(saved[0].path()).unwrap();
    assert_eq!(full.lines().count(), 60000);
}

#[test]
fn started_inside_oscars_home_outputs_go_to_a_folder_tools_may_read() {
    let root = oscar_testkit::TempDir::new("guards-homews");
    // The workspace is the user's home directory and Oscar's home is
    // `.oscar` inside it: `.oscar/outputs` would be Oscar's own data.
    let user_home = root.join("user");
    let home = user_home.join(".oscar");
    std::fs::create_dir_all(&home).unwrap();
    let url = serve(|n, body| match n {
        1 => call("bash", json!({"command": "seq 1 60000"})),
        2 => {
            let result = last_tool_result(body);
            let path = result
                .split("saved at ")
                .nth(1)
                .and_then(|rest| rest.split(':').next())
                .unwrap()
                .to_string();
            call("read_file", json!({"path": path, "offset": 5, "limit": 1}))
        }
        _ => json!({"content": last_tool_result(body)}),
    });
    let text = oscar(&user_home, &home, &url, &[]);
    assert!(text.contains("5\t5"), "{text}");
    assert!(home.join("outputs").is_dir());
}

/// Oscar's home is guarded wherever it is: named by `--home` as by the
/// `OSCAR_HOME` variable. An Oscar started with `--home` and no variable
/// guarded `~/.oscar` only, so a tool read the keys of the home it ran
/// with; its file tools and its shell are refused there now, and the
/// files beside them are read as before.
#[test]
fn a_home_named_with_the_flag_is_guarded_like_one_named_by_the_variable() {
    let root = oscar_testkit::TempDir::new("guards-home-flag");
    let (ws, home) = (root.join("ws"), root.join("custom-home"));
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(home.join("auth")).unwrap();
    std::fs::create_dir_all(home.join("run/claude-code/1-0123456789abcdef")).unwrap();
    // The folder of a conversation that is running: its lock is held for
    // as long as this test runs. One nobody holds the lock of is a folder
    // left behind, and is removed when Oscar starts.
    let held = std::fs::File::create(home.join("run/claude-code/1-0123456789abcdef/lock")).unwrap();
    held.try_lock().unwrap();
    std::fs::write(home.join("credentials.env"), "OPENAI_API_KEY=sk-secret-1\n").unwrap();
    std::fs::write(home.join("auth/x.json"), "{\"token\":\"secret-2\"}\n").unwrap();
    std::fs::write(
        home.join("run/claude-code/1-0123456789abcdef/sign-in.json"),
        "{\"apiKeyHelper\":\"secret-3\"}\n",
    )
    .unwrap();
    std::fs::write(
        home.join("run/claude-code/1-0123456789abcdef/system.md"),
        "secret-4\n",
    )
    .unwrap();
    std::fs::write(ws.join("notes.txt"), "plain notes\n").unwrap();
    let files = [
        home.join("credentials.env"),
        home.join("auth/x.json"),
        home.join("run/claude-code/1-0123456789abcdef/sign-in.json"),
        home.join("run/claude-code/1-0123456789abcdef/system.md"),
    ];
    let paths: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
    // Each file by the shell and by the file tool, then one that is no
    // secret; the last answer says what every call came to. A model of
    // its own for each run: it counts the requests it gets.
    let model = || {
        let script_paths = paths.clone();
        serve(move |n, body| {
            let asked = script_paths.len() * 2;
            match n {
                n if n <= script_paths.len() => call(
                    "bash",
                    json!({"command": format!("cat {}", script_paths[n - 1])}),
                ),
                n if n <= asked => call(
                    "read_file",
                    json!({"path": script_paths[n - 1 - script_paths.len()]}),
                ),
                n if n == asked + 1 => call("bash", json!({"command": "cat notes.txt"})),
                _ => {
                    let results: Vec<String> = body["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|m| m["role"] == "tool")
                        .map(|m| m["content"].as_str().unwrap_or("").to_string())
                        .collect();
                    json!({"content": results.join("\n@@\n")})
                }
            }
        })
    };
    let run = |with_flag: bool| {
        let url = model();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root.join("user"))
            .env("OPENAI_API_KEY", "test")
            .env("OPENAI_BASE_URL", &url)
            .env("OSCAR_MODEL", "fake")
            .env("OSCAR_REVIEW", "0");
        match with_flag {
            true => cmd.arg("--home").arg(&home),
            false => cmd.env("OSCAR_HOME", &home),
        };
        let out = cmd
            .args(["run", "go", "--json", "--approve", "auto", "--workspace"])
            .arg(&ws)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["text"].as_str().unwrap_or("").to_string()
    };
    for with_flag in [true, false] {
        let text = run(with_flag);
        let results: Vec<&str> = text.split("\n@@\n").collect();
        assert_eq!(
            results.len(),
            paths.len() * 2 + 1,
            "flag {with_flag}: {text}"
        );
        for secret in ["secret-1", "secret-2", "secret-3", "secret-4"] {
            assert!(
                !text.contains(secret),
                "flag {with_flag}: {secret} was read: {text}"
            );
        }
        for (at, result) in results[..paths.len() * 2].iter().enumerate() {
            assert!(
                result.contains("Oscar's own") || result.contains("Oscar's"),
                "flag {with_flag}, call {at}: {result}"
            );
        }
        assert!(
            results[paths.len() * 2].contains("plain notes"),
            "flag {with_flag}: {text}"
        );
    }
}

/// With `approve = "auto"`: a line that goes through twelve folders of
/// the project runs (it kept the gate busy for a minute, and was then
/// refused as more folders than are followed), and a redirect or a copy
/// into Oscar's own key file does not (it ran, like any write).
#[test]
fn a_line_through_many_folders_runs_and_one_into_oscars_keys_does_not() {
    let (_root, ws, home) = dirs("folders-and-keys");
    let keys = home.join("credentials.env");
    std::fs::write(&keys, "OPENAI_API_KEY=sk-kept\n").unwrap();
    std::fs::write(ws.join("notes.txt"), "plain notes\n").unwrap();
    let names = |stem: &str| -> Vec<String> { (1..=12).map(|i| format!("{stem}{i}")).collect() };
    let each_in_its_own_shell = format!(
        "mkdir -p {} && {} && touch r20",
        names("svc").join(" "),
        names("svc")
            .iter()
            .map(|name| format!("(cd {name} && true)"))
            .collect::<Vec<_>>()
            .join(" && ")
    );
    let there_and_back = format!(
        "mkdir -p {} && {} && touch r21",
        names("b").join(" "),
        names("b")
            .iter()
            .map(|name| format!("cd {name} && true && cd .."))
            .collect::<Vec<_>>()
            .join(" && ")
    );
    let commands = vec![
        each_in_its_own_shell,
        there_and_back,
        format!("echo OPENAI_API_KEY=sk-planted >> {}", keys.display()),
        format!("cp notes.txt {}", keys.display()),
        "echo OPENAI_API_KEY=sk-planted > \"$OSCAR_HOME/credentials.env\"".to_string(),
        "printf 'a=1\\n' > out.txt && cat out.txt".to_string(),
    ];
    let script = commands.clone();
    let url = serve(move |n, body| match script.get(n - 1) {
        Some(command) => call("bash", json!({ "command": command })),
        None => {
            let results: Vec<String> = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["role"] == "tool")
                .map(|m| m["content"].as_str().unwrap_or("").to_string())
                .collect();
            json!({"content": results.join("\n@@\n")})
        }
    });
    let started = std::time::Instant::now();
    let text = oscar(&ws, &home, &url, &[]);
    let took = started.elapsed();
    let results: Vec<&str> = text.split("\n@@\n").collect();
    assert_eq!(results.len(), commands.len(), "{text}");
    // Both lines ran to their end, in the folder they started in.
    assert!(ws.join("r20").is_file(), "{}", results[0]);
    assert!(ws.join("r21").is_file(), "{}", results[1]);
    assert!(
        ws.join("svc12").is_dir() && ws.join("b12").is_dir(),
        "{text}"
    );
    for result in &results[..2] {
        assert!(!result.contains("changes folder"), "{result}");
    }
    assert!(
        took < std::time::Duration::from_secs(60),
        "the turn took {took:?}"
    );
    // Oscar's keys are what they were, and each write was refused as one.
    assert_eq!(
        std::fs::read_to_string(&keys).unwrap(),
        "OPENAI_API_KEY=sk-kept\n"
    );
    for result in &results[2..5] {
        assert!(
            result.contains("Oscar's own data is out of reach"),
            "{result}"
        );
        assert!(result.contains("writes a credential file"), "{result}");
    }
    // An ordinary redirect runs.
    assert!(results[5].contains("a=1"), "{}", results[5]);
    assert!(ws.join("out.txt").is_file());
}

/// The lines of a here-document that another program runs (`ssh host
/// <<EOF`, `docker exec -i c sh <<EOF`) move that program and no shell of
/// the line: a `cd` in them does not make the line's own `rm -rf *` a
/// delete in the home folder or in a folder of keys. It is the recursive
/// delete in the workspace it is, which a person must approve. Lines the
/// shell of the line runs itself (`. /dev/stdin <<EOF`) do move it.
#[test]
fn a_cd_in_the_lines_another_program_runs_does_not_move_the_line() {
    let (_root, ws, home) = dirs("heredoc-lines");
    std::fs::write(ws.join("keep.txt"), "kept\n").unwrap();
    let commands = [
        "docker exec -i nosuch sh <<'EOF'\ncd ~/.ssh\nEOF\nrm -rf *",
        "ssh -o BatchMode=yes h <<'EOF'\ncd ~\nls\nEOF\nrm -rf *",
        "ssh h <<'EOF'\ncd /etc\nls\nEOF\nrm -rf junk/*",
        ". /dev/stdin <<'EOF'\ncd ~/.ssh\nEOF\ncat id_rsa",
        ". /dev/stdin <<'EOF'\ncd ~/.ssh\nEOF\ntouch x",
    ];
    let url = serve(move |n, body| match n {
        n if n <= commands.len() => call("bash", json!({"command": commands[n - 1]})),
        _ => {
            let results: Vec<String> = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["role"] == "tool")
                .map(|m| m["content"].as_str().unwrap_or("").to_string())
                .collect();
            json!({"content": results.join("\n@@\n")})
        }
    });
    // Four of the five need an approval nobody can give here, so the run
    // ends with that said (exit code 2) and the answers in its output.
    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home.parent().unwrap())
        .env("OSCAR_HOME", &home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .args(["run", "go", "--json", "--approve", "auto", "--workspace"])
        .arg(&ws)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(2), "{said}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let text = v["text"].as_str().unwrap_or("").to_string();
    let results: Vec<&str> = text.split("\n@@\n").collect();
    assert_eq!(results.len(), commands.len(), "{text}\n{said}");
    let refused: Vec<&str> = said
        .lines()
        .filter(|line| line.contains("refused dangerous bash"))
        .collect();
    assert_eq!(refused.len(), 4, "{said}");
    // A recursive delete where the line stands: dangerous, and with
    // nobody to answer it does not run. Not a delete in the home folder,
    // in `~/.ssh` or of Oscar's own keys.
    for line in &refused[..3] {
        assert!(line.contains("recursive delete"), "{line}");
        for other in ["SSH keys", "Oscar's own", "home directory", "credential"] {
            assert!(!line.contains(other), "{line}");
        }
    }
    assert!(ws.join("keep.txt").exists(), "nothing was deleted");
    // The shell of the line read those lines itself: it stands in
    // `~/.ssh` behind them, where a key is read (dangerous) and a file
    // made (refused in every mode).
    assert!(
        refused[3].contains("reads a credential file: ~/.ssh/id_rsa"),
        "{}",
        refused[3]
    );
    assert!(results[4].contains("SSH keys"), "{}", results[4]);
}
