//! Operations across profiles through the real binary: `oscar gateway list
//! [--all]`, `oscar status --all`, and `oscar backup --all-profiles` with
//! its restore. A systemctl of its own that only answers; every path under
//! the test's own HOME.

use std::process::{Command, Output, Stdio};

struct Env {
    root: oscar_testkit::TempDir,
}

impl Env {
    fn new(tag: &str) -> Self {
        let root = oscar_testkit::TempDir::new(&format!("opsprof-{tag}"));
        for dir in ["ws", "units", "bin", ".oscar/profiles/work"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(
            root.join(".oscar/config.toml"),
            "provider = \"openai\"\nmodel = \"m-default\"\n",
        )
        .unwrap();
        std::fs::write(
            root.join(".oscar/credentials.env"),
            "OPENAI_API_KEY=sk-opsprof-0123456789abcdef\n",
        )
        .unwrap();
        std::fs::write(
            root.join(".oscar/profiles/work/config.toml"),
            "provider = \"openai\"\nmodel = \"m-work\"\n",
        )
        .unwrap();
        // The work profile has a gateway service (that systemd says failed).
        std::fs::write(root.join("units/oscar-gateway-work.service"), "[Service]\n").unwrap();
        let ctl = root.join("bin/systemctl");
        oscar_testkit::write_executable(&ctl, "#!/bin/sh\necho failed\nexit 3\n");
        Self { root }
    }

    fn oscar(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_oscar"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.root)
            .env("OSCAR_SYSTEMD_UNIT_DIR", self.root.join("units"))
            .env("OSCAR_SYSTEMCTL", self.root.join("bin/systemctl"))
            .current_dir(self.root.join("ws"))
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn gateways_and_status_of_every_profile() {
    let env = Env::new("list");
    let ws = env.root.join("ws");
    let ws = ws.to_str().unwrap();
    let out = env.oscar(&["--workspace", ws, "gateway", "list"]);
    assert!(out.status.success(), "{}", text(&out));
    let all = text(&out);
    assert!(all.contains("work") && all.contains("failed"), "{all}");
    assert!(all.contains("oscar-gateway-work.service"), "{all}");
    assert!(
        !all.contains("* default"),
        "no gateway, so not listed: {all}"
    );
    let out = env.oscar(&["--workspace", ws, "gateway", "list", "--all"]);
    let all = text(&out);
    assert!(
        all.contains("* default") && all.contains("no gateway"),
        "{all}"
    );

    let out = env.oscar(&["status", "--all"]);
    assert!(out.status.success(), "{}", text(&out));
    let all = text(&out);
    assert!(all.contains("* default — "), "{all}");
    assert!(
        all.contains("openai / m-default") && all.contains("openai / m-work"),
        "{all}"
    );
    assert!(all.contains("work — "), "{all}");
    assert!(!all.contains("sk-opsprof"), "{all}");
}

#[test]
fn every_profile_backs_up_into_one_archive_and_restores() {
    let env = Env::new("backup");
    let archive = env.root.join("all.tar.gz");
    let out = env.oscar(&[
        "backup",
        "--all-profiles",
        "--out",
        archive.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("2 profile(s): default, work"),
        "{}",
        text(&out)
    );
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&archive).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let out = env.oscar(&["restore", archive.to_str().unwrap(), "--dry-run"]);
    assert!(out.status.success(), "{}", text(&out));
    let all = text(&out);
    assert!(all.contains("a backup of 2 profile(s)"), "{all}");
    assert!(all.contains("dry run: nothing was written"), "{all}");
    assert!(all.contains("no secrets inside"), "{all}");
    // Over the existing homes only with --force; they are moved aside.
    let out = env.oscar(&["restore", archive.to_str().unwrap()]);
    assert!(!out.status.success());
    assert!(text(&out).contains("--force"), "{}", text(&out));
    let out = env.oscar(&["restore", archive.to_str().unwrap(), "--force"]);
    assert!(out.status.success(), "{}", text(&out));
    let restored =
        std::fs::read_to_string(env.root.join(".oscar/profiles/work/config.toml")).unwrap();
    assert!(restored.contains("m-work"));
    let aside = std::fs::read_dir(&env.root).unwrap().flatten().any(|e| {
        e.file_name()
            .to_string_lossy()
            .starts_with(".oscar.before-restore-")
    });
    assert!(aside, "the old home was kept");
}
