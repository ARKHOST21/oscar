//! The encrypted file at `$OSCAR_HOME/vault/vault.enc`.
//!
//! Format (JSON, one object):
//!
//! ```text
//! { "format": "oscar-vault", "version": 1,
//!   "protection": { "kind": "key-file" }
//!               | { "kind": "passphrase", "kdf": "pbkdf2-hmac-sha256",
//!                   "iterations": 600000, "salt": b64, "wrap_nonce": b64,
//!                   "wrapped_key": b64 },
//!   "nonce": b64, "ciphertext": b64 }
//! ```
//!
//! The contents are encrypted with ChaCha20-Poly1305 under a random 256-bit
//! data key, with the `protection` object as associated data (so the header
//! cannot be swapped). The data key is either the random key in
//! `vault/key` (0600; the vault is then protected by file permissions only)
//! or wrapped (ChaCha20-Poly1305 again) under a key stretched from
//! `OSCAR_VAULT_PASSPHRASE` with PBKDF2-HMAC-SHA256, at least 600,000
//! rounds, random salt. Every write uses a fresh nonce and replaces the file
//! atomically (temp file, fsync, rename) under an exclusive lock.

use crate::crypto::{self, PBKDF2_ITERATIONS, SALT_LEN, SecretKey};
use crate::error::VaultError;
use crate::item::Contents;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use oscar_core::Secret;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use zeroize::Zeroizing;

pub const VAULT_FILE: &str = "vault.enc";
pub const KEY_FILE: &str = "key";
const LOCK_FILE: &str = ".lock";
const FORMAT: &str = "oscar-vault";
const VERSION: u32 = 1;
const KDF: &str = "pbkdf2-hmac-sha256";

/// How the data key is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Protection {
    /// A random key in `vault/key`: protected by file permissions only.
    KeyFile,
    /// Wrapped under a key derived from `OSCAR_VAULT_PASSPHRASE`.
    Passphrase { iterations: u32 },
}

