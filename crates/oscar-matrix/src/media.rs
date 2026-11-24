//! Media: download and upload through the media repository, and the
//! encrypted attachments of encrypted rooms.
//!
//! In an encrypted room a file is uploaded as ciphertext and the event
//! carries the key in its `file` object (`v`, `key` as a JWK, `iv`,
//! `hashes.sha256`, `url`). Decryption follows the client-server spec:
//! check the version and key type, verify the SHA-256 of the ciphertext
//! against `hashes.sha256` first, then AES-256-CTR with the 128-bit counter
//! block from `iv`. The cipher itself is the Matrix SDK's attachment
//! implementation (the same crate that does Olm/Megolm here).

use crate::MatrixError;
use base64::Engine;
use matrix_sdk_crypto::{AttachmentDecryptor, AttachmentEncryptor, MediaEncryptionInfo};
use sha2::{Digest, Sha256};
use std::io::Read;

/// Largest media file downloaded, by default (`MATRIX_MAX_MEDIA_MB`
/// changes it; see [`crate::MatrixClient::with_max_media`]).
pub const MAX_MEDIA_BYTES: usize = 100 * 1024 * 1024;

fn crypto(message: impl Into<String>) -> MatrixError {
    MatrixError::Crypto(message.into())
}

/// Decode Matrix's unpadded (or padded) standard base64.
fn unpadded_base64(text: &str) -> Result<Vec<u8>, MatrixError> {
    base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(text.trim().trim_end_matches('='))
        .map_err(|e| crypto(format!("bad base64 in the attachment info: {e}")))
}

/// Decrypt an encrypted attachment. `file` is the event's `file` object.
/// Nothing is returned unless the ciphertext matches its hash.
pub fn decrypt_attachment(
    ciphertext: &[u8],
    file: &serde_json::Value,
) -> Result<Vec<u8>, MatrixError> {
    if file.get("v").and_then(|v| v.as_str()) != Some("v2") {
        return Err(crypto("unsupported encrypted attachment version (want v2)"));
    }
    let key = file
        .get("key")
        .ok_or_else(|| crypto("attachment has no key"))?;
    if key.get("alg").and_then(|v| v.as_str()) != Some("A256CTR")
        || key.get("kty").and_then(|v| v.as_str()) != Some("oct")
    {
        return Err(crypto("attachment key is not an A256CTR oct key"));
    }
    let expected = file
        .pointer("/hashes/sha256")
        .and_then(|v| v.as_str())
        .ok_or_else(|| crypto("attachment has no sha256 hash"))?;
    let expected = unpadded_base64(expected)?;
    if Sha256::digest(ciphertext).as_slice() != expected.as_slice() {
        return Err(crypto(
            "attachment hash mismatch: the file was altered or is not this event's",
        ));
    }
    let info: MediaEncryptionInfo = serde_json::from_value(file.clone())
        .map_err(|e| crypto(format!("attachment info: {e}")))?;
    let mut input = ciphertext;
    let mut decryptor =
        AttachmentDecryptor::new(&mut input, info).map_err(|e| crypto(e.to_string()))?;
    let mut plain = Vec::with_capacity(ciphertext.len());
    decryptor
        .read_to_end(&mut plain)
        .map_err(|e| crypto(format!("decrypt attachment: {e}")))?;
    Ok(plain)
}

/// Encrypt a file for an encrypted room: the ciphertext to upload, and the
/// `file` object for the event (add `url` once uploaded).
pub fn encrypt_attachment(plain: &[u8]) -> Result<(Vec<u8>, serde_json::Value), MatrixError> {
    let mut input = plain;
    let mut encryptor = AttachmentEncryptor::new(&mut input);
    let mut ciphertext = Vec::with_capacity(plain.len());
    encryptor
        .read_to_end(&mut ciphertext)
        .map_err(|e| crypto(format!("encrypt attachment: {e}")))?;
    let info = serde_json::to_value(encryptor.finish())
        .map_err(|e| crypto(format!("attachment info: {e}")))?;
    Ok((ciphertext, info))
}

/// `(server, media id)` from an `mxc://server/id` URI.
pub fn parse_mxc(uri: &str) -> Result<(&str, &str), MatrixError> {
    let rest = uri
        .strip_prefix("mxc://")
        .ok_or_else(|| MatrixError::Decode(format!("not an mxc:// URI: {uri}")))?;
    match rest.split_once('/') {
        Some((server, id))
            if !server.is_empty()
                && !id.is_empty()
                && !id.contains('/')
                && !server.contains('?') =>
        {
            Ok((server, id))
        }
        _ => Err(MatrixError::Decode(format!("malformed mxc:// URI: {uri}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The attachment test vector published with the Matrix Rust SDK.
    const VECTOR: &[u8] = &[
        179, 154, 118, 127, 186, 127, 110, 33, 203, 33, 33, 134, 67, 100, 173, 46, 235, 27, 215,
        172, 36, 26, 75, 47, 33, 160,
    ];

    fn vector_info() -> serde_json::Value {
        json!({
            "v": "v2",
            "url": "mxc://example.org/abc",
            "key": {
                "kty": "oct", "alg": "A256CTR", "ext": true,
                "k": "Voq2nkPme_x8no5-Tjq_laDAdxE6iDbxnlQXxwFPgE4",
                "key_ops": ["decrypt", "encrypt"]
            },
            "iv": "i0DovxYdJEcAAAAAAAAAAA",
            "hashes": {"sha256": "ANdt819a8bZl4jKy3Z+jcqtiNICa2y0AW4BBJ/iQRAU"}
        })
    }

    #[test]
    fn decrypts_the_known_vector() {
        let plain = decrypt_attachment(VECTOR, &vector_info()).unwrap();
        assert_eq!(plain, b"It's a secret to everybody");
    }

    #[test]
    fn a_tampered_file_is_refused_before_decrypting() {
        let mut altered = VECTOR.to_vec();
        altered[0] ^= 1;
        let err = decrypt_attachment(&altered, &vector_info()).unwrap_err();
        assert!(err.to_string().contains("hash mismatch"), "{err}");
        let mut wrong_version = vector_info();
        wrong_version["v"] = json!("v1");
        assert!(decrypt_attachment(VECTOR, &wrong_version).is_err());
        let mut wrong_alg = vector_info();
        wrong_alg["key"]["alg"] = json!("A128CBC");
        assert!(decrypt_attachment(VECTOR, &wrong_alg).is_err());
    }

    #[test]
    fn encrypt_then_decrypt_round_trips() {
        let plain = b"OggS voice note bytes".to_vec();
        let (ciphertext, mut info) = encrypt_attachment(&plain).unwrap();
        assert_ne!(ciphertext, plain);
        assert_eq!(info["v"], "v2");
        assert_eq!(info["key"]["alg"], "A256CTR");
        info["url"] = json!("mxc://example.org/up");
        assert_eq!(decrypt_attachment(&ciphertext, &info).unwrap(), plain);
    }

    #[test]
    fn mxc_uris() {
        assert_eq!(
            parse_mxc("mxc://example.org/abc").unwrap(),
            ("example.org", "abc")
        );
        assert!(parse_mxc("https://example.org/abc").is_err());
        assert!(parse_mxc("mxc://example.org/").is_err());
        assert!(parse_mxc("mxc://example.org/a/b").is_err());
    }
}
