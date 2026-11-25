//! `oscar gateway install | uninstall | status | start | stop | restart`
//! without touching this machine's systemd: `--dry-run`, or a temporary unit
//! directory (`OSCAR_SYSTEMD_UNIT_DIR`) and a fake `systemctl`
//! (`OSCAR_SYSTEMCTL`) that only writes down how it was called.

mod chat_support;

use chat_support::{fresh_dir, run};
use std::path::{Path, PathBuf};

const SECRET: &str = "syt_not_a_real_token_but_secret";

/// Oscar's home with the secret files a real one has.
fn home_with_secrets(dir: &Path) -> PathBuf {
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("matrix.env"),
        format!("MATRIX_HOMESERVER=https://matrix.example.org\nMATRIX_ACCESS_TOKEN={SECRET}\n"),
    )
    .unwrap();
    std::fs::write(
        home.join("credentials.env"),
        format!("TELEGRAM_BOT_TOKEN=1:{SECRET}\n"),
    )
    .unwrap();
    home
}

/// A `systemctl` that appends its arguments to `calls.log` and says a
/// service is inactive (3) when asked for its status.
fn fake_systemctl(dir: &Path) -> (PathBuf, PathBuf) {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.join("calls.log");
    let script = bin.join("systemctl");
    oscar_testkit::write_executable(
        &script,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$*\" in *status*) exit 3;; esac\nexit 0\n",
            log.display()
        ),
    );
    (script, log)
}

#[test]
fn a_dry_run_prints_a_unit_that_names_the_secret_files() {
    let dir = fresh_dir("svc-dry");
    let home = home_with_secrets(&dir);
    let units = dir.join("units");
    let env = [(
        "OSCAR_SYSTEMD_UNIT_DIR",
        units.to_string_lossy().to_string(),
    )];
    let (ok, out, err) = run(&dir, &env, &["gateway", "install", "--user", "--dry-run"]);
    assert!(ok, "{out}\n{err}");
    let ws = dir.join("ws").canonicalize().unwrap();
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_oscar"))
        .canonicalize()
        .unwrap();
    for line in [
        format!("ExecStart=\"{}\" gateway serve", exe.display()),
        format!("WorkingDirectory={}", ws.display()),
        format!("Environment=\"OSCAR_HOME={}\"", home.display()),
        format!("Environment=\"OSCAR_WORKSPACE={}\"", ws.display()),
        format!("EnvironmentFile=-{}", home.join("matrix.env").display()),
        "Restart=on-failure".to_string(),
        "WantedBy=default.target".to_string(),
    ] {
        assert!(out.lines().any(|l| l == line), "no `{line}` in:\n{out}");
    }
    assert!(
        !out.contains("credentials.env"),
        "Oscar reads credentials.env itself; the unit must not load it:\n{out}"
    );
    assert!(
        !out.contains(SECRET) && !err.contains(SECRET),
        "a secret leaked"
    );
    assert!(
        err.contains("would run: systemctl --user daemon-reload"),
        "{err}"
    );
    assert!(err.contains("would run: systemctl --user enable oscar-gateway.service"));
    assert!(!units.exists(), "a dry run writes nothing");
}

#[test]
fn install_control_and_uninstall_go_through_systemctl() {
    let dir = fresh_dir("svc-real");
    home_with_secrets(&dir);
    let units = dir.join("units");
    let (systemctl, log) = fake_systemctl(&dir);
    let extra = dir.join("extra.env");
    std::fs::write(&extra, "OSCAR_MODEL=fake\n").unwrap();
    let env = [
        (
            "OSCAR_SYSTEMD_UNIT_DIR",
            units.to_string_lossy().to_string(),
        ),
        ("OSCAR_SYSTEMCTL", systemctl.to_string_lossy().to_string()),
    ];
    let extra_arg = extra.to_string_lossy().to_string();
    let (ok, out, err) = run(
        &dir,
        &env,
        &[
            "gateway",
            "install",
            "--user",
            "--start",
            "--env-file",
            &extra_arg,
        ],
    );
    assert!(ok, "{out}\n{err}");
    let unit = std::fs::read_to_string(units.join("oscar-gateway.service")).unwrap();
    assert!(unit.contains(&format!(
        "EnvironmentFile=-{}",
        extra.canonicalize().unwrap().display()
    )));
    assert!(!unit.contains(SECRET), "a secret leaked into the unit");
    assert!(
        err.contains("journalctl --user -u oscar-gateway.service"),
        "{err}"
    );
    let calls = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        vec![
            "--user daemon-reload",
            "--user enable oscar-gateway.service",
            "--user restart oscar-gateway.service",
        ]
    );

    for verb in ["start", "stop", "restart"] {
        let (ok, out, err) = run(&dir, &env, &["gateway", verb, "--user"]);
        assert!(ok, "{verb}: {out}\n{err}");
    }
    // `status` passes systemctl's answer on (3: inactive).
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .envs(env.iter().map(|(k, v)| (k, v)))
        .args(["gateway", "status", "--user"])
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(3));

    let (ok, out, err) = run(&dir, &env, &["gateway", "uninstall", "--user"]);
    assert!(ok, "{out}\n{err}");
    assert!(!units.join("oscar-gateway.service").exists());
    let calls = std::fs::read_to_string(&log).unwrap();
    let tail: Vec<&str> = calls.lines().skip(3).collect();
    assert_eq!(
        tail,
        vec![
            "--user start oscar-gateway.service",
            "--user stop oscar-gateway.service",
            "--user restart oscar-gateway.service",
            "--user status oscar-gateway.service --no-pager",
            "--user disable --now oscar-gateway.service",
            "--user daemon-reload",
        ]
    );
}

