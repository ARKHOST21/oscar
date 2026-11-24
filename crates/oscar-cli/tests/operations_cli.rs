//! The operations commands end to end, each in a throwaway HOME: profiles,
//! config, backup/restore, logs (files, journald through a fake
//! journalctl, the audit logs), the gateway's log file, status, dump,
//! completion, update (fake forge; the binary replaced is a copy) and the
//! setup sections. No network beyond 127.0.0.1, no real systemd, never the
//! real home or binary.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

const TOKEN: &str = "123456:AAH-not-a-real-telegram-token-xyz";
const OR_KEY: &str = "sk-or-v1-0123456789abcdefghijklmnopqrstuv";

fn fresh(tag: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("ops-{tag}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    dir
}

/// `oscar <args>` with HOME = `dir` (so ~/.oscar is `dir/.oscar`), in the
/// workspace `dir/ws`, with `env` added and `stdin` fed: (ok, stdout, stderr).
fn oscar(dir: &Path, env: &[(&str, &str)], args: &[&str], stdin: &str) -> (bool, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_oscar"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OPENAI_API_KEY", "test")
        .env("OSCAR_MODEL", "fake")
        .current_dir(dir.join("ws"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        command.env(k, v);
    }
    let mut child = command.args(args).spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// A default home with a bit of everything a real one has.
fn populated_home(dir: &Path) -> PathBuf {
    let home = dir.join(".oscar");
    for sub in [
        "auth",
        "matrix-crypto",
        "cache",
        "skills-bundled/x",
        "logs",
        "skills/mine",
        "audit",
    ] {
        std::fs::create_dir_all(home.join(sub)).unwrap();
    }
    std::fs::write(
        home.join("config.toml"),
        "# mine\nprovider = \"openrouter\"\nmodel = \"x/y\"\n",
    )
    .unwrap();
    std::fs::write(
        home.join("credentials.env"),
        format!("OPENROUTER_API_KEY={OR_KEY}\nTELEGRAM_BOT_TOKEN={TOKEN}\n"),
    )
    .unwrap();
    std::fs::set_permissions(
        home.join("credentials.env"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    std::fs::write(
        home.join("matrix.env"),
        "MATRIX_ACCESS_TOKEN=syt_secret_matrix_token\n",
    )
    .unwrap();
    std::fs::write(
        home.join("auth/openai-codex.json"),
        "{\"access_token\":\"oauth-secret\"}",
    )
    .unwrap();
    std::fs::write(home.join("matrix-crypto/store.json"), "device keys").unwrap();
    std::fs::write(home.join("cache/models.json"), "[]").unwrap();
    std::fs::write(home.join("skills-bundled/x/SKILL.md"), "bundled").unwrap();
    std::fs::write(home.join("logs/gateway.log"), "old log\n").unwrap();
    std::fs::write(
        home.join("skills/mine/SKILL.md"),
        "---\nname: mine\n---\nmine\n",
    )
    .unwrap();
    std::fs::write(home.join("MEMORY.md"), "remember this\n").unwrap();
    let db = rusqlite::Connection::open(home.join("oscar.db")).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE sessions (id TEXT); INSERT INTO sessions VALUES ('s-1');")
        .unwrap();
    drop(db);
    home
}

/// Names in a .tar.gz.
fn listing(archive: &Path) -> Vec<String> {
    let f = std::fs::File::open(archive).unwrap();
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(f));
    tar.entries()
        .unwrap()
        .map(|e| e.unwrap().path().unwrap().display().to_string())
        .collect()
}

#[test]
fn profiles_have_their_own_homes_units_and_aliases() {
    let dir = fresh("profiles");
    let (ok, out, err) = oscar(&dir, &[], &["profile", "create", "work"], "");
    assert!(ok, "{out}{err}");
    let work = dir.join(".oscar/profiles/work");
    assert!(work.is_dir());
    assert_eq!(mode(&work), 0o700);
    // -p NAME writes into the profile's home only.
    let (ok, _, err) = oscar(
        &dir,
        &[],
        &["-p", "work", "config", "set", "theme", "gruvbox"],
        "",
    );
    assert!(ok, "{err}");
    assert!(
        std::fs::read_to_string(work.join("config.toml"))
            .unwrap()
            .contains("gruvbox")
    );
    assert!(!dir.join(".oscar/config.toml").exists());
    // OSCAR_PROFILE too.
    let (ok, out, _) = oscar(
        &dir,
        &[("OSCAR_PROFILE", "work")],
        &["config", "get", "theme"],
        "",
    );
    assert!(ok);
    assert_eq!(out.trim(), "gruvbox");
    // A profile that does not exist is an error, not a new home.
    let (ok, _, err) = oscar(&dir, &[], &["-p", "nope", "status"], "");
    assert!(!ok);
    assert!(err.contains("profile `nope` does not exist"), "{err}");
    assert!(!dir.join(".oscar/profiles/nope").exists());
    // List marks the one in use.
    let (_, out, _) = oscar(&dir, &[], &["-p", "work", "profile", "list"], "");
    assert!(out.lines().any(|l| l.starts_with("* work")), "{out}");
    // Its gateway unit has its own name and home.
    let units = dir.join("units");
    let units_s = units.display().to_string();
    let (ok, out, err) = oscar(
        &dir,
        &[("OSCAR_SYSTEMD_UNIT_DIR", &units_s)],
        &["-p", "work", "gateway", "install", "--user", "--dry-run"],
        "",
    );
    assert!(ok, "{out}{err}");
    assert!(
        out.contains(&format!(
            "# {}",
            units.join("oscar-gateway-work.service").display()
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!("Environment=\"OSCAR_HOME={}\"", work.display())),
        "{out}"
    );
    assert!(out.contains("profile work"), "{out}");
    // The alias runs oscar with the profile.
    let bin = dir.join("bin");
    let bin_s = bin.display().to_string();
    let (ok, _, err) = oscar(
        &dir,
        &[],
        &["profile", "alias", "work", "--dir", &bin_s],
        "",
    );
    assert!(ok, "{err}");
    let alias = std::fs::read_to_string(bin.join("oscar-work")).unwrap();
    assert!(alias.contains("--profile 'work' \"$@\""), "{alias}");
    assert_eq!(mode(&bin.join("oscar-work")), 0o755);
    let out = Command::new(bin.join("oscar-work"))
        .args(["config", "get", "theme"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .current_dir(dir.join("ws"))
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "gruvbox");
    // Delete: never the default, never the active one, asks without --yes.
    let (ok, _, err) = oscar(&dir, &[], &["profile", "delete", "default", "--yes"], "");
    assert!(!ok && err.contains("default profile"), "{err}");
    let (ok, _, err) = oscar(
        &dir,
        &[],
        &["-p", "work", "profile", "delete", "work", "--yes"],
        "",
    );
    assert!(!ok && err.contains("in use"), "{err}");
    let (ok, _, err) = oscar(&dir, &[], &["profile", "delete", "work"], "");
    assert!(!ok && err.contains("--yes"), "{err}");
    assert!(work.exists());
    let (ok, out, err) = oscar(&dir, &[], &["profile", "delete", "work", "--yes"], "");
    assert!(ok, "{out}{err}");
    assert!(!work.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_named_profile_also_keeps_tools_out_of_the_default_home() {
    let dir = fresh("profile-guard");
    oscar(&dir, &[], &["profile", "create", "work"], "");
    // The workspace may not be inside ~/.oscar when a named profile runs.
    let inside = dir.join(".oscar/inner");
    std::fs::create_dir_all(&inside).unwrap();
    let inside_s = inside.display().to_string();
    let (ok, _, err) = oscar(
        &dir,
        &[],
        &["-p", "work", "--workspace", &inside_s, "context"],
        "",
    );
    assert!(!ok, "{err}");
    assert!(
        err.contains("profiles keep their keys") || err.contains("inside OSCAR_HOME"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn config_set_get_unset_check_and_show() {
    let dir = fresh("config");
    let home = dir.join(".oscar");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "# my notes\nprovider = \"openrouter\"  # main\n",
    )
    .unwrap();
    std::fs::write(
        home.join("credentials.env"),
        format!("OPENROUTER_API_KEY={OR_KEY}\n"),
    )
    .unwrap();
    std::fs::set_permissions(
        home.join("credentials.env"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let (ok, _, err) = oscar(&dir, &[], &["config", "set", "provider", "anthropic"], "");
    assert!(ok, "{err}");
    let (ok, _, err) = oscar(
        &dir,
        &[],
        &["config", "set", "OSCAR_THEME", "catppuccin"],
        "",
    );
    assert!(ok, "{err}");
    let text = std::fs::read_to_string(home.join("config.toml")).unwrap();
    assert_eq!(
        text,
        "# my notes\nprovider = \"anthropic\"  # main\ntheme = \"catppuccin\"\n"
    );
    assert_eq!(mode(&home.join("config.toml")), 0o644);
    // Bad values, unknown keys and secrets are refused, and nothing changes.
    for (args, expect) in [
        (
            vec!["config", "set", "approve", "always"],
            "ask, auto, never",
        ),
        (vec!["config", "set", "modle", "x"], "did you mean `model`"),
        (vec!["config", "set", "api_key", OR_KEY], "credentials.env"),
        (vec!["config", "set", "model", OR_KEY], "secret"),
    ] {
        let (ok, out, err) = oscar(&dir, &[], &args, "");
        assert!(!ok, "{args:?}");
        assert!(err.contains(expect), "{args:?}: {err}");
        assert!(
            !out.contains(OR_KEY) && !err.contains(OR_KEY),
            "the key was echoed"
        );
    }
    assert_eq!(
        std::fs::read_to_string(home.join("config.toml")).unwrap(),
        text
    );
    // An UPPER_SNAKE secret goes to credentials.env (0600), never to
    // config.toml, and its value is never echoed.
    let (ok, out, err) = oscar(
        &dir,
        &[],
        &["config", "set", "OPENROUTER_API_KEY", OR_KEY],
        "",
    );
    assert!(ok, "{err}");
    assert!(out.contains("credentials.env"), "{out}");
    assert!(
        !out.contains(OR_KEY) && !err.contains(OR_KEY),
        "the key was echoed"
    );
    assert_eq!(mode(&home.join("credentials.env")), 0o600);
    assert!(
        std::fs::read_to_string(home.join("credentials.env"))
            .unwrap()
            .contains(&format!("OPENROUTER_API_KEY={OR_KEY}"))
    );
    assert_eq!(
        std::fs::read_to_string(home.join("config.toml")).unwrap(),
        text
    );
    // get / unset.
    let (ok, out, _) = oscar(&dir, &[], &["config", "get", "theme"], "");
    assert!(ok && out.trim() == "catppuccin");
    let (ok, _, _) = oscar(&dir, &[], &["config", "get", "update_channel"], "");
    assert!(!ok, "an unset key exits 1");
    oscar(&dir, &[], &["config", "unset", "theme"], "");
    assert!(
        !std::fs::read_to_string(home.join("config.toml"))
            .unwrap()
            .contains("theme")
    );
    // show masks; path prints the file.
    let (ok, out, _) = oscar(&dir, &[], &["config", "show"], "");
    assert!(ok);
    assert!(out.contains("OPENROUTER_API_KEY = ********"), "{out}");
    assert!(!out.contains(OR_KEY), "{out}");
    let (_, out, _) = oscar(&dir, &[], &["config", "path"], "");
    assert_eq!(out.trim(), home.join("config.toml").display().to_string());
    // check: line numbers, and it works when config.toml is broken.
    std::fs::write(
        home.join("config.toml"),
        "provider = \"openrouter\"\nmodle = \"x\"\nsandbox = \"moon\"\n",
    )
    .unwrap();
    std::fs::set_permissions(
        home.join("credentials.env"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let (ok, out, _) = oscar(&dir, &[], &["config", "check"], "");
    assert!(!ok);
    assert!(out.contains("config.toml:2: unknown key `modle`"), "{out}");
    assert!(out.contains("config.toml:3: sandbox"), "{out}");
    assert!(out.contains("chmod 600"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn backup_leaves_out_caches_and_secrets_unless_asked_and_restore_swaps_safely() {
    let dir = fresh("backup");
    let home = populated_home(&dir);
    let plain = dir.join("plain.tar.gz");
    let plain_s = plain.display().to_string();
    let (ok, out, err) = oscar(&dir, &[], &["backup", "--out", &plain_s], "");
    assert!(ok, "{out}{err}");
    assert_eq!(mode(&plain), 0o600);
    assert!(!out.contains(OR_KEY) && !out.contains(TOKEN));
    let names = listing(&plain);
    assert_eq!(names[0], "OSCAR-BACKUP.json");
    for kept in [
        "home/config.toml",
        "home/MEMORY.md",
        "home/skills/mine/SKILL.md",
        "home/oscar.db",
    ] {
        assert!(names.iter().any(|n| n == kept), "{kept} missing: {names:?}");
    }
    for left in [
        "credentials.env",
        "matrix.env",
        "auth/",
        "matrix-crypto",
        "cache/",
        "skills-bundled",
        "logs/",
        "oscar.db-wal",
    ] {
        assert!(
            !names.iter().any(|n| n.contains(left)),
            "{left} included: {names:?}"
        );
    }
    // A backup written into the home itself is refused.
    let inside = home.join("b.tar.gz").display().to_string();
    let (ok, _, err) = oscar(&dir, &[], &["backup", "--out", &inside], "");
    assert!(!ok && err.contains("outside"), "{err}");

    let full = dir.join("full.tar.gz");
    let full_s = full.display().to_string();
    let (ok, out, _) = oscar(
        &dir,
        &[],
        &["backup", "--out", &full_s, "--include-secrets"],
        "",
    );
    assert!(ok);
    assert!(out.contains("CONTAINS SECRETS"), "{out}");
    let names = listing(&full);
    for secret in [
        "home/credentials.env",
        "home/matrix.env",
        "home/auth/openai-codex.json",
        "home/matrix-crypto/store.json",
    ] {
        assert!(names.iter().any(|n| n == secret), "{secret} missing");
    }

    // Restore: refuses to overwrite, a dry run writes nothing, --force moves
    // the old home aside.
    std::fs::write(home.join("MEMORY.md"), "changed since\n").unwrap();
    let (ok, _, err) = oscar(&dir, &[], &["restore", &full_s], "");
    assert!(!ok && err.contains("--force"), "{err}");
    let (ok, out, _) = oscar(&dir, &[], &["restore", &full_s, "--dry-run"], "");
    assert!(ok && out.contains("dry run"), "{out}");
    assert_eq!(
        std::fs::read_to_string(home.join("MEMORY.md")).unwrap(),
        "changed since\n"
    );
    let (ok, out, err) = oscar(&dir, &[], &["restore", &full_s, "--force"], "");
    assert!(ok, "{out}{err}");
    assert!(out.contains("restart"), "{out}");
    assert_eq!(
        std::fs::read_to_string(home.join("MEMORY.md")).unwrap(),
        "remember this\n"
    );
    assert_eq!(mode(&home.join("credentials.env")), 0o600);
    assert_eq!(mode(&home.join("auth")), 0o700);
    assert_eq!(mode(&home), 0o700);
    let aside: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".oscar.before-restore-")
        })
        .collect();
    assert_eq!(aside.len(), 1, "the old home was moved aside, not deleted");
    let db = rusqlite::Connection::open(home.join("oscar.db")).unwrap();
    let n: i64 = db
        .query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1, "the database snapshot holds the data");

    // Into a new profile.
    let (ok, out, err) = oscar(
        &dir,
        &[],
        &["profile", "import", &plain_s, "--name", "copy"],
        "",
    );
    assert!(ok, "{out}{err}");
    assert!(dir.join(".oscar/profiles/copy/config.toml").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A tar.gz with one hand-made entry (`name` written raw into the header,
/// so `..` and absolute names get through).
fn crafted(path: &Path, name: &str, kind: tar::EntryType, link: Option<&str>) {
    let gz = flate2::write::GzEncoder::new(
        std::fs::File::create(path).unwrap(),
        flate2::Compression::fast(),
    );
    let mut tar = tar::Builder::new(gz);
    let manifest = br#"{"format": 1, "oscar_version": "0.0.1", "files": 1}"#;
    let mut h = tar::Header::new_gnu();
    h.set_size(manifest.len() as u64);
    h.set_mode(0o600);
    h.set_path("OSCAR-BACKUP.json").unwrap();
    h.set_cksum();
    tar.append(&h, &manifest[..]).unwrap();
    let mut h = tar::Header::new_old();
    h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
    if let Some(link) = link {
        h.as_old_mut().linkname[..link.len()].copy_from_slice(link.as_bytes());
    }
    h.set_entry_type(kind);
    h.set_mode(0o644);
    let body = b"owned";
    h.set_size(if kind == tar::EntryType::Regular {
        body.len() as u64
    } else {
        0
    });
    h.set_cksum();
    if kind == tar::EntryType::Regular {
        tar.append(&h, &body[..]).unwrap();
    } else {
        tar.append(&h, std::io::empty()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap();
}

#[test]
fn restore_refuses_archives_that_reach_outside_the_home() {
    let dir = fresh("evil");
    for (tag, name, kind, link) in [
        ("dotdot", "home/../evil.txt", tar::EntryType::Regular, None),
        ("absolute", "/tmp/evil.txt", tar::EntryType::Regular, None),
        (
            "symlink",
            "home/link",
            tar::EntryType::Symlink,
            Some("/etc"),
        ),
        (
            "uplink",
            "home/up",
            tar::EntryType::Symlink,
            Some("../../x"),
        ),
        (
            "hardlink",
            "home/hard",
            tar::EntryType::Link,
            Some("/etc/passwd"),
        ),
        ("device", "home/dev", tar::EntryType::Char, None),
    ] {
        let archive = dir.join(format!("{tag}.tar.gz"));
        crafted(&archive, name, kind, link);
        let s = archive.display().to_string();
        let (ok, out, err) = oscar(&dir, &[], &["restore", &s], "");
        assert!(!ok, "{tag}: restored:\n{out}");
        assert!(err.contains("refusing to restore"), "{tag}: {err}");
        assert!(!dir.join(".oscar").exists(), "{tag}: something was written");
        assert!(!dir.join("evil.txt").exists());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn logs_files_audit_and_journald_are_masked_and_filtered() {
    let dir = fresh("logs");
    let home = dir.join(".oscar");
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::fs::create_dir_all(home.join("audit")).unwrap();
    std::fs::write(
        home.join("credentials.env"),
        format!("TELEGRAM_BOT_TOKEN={TOKEN}\n"),
    )
    .unwrap();
    let now = chrono::Utc::now();
    let old = (now - chrono::Duration::hours(5)).to_rfc3339();
    let recent = (now - chrono::Duration::minutes(2)).to_rfc3339();
    std::fs::write(
        home.join("logs/gateway.log"),
        format!(
            "{old} matrix: started\n{recent} telegram: stopped: bad token {TOKEN}\n{recent} matrix: ok\n"
        ),
    )
    .unwrap();
    std::fs::write(
        home.join("logs/gateway.log.1"),
        format!("{old} the oldest line\n"),
    )
    .unwrap();
    let (ok, out, _) = oscar(&dir, &[], &["logs", "gateway", "-n", "10"], "");
    assert!(ok);
    assert!(out.starts_with(&format!("{old} the oldest line")), "{out}");
    assert!(!out.contains(TOKEN), "{out}");
    let (_, out, _) = oscar(&dir, &[], &["logs", "-n", "1"], "");
    assert_eq!(out.lines().count(), 1);
    assert!(out.contains("matrix: ok"));
    let (_, out, _) = oscar(
        &dir,
        &[],
        &["logs", "--since", "1h", "--grep", "TELEGRAM"],
        "",
    );
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(out.contains("stopped"));
    let (ok, _, err) = oscar(&dir, &[], &["logs", "--since", "soon"], "");
    assert!(!ok && err.contains("duration"));

    std::fs::write(
        home.join("audit/commands.jsonl"),
        "{\"ts\":\"2026-01-01T00:00:02Z\",\"event\":\"host_command\",\"cwd\":\"/w\",\"command\":\"curl -H 'Authorization: Bearer abcdefghijklmnop'\",\"status\":0,\"ms\":5}\n",
    )
    .unwrap();
    std::fs::write(
        home.join("audit/approvals.jsonl"),
        "{\"ts\":\"2026-01-01T00:00:01Z\",\"event\":\"auto_approved\",\"session\":\"s\",\"tool\":\"bash\",\"detail\":\"rm x\",\"depth\":0}\n",
    )
    .unwrap();
    let (ok, out, _) = oscar(&dir, &[], &["logs", "audit"], "");
    assert!(ok);
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].contains("approved  bash"), "{out}");
    assert!(lines[1].contains("command   exit 0"), "{out}");
    assert!(!out.contains("abcdefghijklmnop"), "{out}");

    // With the service installed, the gateway's log comes from journald.
    let units = dir.join("units");
    std::fs::create_dir_all(&units).unwrap();
    std::fs::write(units.join("oscar-gateway.service"), "[Unit]\n").unwrap();
    let journalctl = dir.join("journalctl");
    oscar_testkit::write_executable(
        &journalctl,
        format!(
            "#!/bin/sh\necho \"$@\" > '{}'\necho '2026-01-01T00:00:00+0000 host oscar[1]: telegram: token {TOKEN}'\necho '2026-01-01T00:00:01+0000 host oscar[1]: matrix: ok'\n",
            dir.join("journal-args").display()
        ),
    );
    let units_s = units.display().to_string();
    let journal_s = journalctl.display().to_string();
    let env = [
        ("OSCAR_SYSTEMD_UNIT_DIR", units_s.as_str()),
        ("OSCAR_JOURNALCTL", journal_s.as_str()),
    ];
    let (ok, out, err) = oscar(&dir, &env, &["logs", "gateway", "-n", "5"], "");
    assert!(ok, "{err}");
    assert!(out.contains("matrix: ok"), "{out}");
    assert!(!out.contains(TOKEN), "{out}");
    let args = std::fs::read_to_string(dir.join("journal-args")).unwrap();
    assert!(args.contains("-u oscar-gateway.service"), "{args}");
    assert!(args.contains("--lines=5"), "{args}");
    // --file reads the file even then.
    let (_, out, _) = oscar(&dir, &env, &["logs", "gateway", "--file", "-n", "1"], "");
    assert!(
        out.contains("matrix: ok") && !out.contains("host oscar"),
        "{out}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_gateway_copies_its_stderr_into_a_masked_log_file() {
    let dir = fresh("gwlog");
    let home = dir.join(".oscar");
    std::fs::create_dir_all(&home).unwrap();
    // A Telegram platform whose API is a closed port: it fails and retries.
    let mut child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .args(["gateway", "serve"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OPENAI_API_KEY", "test")
        .env("OSCAR_MODEL", "fake")
        .env("TELEGRAM_BOT_TOKEN", TOKEN)
        .env("TELEGRAM_ALLOWED_USERS", "42")
        .env("TELEGRAM_API_URL", "http://127.0.0.1:9")
        .current_dir(dir.join("ws"))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let log = home.join("logs/gateway.log");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !std::fs::read_to_string(&log).is_ok_and(|t| t.contains("telegram: stopped")) {
        assert!(std::time::Instant::now() < deadline, "no gateway.log");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let _ = child.kill();
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    // stderr still gets everything.
    assert!(
        stderr.contains("oscar gateway: serving telegram"),
        "{stderr}"
    );
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.contains("oscar gateway: serving telegram"), "{text}");
    assert!(!text.contains(TOKEN), "the token reached the log: {text}");
    assert_eq!(mode(&log), 0o600);
    let errors = std::fs::read_to_string(home.join("logs/errors.log")).unwrap();
    assert!(errors.contains("telegram: stopped"), "{errors}");
    assert!(!errors.contains("serving telegram"), "{errors}");

    // A gateway that cannot start still shows why on stderr, and logs it.
    // (Without a chat platform it would run the scheduled jobs only, so
    // here there is no model to use.)
    let (ok, _, err) = oscar(&dir, &[("OPENAI_API_KEY", "")], &["gateway", "serve"], "");
    assert!(!ok);
    assert!(err.contains("no provider configured"), "{err}");
    let errors = std::fs::read_to_string(home.join("logs/errors.log")).unwrap();
    assert!(errors.contains("no provider configured"), "{errors}");
    assert!(
        errors.contains("no chat platform is configured"),
        "{errors}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn status_dump_and_completion() {
    let dir = fresh("status");
    populated_home(&dir);
    let (ok, out, err) = oscar(&dir, &[], &["status"], "");
    assert!(ok, "{err}");
    for want in [
        "profile    default",
        "model      openrouter / fake",
        "gateway    not running",
        "platforms  telegram",
        "sessions   1",
    ] {
        assert!(out.contains(want), "no `{want}` in:\n{out}");
    }
    let (ok, out, err) = oscar(&dir, &[], &["dump", "--lines", "5"], "");
    assert!(ok, "{err}");
    for section in [
        "## version",
        "## config",
        "## doctor",
        "## gateway",
        "logs/gateway.log",
    ] {
        assert!(out.contains(section), "no {section}");
    }
    for secret in [OR_KEY, TOKEN, "syt_secret_matrix_token", "oauth-secret"] {
        assert!(!out.contains(secret), "{secret} in the dump");
    }
    let report = dir.join("report.txt");
    let report_s = report.display().to_string();
    let (ok, _, _) = oscar(&dir, &[], &["dump", "--out", &report_s], "");
    assert!(ok);
    assert_eq!(mode(&report), 0o600);

    for (shell, marker) in [
        ("bash", "_oscar()"),
        ("zsh", "#compdef oscar"),
        ("fish", "complete -c oscar"),
        ("powershell", "Register-ArgumentCompleter"),
        ("elvish", "edit:completion"),
    ] {
        let (ok, out, err) = oscar(&dir, &[], &["completion", shell], "");
        assert!(ok, "{shell}: {err}");
        assert!(out.contains(marker), "{shell}: no {marker}");
        assert!(out.contains("profile"), "{shell}: subcommands missing");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The first run makes Oscar's home private (it holds keys, sessions,
/// memory and copies of workspace files); a home that exists is left as
/// it is, and a profile that does not exist is still refused, not made.
#[test]
fn the_first_run_makes_a_private_home() {
    let dir = fresh("private-home");
    let home = dir.join(".oscar");
    assert!(!home.exists());
    let (ok, out, err) = oscar(&dir, &[], &["doctor"], "");
    assert!(ok, "{out}\n{err}");
    assert_eq!(mode(&home), 0o700, "{out}");
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o750)).unwrap();
    let (ok, _, err) = oscar(&dir, &[], &["doctor"], "");
    assert!(ok, "{err}");
    assert_eq!(mode(&home), 0o750, "an existing home was changed");
    let (ok, _, err) = oscar(&dir, &[], &["-p", "ghost", "doctor"], "");
    assert!(
        !ok && err.contains("profile `ghost` does not exist"),
        "{err}"
    );
    assert!(!home.join("profiles/ghost").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

type Seen = Arc<Mutex<Vec<String>>>;

/// A tiny HTTP server answering `routes` (path → (status, body)).
fn serve(routes: impl FnOnce(&str) -> BTreeMap<String, (u16, String)>) -> (String, Seen) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let routes = routes(&base);
    let seen: Seen = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let head = String::from_utf8_lossy(&buf).to_string();
            let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
            log.lock().unwrap().push(head.clone());
            let (status, body) = routes
                .get(&path)
                .cloned()
                .unwrap_or((404, "{}".to_string()));
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        }
    });
    (base, seen)
}

/// A copy of the test binary to replace (never the real one).
fn binary_copy(dir: &Path) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let copy = bin.join("oscar");
    oscar_testkit::write_executable(&copy, "#!/bin/sh\necho \"oscar 0.0.1\"\n");
    copy
}

#[test]
fn update_checks_refuses_without_a_key_and_rolls_back() {
    let dir = fresh("update");
    let (forge, seen) = serve(|base| {
        let releases = format!(
            "[{{\"tag_name\": \"v99.1.0\", \"prerelease\": false, \"draft\": false, \"html_url\": \"{base}/r\",
               \"assets\": [{{\"name\": \"SHA256SUMS\", \"browser_download_url\": \"{base}/dl/SHA256SUMS\"}}]}},
              {{\"tag_name\": \"v99.2.0-beta.1\", \"prerelease\": true, \"draft\": false, \"assets\": []}}]"
        );
        BTreeMap::from([(
            "/api/v1/repos/o/r/releases?limit=50".to_string(),
            (200, releases),
        )])
    });
    let env = [
        // The forge route is opt-in (the default is the signed manifest).
        ("OSCAR_UPDATE_SOURCE", "forge"),
        ("OSCAR_UPDATE_URL", forge.as_str()),
        ("OSCAR_UPDATE_REPO", "o/r"),
        ("OSCAR_UPDATE_TOKEN", "private-forge-token"),
    ];
    let copy = binary_copy(&dir);
    let copy_s = copy.display().to_string();
    let (ok, out, err) = oscar(&dir, &env, &["update", "--check"], "");
    assert!(ok, "{out}{err}");
    assert!(out.contains("oscar 99.1.0 is available"), "{out}");
    let (_, out, _) = oscar(&dir, &env, &["update", "--check", "--channel", "beta"], "");
    assert!(out.contains("99.2.0-beta.1"), "{out}");
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|h| h.contains("token private-forge-token")),
        "the token goes to the forge"
    );
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|h| h.contains("Oscar-Agent/")),
        "user agent"
    );
    // Without a terminal an update must be confirmed; with the placeholder
    // key it is refused either way, and the binary is untouched.
    let (ok, _, err) = oscar(&dir, &env, &["update", "--binary", &copy_s], "");
    assert!(!ok, "{err}");
    let (ok, _, err) = oscar(&dir, &env, &["update", "--yes", "--binary", &copy_s], "");
    let key = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../release/oscar-release.pub"),
    )
    .unwrap();
    if key.contains("PLACEHOLDER") {
        assert!(!ok && err.contains("no release signing key"), "{err}");
    } else {
        assert!(
            !ok,
            "a fake release without a signature must not install: {err}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(&copy).unwrap(),
        "#!/bin/sh\necho \"oscar 0.0.1\"\n"
    );
    assert!(!err.contains("private-forge-token"));

    // Rollback swaps with .oscar.previous, and restarts the service on
    // --restart (a fake systemctl).
    let (ok, _, err) = oscar(
        &dir,
        &[],
        &["update", "--rollback", "--yes", "--binary", &copy_s],
        "",
    );
    assert!(!ok && err.contains("no previous binary"), "{err}");
    let previous = dir.join("bin/.oscar.previous");
    oscar_testkit::write_executable(&previous, "#!/bin/sh\necho \"oscar 0.0.0\"\n");
    let units = dir.join("units");
    std::fs::create_dir_all(&units).unwrap();
    std::fs::write(units.join("oscar-gateway.service"), "[Unit]\n").unwrap();
    let systemctl = dir.join("systemctl");
    oscar_testkit::write_executable(
        &systemctl,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\n",
            dir.join("systemctl.log").display()
        ),
    );
    let units_s = units.display().to_string();
    let systemctl_s = systemctl.display().to_string();
    let env = [
        ("OSCAR_SYSTEMD_UNIT_DIR", units_s.as_str()),
        ("OSCAR_SYSTEMCTL", systemctl_s.as_str()),
    ];
    let (ok, out, err) = oscar(
        &dir,
        &env,
        &[
            "update",
            "--rollback",
            "--yes",
            "--restart",
            "--binary",
            &copy_s,
        ],
        "",
    );
    assert!(ok, "{out}{err}");
    assert!(out.contains("rolled back to oscar 0.0.0"), "{out}");
    assert!(std::fs::read_to_string(&copy).unwrap().contains("0.0.0"));
    assert!(
        std::fs::read_to_string(&previous)
            .unwrap()
            .contains("0.0.1")
    );
    let calls = std::fs::read_to_string(dir.join("systemctl.log")).unwrap();
    assert!(calls.contains("restart oscar-gateway.service"), "{calls}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn setup_sections_take_flags_and_secrets_from_stdin_never_argv() {
    let dir = fresh("setup");
    let home = dir.join(".oscar");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "# keep me\nprovider = \"openrouter\"\nmodel = \"x/y\"\n",
    )
    .unwrap();
    let (telegram, _) = serve(|_| {
        BTreeMap::from([(
            format!("/bot{TOKEN}/getMe"),
            (
                200,
                "{\"ok\": true, \"result\": {\"id\": 7, \"is_bot\": true, \"first_name\": \"Oscar\", \"username\": \"oscar_test_bot\"}}"
                    .to_string(),
            ),
        )])
    });
    let (ok, out, err) = oscar(
        &dir,
        &[("TELEGRAM_API_URL", telegram.as_str())],
        &[
            "setup",
            "gateways",
            "--telegram-allowed",
            "42,@me",
            "--secrets-stdin",
        ],
        &format!("TELEGRAM_BOT_TOKEN={TOKEN}\n"),
    );
    assert!(ok, "{out}{err}");
    assert!(err.contains("telegram: ok, bot @oscar_test_bot"), "{err}");
    assert!(
        !out.contains(TOKEN) && !err.contains(TOKEN),
        "the token was printed"
    );
    let creds = std::fs::read_to_string(home.join("credentials.env")).unwrap();
    assert!(creds.contains(&format!("TELEGRAM_BOT_TOKEN={TOKEN}")));
    assert_eq!(mode(&home.join("credentials.env")), 0o600);
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(
        config.starts_with("# keep me\nprovider = \"openrouter\"\n"),
        "{config}"
    );
    assert!(
        config.contains("telegram_allowed_users = \"42,@me\""),
        "{config}"
    );

    // Other sections; a bad value or an unknown secret name changes nothing.
    let (ok, _, err) = oscar(
        &dir,
        &[],
        &["setup", "web", "--web-backend", "tavily", "--secrets-stdin"],
        "TAVILY_API_KEY=tvly-test-key-0123456789\n",
    );
    assert!(ok, "{err}");
    let (ok, _, err) = oscar(
        &dir,
        &[],
        &["setup", "voice", "--tts-backend", "banana"],
        "",
    );
    assert!(!ok && err.contains("tts_backend"), "{err}");
    let (ok, _, err) = oscar(
        &dir,
        &[],
        &["setup", "memory", "--secrets-stdin"],
        "NOT_A_SETTING=1\n",
    );
    assert!(!ok && err.contains("NOT_A_SETTING"), "{err}");
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(config.contains("web_backend = \"tavily\""));
    assert!(!config.contains("banana"));
    assert!(
        std::fs::read_to_string(home.join("credentials.env"))
            .unwrap()
            .contains("TAVILY_API_KEY=")
    );
    // A failed platform check is reported (and fails a scripted run).
    let (ok, _, err) = oscar(
        &dir,
        &[("TELEGRAM_API_URL", "http://127.0.0.1:9")],
        &["setup", "gateways", "--telegram-allowed", "43"],
        "",
    );
    assert!(!ok && err.contains("check failed"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Settings in other `*.env` files of the home (e.g. `matrix.env`) count:
/// `oscar status` sees a Matrix set up only there, and never shows the token.
/// Scheduled jobs and board cards are counted from their own tables.
#[test]
fn status_reads_the_homes_env_files_and_counts_jobs() {
    let dir = fresh("status-env");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("matrix.env"),
        "MATRIX_HOMESERVER=https://matrix.example.org\nMATRIX_ACCESS_TOKEN=syt_SECRETVALUE123\n",
    )
    .unwrap();
    let (ok, out, err) = oscar(
        &dir,
        &[("OSCAR_HOME", home.to_str().unwrap())],
        &["status"],
        "",
    );
    assert!(ok, "{out}\n{err}");
    let platforms = out
        .lines()
        .find(|l| l.starts_with("platforms"))
        .unwrap_or_default();
    assert!(platforms.contains("matrix"), "{out}");
    assert!(!out.contains("SECRETVALUE") && !err.contains("SECRETVALUE"));
    let jobs: Vec<&str> = out.lines().filter(|l| l.starts_with("jobs")).collect();
    assert!(jobs.len() <= 1, "one jobs line at most: {out}");
}

/// Every sandbox and approval mode Oscar has can be set with `oscar config`.
#[test]
fn config_set_accepts_every_sandbox_and_approval_mode() {
    let dir = fresh("config-modes");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let env = [("OSCAR_HOME", home.to_str().unwrap())];
    for (key, value) in [
        ("sandbox", "docker"),
        ("sandbox", "ssh"),
        ("sandbox", "workspace"),
        ("approve", "smart"),
    ] {
        let (ok, out, err) = oscar(&dir, &env, &["config", "set", key, value], "");
        assert!(ok, "{key}={value}: {out}\n{err}");
    }
    let (ok, _, _) = oscar(&dir, &env, &["config", "set", "sandbox", "moon"], "");
    assert!(!ok, "an unknown sandbox is refused");
}
