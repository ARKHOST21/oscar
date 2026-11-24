//! Time-based one-time passwords (RFC 6238, on HOTP from RFC 4226).
//!
//! Defaults are what authenticator apps use: SHA-1, 6 digits, 30 seconds.
//! A secret is given as base32 (the "setup key" a site shows) or as an
//! `otpauth://totp/…` URI, which may also choose SHA-256/SHA-512, 7-8 digits
//! or another period.

use hmac::{Hmac, KeyInit, Mac};
use oscar_core::Secret;
use std::fmt;
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algorithm {
    Sha1,
    Sha256,
    Sha512,
}

impl Algorithm {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sha1 => "SHA1",
            Self::Sha256 => "SHA256",
            Self::Sha512 => "SHA512",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_uppercase().replace('-', "").as_str() {
            "SHA1" => Some(Self::Sha1),
            "SHA256" => Some(Self::Sha256),
            "SHA512" => Some(Self::Sha512),
            _ => None,
        }
    }
}

/// An authenticator key. `Debug` never shows the key; the bytes are wiped
/// on drop.
#[derive(Clone)]
pub struct Totp {
    key: Zeroizing<Vec<u8>>,
    pub algorithm: Algorithm,
    pub digits: u32,
    pub period: u64,
}

impl fmt::Debug for Totp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Totp(***, {}, {} digits, {}s)",
            self.algorithm.name(),
            self.digits,
            self.period
        )
    }
}

/// Shorter keys are almost certainly a typo (RFC 4226 asks for 128 bits;
/// 80 is the least services hand out).
const MIN_KEY_BYTES: usize = 10;

impl Totp {
    /// From raw key bytes, with explicit parameters.
    pub fn new(
        key: Vec<u8>,
        algorithm: Algorithm,
        digits: u32,
        period: u64,
    ) -> Result<Self, String> {
        let key = Zeroizing::new(key);
        if key.len() < MIN_KEY_BYTES {
            return Err(format!(
                "the authenticator key is too short ({} bytes; at least {MIN_KEY_BYTES})",
                key.len()
            ));
        }
        if !(6..=8).contains(&digits) {
            return Err(format!("codes must have 6 to 8 digits, not {digits}"));
        }
        if !(1..=600).contains(&period) {
            return Err(format!(
                "the code period must be 1-600 seconds, not {period}"
            ));
        }
        Ok(Self {
            key,
            algorithm,
            digits,
            period,
        })
    }

    /// A base32 setup key (spaces, dashes and lower case are fine) or an
    /// `otpauth://totp/…` URI.
    pub fn parse(input: &str) -> Result<Self, String> {
        let input = input.trim();
        if input.to_ascii_lowercase().starts_with("otpauth://") {
            return Self::parse_uri(input);
        }
        Self::new(base32_decode(input)?, Algorithm::Sha1, 6, 30)
    }

    fn parse_uri(input: &str) -> Result<Self, String> {
        let url = url::Url::parse(input).map_err(|_| "not a valid otpauth:// URI".to_string())?;
        match url.host_str().map(str::to_ascii_lowercase).as_deref() {
            Some("totp") => {}
            Some("hotp") => {
                return Err(
                    "counter-based codes (otpauth://hotp) are not supported; use a time-based \
                     (totp) key"
                        .into(),
                );
            }
            _ => return Err("an otpauth URI must be otpauth://totp/…".into()),
        }
        let mut secret: Option<Zeroizing<String>> = None;
        let mut algorithm = Algorithm::Sha1;
        let mut digits = 6;
        let mut period = 30;
        for (key, value) in url.query_pairs() {
            match key.to_ascii_lowercase().as_str() {
                "secret" => secret = Some(Zeroizing::new(value.into_owned())),
                "algorithm" => {
                    algorithm = Algorithm::parse(&value).ok_or_else(|| {
                        format!("unsupported algorithm '{value}' (SHA1, SHA256 or SHA512)")
                    })?
                }
                "digits" => {
                    digits = value
                        .parse()
                        .map_err(|_| format!("digits must be a number, not '{value}'"))?
                }
                "period" => {
                    period = value
                        .parse()
                        .map_err(|_| format!("period must be a number of seconds, not '{value}'"))?
                }
                _ => {}
            }
        }
        let secret = secret.ok_or("the otpauth URI has no secret= parameter")?;
        Self::new(base32_decode(&secret)?, algorithm, digits, period)
    }