/// Without a chat platform the gateway runs the scheduled jobs only: it is
/// installed (and started with `--start`) with a note on how to chat with
/// it; plain `install` enables it without starting it.
#[test]
fn without_a_chat_platform_install_says_the_gateway_runs_jobs_only() {
    let dir = fresh_dir("svc-noplatform");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    let units = dir.join("units");
    let (systemctl, log) = fake_systemctl(&dir);
    let env = [
        (
            "OSCAR_SYSTEMD_UNIT_DIR",
            units.to_string_lossy().to_string(),
        ),
        ("OSCAR_SYSTEMCTL", systemctl.to_string_lossy().to_string()),
    ];
    let (ok, out, err) = run(&dir, &env, &["gateway", "install", "--user"]);
    assert!(ok, "{out}\n{err}");
    assert!(units.join("oscar-gateway.service").exists());
    assert!(err.contains("enabled; start it now"), "{err}");
    assert!(err.contains("runs scheduled jobs only"), "{err}");
    assert!(err.contains("oscar setup gateways"), "{err}");
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        !calls.contains("restart") && !calls.contains("start "),
        "{calls}"
    );

    let (ok, out, err) = run(&dir, &env, &["gateway", "install", "--user", "--start"]);
    assert!(ok, "{out}\n{err}");
    assert!(err.contains("enabled and started"), "{err}");
    assert!(err.contains("runs scheduled jobs only"), "{err}");

    // With a platform, --start starts it as before.
    std::fs::write(
        dir.join("home/credentials.env"),
        format!("TELEGRAM_BOT_TOKEN=1:{SECRET}\n"),
    )
    .unwrap();
    let (ok, out, err) = run(&dir, &env, &["gateway", "install", "--user", "--start"]);
    assert!(ok, "{out}\n{err}");
    assert!(err.contains("enabled and started"), "{err}");
    assert!(!err.contains("runs scheduled jobs only"), "{err}");
    assert!(!err.contains(SECRET), "a secret leaked");
}

#[test]
fn a_unit_directory_without_a_systemctl_runs_nothing() {
    let dir = fresh_dir("svc-norun");
    home_with_secrets(&dir);
    let units = dir.join("units");
    let env = [(
        "OSCAR_SYSTEMD_UNIT_DIR",
        units.to_string_lossy().to_string(),
    )];
    // As --system, so a real run would need root and the machine's systemd.
    let (ok, out, err) = run(&dir, &env, &["gateway", "install", "--system"]);
    assert!(ok, "{out}\n{err}");
    let unit = std::fs::read_to_string(units.join("oscar-gateway.service")).unwrap();
    assert!(unit.contains("WantedBy=multi-user.target"));
    assert!(err.contains("would run: systemctl daemon-reload"), "{err}");
    assert!(err.contains("would run: systemctl enable oscar-gateway.service"));
    let (ok, _, err) = run(&dir, &env, &["gateway", "install", "--user", "--system"]);
    assert!(!ok && err.contains("cannot be used with"), "{err}");
}

/// `oscar gateway restart` from one of Oscar's own tool shells (a turn of
/// the gateway asking to restart it) does not wait: waiting would wait for
/// that very turn until the drain cuts it off. From a person's terminal it
/// waits as before.
#[test]
fn a_restart_asked_from_a_turn_does_not_wait_for_it() {
    let dir = fresh_dir("svc-self-restart");
    home_with_secrets(&dir);
    let units = dir.join("units");
    let (systemctl, log) = fake_systemctl(&dir);
    let base = [
        (
            "OSCAR_SYSTEMD_UNIT_DIR",
            units.to_string_lossy().to_string(),
        ),
        ("OSCAR_SYSTEMCTL", systemctl.to_string_lossy().to_string()),
    ];
    let mut from_turn = base.to_vec();
    from_turn.push(("OSCAR_TOOL_SHELL", "1".to_string()));
    let (ok, out, err) = run(&dir, &from_turn, &["gateway", "restart", "--user"]);
    assert!(ok, "{out}\n{err}");
    assert!(out.contains("restarts once its running turns end"), "{out}");
    let (ok, out, err) = run(&dir, &base, &["gateway", "restart", "--user"]);
    assert!(ok, "{out}\n{err}");
    let calls = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = calls.lines().collect();
    assert!(
        lines[0].contains("restart") && lines[0].contains("--no-block"),
        "{calls}"
    );
    assert!(
        lines[1].contains("restart") && !lines[1].contains("--no-block"),
        "{calls}"
    );
}
