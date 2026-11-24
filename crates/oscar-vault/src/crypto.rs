//! The primitives: ChaCha20-Poly1305 with a random 256-bit key, random
//! nonces and salts, PBKDF2-HMAC-SHA256 for a passphrase.

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, KeyInit, Nonce};
use rand::Rng;
use std::fmt;
use zeroize::{Zeroize, Zeroizing};

pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 12;
pub const SALT_LEN: usize = 16;
/// The least PBKDF2 work Oscar uses or accepts (OWASP's figure for
/// PBKDF2-HMAC-SHA256). A file asking for fewer rounds is refused.
pub const PBKDF2_ITERATIONS: u32 = 600_000;

/// A 256-bit key. `Debug` hides it; it is wiped on drop.
pub struct SecretKey([u8; KEY_LEN]);

impl SecretKey {
    pub fn random() -> Self {
        Self(random_bytes())
    }

    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        let array: [u8; KEY_LEN] = bytes.try_into().ok()?;
        Some(Self(array))
    }

    pub fn bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }

    /// PBKDF2-HMAC-SHA256 of `passphrase`.
    pub fn derive(passphrase: &str, salt: &[u8], iterations: u32) -> Self {
        let mut key = [0u8; KEY_LEN];
        pbkdf2::pbkdf2_hmac::<sha2::Sha256>(passphrase.as_bytes(), salt, iterations, &mut key);
        Self(key)
    }
}

impl Clone for SecretKey {
    fn clone(&self) -> Self {
        Self(self.0)
    }
}

impl PartialEq for SecretKey {
    fn eq(&self, other: &Self) -> bool {
        // Not secret-dependent timing in any way that matters here: only
        // used to compare cached keys.
        self.0 == other.0
    }
}

impl Drop for SecretKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey(***)")
    }
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    rand::rng().fill_bytes(&mut bytes);
    bytes
}

fn cipher(key: &SecretKey) -> ChaCha20Poly1305 {
    ChaCha20Poly1305::new(&Key::from(*key.bytes()))
}

/// Encrypt with a fresh random nonce. Returns `(nonce, ciphertext+tag)`.
pub fn seal(key: &SecretKey, plaintext: &[u8], aad: &[u8]) -> ([u8; NONCE_LEN], Vec<u8>) {
    let nonce: [u8; NONCE_LEN] = random_bytes();
    let ciphertext = cipher(key)
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .expect("ChaCha20-Poly1305 encryption of an in-memory buffer cannot fail");
    (nonce, ciphertext)
}

/// Decrypt and authenticate; `None` when the key is wrong or anything (the
/// ciphertext, the tag, the nonce or the associated data) was changed.
pub fn open(
    key: &SecretKey,
    nonce: &[u8],
    ciphertext: &[u8],
    aad: &[u8],
) -> Option<Zeroizing<Vec<u8>>> {
    let nonce: [u8; NONCE_LEN] = nonce.try_into().ok()?;
    cipher(key)
        .decrypt(
            &Nonce::from(nonce),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .ok()
        .map(Zeroizing::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_round_trip_and_tamper() {
        let key = SecretKey::random();
        let (nonce, mut ct) = seal(&key, b"hello vault", b"aad");
        assert_eq!(
            open(&key, &nonce, &ct, b"aad").unwrap().as_slice(),
            b"hello vault"
        );
        assert!(open(&key, &nonce, &ct, b"other aad").is_none());
        assert!(open(&SecretKey::random(), &nonce, &ct, b"aad").is_none());
        ct[0] ^= 1;
        assert!(open(&key, &nonce, &ct, b"aad").is_none());
    }

    #[test]
    fn pbkdf2_matches_a_known_vector() {
        // RFC 7914 §11 (PBKDF2-HMAC-SHA256, "passwd"/"salt", 1 iteration).
        let key = SecretKey::derive("passwd", b"salt", 1);
        assert_eq!(
            &key.bytes()[..16],
            &[
                0x55, 0xac, 0x04, 0x6e, 0x56, 0xe3, 0x08, 0x9f, 0xec, 0x16, 0x91, 0xc2, 0x25, 0x44,
                0xb6, 0x05
            ]
        );
    }
}
