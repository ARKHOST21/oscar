//! `oscar update` from the signed release manifest, end to end with the real
//! binary: the manifest is the default source, its signature is checked
//! before anything in it is read (a foreign key is refused, whatever the
//! bytes), no token goes to the manifest host, and the update settings are
//! checked by `oscar config set`. The fully signed update (install, beta,
//! replay, rollback, tampering) is covered by the unit tests in
//! `update_cmd.rs`, which can inject a test key; the binary here trusts only
//! the real release key. Each test has its own HOME; no network beyond
//! 127.0.0.1; the binary replaced is a script, never the real one.

use base64::Engine as _;
use ed25519_dalek::Signer;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

const TOKEN: &str = "private-forge-token-5678";

fn fresh(tag: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("upd-{tag}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    dir
}

/// `oscar <args>` with HOME = `dir`: (ok, stdout, stderr).
fn oscar(dir: &Path, env: &[(&str, &str)], args: &[&str]) -> (bool, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_oscar"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join(".oscar"))
        .env("OPENAI_API_KEY", "test")
        .env("OSCAR_MODEL", "fake")
        .current_dir(dir.join("ws"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        command.env(k, v);
    }
    let out = command.args(args).output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// A tiny HTTP server answering `routes` (path → body); records each
/// request's path and Authorization header.
fn serve(routes: BTreeMap<String, Vec<u8>>) -> (String, Seen) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen: Seen = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let head = String::from_utf8_lossy(&buf).to_string();
            let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
            let auth = head.lines().find_map(|l| {
                l.to_ascii_lowercase()
                    .starts_with("authorization:")
                    .then(|| l[14..].trim().to_string())
            });
            log.lock().unwrap().push((path.clone(), auth));
            let (status, body) = match routes.get(&path) {
                Some(body) => (200, body.clone()),
                None => (404, b"not found".to_vec()),
            };
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            );
            let _ = stream.write_all(&body);
        }
    });
    (base, seen)
}

/// A minisign signature of `data` by a throwaway key (not the release key).
fn foreign_signature(data: &[u8], comment: &str) -> String {
    let key = ed25519_dalek::SigningKey::from_bytes(&[5u8; 32]);
    let sig = key.sign(data).to_bytes();
    let mut first = b"Ed".to_vec();
    first.extend_from_slice(&[9, 9, 9, 9, 9, 9, 9, 9]);
    first.extend_from_slice(&sig);
    let mut global = sig.to_vec();
    global.extend_from_slice(comment.as_bytes());
    let global = key.sign(&global).to_bytes();
    let b64 = base64::engine::general_purpose::STANDARD;
    format!(
        "untrusted comment: signature from a test key\n{}\ntrusted comment: {comment}\n{}\n",
        b64.encode(first),
        b64.encode(global)
    )
}

/// A website whose latest.json is not even JSON, signed by a foreign key.
fn foreign_site() -> (String, Seen) {
    let manifest = b"this is not JSON {".to_vec();
    let sig = foreign_signature(&manifest, "oscar latest.json 2026-11-20T10:00:00Z");
    serve(BTreeMap::from([
        ("/latest.json".to_string(), manifest),
        ("/latest.json.minisig".to_string(), sig.into_bytes()),
    ]))
}

fn placeholder_key() -> bool {
    std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../release/oscar-release.pub"),
    )
    .unwrap()
    .contains("PLACEHOLDER")
}

fn script(path: &Path, version: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    oscar_testkit::write_executable(path, format!("#!/bin/sh\necho \"oscar {version}\"\n"));
}

