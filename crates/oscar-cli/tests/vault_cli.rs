//! `oscar vault …` and the vault line of `oscar doctor`, through the real
//! binary. Password managers are fake executables on PATH; no network.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const PASSWORD: &str = "Sup3r-secret-pw-0451";
/// RFC 6238's SHA-1 seed as a base32 setup key.
const TOTP_KEY: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

/// The canonical path, and the test kit's folder holding it (removed on
/// drop).
struct TempDir(PathBuf, #[allow(dead_code)] oscar_testkit::TempDir);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = oscar_testkit::TempDir::new(&format!("vault-cli-{tag}"));
        for sub in ["home", "user", "ws", "bin"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        Self(dir.canonicalize().unwrap(), dir)
    }

    fn home(&self) -> PathBuf {
        self.0.join("home")
    }

    fn vault(&self) -> PathBuf {
        self.home().join("vault")
    }
}

struct Run {
    status: bool,
    stdout: String,
    stderr: String,
}

fn oscar(t: &TempDir, args: &[&str], stdin: Option<&str>, env: &[(&str, &str)]) -> Run {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", t.0.join("bin").display()),
        )
        .env("HOME", t.0.join("user"))
        .env("OSCAR_HOME", t.home())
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
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    if let Some(input) = stdin {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    }
    let Output {
        status,
        stdout,
        stderr,
    } = child.wait_with_output().unwrap();
    let run = Run {
        status: status.success(),
        stdout: String::from_utf8_lossy(&stdout).to_string(),
        stderr: String::from_utf8_lossy(&stderr).to_string(),
    };
    for secret in [PASSWORD, "bw-list-password-zzz", "op-secret-pw"] {
        assert!(
            !run.stdout.contains(secret) && !run.stderr.contains(secret),
            "{args:?} printed a password:\n{}\n{}",
            run.stdout,
            run.stderr
        );
    }
    run
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn codes_around_now() -> Vec<String> {
    let totp = oscar_vault::Totp::parse(TOTP_KEY).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    [now - 30, now, now + 30]
        .iter()
        .map(|t| totp.code_at(*t).expose().to_string())
        .collect()
}

