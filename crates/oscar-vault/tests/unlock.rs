//! `op` and `bw` found on PATH: detected (not used) until unlocked once with
//! the master password; the session key stays in memory, reaches only the
//! manager's own runs, and is never written. Fake programs only.

use oscar_core::Secret;
use oscar_vault::{BackendKind, Vault, VaultConfig};
use std::path::Path;

struct TempDir(oscar_testkit::TempDir);

impl TempDir {
    fn new(tag: &str) -> Self {
        Self(oscar_testkit::TempDir::new(&format!("vault-unlock-{tag}")))
    }
}

fn script(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    // Written by another process, so a child this test process starts at
    // the same moment cannot hold it open (ETXTBSY when it runs).
    oscar_testkit::write_executable(&path, format!("#!/bin/sh\n{body}"));
}

const FAKE_BW: &str = r#"
case "$1" in
  unlock)
    if [ "$OSCAR_VAULT_UNLOCK" = "master-pw" ]; then printf 'BW-SESSION-KEY-123\n'
    else echo "Invalid master password." >&2; exit 1; fi ;;
  list)
    if [ "$BW_SESSION" != "BW-SESSION-KEY-123" ]; then echo "Vault is locked." >&2; exit 1; fi
    cat <<'JSON'
[{"id":"item-1","name":"Shop","type":1,"login":{"username":"ada","uris":[{"uri":"https://shop.example/login"}]}}]
JSON
    ;;
  get)
    if [ "$BW_SESSION" = "BW-SESSION-KEY-123" ]; then printf 'bw-pw\n'; else exit 1; fi ;;
esac
"#;

const FAKE_OP: &str = r#"
case "$1" in
  signin)
    read pw
    if [ "$pw" = "op-master" ]; then echo 'export OP_SESSION_team="OP-KEY-456"'; echo '# done'
    else echo "[ERROR] authentication failed" >&2; exit 1; fi ;;
  item)
    if [ "$OP_SESSION_team" != "OP-KEY-456" ]; then echo "[ERROR] not signed in" >&2; exit 1; fi
    echo '[{"id":"abcd1234","title":"Mail","vault":{"id":"v1"},"urls":[{"href":"https://mail.example/"}]}]' ;;
esac
"#;

fn lookup(path: String) -> impl Fn(&str) -> Option<String> {
    move |name| (name == "PATH").then(|| path.clone())
}

#[tokio::test]
async fn bitwarden_on_path_is_offered_once_and_unlocked_in_memory() {
    let dir = TempDir::new("bw");
    let bin = dir.0.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    script(&bin, "bw", FAKE_BW);
    let home = dir.0.join("home");
    let cfg = VaultConfig::from_lookup(&home, &lookup(bin.display().to_string()));
    assert!(cfg.bitwarden.is_none(), "found, not turned on");
    assert!(cfg.detected_bw.is_some());
    let vault = Vault::new(cfg);
    assert!(!vault.has_backend());
    assert_eq!(vault.detected(), vec![BackendKind::Bitwarden]);
    // Not used before the unlock.
    assert!(vault.list().await.logins.is_empty());

    assert_eq!(vault.offer_unlock(), vec![BackendKind::Bitwarden]);
    assert!(vault.offer_unlock().is_empty(), "offered once");

    let wrong = vault
        .unlock(BackendKind::Bitwarden, &Secret::new("guess"))
        .await
        .unwrap_err()
        .to_string();
    assert!(wrong.contains("Invalid master password"), "{wrong}");
    assert!(!wrong.contains("guess"));

    vault
        .unlock(BackendKind::Bitwarden, &Secret::new("master-pw"))
        .await
        .unwrap();
    assert!(vault.has_backend());
    assert!(vault.detected().is_empty());
    let listing = vault.list().await;
    assert!(listing.problems.is_empty(), "{:?}", listing.problems);
    assert_eq!(listing.logins[0].handle, "bw:item-1");
    assert_eq!(vault.password("bw:item-1").await.unwrap().expose(), "bw-pw");

    // Nothing was written: no vault folder, no file with the key.
    assert!(!home.exists(), "the unlock wrote nothing");

    // Turned off: not even detected.
    let off = move |name: &str| match name {
        "PATH" => Some(bin.display().to_string()),
        "OSCAR_VAULT_BW" => Some("off".to_string()),
        _ => None,
    };
    let cfg = VaultConfig::from_lookup(&home, &off);
    assert!(cfg.detected_bw.is_none() && cfg.bitwarden.is_none());
}

#[tokio::test]
async fn onepassword_signs_in_with_the_password_on_stdin() {
    let dir = TempDir::new("op");
    let bin = dir.0.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    script(&bin, "op", FAKE_OP);
    let home = dir.0.join("home");
    let vault = Vault::new(VaultConfig::from_lookup(
        &home,
        &lookup(bin.display().to_string()),
    ));
    assert_eq!(vault.detected(), vec![BackendKind::OnePassword]);
    assert!(
        vault
            .unlock(BackendKind::OnePassword, &Secret::new("nope"))
            .await
            .is_err()
    );
    vault
        .unlock(BackendKind::OnePassword, &Secret::new("op-master"))
        .await
        .unwrap();
    let listing = vault.list().await;
    assert!(listing.problems.is_empty(), "{:?}", listing.problems);
    assert_eq!(listing.logins[0].handle, "op:abcd1234");
    assert!(!home.exists());
}
