//! The encrypted store: round trips, passphrases, tampering, permissions.

use oscar_core::Secret;
use oscar_vault::{
    Binding, NewLogin, Origin, PBKDF2_ITERATIONS, Protection, Store, Totp, VaultError,
};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

struct TempDir(oscar_testkit::TempDir);

impl TempDir {
    fn new(tag: &str) -> Self {
        Self(oscar_testkit::TempDir::new(&format!("vault-{tag}")))
    }

    fn vault(&self) -> PathBuf {
        self.0.join("vault")
    }
}

const PASSWORD: &str = "c0rrect-h0rse-battery-staple";

fn login(origin: &str, user: &str, password: &str) -> NewLogin {
    NewLogin {
        binding: Binding::exact(Origin::parse(origin).unwrap()),
        username: user.into(),
        password: Secret::new(password),
        totp: Some(Totp::parse("JBSWY3DPEHPK3PXPJBSWY3DP").unwrap()),
        notes: Some(Secret::new("backup codes 1111 2222")),
        linked: None,
        handle: None,
    }
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn raw(path: &Path) -> String {
    String::from_utf8_lossy(&std::fs::read(path).unwrap()).to_string()
}

#[test]
fn key_file_round_trip_with_private_permissions() {
    let dir = TempDir::new("keyfile");
    let store = Store::new(dir.vault(), None);
    assert!(!store.exists());
    assert!(
        store.load().unwrap().logins.is_empty(),
        "no vault reads as empty"
    );

    let handle = store
        .modify(|c| {
            Ok(c.add(login("https://github.com", "alice", PASSWORD))?
                .handle
                .clone())
        })
        .unwrap();
    assert_eq!(handle, "github.com");
    assert_eq!(store.protection().unwrap(), Some(Protection::KeyFile));

    // Directory 0700, files 0600; nothing readable on disk.
    assert_eq!(mode(&dir.vault()), 0o700);
    assert_eq!(mode(&store.vault_file()), 0o600);
    assert_eq!(mode(&store.key_file()), 0o600);
    let on_disk = raw(&store.vault_file());
    for leak in [PASSWORD, "alice", "github", "backup codes", "JBSWY3DP"] {
        assert!(
            !on_disk.contains(leak),
            "{leak} is visible in the vault file"
        );
    }
    assert!(store.problems().is_empty(), "{:?}", store.problems());

    // A second store (another process) reads it back.
    let again = Store::new(dir.vault(), None);
    let contents = again.load().unwrap();
    let saved = contents.get("github.com").unwrap();
    assert_eq!(saved.password.expose(), PASSWORD);
    assert_eq!(saved.username, "alice");
    assert_eq!(
        saved.notes.as_ref().unwrap().expose(),
        "backup codes 1111 2222"
    );
    assert!(saved.totp.is_some());
    assert!(!format!("{saved:?}").contains(PASSWORD));

    // Removing persists; no temp files are left behind.
    again.modify(|c| Ok(c.remove("github.com"))).unwrap();
    assert!(store.load().unwrap().logins.is_empty());
    let leftovers: Vec<_> = std::fs::read_dir(dir.vault())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.contains(".tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn a_failed_change_writes_nothing() {
    let dir = TempDir::new("nochange");
    let store = Store::new(dir.vault(), None);
    store
        .modify(|c| {
            c.add(login("https://github.com", "alice", PASSWORD))
                .map(|_| ())
        })
        .unwrap();
    let before = raw(&store.vault_file());
    let err = store
        .modify(|c| {
            c.add(login("https://github.com", "alice", "other"))
                .map(|_| ())
        })
        .unwrap_err();
    assert!(err.to_string().contains("already saved"), "{err}");
    assert_eq!(raw(&store.vault_file()), before);
}

#[test]
fn passphrase_round_trip_and_wrong_passphrase() {
    let dir = TempDir::new("passphrase");
    let store = Store::new(dir.vault(), Some(Secret::new("tr0ub4dor&3")));
    store
        .modify(|c| {
            c.add(login("https://example.com", "bob", PASSWORD))
                .map(|_| ())
        })
        .unwrap();
    assert_eq!(
        store.protection().unwrap(),
        Some(Protection::Passphrase {
            iterations: PBKDF2_ITERATIONS
        })
    );
    const { assert!(PBKDF2_ITERATIONS >= 600_000) };
    assert!(!store.key_file().exists(), "no key file with a passphrase");
    assert!(!raw(&store.vault_file()).contains(PASSWORD));

    let same = Store::new(dir.vault(), Some(Secret::new("tr0ub4dor&3")));
    assert_eq!(
        same.load()
            .unwrap()
            .get("example.com")
            .unwrap()
            .password
            .expose(),
        PASSWORD
    );

    let wrong = Store::new(dir.vault(), Some(Secret::new("Tr0ub4dor&3")));
    assert!(matches!(wrong.load(), Err(VaultError::WrongPassphrase)));
    let none = Store::new(dir.vault(), None);
    let err = none.load().unwrap_err();
    assert!(matches!(err, VaultError::PassphraseRequired), "{err}");
    assert!(err.to_string().contains("OSCAR_VAULT_PASSPHRASE"));
    // A wrong passphrase never overwrites the vault.
    assert!(wrong.modify(|_| Ok(())).is_err());
    assert!(same.load().is_ok());
}

#[test]
fn tampering_is_detected_with_a_clear_error() {
    let dir = TempDir::new("tamper");
    let store = Store::new(dir.vault(), None);
    store
        .modify(|c| {
            c.add(login("https://github.com", "alice", PASSWORD))
                .map(|_| ())
        })
        .unwrap();
    let original = raw(&store.vault_file());
    let mut envelope: serde_json::Value = serde_json::from_str(&original).unwrap();

    // Flip one byte of the ciphertext.
    let ct = envelope["ciphertext"].as_str().unwrap().to_string();
    let mut bytes = base64_decode(&ct);
    bytes[3] ^= 0x01;
    envelope["ciphertext"] = base64_encode(&bytes).into();
    std::fs::write(store.vault_file(), envelope.to_string()).unwrap();
    let err = store.load().unwrap_err();
    assert!(matches!(err, VaultError::Tampered(_)), "{err}");
    assert!(err.to_string().contains("integrity check failed"), "{err}");

    // Swap the header for a passphrase header: also refused.
    let mut swapped: serde_json::Value = serde_json::from_str(&original).unwrap();
    swapped["nonce"] = base64_encode(&[0u8; 12]).into();
    std::fs::write(store.vault_file(), swapped.to_string()).unwrap();
    assert!(matches!(store.load(), Err(VaultError::Tampered(_))));

    // A different key file does not open it either.
    std::fs::write(store.vault_file(), &original).unwrap();
    std::fs::write(store.key_file(), format!("{}\n", base64_encode(&[7u8; 32]))).unwrap();
    std::fs::set_permissions(store.key_file(), std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(matches!(store.load(), Err(VaultError::Tampered(_))));

    // Garbage is not a vault.
    std::fs::write(store.vault_file(), "not json").unwrap();
    assert!(matches!(store.load(), Err(VaultError::Format(_))));
}

#[test]
fn a_weakened_passphrase_header_is_refused() {
    let dir = TempDir::new("weak");
    let store = Store::new(dir.vault(), Some(Secret::new("pass phrase")));
    store.modify(|_| Ok(())).unwrap();
    let mut envelope: serde_json::Value = serde_json::from_str(&raw(&store.vault_file())).unwrap();
    envelope["protection"]["iterations"] = 1000.into();
    std::fs::write(store.vault_file(), envelope.to_string()).unwrap();
    let fresh = Store::new(dir.vault(), Some(Secret::new("pass phrase")));
    let err = fresh.load().unwrap_err();
    assert!(err.to_string().contains("weakened"), "{err}");
}

#[test]
fn key_file_permissions_are_enforced() {
    let dir = TempDir::new("perms");
    let store = Store::new(dir.vault(), None);
    store.modify(|_| Ok(())).unwrap();
    std::fs::set_permissions(store.key_file(), std::fs::Permissions::from_mode(0o644)).unwrap();
    let err = store.load().unwrap_err();
    assert!(matches!(err, VaultError::Permissions(_)), "{err}");
    assert!(err.to_string().contains("chmod 600"), "{err}");
    assert!(!store.problems().is_empty());

    // A loose directory is tightened on the next write.
    std::fs::set_permissions(store.key_file(), std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::set_permissions(dir.vault(), std::fs::Permissions::from_mode(0o755)).unwrap();
    store.modify(|_| Ok(())).unwrap();
    assert_eq!(mode(&dir.vault()), 0o700);

    // A missing key file says so.
    std::fs::remove_file(store.key_file()).unwrap();
    assert!(matches!(store.load(), Err(VaultError::KeyMissing(_))));
}

#[test]
fn moving_between_key_file_and_passphrase() {
    let dir = TempDir::new("reprotect");
    let store = Store::new(dir.vault(), None);
    store
        .modify(|c| {
            c.add(login("https://github.com", "alice", PASSWORD))
                .map(|_| ())
        })
        .unwrap();
    assert!(store.key_file().exists());

    // Key file → passphrase: re-encrypted, key file deleted.
    let first = Secret::new("first passphrase");
    assert!(matches!(
        store.reprotect(Some(&first)).unwrap(),
        Protection::Passphrase { .. }
    ));
    assert!(!store.key_file().exists());
    let with_first = Store::new(dir.vault(), Some(first.clone()));
    assert_eq!(
        with_first
            .load()
            .unwrap()
            .get("github.com")
            .unwrap()
            .password
            .expose(),
        PASSWORD
    );

    // A new passphrase replaces the old one.
    let second = Secret::new("second passphrase");
    with_first.reprotect(Some(&second)).unwrap();
    assert!(matches!(
        Store::new(dir.vault(), Some(first)).load(),
        Err(VaultError::WrongPassphrase)
    ));
    let with_second = Store::new(dir.vault(), Some(second));
    assert_eq!(with_second.load().unwrap().logins.len(), 1);

    // And back to a key file.
    assert_eq!(with_second.reprotect(None).unwrap(), Protection::KeyFile);
    assert_eq!(mode(&store.key_file()), 0o600);
    let plain = Store::new(dir.vault(), None);
    assert_eq!(plain.load().unwrap().logins.len(), 1);
    assert!(plain.reprotect(None).is_err(), "already a key file");
}

#[test]
fn concurrent_writers_do_not_lose_changes() {
    let dir = TempDir::new("concurrent");
    let path = dir.vault();
    Store::new(&path, None).modify(|_| Ok(())).unwrap();
    let threads: Vec<_> = (0..6)
        .map(|i| {
            let path = path.clone();
            std::thread::spawn(move || {
                Store::new(path, None)
                    .modify(|c| {
                        c.add(login(&format!("https://site{i}.example"), "u", PASSWORD))
                            .map(|_| ())
                    })
                    .unwrap();
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(Store::new(&path, None).load().unwrap().logins.len(), 6);
}

// Small base64 helpers so the test needs no extra dependency.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn base64_decode(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0;
    for c in text.bytes().filter(|c| *c != b'=') {
        buf = (buf << 6) | ALPHABET.iter().position(|a| *a == c).unwrap() as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    out
}