#[test]
fn add_list_code_and_remove() {
    let t = TempDir::new("basic");
    let out = oscar(
        &t,
        &[
            "vault",
            "add",
            "https://github.com/login",
            "--username",
            "alice",
            "--password-stdin",
            "--totp",
            TOTP_KEY,
        ],
        Some(&format!("{PASSWORD}\n")),
        &[],
    );
    assert!(out.status, "{}", out.stderr);
    assert!(
        out.stdout
            .contains("saved github.com: https://github.com as alice (2FA codes: yes)"),
        "{}",
        out.stdout
    );
    assert!(
        out.stderr.contains("protected by file permissions only"),
        "{}",
        out.stderr
    );

    // On disk: private, and nothing readable.
    assert_eq!(mode(&t.vault()), 0o700);
    assert_eq!(mode(&t.vault().join("vault.enc")), 0o600);
    assert_eq!(mode(&t.vault().join("key")), 0o600);
    let raw = std::fs::read_to_string(t.vault().join("vault.enc")).unwrap();
    assert!(!raw.contains(PASSWORD) && !raw.contains("alice") && !raw.contains("GEZDGNBV"));

    let out = oscar(&t, &["vault", "list"], None, &[]);
    assert!(out.status, "{}", out.stderr);
    let row = out
        .stdout
        .lines()
        .find(|l| l.starts_with("github.com"))
        .unwrap_or_else(|| panic!("{}", out.stdout));
    for cell in ["https://github.com", "alice", "yes", "local"] {
        assert!(row.contains(cell), "{row}");
    }

    let out = oscar(&t, &["vault", "code", "github.com"], None, &[]);
    assert!(out.status, "{}", out.stderr);
    let code = out.stdout.trim();
    assert!(codes_around_now().iter().any(|c| c == code), "{code}");
    assert!(out.stderr.contains("valid for"), "{}", out.stderr);

    let out = oscar(&t, &["doctor"], None, &[]);
    assert!(out.status, "{}", out.stderr);
    let line = out
        .stdout
        .lines()
        .find(|l| l.starts_with("vault "))
        .unwrap_or_else(|| panic!("{}", out.stdout));
    assert!(line.contains("1 login(s)"), "{line}");
    assert!(
        line.contains("protected by file permissions only"),
        "{line}"
    );
    assert!(line.contains("no password-manager backends"), "{line}");

    // The same login twice is refused; another one is fine.
    let out = oscar(
        &t,
        &[
            "vault",
            "add",
            "github.com",
            "--username",
            "alice",
            "--password-stdin",
        ],
        Some("x-other-pw\n"),
        &[],
    );
    assert!(
        !out.status && out.stderr.contains("already saved"),
        "{}",
        out.stderr
    );
    let out = oscar(
        &t,
        &[
            "vault",
            "add",
            "http://localhost:3000",
            "--handle",
            "dev",
            "--password-stdin",
        ],
        Some("dev-password\n"),
        &[],
    );
    assert!(out.status, "{}", out.stderr);
    assert!(
        out.stdout.contains("saved dev: http://localhost:3000"),
        "{}",
        out.stdout
    );

    let out = oscar(&t, &["vault", "remove", "github.com"], None, &[]);
    assert!(out.status, "{}", out.stderr);
    assert!(out.stdout.contains("removed github.com"), "{}", out.stdout);
    let out = oscar(&t, &["vault", "remove", "github.com"], None, &[]);
    assert!(
        !out.status && out.stderr.contains("no saved login"),
        "{}",
        out.stderr
    );
    let out = oscar(&t, &["vault", "list"], None, &[]);
    assert!(
        !out.stdout.contains("github.com") && out.stdout.contains("dev"),
        "{}",
        out.stdout
    );
}

#[test]
fn passwords_never_come_from_the_command_line() {
    let t = TempDir::new("argv");
    let out = oscar(
        &t,
        &["vault", "add", "https://x.example", "--password", "hunter2"],
        None,
        &[],
    );
    assert!(!out.status, "there is no --password option");
    // No terminal and no --password-stdin: refused, nothing saved.
    let out = oscar(
        &t,
        &["vault", "add", "https://x.example", "--username", "u"],
        Some("piped-but-not-asked\n"),
        &[],
    );
    assert!(
        !out.status && out.stderr.contains("--password-stdin"),
        "{}",
        out.stderr
    );
    assert!(!t.vault().join("vault.enc").exists());
    // Plain http only for local development.
    let out = oscar(
        &t,
        &["vault", "add", "http://example.com", "--password-stdin"],
        Some("pw-123456\n"),
        &[],
    );
    assert!(
        !out.status && out.stderr.contains("plain http"),
        "{}",
        out.stderr
    );
    let out = oscar(
        &t,
        &["vault", "add", "https://x.example", "--password-stdin"],
        Some("\n"),
        &[],
    );
    assert!(
        !out.status && out.stderr.contains("no password"),
        "{}",
        out.stderr
    );
}

