//! TOTP against the RFC 6238 and RFC 4226 test vectors, and otpauth parsing.

use oscar_vault::Totp;
use oscar_vault::totp::{Algorithm, base32_encode, hotp};

const SEED_SHA1: &[u8] = b"12345678901234567890";
const SEED_SHA256: &[u8] = b"12345678901234567890123456789012";
const SEED_SHA512: &[u8] = b"1234567890123456789012345678901234567890123456789012345678901234";

#[test]
fn rfc6238_appendix_b_vectors() {
    // (time, SHA-1, SHA-256, SHA-512), 8 digits, 30-second steps.
    let vectors: [(u64, &str, &str, &str); 6] = [
        (59, "94287082", "46119246", "90693936"),
        (1111111109, "07081804", "68084774", "25091201"),
        (1111111111, "14050471", "67062674", "99943326"),
        (1234567890, "89005924", "91819424", "93441116"),
        (2000000000, "69279037", "90698825", "38618901"),
        (20000000000, "65353130", "77737706", "47863826"),
    ];
    let sha1 = Totp::new(SEED_SHA1.to_vec(), Algorithm::Sha1, 8, 30).unwrap();
    let sha256 = Totp::new(SEED_SHA256.to_vec(), Algorithm::Sha256, 8, 30).unwrap();
    let sha512 = Totp::new(SEED_SHA512.to_vec(), Algorithm::Sha512, 8, 30).unwrap();
    for (time, a, b, c) in vectors {
        assert_eq!(sha1.code_at(time).expose(), a, "SHA-1 at {time}");
        assert_eq!(sha256.code_at(time).expose(), b, "SHA-256 at {time}");
        assert_eq!(sha512.code_at(time).expose(), c, "SHA-512 at {time}");
    }
}

#[test]
fn rfc4226_hotp_vectors() {
    let expected = [
        755224, 287082, 359152, 969429, 338314, 254676, 287922, 162583, 399871, 520489,
    ];
    for (counter, want) in expected.iter().enumerate() {
        assert_eq!(hotp(SEED_SHA1, counter as u64, 6, Algorithm::Sha1), *want);
    }
}

#[test]
fn defaults_are_sha1_six_digits_thirty_seconds() {
    // The RFC seed as a base32 setup key, the way a site shows it.
    let key = base32_encode(SEED_SHA1);
    assert_eq!(key, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
    let totp = Totp::parse(&key.to_lowercase()).unwrap();
    assert_eq!(totp.algorithm, Algorithm::Sha1);
    assert_eq!(totp.digits, 6);
    assert_eq!(totp.period, 30);
    // 6-digit code = last six digits of the 8-digit vector.
    assert_eq!(totp.code_at(59).expose(), "287082");
    assert_eq!(totp.code_at(1111111109).expose(), "081804");
    // Codes keep their leading zeros.
    assert_eq!(totp.code_at(1111111109).expose().len(), 6);
    let (now, left) = totp.now();
    assert_eq!(now.expose().len(), 6);
    assert!((1..=30).contains(&left));
    // Grouped the way sites print it.
    assert!(Totp::parse("GEZD GNBV GY3T QOJQ GEZD GNBV GY3T QOJQ").is_ok());
}

#[test]
fn otpauth_uris() {
    let uri = "otpauth://totp/Example:alice@example.com?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=Example";
    let totp = Totp::parse(uri).unwrap();
    assert_eq!(
        (totp.algorithm, totp.digits, totp.period),
        (Algorithm::Sha1, 6, 30)
    );
    assert_eq!(totp.code_at(59).expose(), "287082");

    let sha256 = format!(
        "otpauth://totp/x?secret={}&algorithm=SHA256&digits=8&period=30",
        base32_encode(SEED_SHA256)
    );
    let totp = Totp::parse(&sha256).unwrap();
    assert_eq!(totp.algorithm, Algorithm::Sha256);
    assert_eq!(totp.code_at(1234567890).expose(), "91819424");

    let sixty = format!(
        "OTPAUTH://TOTP/Label?period=60&secret={}",
        base32_encode(SEED_SHA1)
    );
    assert_eq!(Totp::parse(&sixty).unwrap().period, 60);

    for (bad, why) in [
        (
            "otpauth://hotp/x?secret=GEZDGNBVGY3TQOJQ&counter=1",
            "counter-based",
        ),
        ("otpauth://totp/x?issuer=Nope", "no secret"),
        (
            "otpauth://totp/x?secret=GEZDGNBVGY3TQOJQGEZD&algorithm=MD5",
            "unsupported algorithm",
        ),
        (
            "otpauth://totp/x?secret=GEZDGNBVGY3TQOJQGEZD&digits=12",
            "6 to 8 digits",
        ),
        ("otpauth://totp/x?secret=MZXW6", "too short"),
        ("not base32 at all!", "not base32"),
    ] {
        let err = Totp::parse(bad).unwrap_err();
        assert!(err.contains(why), "{bad}: {err}");
    }
    // Debug never shows the key.
    let shown = format!("{:?}", Totp::parse(uri).unwrap());
    assert!(!shown.contains("GEZD"), "{shown}");
}
