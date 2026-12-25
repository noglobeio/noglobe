//! Console passwords: Argon2id hashing and the password policy
//! (NIST SP 800-63B: length, no composition rules, common-password list).

use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::{Algorithm, Argon2, Params, Version};

pub const MIN_LEN: usize = 12;
pub const MAX_LEN: usize = 256;

/// Argon2id parameters (console-and-iam.md §2). Stored inside each PHC hash
/// string, so they can be raised later without invalidating old hashes.
pub const M_COST_KIB: u32 = 64 * 1024;
pub const T_COST: u32 = 3;
pub const P_COST: u32 = 1;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PasswordError {
    #[error("password must be at least {MIN_LEN} characters")]
    TooShort,
    #[error("password must be at most {MAX_LEN} characters")]
    TooLong,
    #[error("password is too common")]
    TooCommon,
    #[error("password must not contain the user name")]
    ContainsUserName,
    #[error("password hashing failed: {0}")]
    Hash(String),
}

/// Hashing parameters; tests use [`HashParams::fast_for_tests`].
#[derive(Debug, Clone, Copy)]
pub struct HashParams {
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

impl Default for HashParams {
    fn default() -> Self {
        Self {
            m_cost_kib: M_COST_KIB,
            t_cost: T_COST,
            p_cost: P_COST,
        }
    }
}

impl HashParams {
    /// Minimal cost. Never use outside tests.
    #[must_use]
    pub const fn fast_for_tests() -> Self {
        Self {
            m_cost_kib: 8,
            t_cost: 1,
            p_cost: 1,
        }
    }

    fn argon2(&self) -> Result<Argon2<'static>, PasswordError> {
        let params = Params::new(self.m_cost_kib, self.t_cost, self.p_cost, None)
            .map_err(|e| PasswordError::Hash(e.to_string()))?;
        Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
    }
}

/// Check a new password against the policy.
pub fn check_policy(password: &str, user_name: &str) -> Result<(), PasswordError> {
    let len = password.chars().count();
    if len < MIN_LEN {
        return Err(PasswordError::TooShort);
    }
    if len > MAX_LEN {
        return Err(PasswordError::TooLong);
    }
    let lower = password.to_lowercase();
    if user_name.len() >= 3 && lower.contains(&user_name.to_lowercase()) {
        return Err(PasswordError::ContainsUserName);
    }
    let distinct: std::collections::HashSet<char> = lower.chars().collect();
    // Core = the password without leading/trailing digits and symbols, so
    // "Password2024!" and "!!qwerty123" are caught.
    let core = lower.trim_matches(|c: char| !c.is_alphabetic());
    if distinct.len() < 4 || COMMON.iter().any(|c| lower == *c || core == *c) {
        return Err(PasswordError::TooCommon);
    }
    Ok(())
}

/// Hash a password into a PHC string (`$argon2id$v=19$m=…,t=…,p=…$salt$hash`).
pub fn hash(password: &str, params: HashParams) -> Result<String, PasswordError> {
    let salt = crate::token::random_bytes::<16>();
    let hashed: PasswordHash = params
        .argon2()?
        .hash_password_with_salt(password.as_bytes(), &salt)
        .map_err(|e| PasswordError::Hash(e.to_string()))?;
    Ok(hashed.to_string())
}

/// Verify a password against a stored PHC string (parameters come from the
/// string). Malformed hashes verify as false.
#[must_use]
pub fn verify(password: &str, phc: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// A hash to verify against when the user does not exist, so that response
/// time does not reveal whether an account exists.
pub fn dummy_hash(params: HashParams) -> Result<String, PasswordError> {
    hash("noglobe-dummy-password-for-timing", params)
}

/// Very common passwords and stems (lower case). Deliberately small; a
/// larger list is planned (M12). Matching also rejects these wrapped in
/// digits or symbols (e.g. "password2024!").
const COMMON: &[&str] = &[
    "password",
    "passw0rd",
    "p@ssw0rd",
    "p@ssword",
    "123456789",
    "1234567890",
    "12345678",
    "qwertyuiop",
    "qwerty123",
    "1q2w3e4r",
    "1qaz2wsx",
    "zaq12wsx",
    "iloveyou",
    "letmein",
    "welcome",
    "admin",
    "administrator",
    "changeme",
    "trustno1",
    "football",
    "baseball",
    "superman",
    "batman",
    "dragon",
    "monkey",
    "master",
    "sunshine",
    "princess",
    "shadow",
    "michael",
    "jennifer",
    "starwars",
    "whatever",
    "qazwsx",
    "asdfghjkl",
    "zxcvbnm",
    "secret",
    "default",
    "minioadmin",
    "rootroot",
    "toor",
    "noglobe",
    "computer",
    "internet",
    "abc123",
    "abcdefgh",
    "abcd1234",
    "aaaaaaaa",
    "11111111",
    "00000000",
    "87654321",
    "q1w2e3r4",
    "access",
    "login",
    "hello",
    "freedom",
    "mustang",
    "summer",
    "winter",
    "autumn",
    "spring",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_and_verify() {
        let p = HashParams::fast_for_tests();
        let h = hash("correct horse battery staple", p).unwrap();
        assert!(h.starts_with("$argon2id$v=19$"));
        assert!(verify("correct horse battery staple", &h));
        assert!(!verify("correct horse battery stapl", &h));
        assert!(!verify("x", "not-a-hash"));
        // Salted: same password, different hash.
        assert_ne!(h, hash("correct horse battery staple", p).unwrap());
    }

    #[test]
    fn default_params_are_recorded_in_hash() {
        let h = hash("correct horse battery staple", HashParams::default()).unwrap();
        assert!(h.contains("m=65536,t=3,p=1"), "{h}");
        assert!(verify("correct horse battery staple", &h));
    }

    #[test]
    fn policy() {
        assert_eq!(check_policy("short", "bob"), Err(PasswordError::TooShort));
        assert_eq!(
            check_policy(&"x".repeat(257), "bob"),
            Err(PasswordError::TooLong)
        );
        assert_eq!(
            check_policy("password2024!", "bob"),
            Err(PasswordError::TooCommon)
        );
        assert_eq!(
            check_policy("aaaaaaaaaaaaaaaa", "bob"),
            Err(PasswordError::TooCommon)
        );
        assert_eq!(
            check_policy("my-alice-is-great", "alice"),
            Err(PasswordError::ContainsUserName)
        );
        assert!(check_policy("correct horse battery staple", "alice").is_ok());
        assert!(check_policy("ünïcødé pässwörd ok", "alice").is_ok());
    }
}