    /// The key as unpadded base32, for storage.
    pub fn key_base32(&self) -> Secret {
        let mut text = base32_encode(&self.key);
        let secret = Secret::new(text.clone());
        text.zeroize();
        secret
    }

    /// The code valid at `unix` seconds.
    pub fn code_at(&self, unix: u64) -> Secret {
        let counter = unix / self.period;
        let value = hotp(&self.key, counter, self.digits, self.algorithm);
        Secret::new(format!("{value:0width$}", width = self.digits as usize))
    }

    /// The code valid now, and the seconds it stays valid.
    pub fn now(&self) -> (Secret, u64) {
        let unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        (self.code_at(unix), self.period - unix % self.period)
    }
}

fn mac_bytes<M: Mac + KeyInit>(key: &[u8], message: &[u8]) -> Zeroizing<Vec<u8>> {
    let mut mac = <M as KeyInit>::new_from_slice(key).expect("HMAC takes keys of any length");
    mac.update(message);
    Zeroizing::new(mac.finalize().into_bytes().to_vec())
}

/// HOTP (RFC 4226): the truncated HMAC of the counter, `digits` long.
pub fn hotp(key: &[u8], counter: u64, digits: u32, algorithm: Algorithm) -> u32 {
    let message = counter.to_be_bytes();
    let hash = match algorithm {
        Algorithm::Sha1 => mac_bytes::<Hmac<sha1::Sha1>>(key, &message),
        Algorithm::Sha256 => mac_bytes::<Hmac<sha2::Sha256>>(key, &message),
        Algorithm::Sha512 => mac_bytes::<Hmac<sha2::Sha512>>(key, &message),
    };
    let offset = (hash[hash.len() - 1] & 0x0f) as usize;
    let binary = (u32::from(hash[offset]) & 0x7f) << 24
        | u32::from(hash[offset + 1]) << 16
        | u32::from(hash[offset + 2]) << 8
        | u32::from(hash[offset + 3]);
    binary % 10u32.pow(digits)
}

const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// RFC 4648 base32, forgiving about case, spaces, dashes and padding.
pub fn base32_decode(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len() * 5 / 8);
    let mut buffer: u64 = 0;
    let mut bits = 0u32;
    for c in input.chars() {
        if c.is_whitespace() || c == '-' || c == '=' {
            continue;
        }
        let upper = c.to_ascii_uppercase() as u8;
        let Some(value) = BASE32.iter().position(|b| *b == upper) else {
            buffer.zeroize();
            out.zeroize();
            return Err("the authenticator key is not base32 (letters A-Z and digits 2-7)".into());
        };
        buffer = (buffer << 5) | value as u64;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    buffer.zeroize();
    if out.is_empty() {
        return Err("the authenticator key is empty".into());
    }
    Ok(out)
}

/// Unpadded RFC 4648 base32.
pub fn base32_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let mut buffer: u64 = 0;
    let mut bits = 0u32;
    for byte in bytes {
        buffer = (buffer << 8) | u64::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(BASE32[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(BASE32[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    buffer.zeroize();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base32_round_trips() {
        for bytes in [&b"f"[..], b"fo", b"foo", b"foob", b"fooba", b"foobar"] {
            assert_eq!(base32_decode(&base32_encode(bytes)).unwrap(), bytes);
        }
        assert_eq!(base32_encode(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32_decode("mzxw 6ytb-oi======").unwrap(), b"foobar");
        assert!(base32_decode("MZXW1").is_err(), "1 is not base32");
    }
}