impl Protection {
    pub fn describe(&self) -> String {
        match self {
            Self::KeyFile => "key file (protected by file permissions only)".into(),
            Self::Passphrase { iterations } => {
                format!("passphrase (PBKDF2-HMAC-SHA256, {iterations} rounds)")
            }
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum Header {
    KeyFile,
    Passphrase {
        kdf: String,
        iterations: u32,
        salt: String,
        wrap_nonce: String,
        wrapped_key: String,
    },
}

impl Header {
    fn protection(&self) -> Protection {
        match self {
            Self::KeyFile => Protection::KeyFile,
            Self::Passphrase { iterations, .. } => Protection::Passphrase {
                iterations: *iterations,
            },
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    format: String,
    version: u32,
    protection: Header,
    nonce: String,
    ciphertext: String,
}

fn aad(header: &Header) -> Vec<u8> {
    let mut out = b"oscar-vault/1\n".to_vec();
    out.extend(serde_json::to_vec(header).expect("header serializes"));
    out
}

fn wrap_aad(salt: &[u8], iterations: u32) -> Vec<u8> {
    let mut out = b"oscar-vault/1/key\n".to_vec();
    out.extend_from_slice(salt);
    out.extend_from_slice(&iterations.to_be_bytes());
    out
}

fn b64(field: &str, text: &str) -> Result<Vec<u8>, VaultError> {
    B64.decode(text.trim())
        .map_err(|_| VaultError::Format(format!("the vault's {field} is not valid base64")))
}

/// The local encrypted store.
pub struct Store {
    dir: PathBuf,
    passphrase: Option<Secret>,
    /// The data key unwrapped for a passphrase header, so the passphrase is
    /// stretched once per process, not on every read.
    cache: Mutex<Option<(Header, SecretKey)>>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("dir", &self.dir)
            .field("passphrase", &self.passphrase.is_some())
            .finish()
    }
}

impl Store {
    /// `dir` is `$OSCAR_HOME/vault`; `passphrase` is `OSCAR_VAULT_PASSPHRASE`.
    pub fn new(dir: impl Into<PathBuf>, passphrase: Option<Secret>) -> Self {
        Self {
            dir: dir.into(),
            passphrase: passphrase.filter(|p| !p.is_empty()),
            cache: Mutex::new(None),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn vault_file(&self) -> PathBuf {
        self.dir.join(VAULT_FILE)
    }

    pub fn key_file(&self) -> PathBuf {
        self.dir.join(KEY_FILE)
    }

    pub fn exists(&self) -> bool {
        self.vault_file().is_file()
    }

    pub fn has_passphrase(&self) -> bool {
        self.passphrase.is_some()
    }

    fn read_envelope(&self) -> Result<Option<Envelope>, VaultError> {
        let path = self.vault_file();
        let text = match fs::read(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(VaultError::io(&path, e)),
        };
        let envelope: Envelope = serde_json::from_slice(&text).map_err(|_| {
            VaultError::Format(format!(
                "{} is not an Oscar vault (or it was damaged)",
                path.display()
            ))
        })?;
        if envelope.format != FORMAT {
            return Err(VaultError::Format(format!(
                "{} is not an Oscar vault",
                path.display()
            )));
        }
        if envelope.version != VERSION {
            return Err(VaultError::Format(format!(
                "{} has format version {}, newer than this Oscar understands",
                path.display(),
                envelope.version
            )));
        }
        Ok(Some(envelope))
    }

    /// How the vault is protected, from its header (nothing is decrypted);
    /// `None` when there is no vault.
    pub fn protection(&self) -> Result<Option<Protection>, VaultError> {
        Ok(self.read_envelope()?.map(|e| e.protection.protection()))
    }

    fn read_key_file(&self) -> Result<SecretKey, VaultError> {
        let path = self.key_file();
        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(VaultError::KeyMissing(path));
            }
            Err(e) => return Err(VaultError::io(&path, e)),
        };
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(VaultError::Permissions(format!(
                "{} is accessible to other users (mode {mode:o}); run `chmod 600 {}`",
                path.display(),
                path.display()
            )));
        }
        let text = Zeroizing::new(fs::read_to_string(&path).map_err(|e| VaultError::io(&path, e))?);
        let raw =
            Zeroizing::new(B64.decode(text.trim()).map_err(|_| {
                VaultError::Format(format!("{} is not a vault key", path.display()))
            })?);
        SecretKey::from_slice(&raw)
            .ok_or_else(|| VaultError::Format(format!("{} is not a vault key", path.display())))
    }

    fn data_key(&self, header: &Header) -> Result<SecretKey, VaultError> {
        let Header::Passphrase {
            kdf,
            iterations,
            salt,
            wrap_nonce,
            wrapped_key,
        } = header
        else {
            // Read every time: the key file may have been replaced.
            return self.read_key_file();
        };
        if let Ok(cache) = self.cache.lock()
            && let Some((cached, key)) = cache.as_ref()
            && cached == header
        {
            return Ok(key.clone());
        }
        if kdf != KDF {
            return Err(VaultError::Format(format!(
                "the vault uses an unknown key derivation '{kdf}'"
            )));
        }
        if *iterations < PBKDF2_ITERATIONS {
            return Err(VaultError::Format(format!(
                "the vault header asks for only {iterations} PBKDF2 rounds (at least \
                 {PBKDF2_ITERATIONS}); refusing a weakened header"
            )));
        }
        let passphrase = self
            .passphrase
            .as_ref()
            .ok_or(VaultError::PassphraseRequired)?;
        let salt = b64("salt", salt)?;
        let nonce = b64("key nonce", wrap_nonce)?;
        let wrapped = b64("wrapped key", wrapped_key)?;
        let kek = SecretKey::derive(passphrase.expose(), &salt, *iterations);
        let raw = crypto::open(&kek, &nonce, &wrapped, &wrap_aad(&salt, *iterations))
            .ok_or(VaultError::WrongPassphrase)?;
        let key = SecretKey::from_slice(&raw).ok_or_else(|| {
            VaultError::Format("the wrapped vault key has the wrong length".into())
        })?;
        if let Ok(mut cache) = self.cache.lock() {
            *cache = Some((header.clone(), key.clone()));
        }
        Ok(key)
    }

    fn decrypt(&self, envelope: &Envelope) -> Result<(Contents, SecretKey), VaultError> {
        let key = self.data_key(&envelope.protection)?;
        let nonce = b64("nonce", &envelope.nonce)?;
        let ciphertext = b64("ciphertext", &envelope.ciphertext)?;
        let plain = crypto::open(&key, &nonce, &ciphertext, &aad(&envelope.protection))
            .ok_or_else(|| VaultError::Tampered(self.vault_file()))?;
        Ok((Contents::from_json(&plain)?, key))
    }

    /// The decrypted contents; empty when there is no vault yet.
    pub fn load(&self) -> Result<Contents, VaultError> {
        match self.read_envelope()? {
            None => Ok(Contents::default()),
            Some(envelope) => Ok(self.decrypt(&envelope)?.0),
        }
    }

    /// A header and data key for a new vault (or a re-protected one).
    fn new_header(&self, passphrase: Option<&Secret>) -> Result<(Header, SecretKey), VaultError> {
        match passphrase {
            Some(passphrase) => {
                let key = SecretKey::random();
                let salt: [u8; SALT_LEN] = crypto::random_bytes();
                let kek = SecretKey::derive(passphrase.expose(), &salt, PBKDF2_ITERATIONS);
                let (nonce, wrapped) =
                    crypto::seal(&kek, key.bytes(), &wrap_aad(&salt, PBKDF2_ITERATIONS));
                let header = Header::Passphrase {
                    kdf: KDF.into(),
                    iterations: PBKDF2_ITERATIONS,
                    salt: B64.encode(salt),
                    wrap_nonce: B64.encode(nonce),
                    wrapped_key: B64.encode(wrapped),
                };
                if let Ok(mut cache) = self.cache.lock() {
                    *cache = Some((header.clone(), key.clone()));
                }
                Ok((header, key))
            }
            None => {
                let key = match self.read_key_file() {
                    Ok(existing) => existing,
                    Err(VaultError::KeyMissing(_)) => {
                        let key = SecretKey::random();
                        self.write_key_file(&key)?;
                        key
                    }
                    Err(e) => return Err(e),
                };
                Ok((Header::KeyFile, key))
            }
        }
    }

    fn write_key_file(&self, key: &SecretKey) -> Result<(), VaultError> {
        let mut text = Zeroizing::new(B64.encode(key.bytes()));
        text.push('\n');
        write_atomic(&self.key_file(), text.as_bytes())
    }

    fn write(
        &self,
        header: &Header,
        key: &SecretKey,
        contents: &Contents,
    ) -> Result<(), VaultError> {
        let plain = contents.to_json();
        let (nonce, ciphertext) = crypto::seal(key, &plain, &aad(header));
        let envelope = Envelope {
            format: FORMAT.into(),
            version: VERSION,
            protection: header.clone(),
            nonce: B64.encode(nonce),
            ciphertext: B64.encode(ciphertext),
        };
        let mut text = serde_json::to_vec_pretty(&envelope).expect("envelope serializes");
        text.push(b'\n');
        write_atomic(&self.vault_file(), &text)
    }

    fn ensure_dir(&self) -> Result<(), VaultError> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .map_err(|e| VaultError::io(&self.dir, e))?;
        let mode = fs::metadata(&self.dir)
            .map_err(|e| VaultError::io(&self.dir, e))?
            .permissions()
            .mode()
            & 0o777;
        if mode != 0o700 {
            fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))
                .map_err(|e| VaultError::io(&self.dir, e))?;
        }
        Ok(())
    }

