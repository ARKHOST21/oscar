//! `oscar vault add-card`, `add-address`, listing and removing them, and the
//! doctor line, through the real binary. The card number never appears in
//! any output; a password manager on PATH is reported as found.

use std::io::Write;
use std::process::{Command, Stdio};

const NUMBER: &str = "5555555555554444";

struct TempDir(oscar_testkit::TempDir);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = oscar_testkit::TempDir::new(&format!("vault-wallet-{tag}"));
        for sub in ["home", "user", "ws", "bin"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        Self(dir)
    }
}

fn oscar(t: &TempDir, args: &[&str], stdin: Option<&str>) -> (bool, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", t.0.join("bin").display()),
        )
        .env("HOME", t.0.join("user"))
        .env("OSCAR_HOME", t.0.join("home"))
        .env("OSCAR_REVIEW", "0")
        .current_dir(t.0.join("ws"))
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    if let Some(text) = stdin {
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    );
    assert!(
        !stdout.contains(NUMBER) && !stderr.contains(NUMBER),
        "the card number was printed: {stdout}{stderr}"
    );
    (out.status.success(), stdout, stderr)
}

#[test]
fn cards_and_addresses_are_saved_listed_and_removed_without_showing_the_number() {
    let t = TempDir::new("cards");
    // A wrong number is refused, nothing saved.
    let (ok, _, err) = oscar(
        &t,
        &[
            "vault",
            "add-card",
            "--site",
            "https://shop.example",
            "--stdin",
        ],
        Some("5555 5555 5555 4440\n04/30\n123\n"),
    );
    assert!(!ok && err.contains("does not check out"), "{err}");
    // A site is required.
    let (ok, _, _) = oscar(&t, &["vault", "add-card", "--stdin"], Some("x\n"));
    assert!(!ok);

    let (ok, out, err) = oscar(
        &t,
        &[
            "vault",
            "add-card",
            "--site",
            "https://shop.example",
            "--site",
            "pay.example",
            "--name",
            "Ada Lovelace",
            "--label",
            "personal",
            "--stdin",
        ],
        Some("5555 5555 5555 4444\n04/30\n123\n"),
    );
    assert!(ok, "{err}");
    assert!(
        out.contains("saved mastercard-4444: Mastercard card ending 4444 (expires 04/2030)"),
        "{out}"
    );
    assert!(out.contains("https://pay.example"), "{out}");

    let (ok, out, err) = oscar(
        &t,
        &[
            "vault",
            "add-address",
            "--site",
            "https://shop.example",
            "--name",
            "Ada Lovelace",
            "--street",
            "12 St James's Square",
            "--city",
            "London",
            "--postal-code",
            "SW1Y 4LB",
            "--country",
            "GB",
            "--label",
            "home",
        ],
        None,
    );
    assert!(ok, "{err}");
    assert!(out.contains("saved address: address in London"), "{out}");

    let (ok, out, _) = oscar(&t, &["vault", "list"], None);
    assert!(ok);
    assert!(out.contains("mastercard-4444"), "{out}");
    assert!(out.contains("Mastercard ending 4444"), "{out}");
    assert!(out.contains("London (GB)"), "{out}");
    assert!(!out.contains("123"), "no security code: {out}");

    // The vault file holds them encrypted.
    let file = std::fs::read_to_string(t.0.join("home/vault/vault.enc")).unwrap();
    assert!(!file.contains("4444") && !file.contains("London"));

    let (_, out, _) = oscar(&t, &["doctor"], None);
    assert!(out.contains("1 card(s), 1 address(es)"), "{out}");

    let (ok, out, _) = oscar(&t, &["vault", "remove", "mastercard-4444"], None);
    assert!(
        ok && out.contains("removed mastercard-4444: Mastercard card ending 4444"),
        "{out}"
    );
    let (ok, out, _) = oscar(&t, &["vault", "remove", "address"], None);
    assert!(ok && out.contains("removed address"), "{out}");
    let (_, out, _) = oscar(&t, &["vault", "list"], None);
    assert!(out.contains("no saved logins"), "{out}");
}

#[test]
fn a_password_manager_on_path_is_found_and_reported() {
    let t = TempDir::new("detect");
    let bw = t.0.join("bin/bw");
    oscar_testkit::write_executable(&bw, "#!/bin/sh\nexit 1\n");
    let (_, out, _) = oscar(&t, &["doctor"], None);
    assert!(out.contains("found bw on PATH"), "{out}");
    // Not a terminal: nothing is asked and bw is not run for the listing.
    let (ok, out, err) = oscar(&t, &["vault", "list"], None);
    assert!(ok, "{err}");
    assert!(out.contains("no saved logins"), "{out}");
    assert!(!err.contains("Bitwarden"), "{err}");
}