#[test]
fn passphrase_protection_and_changing_it() {
    let t = TempDir::new("passphrase");
    let first = [("OSCAR_VAULT_PASSPHRASE", "correct horse battery")];
    let out = oscar(
        &t,
        &[
            "vault",
            "add",
            "https://example.com",
            "--username",
            "bob",
            "--password-stdin",
        ],
        Some(&format!("{PASSWORD}\n")),
        &first,
    );
    assert!(out.status, "{}", out.stderr);
    assert!(
        out.stderr
            .contains("passphrase (PBKDF2-HMAC-SHA256, 600000 rounds)"),
        "{}",
        out.stderr
    );
    assert!(!t.vault().join("key").exists());

    let out = oscar(&t, &["vault", "list"], None, &first);
    assert!(out.stdout.contains("example.com"), "{}", out.stdout);
    let wrong = [("OSCAR_VAULT_PASSPHRASE", "Correct horse battery")];
    let out = oscar(&t, &["vault", "list"], None, &wrong);
    assert!(
        out.stderr.contains("wrong vault passphrase"),
        "{}",
        out.stderr
    );
    assert!(!out.stdout.contains("bob"));
    let out = oscar(&t, &["vault", "list"], None, &[]);
    assert!(
        out.stderr.contains("OSCAR_VAULT_PASSPHRASE"),
        "{}",
        out.stderr
    );
    let out = oscar(&t, &["doctor"], None, &wrong);
    assert!(
        out.stdout.contains("CANNOT OPEN: wrong vault passphrase"),
        "{}",
        out.stdout
    );

    // A new passphrase: the old one stops working.
    let out = oscar(
        &t,
        &["vault", "passphrase", "--stdin"],
        Some("a brand new passphrase\n"),
        &first,
    );
    assert!(out.status, "{}", out.stderr);
    assert!(
        out.stderr
            .contains("set OSCAR_VAULT_PASSPHRASE to the new passphrase"),
        "{}",
        out.stderr
    );
    let out = oscar(&t, &["vault", "list"], None, &first);
    assert!(
        out.stderr.contains("wrong vault passphrase"),
        "{}",
        out.stderr
    );
    let second = [("OSCAR_VAULT_PASSPHRASE", "a brand new passphrase")];
    let out = oscar(&t, &["vault", "list"], None, &second);
    assert!(out.stdout.contains("bob"), "{}", out.stdout);
    let out = oscar(
        &t,
        &["vault", "passphrase", "--stdin"],
        Some("short\n"),
        &second,
    );
    assert!(
        !out.status && out.stderr.contains("at least 8"),
        "{}",
        out.stderr
    );

    // Back to a key file.
    let out = oscar(&t, &["vault", "passphrase", "--remove"], None, &second);
    assert!(out.status, "{}", out.stderr);
    assert_eq!(mode(&t.vault().join("key")), 0o600);
    let out = oscar(&t, &["vault", "list"], None, &[]);
    assert!(out.stdout.contains("bob"), "{}", out.stdout);
    let out = oscar(&t, &["doctor"], None, &second);
    assert!(
        out.stdout
            .contains("OSCAR_VAULT_PASSPHRASE is set but the vault uses a key file"),
        "{}",
        out.stdout
    );

    // Key file → passphrase, with the passphrase kept in credentials.env.
    std::fs::write(
        t.home().join("credentials.env"),
        "OSCAR_VAULT_PASSPHRASE=kept in credentials\n",
    )
    .unwrap();
    std::fs::set_permissions(
        t.home().join("credentials.env"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let out = oscar(
        &t,
        &["vault", "passphrase", "--stdin"],
        Some("the third passphrase\n"),
        &[],
    );
    assert!(out.status, "{}", out.stderr);
    assert!(
        out.stdout.contains("the key file is deleted"),
        "{}",
        out.stdout
    );
    assert!(!t.vault().join("key").exists());
    let out = oscar(&t, &["vault", "list"], None, &[]);
    assert!(
        out.stdout.contains("bob"),
        "credentials.env was updated: {}",
        out.stderr
    );
}

const FAKE_OP: &str = r#"#!/bin/sh
env > "$(dirname "$0")/op.env"
case "$1 $2" in
  "item list") cat <<'JSON'
[{"id":"abcd1234","title":"GitHub","vault":{"id":"vault01"},"additional_information":"octo@example.com","urls":[{"href":"https://github.com/"}]}]
JSON
  ;;
  "item get") echo 123456 ;;
  "read op://vault01/abcd1234/password") echo op-secret-pw ;;
  *) echo "[ERROR] unknown" >&2; exit 1 ;;
esac
"#;

const FAKE_BW: &str = r#"#!/bin/sh
case "$1" in
  list) cat <<'JSON'