#[test]
fn the_manifest_is_the_default_and_a_foreign_signature_is_refused_before_reading() {
    let dir = fresh("foreign");
    let (site, site_seen) = foreign_site();
    // A forge that must not be asked: update_url alone does not switch
    // the source.
    let (forge, forge_seen) = serve(BTreeMap::new());
    let manifest = format!("{site}/latest.json");
    let env = [
        ("OSCAR_UPDATE_MANIFEST", manifest.as_str()),
        ("OSCAR_UPDATE_URL", forge.as_str()),
        ("OSCAR_UPDATE_REPO", "o/r"),
        ("OSCAR_UPDATE_TOKEN", TOKEN),
    ];
    let (ok, out, err) = oscar(&dir, &env, &["update", "--check"]);
    assert!(!ok, "{out}{err}");
    assert!(
        err.contains("update_source is not `forge`"),
        "a note says the forge settings are not used: {err}"
    );
    if placeholder_key() {
        assert!(err.contains("no release signing key"), "{err}");
        assert!(site_seen.lock().unwrap().is_empty(), "nothing fetched");
    } else {
        assert!(err.contains("does not verify"), "{err}");
        assert!(err.contains("nothing was read from it"), "{err}");
        assert!(
            !err.contains("JSON"),
            "the manifest was never parsed: {err}"
        );
        let asked: Vec<String> = site_seen
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _)| p.clone())
            .collect();
        assert_eq!(asked, ["/latest.json", "/latest.json.minisig"]);
    }
    assert!(
        site_seen.lock().unwrap().iter().all(|(_, a)| a.is_none()),
        "no token to the manifest host"
    );
    assert!(forge_seen.lock().unwrap().is_empty(), "the forge is opt-in");
    assert!(!out.contains(TOKEN) && !err.contains(TOKEN));

    // An install is refused the same way, and the binary is untouched.
    let binary = dir.join("bin/oscar");
    script(&binary, "0.0.1");
    let binary_s = binary.display().to_string();
    let (ok, out, err) = oscar(&dir, &env, &["update", "--yes", "--binary", &binary_s]);
    assert!(!ok, "{out}{err}");
    assert!(
        err.contains("does not verify") || err.contains("no release signing key"),
        "{err}"
    );
    assert_eq!(
        std::fs::read_to_string(&binary).unwrap(),
        "#!/bin/sh\necho \"oscar 0.0.1\"\n"
    );
    assert!(!dir.join("bin/.oscar.previous").exists());
    assert!(
        !dir.join(".oscar/update-manifest.seen").exists(),
        "an unverified manifest is not remembered"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn update_settings_are_checked_and_config_toml_names_the_manifest() {
    let dir = fresh("settings");
    for (key, bad) in [
        ("update_source", "website"),
        ("update_manifest", "ftp://mirror.example/latest.json"),
        ("update_releases", "gitlab.com/arkhost/oscar-agent"),
    ] {
        let (ok, out, err) = oscar(&dir, &[], &["config", "set", key, bad]);
        assert!(!ok, "{key} = {bad} accepted: {out}{err}");
    }
    let (ok, out, err) = oscar(&dir, &[], &["config", "set", "update_source", "forge"]);
    assert!(ok, "{out}{err}");
    let (_, out, _) = oscar(&dir, &[], &["config", "get", "update_source"]);
    assert!(out.contains("forge"), "{out}");
    let (ok, out, err) = oscar(&dir, &[], &["config", "set", "update_source", "manifest"]);
    assert!(ok, "{out}{err}");

    // config.toml's update_manifest is the one asked.
    let (site, site_seen) = foreign_site();
    let manifest = format!("{site}/latest.json");
    let (ok, out, err) = oscar(&dir, &[], &["config", "set", "update_manifest", &manifest]);
    assert!(ok, "{out}{err}");
    let (ok, _, err) = oscar(&dir, &[], &["update", "--check"]);
    assert!(!ok);
    if !placeholder_key() {
        assert!(err.contains("does not verify"), "{err}");
        assert!(!site_seen.lock().unwrap().is_empty());
    }
    assert!(
        !err.contains("update_source is not"),
        "no note without forge settings: {err}"
    );

    // An unknown source is an error, not a silent default.
    let (ok, _, err) = oscar(
        &dir,
        &[("OSCAR_UPDATE_SOURCE", "website")],
        &["update", "--check"],
    );
    assert!(!ok);
    assert!(
        err.contains("update_source must be manifest or forge"),
        "{err}"
    );
    // Plain HTTP off this machine is refused before anything is fetched.
    let (ok, _, err) = oscar(
        &dir,
        &[("OSCAR_UPDATE_MANIFEST", "http://site.example/latest.json")],
        &["update", "--check"],
    );
    assert!(!ok);
    assert!(err.contains("update_manifest must use https://"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}
