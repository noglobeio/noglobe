//! Random tokens, digests and recovery codes.

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Fill `buf` from the operating system CSPRNG.
///
/// # Panics
/// If the OS random source fails, which leaves no safe way to continue.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    #[allow(clippy::expect_used)]
    getrandom::fill(&mut buf).expect("operating system random source failed");
    buf
}

/// A 256-bit bearer token, URL-safe base64 without padding (43 chars).
#[must_use]
pub fn new_token() -> String {
    data_encoding::BASE64URL_NOPAD.encode(&random_bytes::<32>())
}

/// SHA-256 of a token; only this digest is ever stored.
#[must_use]
pub fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// Constant-time comparison of two digests.
#[must_use]
pub fn digest_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.ct_eq(b).into()
}

/// Ten single-use MFA recovery codes, formatted `xxxxx-xxxxx` (base32,
/// 50 bits each). Store only their [`digest`]s (after [`normalize_code`]).
#[must_use]
pub fn recovery_codes() -> Vec<String> {
    (0..10)
        .map(|_| {
            let raw = data_encoding::BASE32_NOPAD
                .encode(&random_bytes::<7>())
                .to_ascii_lowercase();
            format!("{}-{}", &raw[..5], &raw[5..10])
        })
        .collect()
}

/// Canonical form of a user-typed recovery code.
#[must_use]
pub fn normalize_code(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// An S3-style access key id: `NK` + 18 base32 chars (20 total).
#[must_use]
pub fn new_access_key_id() -> String {
    let raw = data_encoding::BASE32_NOPAD.encode(&random_bytes::<12>());
    format!("NK{}", &raw[..18])
}

/// An S3-style secret access key: 40 chars of base64 alphabet.
#[must_use]
pub fn new_secret_key() -> String {
    data_encoding::BASE64.encode(&random_bytes::<30>())
}

/// CSRF token bound to a session: `base64url(HMAC-SHA256(key, "csrf" ‖
/// session digest))`. Recomputable from the session, so nothing extra is
/// stored, and useless for any other session.
#[must_use]
pub fn csrf_token(key: &[u8; 32], session_digest: &[u8; 32]) -> String {
    #[allow(clippy::expect_used)]
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(b"csrf\0");
    mac.update(session_digest);
    data_encoding::BASE64URL_NOPAD.encode(&mac.finalize().into_bytes())
}

/// Constant-time string comparison.
#[must_use]
pub fn str_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes() {
        assert_eq!(new_token().len(), 43);
        assert_ne!(new_token(), new_token());
        let id = new_access_key_id();
        assert_eq!(id.len(), 20);
        assert!(id.starts_with("NK"));
        assert_eq!(new_secret_key().len(), 40);
        let codes = recovery_codes();
        assert_eq!(codes.len(), 10);
        assert!(
            codes
                .iter()
                .all(|c| c.len() == 11 && c.as_bytes()[5] == b'-')
        );
        assert_eq!(normalize_code(" ABCDE-fghij "), "abcdefghij");
    }

    #[test]
    fn csrf() {
        let k = [3u8; 32];
        let a = csrf_token(&k, &[1; 32]);
        assert_eq!(a, csrf_token(&k, &[1; 32]));
        assert_ne!(a, csrf_token(&k, &[2; 32]));
        assert_ne!(a, csrf_token(&[4u8; 32], &[1; 32]));
        assert!(str_eq(&a, &a.clone()));
        assert!(!str_eq(&a, "x"));
    }

    #[test]
    fn digests() {
        let t = new_token();
        assert!(digest_eq(&digest(&t), &digest(&t)));
        assert!(!digest_eq(&digest(&t), &digest("other")));
    }
}