[{"id":"bw-item-1","type":1,"name":"Example","login":{"username":"bee","password":"bw-list-password-zzz","totp":"JBSWY3DPEHPK3PXP","uris":[{"match":null,"uri":"https://example.com/"}]}}]
JSON
  ;;
  get) if [ "$2" = "totp" ]; then echo 654321; else printf 'bw-secret'; fi ;;
  *) echo "Vault is locked." >&2; exit 1 ;;
esac
"#;

fn install(t: &TempDir, name: &str, body: &str) {
    let path = t.0.join("bin").join(name);
    oscar_testkit::write_executable(&path, body);
}

#[test]
fn password_manager_backends_from_fake_executables_on_path() {
    let t = TempDir::new("backends");
    install(&t, "op", FAKE_OP);
    install(&t, "bw", FAKE_BW);
    install(&t, "vault-helper", "#!/bin/sh\necho \"cmd-secret-$2\"\n");
    std::fs::write(
        t.home().join("config.toml"),
        "vault_op = \"on\"\nvault_bw = \"on\"\nvault_command = \"vault-helper --flag\"\n",
    )
    .unwrap();
    let env = [("OSCAR_VAULT_PASSPHRASE", "never-for-children")];

    let out = oscar(&t, &["vault", "list"], None, &env);
    assert!(out.status, "{}", out.stderr);
    assert!(out.stderr.is_empty(), "{}", out.stderr);
    let op = out
        .stdout
        .lines()
        .find(|l| l.starts_with("op:abcd1234"))
        .unwrap_or_else(|| panic!("{}", out.stdout));
    for cell in [
        "https://github.com",
        "octo@example.com",
        "?",
        "1Password (GitHub)",
    ] {
        assert!(op.contains(cell), "{op}");
    }
    let bw = out
        .stdout
        .lines()
        .find(|l| l.starts_with("bw:bw-item-1"))
        .unwrap_or_else(|| panic!("{}", out.stdout));
    for cell in ["https://example.com", "bee", "yes", "Bitwarden (Example)"] {
        assert!(bw.contains(cell), "{bw}");
    }
    // The CLIs never see the vault passphrase.
    let child_env = std::fs::read_to_string(t.0.join("bin").join("op.env")).unwrap();
    assert!(!child_env.contains("OSCAR_VAULT_PASSPHRASE"), "{child_env}");

    let out = oscar(&t, &["vault", "code", "op:abcd1234"], None, &env);
    assert_eq!(out.stdout.trim(), "123456", "{}", out.stderr);
    let out = oscar(&t, &["vault", "code", "bw:bw-item-1"], None, &env);
    assert_eq!(out.stdout.trim(), "654321", "{}", out.stderr);
    let out = oscar(&t, &["vault", "remove", "op:abcd1234"], None, &env);
    assert!(
        !out.status && out.stderr.contains("password manager"),
        "{}",
        out.stderr
    );

    // A login bound locally whose password comes from the command.
    let out = oscar(
        &t,
        &[
            "vault",
            "add",
            "https://intranet.example",
            "--username",
            "me",
            "--from",
            "cmd:intranet",
        ],
        None,
        &env,
    );
    assert!(out.status, "{}", out.stderr);
    let out = oscar(&t, &["vault", "list"], None, &env);
    let row = out
        .stdout
        .lines()
        .find(|l| l.starts_with("intranet.example"))
        .unwrap_or_else(|| panic!("{}", out.stdout));
    assert!(row.contains("local, password from command"), "{row}");

    let out = oscar(&t, &["doctor"], None, &env);
    let line = out
        .stdout
        .lines()
        .find(|l| l.starts_with("vault "))
        .unwrap();
    assert!(
        line.contains("backends: 1Password (op), Bitwarden (bw), command"),
        "{line}"
    );
    assert!(
        line.contains("1 login(s)") && line.contains("passphrase"),
        "{line}"
    );
}