    /// Held for a read-modify-write, so two Oscar processes cannot lose each
    /// other's change.
    fn lock(&self) -> Result<fs::File, VaultError> {
        let path = self.dir.join(LOCK_FILE);
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| VaultError::io(&path, e))?;
        file.lock().map_err(|e| VaultError::io(&path, e))?;
        Ok(file)
    }

    /// Change the contents under the lock: load (or start an empty vault,
    /// protected by the passphrase if one is set, else by a new key file),
    /// apply `change`, write. Nothing is written when `change` fails.
    pub fn modify<R>(
        &self,
        change: impl FnOnce(&mut Contents) -> Result<R, VaultError>,
    ) -> Result<R, VaultError> {
        self.ensure_dir()?;
        let _lock = self.lock()?;
        let (mut contents, header, key) = match self.read_envelope()? {
            Some(envelope) => {
                let (contents, key) = self.decrypt(&envelope)?;
                (contents, envelope.protection, key)
            }
            None => {
                let (header, key) = self.new_header(self.passphrase.as_ref())?;
                (Contents::default(), header, key)
            }
        };
        let out = change(&mut contents)?;
        self.write(&header, &key, &contents)?;
        Ok(out)
    }

    /// Re-encrypt everything under a new random data key: wrapped under
    /// `passphrase`, or (with `None`) kept in a new key file. Moving to a
    /// passphrase deletes the key file once the vault is written.
    pub fn reprotect(&self, passphrase: Option<&Secret>) -> Result<Protection, VaultError> {
        self.ensure_dir()?;
        let _lock = self.lock()?;
        let envelope = self.read_envelope()?.ok_or_else(|| {
            VaultError::Invalid("there is no vault yet; `oscar vault add` creates one".into())
        })?;
        let (contents, _old) = self.decrypt(&envelope)?;
        let (header, key) = match passphrase {
            Some(p) if !p.is_empty() => self.new_header(Some(p))?,
            Some(_) => return Err(VaultError::Invalid("the new passphrase is empty".into())),
            None => {
                if envelope.protection == Header::KeyFile {
                    return Err(VaultError::Invalid(
                        "the vault already uses a key file".into(),
                    ));
                }
                // The vault is passphrase-protected, so no key file is in
                // use: writing a new one first is safe if we stop halfway.
                let key = SecretKey::random();
                self.write_key_file(&key)?;
                (Header::KeyFile, key)
            }
        };
        self.write(&header, &key, &contents)?;
        if matches!(header, Header::Passphrase { .. }) {
            match fs::remove_file(self.key_file()) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(VaultError::io(&self.key_file(), e)),
            }
        }
        Ok(header.protection())
    }

    /// Permission and leftover problems worth a line in `oscar doctor`.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mode = |p: &Path| fs::metadata(p).ok().map(|m| m.permissions().mode() & 0o777);
        if let Some(m) = mode(&self.dir)
            && m != 0o700
        {
            out.push(format!("{} has mode {m:o} (want 700)", self.dir.display()));
        }
        for file in [self.vault_file(), self.key_file()] {
            if let Some(m) = mode(&file)
                && m & 0o077 != 0
            {
                out.push(format!("{} has mode {m:o} (want 600)", file.display()));
            }
        }
        if let Ok(Some(Protection::Passphrase { .. })) = self.protection()
            && self.key_file().exists()
        {
            out.push(format!(
                "{} is left over from before the passphrase; it is not used and can be deleted",
                self.key_file().display()
            ));
        }
        out
    }
}

/// Write via a temp file in the same directory (mode 0600 from the first
/// byte), fsync, rename into place, fsync the directory.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), VaultError> {
    let dir = path
        .parent()
        .ok_or_else(|| VaultError::Io(format!("{} has no parent", path.display())))?;
    let suffix: [u8; 4] = crypto::random_bytes();
    let tmp = dir.join(format!(
        ".{}.tmp-{}-{:02x}{:02x}{:02x}{:02x}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("vault"),
        std::process::id(),
        suffix[0],
        suffix[1],
        suffix[2],
        suffix[3]
    ));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        if let Ok(d) = fs::File::open(dir) {
            let _ = d.sync_all();
        }
        Ok::<(), std::io::Error>(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(VaultError::io(path, e));
    }
    Ok(())
}
