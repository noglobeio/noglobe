//! TOTP (RFC 6238 over RFC 4226 HOTP): SHA-1, 6 digits, 30-second steps,
//! ±1 step of clock skew, replay of an already used step rejected.

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop};

pub const STEP_SECONDS: u64 = 30;
pub const DIGITS: u32 = 6;
/// Accepted clock skew, in steps, on each side.
pub const SKEW_STEPS: u64 = 1;
pub const SECRET_LEN: usize = 20;

/// A TOTP shared secret. Zeroized on drop.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct TotpSecret(Vec<u8>);

impl std::fmt::Debug for TotpSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TotpSecret(..)")
    }
}

impl TotpSecret {
    /// A new random 160-bit secret.
    #[must_use]
    pub fn generate() -> Self {
        Self(crate::token::random_bytes::<SECRET_LEN>().to_vec())
    }

    #[must_use]
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Base32 (no padding), as typed into authenticator apps.
    #[must_use]
    pub fn to_base32(&self) -> String {
        data_encoding::BASE32_NOPAD.encode(&self.0)
    }

    /// `otpauth://` URI for QR codes. `issuer` and `account` are
    /// percent-encoded.
    #[must_use]
    pub fn provisioning_uri(&self, issuer: &str, account: &str) -> String {
        let (i, a) = (pct(issuer), pct(account));
        format!(
            "otpauth://totp/{i}:{a}?secret={}&issuer={i}&algorithm=SHA1&digits={DIGITS}&period={STEP_SECONDS}",
            self.to_base32()
        )
    }
}

fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// RFC 4226 HOTP value for `counter`, truncated to `digits`.
#[must_use]
pub fn hotp(key: &[u8], counter: u64, digits: u32) -> u32 {
    #[allow(clippy::expect_used)]
    let mut mac =
        <Hmac<Sha1> as KeyInit>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(&counter.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let off = (h[h.len() - 1] & 0x0f) as usize;
    let bin = (u32::from(h[off]) & 0x7f) << 24
        | u32::from(h[off + 1]) << 16
        | u32::from(h[off + 2]) << 8
        | u32::from(h[off + 3]);
    bin % 10u32.pow(digits)
}

/// The code for a Unix time, as a zero-padded string.
#[must_use]
pub fn code_at(secret: &TotpSecret, unix_seconds: u64) -> String {
    format!(
        "{:0width$}",
        hotp(&secret.0, unix_seconds / STEP_SECONDS, DIGITS),
        width = DIGITS as usize
    )
}

/// Verify `code` at `unix_seconds`. `last_used_step` is the step of the last
/// accepted code for this device (replay protection). Returns the accepted
/// step, which the caller must persist, or `None`.
#[must_use]
pub fn verify(
    secret: &TotpSecret,
    code: &str,
    unix_seconds: u64,
    last_used_step: Option<u64>,
) -> Option<u64> {
    let code = code.trim();
    if code.len() != DIGITS as usize || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let now = unix_seconds / STEP_SECONDS;
    let mut accepted = None;
    // Check every candidate step (no early exit) to keep timing uniform.
    for step in now.saturating_sub(SKEW_STEPS)..=now + SKEW_STEPS {
        let expected = format!(
            "{:0width$}",
            hotp(&secret.0, step, DIGITS),
            width = DIGITS as usize
        );
        let fresh = last_used_step.is_none_or(|l| step > l);
        if bool::from(expected.as_bytes().ct_eq(code.as_bytes())) && fresh && accepted.is_none() {
            accepted = Some(step);
        }
    }
    accepted
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 4226 Appendix D.
    #[test]
    fn rfc4226_vectors() {
        let key = b"12345678901234567890";
        let expected = [
            755224, 287082, 359152, 969429, 338314, 254676, 287922, 162583, 399871, 520489,
        ];
        for (c, e) in expected.iter().enumerate() {
            assert_eq!(hotp(key, c as u64, 6), *e, "counter {c}");
        }
    }

    /// RFC 6238 Appendix B, SHA-1 column (8 digits).
    #[test]
    fn rfc6238_vectors() {
        let key = b"12345678901234567890";
        let cases = [
            (59u64, 94287082u32),
            (1111111109, 7081804),
            (1111111111, 14050471),
            (1234567890, 89005924),
            (2000000000, 69279037),
            (20000000000, 65353130),
        ];
        for (t, e) in cases {
            assert_eq!(hotp(key, t / 30, 8), e, "time {t}");
        }
    }

    #[test]
    fn skew_and_replay() {
        let s = TotpSecret::generate();
        let t = 1_800_000_000;
        let code = code_at(&s, t);
        let step = verify(&s, &code, t, None).unwrap();
        assert_eq!(step, t / 30);
        // Same code again is a replay.
        assert_eq!(verify(&s, &code, t, Some(step)), None);
        // Previous-step code accepted within skew, older not.
        let prev = code_at(&s, t - 30);
        assert!(verify(&s, &prev, t, None).is_some());
        let old = code_at(&s, t - 90);
        assert_eq!(verify(&s, &old, t, None), None);
        // Malformed input.
        assert_eq!(verify(&s, "12345", t, None), None);
        assert_eq!(verify(&s, "abcdef", t, None), None);
    }

    #[test]
    fn uri() {
        let s = TotpSecret::from_bytes(b"12345678901234567890".to_vec());
        let u = s.provisioning_uri("noglobe", "alice@example");
        assert!(u.starts_with(
            "otpauth://totp/noglobe:alice%40example?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
        ));
    }
}
