//! `sandbox = "docker"` and `sandbox = "ssh"` through the real binary, with
//! fake `docker` and `ssh` programs on PATH that record their calls. No
//! container is started and no connection is made.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

const FAKE_DOCKER: &str = r#"#!/bin/bash
dir="$(dirname "$0")"
log="$dir/docker.log"; state="$dir/state"; mkdir -p "$state"
printf '%s' "$*" | tr '\n' '~' >> "$log"; echo >> "$log"
[ -n "$OPENAI_API_KEY" ] && echo "SECRET VISIBLE" >> "$log"
case "$1" in
  version) echo "27.1.0"; exit 0;;
  inspect) name="${@: -1}"; if [ -f "$state/$name" ]; then echo true; exit 0; fi; exit 1;;
  run) while [ $# -gt 0 ]; do case "$1" in --name) name="$2";; --label) case "$2" in oscar.pid=*) pid="${2#oscar.pid=}";; esac;; esac; shift; done
       echo "$pid" > "$state/$name"; echo fakeid; exit 0;;
  rm) shift; [ "$1" = "-f" ] && shift; rm -f "$state/$1"; exit 0;;
  ps) for f in "$state"/*; do [ -f "$f" ] && printf '%s\t%s\n' "$(basename "$f")" "$(cat "$f")"; done; exit 0;;
  exec) shift
        while [ $# -gt 0 ]; do case "$1" in -i) shift;; -w|-e) shift 2;; *) break;; esac; done
        name="$1"; shift
        [ -f "$state/$name" ] || { echo "No such container: $name" >&2; exit 1; }
        exec "$@";;
esac
exit 2
"#;

const FAKE_SSH: &str = r#"#!/bin/bash
dir="$(dirname "$0")"; log="$dir/ssh.log"
printf '%s' "$*" | tr '\n' '~' >> "$log"; echo >> "$log"
[ -n "$OPENAI_API_KEY" ] && echo "SECRET VISIBLE" >> "$log"
host=""; op=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o|-p|-i|-l) shift 2;;
    -O) op="$2"; shift 2;;
    --) shift; break;;
    *) if [ -z "$host" ]; then host="$1"; shift; else break; fi;;
  esac
done
[ -n "$op" ] && exit 0
exec sh -c "$*"
"#;

/// A scripted model that keeps every request body.
fn serve<F>(script: F) -> (String, Arc<Mutex<Vec<Value>>>)
where
    F: Fn(usize, &Value) -> Value + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let bodies: Arc<Mutex<Vec<Value>>> = Arc::default();
    let keep = bodies.clone();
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
            let start = buf
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .map(|p| p + 4)
                .unwrap_or(0);
            let body: Value = serde_json::from_slice(&buf[start..]).unwrap_or_default();
            let n = {
                let mut all = keep.lock().unwrap();
                all.push(body.clone());
                all.len()
            };
            let chunk = json!({"choices": [{"delta": script(n, &body)}]});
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
    (url, bodies)
}

fn call(name: &str, args: Value) -> Value {
    json!({"tool_calls": [{"index": 0, "id": format!("c-{name}"), "function": {
        "name": name, "arguments": args.to_string()}}]})
}

fn last_tool(body: &Value) -> String {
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

fn system(body: &Value) -> String {
    body["messages"][0]["content"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

struct Dirs {
    ws: PathBuf,
    home: PathBuf,
    bin: PathBuf,
    remote: PathBuf,
    /// The folder holding them (removed on drop).
    _root: oscar_testkit::TempDir,
}

fn dirs(tag: &str) -> Dirs {
    let root = oscar_testkit::TempDir::new(&format!("backends-{tag}"));
    let d = Dirs {
        ws: root.join("ws"),
        home: root.join("home"),
        bin: root.join("bin"),
        remote: root.join("remote"),
        _root: root,
    };
    for p in [&d.ws, &d.home, &d.bin, &d.remote] {
        std::fs::create_dir_all(p).unwrap();
    }
    for (name, body) in [("docker", FAKE_DOCKER), ("ssh", FAKE_SSH)] {
        oscar_testkit::write_executable(&d.bin.join(name), body);
    }
    Dirs {
        ws: d.ws.canonicalize().unwrap(),
        remote: d.remote.canonicalize().unwrap(),
        ..d
    }
}

fn oscar(d: &Dirs, url: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", d.bin.display()))
        .env("HOME", d.home.parent().unwrap())
        .env("OSCAR_HOME", &d.home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .args(args)
        .arg("--workspace")
        .arg(&d.ws)
        .output()
        .unwrap()
}

fn log(bin: &Path, name: &str) -> String {
    std::fs::read_to_string(bin.join(name)).unwrap_or_default()
}

#[test]
fn docker_mode_runs_commands_in_the_container_and_removes_it_at_exit() {
    let d = dirs("docker");
    std::fs::write(
        d.home.join("config.toml"),
        "sandbox = \"docker\"\ndocker_image = \"alpine:3\"\ndocker_network = \"off\"\n",
    )
    .unwrap();
    let (url, bodies) = serve(|n, body| match n {
        1 => call("bash", json!({"command": "pwd; echo hi > made.txt"})),
        _ => json!({"content": last_tool(body)}),
    });
    let out = oscar(&d, &url, &["run", "go", "--json", "--approve", "auto"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v["text"]
            .as_str()
            .unwrap()
            .contains(&d.ws.display().to_string()),
        "{v}"
    );
    assert_eq!(
        std::fs::read_to_string(d.ws.join("made.txt")).unwrap(),
        "hi\n"
    );
    let calls = log(&d.bin, "docker.log");
    assert!(calls.contains("run -d --name oscar-"), "{calls}");
    assert!(
        calls.contains("alpine:3") && calls.contains("--network none"),
        "{calls}"
    );
    assert!(
        calls.contains("rm -f oscar-"),
        "removed when the run ends: {calls}"
    );
    assert!(
        !calls.contains("SECRET VISIBLE"),
        "secrets stay out of docker's environment"
    );
    let prompt = system(&bodies.lock().unwrap()[0]);
    assert!(
        prompt.contains("Docker container") && prompt.contains("alpine:3"),
        "{prompt}"
    );
    let audit = std::fs::read_to_string(d.home.join("audit/commands.jsonl")).unwrap();
    assert!(audit.contains("docker_command"), "{audit}");

    let doctor = oscar(&d, &url, &["doctor"]);
    let text = String::from_utf8_lossy(&doctor.stdout);
    assert!(text.contains("sandbox     docker"), "{text}");
    assert!(text.contains("docker 27.1.0 reachable"), "{text}");

    // A container whose Oscar died is cleaned up on request.
    std::fs::write(d.bin.join("state/oscar-left-999999999"), "999999999").unwrap();
    let clean = oscar(&d, &url, &["docker", "clean"]);
    assert!(String::from_utf8_lossy(&clean.stdout).contains("removed oscar-left-999999999"));
}

#[test]
fn docker_mode_refuses_to_mount_oscars_home() {
    let d = dirs("docker-home");
    std::fs::write(
        d.home.join("config.toml"),
        format!(
            "sandbox = \"docker\"\ndocker_mounts = \"{}:/oscar\"\n",
            d.home.display()
        ),
    )
    .unwrap();
    let (url, _) = serve(|n, body| match n {
        1 => call("bash", json!({"command": "ls /oscar"})),
        _ => json!({"content": last_tool(body)}),
    });
    let out = oscar(&d, &url, &["run", "go", "--json", "--approve", "auto"]);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["text"].as_str().unwrap().contains("never mounted"), "{v}");
    assert!(
        !log(&d.bin, "docker.log").contains("run -d"),
        "no container was made"
    );
}

#[test]
fn ssh_mode_runs_commands_and_file_tools_on_the_remote_host() {
    let d = dirs("ssh");
    std::fs::write(
        d.home.join("config.toml"),
        format!(
            "sandbox = \"ssh\"\nssh_host = \"box\"\nssh_user = \"dev\"\nssh_workspace = \"{}\"\n",
            d.remote.display()
        ),
    )
    .unwrap();
    let (url, bodies) = serve(|n, body| match n {
        1 => call(
            "write_file",
            json!({"path": "notes.txt", "content": "remote words\n"}),
        ),
        2 => call("bash", json!({"command": "cat notes.txt; pwd"})),
        3 => call(
            "read_file",
            json!({"path": "notes.txt", "offset": 1, "limit": 1}),
        ),
        _ => json!({"content": last_tool(body)}),
    });
    let out = oscar(&d, &url, &["run", "go", "--json", "--approve", "auto"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(d.remote.join("notes.txt")).unwrap(),
        "remote words\n"
    );
    assert!(!d.ws.join("notes.txt").exists(), "nothing written locally");
    let all = bodies.lock().unwrap();
    let bash_result = last_tool(&all[2]);
    assert!(bash_result.contains("remote words"), "{bash_result}");
    assert!(
        bash_result.contains(&d.remote.display().to_string()),
        "{bash_result}"
    );
    let read_result = last_tool(&all[3]);
    assert!(read_result.contains("1\tremote words"), "{read_result}");
    let prompt = system(&all[0]);
    assert!(prompt.contains("remote host dev@box"), "{prompt}");
    assert!(
        prompt.contains(&format!("Workspace: {}", d.remote.display())),
        "{prompt}"
    );
    drop(all);
    let calls = log(&d.bin, "ssh.log");
    assert!(
        calls.contains("ControlMaster=auto") && calls.contains("StrictHostKeyChecking=accept-new")
    );
    assert!(
        calls.contains("-O exit"),
        "the connection is closed at exit: {calls}"
    );
    assert!(!calls.contains("SECRET VISIBLE"));

    let doctor = oscar(&d, &url, &["doctor"]);
    let text = String::from_utf8_lossy(&doctor.stdout);
    assert!(text.contains("dev@box reachable"), "{text}");
}

#[test]
fn ssh_host_key_checking_cannot_be_turned_off() {
    let d = dirs("ssh-nokeys");
    std::fs::write(
        d.home.join("config.toml"),
        "sandbox = \"ssh\"\nssh_host = \"box\"\nssh_host_key_check = \"no\"\n",
    )
    .unwrap();
    let (url, _) = serve(|n, body| match n {
        1 => call("bash", json!({"command": "touch ran.txt"})),
        _ => json!({"content": last_tool(body)}),
    });
    let doctor = oscar(&d, &url, &["doctor"]);
    let text = String::from_utf8_lossy(&doctor.stdout);
    assert!(text.contains("never turned off"), "{text}");
    let out = oscar(&d, &url, &["run", "go", "--json", "--approve", "auto"]);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v["text"].as_str().unwrap().contains("never turned off"),
        "{v}"
    );
    assert!(!log(&d.bin, "ssh.log").contains("touch ran.txt"));
}
