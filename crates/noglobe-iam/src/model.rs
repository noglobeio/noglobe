//! IAM records as stored in the metadata engine (console-and-iam.md §2,
//! data-model.md §6.1). Names are validated here; storage layout lives in
//! `noglobe-meta`.
//!
//! Stored with postcard (positional): never use internally tagged enums and
//! only append fields together with a schema version bump.

use std::collections::{BTreeMap, BTreeSet};

use noglobe_core::time::Timestamp;
use serde::{Deserialize, Serialize};

/// Maximum active+inactive personal access keys per user (rotation).
pub const MAX_PERSONAL_KEYS: usize = 2;
/// Maximum stored versions per managed policy (as in AWS).
pub const MAX_POLICY_VERSIONS: usize = 5;
pub const ROOT_USER: &str = "root";

/// Structural rule for user, group and policy names, enforced when a command
/// is applied: 1..=64 characters, ASCII limited to `[A-Za-z0-9+=,.@_-]`, no
/// white space or control characters.
///
/// Every replica must reach the same verdict, so nothing here may depend on
/// a Unicode table that changes between versions. [`new_name`] is stricter.
pub fn validate_name(kind: &str, name: &str) -> Result<(), String> {
    let allowed = |c: char| match c {
        c if c.is_ascii() => c.is_ascii_alphanumeric() || "+=,.@_-".contains(c),
        // C1 controls, spaces, bidirectional and zero-width formatting,
        // private use, byte order mark, replacement character.
        '\u{80}'..='\u{a0}'
        | '\u{ad}'
        | '\u{1680}'
        | '\u{2000}'..='\u{206f}'
        | '\u{3000}'
        | '\u{e000}'..='\u{f8ff}'
        | '\u{feff}'
        | '\u{fff0}'..='\u{ffff}'
        | '\u{e0000}'.. => false,
        _ => true,
    };
    if (1..=64).contains(&name.chars().count()) && name.chars().all(allowed) {
        Ok(())
    } else {
        Err(format!(
            "invalid {kind} name {name:?}: 1-64 letters (of any alphabet), digits and + = , . @ _ -"
        ))
    }
}

/// Canonical form of a name typed by a person: the same visible name must
/// always be the same bytes, however the keyboard composes it.
#[must_use]
pub fn normalize_name(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.nfc().collect()
}

/// Validate the name of something about to be created and return its
/// canonical form. Beyond [`validate_name`] it accepts only letters and
/// digits outside ASCII, and refuses names that mix alphabets, such as
/// "admin" with a Cyrillic "а", which could pass for another account.
pub fn new_name(kind: &str, name: &str) -> Result<String, String> {
    use unicode_security::MixedScript;
    let name = normalize_name(name);
    validate_name(kind, &name)?;
    if let Some(c) = name.chars().find(|c| {
        !c.is_ascii() && !c.is_alphanumeric() && !unicode_normalization::char::is_combining_mark(*c)
    }) {
        return Err(format!(
            "invalid {kind} name {name:?}: {c:?} is not a letter or digit"
        ));
    }
    if !name.as_str().is_single_script() {
        return Err(format!(
            "invalid {kind} name {name:?}: it mixes letters of different alphabets"
        ));
    }
    Ok(name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserStatus {
    Active,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MfaKind {
    Totp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MfaDevice {
    pub id: String,
    pub kind: MfaKind,
    /// Sealed with [`crate::secret::seal`], purpose [`TOTP_PURPOSE`], owner = user name.
    pub sealed_secret: Vec<u8>,
    pub created_at: Timestamp,
    /// Last accepted TOTP step (replay protection).
    pub last_step: Option<u64>,
}

pub const TOTP_PURPOSE: &str = "totp";
pub const ACCESS_KEY_PURPOSE: &str = "access-key";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserRecord {
    pub name: String,
    pub is_root: bool,
    pub status: UserStatus,
    pub created_at: Timestamp,
    /// Argon2id PHC string; `None` = no console login.
    pub password_hash: Option<String>,
    pub password_changed_at: Option<Timestamp>,
    pub mfa_devices: Vec<MfaDevice>,
    /// SHA-256 digests of unused recovery codes.
    pub recovery_codes: Vec<[u8; 32]>,
    pub groups: BTreeSet<String>,
    pub policies: BTreeSet<String>,
    /// Inline policies: name → JSON document.
    pub inline_policies: BTreeMap<String, String>,
    /// Recent failed console logins (pruned to the lockout window).
    pub failed_logins: Vec<Timestamp>,
    pub locked_until: Option<Timestamp>,
}

impl UserRecord {
    #[must_use]
    pub fn new(name: &str, created_at: Timestamp) -> Self {
        Self {
            name: name.to_string(),
            is_root: false,
            status: UserStatus::Active,
            created_at,
            password_hash: None,
            password_changed_at: None,
            mfa_devices: Vec::new(),
            recovery_codes: Vec::new(),
            groups: BTreeSet::new(),
            policies: BTreeSet::new(),
            inline_policies: BTreeMap::new(),
            failed_logins: Vec::new(),
            locked_until: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupRecord {
    pub name: String,
    pub created_at: Timestamp,
    pub members: BTreeSet<String>,
    pub policies: BTreeSet<String>,
    pub inline_policies: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyVersion {
    pub created_at: Timestamp,
    pub document: String,
}

/// A managed policy. The last version is the default one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyRecord {
    pub name: String,
    pub builtin: bool,
    pub created_at: Timestamp,
    pub versions: Vec<PolicyVersion>,
}

impl PolicyRecord {
    #[must_use]
    pub fn current(&self) -> Option<&str> {
        self.versions.last().map(|v| v.document.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyStatus {
    Active,
    Inactive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessKeyRecord {
    pub access_key_id: String,
    pub owner: String,
    /// Sealed with purpose [`ACCESS_KEY_PURPOSE`], owner = access key id.
    pub sealed_secret: Vec<u8>,
    pub status: KeyStatus,
    pub created_at: Timestamp,
    pub expires_at: Option<Timestamp>,
    /// Service accounts: a session policy that can only narrow the owner's
    /// permissions. `None` = personal access key.
    pub session_policy: Option<String>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    /// SHA-256 of the session token.
    pub digest: [u8; 32],
    /// SHA-256 of the session's CSRF token.
    pub csrf_digest: [u8; 32],
    pub user: String,
    pub created_at: Timestamp,
    /// Updated at most once per [`SESSION_TOUCH_INTERVAL_NANOS`].
    pub last_seen: Timestamp,
    /// Absolute expiry.
    pub expires_at: Timestamp,
    pub mfa_satisfied: bool,
    pub source_ip: String,
    pub user_agent: String,
}

/// Granularity of session idle tracking (limits Raft writes per request).
pub const SESSION_TOUCH_INTERVAL_NANOS: i64 = 60 * 1_000_000_000;

/// Purpose under which OIDC client secrets are sealed.
pub const OIDC_SECRET_PURPOSE: &str = "oidc-client-secret";

/// Provider ids appear in URLs: 1..=32 chars of `[a-z0-9-]`, no `-` at the ends.
pub fn validate_provider_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty()
        && id.len() <= 32
        && !id.starts_with('-')
        && !id.ends_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid provider id {id:?}: 1-32 characters of a-z 0-9 and -"
        ))
    }
}

/// An OpenID Connect provider users can sign in with (ADR-015).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityProviderRecord {
    pub id: String,
    /// Shown on the sign-in button.
    pub display_name: String,
    pub enabled: bool,
    pub issuer: String,
    pub client_id: String,
    /// Sealed with [`crate::secret::seal`], purpose [`OIDC_SECRET_PURPOSE`],
    /// owner = [`Self::secret_owner`]. `None` = public client (PKCE only).
    pub sealed_client_secret: Option<Vec<u8>>,
    /// Requested in addition to `openid`.
    pub scopes: Vec<String>,
    pub username_claim: String,
    pub groups_claim: Option<String>,
    /// Provider group → local groups.
    pub group_mappings: BTreeMap<String, BTreeSet<String>>,
    /// Local groups given to everyone who signs in through this provider.
    pub default_groups: BTreeSet<String>,
    /// Create a local user at the first sign-in.
    pub create_users: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl IdentityProviderRecord {
    /// Binds the sealed client secret to the issuer it was entered for, so it
    /// can never be sent to a different one.
    #[must_use]
    pub fn secret_owner(id: &str, issuer: &str) -> Vec<u8> {
        [id.as_bytes(), b"\0", issuer.as_bytes()].concat()
    }

    /// Every local group this provider can put a user into.
    #[must_use]
    pub fn local_groups(&self) -> BTreeSet<&str> {
        self.group_mappings
            .values()
            .flatten()
            .chain(&self.default_groups)
            .map(String::as_str)
            .collect()
    }

    /// Local groups for a user whose provider groups are `external`.
    #[must_use]
    pub fn map_groups(&self, external: &BTreeSet<String>) -> BTreeSet<String> {
        let mut out = self.default_groups.clone();
        for g in external {
            if let Some(local) = self.group_mappings.get(g) {
                out.extend(local.iter().cloned());
            }
        }
        out
    }
}

/// Link from an identity at an issuer (`iss` + `sub`) to a local user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalIdentityRecord {
    /// Provider used at the last sign-in.
    pub provider: String,
    pub issuer: String,
    pub subject: String,
    pub user: String,
    /// Memberships added by sign-in; only these are removed again when the
    /// provider stops reporting them.
    pub managed_groups: BTreeSet<String>,
    pub created_at: Timestamp,
    pub last_login: Timestamp,
}

/// What a policy is attached to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Target {
    User(String),
    Group(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(validate_name("user", "alice.smith@corp").is_ok());
        assert!(validate_name("user", "").is_err());
        for ok in [
            "Əli",
            "şəbnəm.quliyeva",
            "Çingiz_İsmayılov",
            "mühasibat",
            "Иван",
            "山田太郎",
            "محمد",
            "Zoë",
        ] {
            assert_eq!(new_name("user", ok).as_deref(), Ok(ok));
            assert!(validate_name("user", ok).is_ok());
        }
        // Decomposed input is stored composed.
        assert_eq!(new_name("user", "s\u{327}ule").as_deref(), Ok("şule"));
        for bad in [
            "\u{430}dmin",
            "ro\u{43e}t",
            "a b",
            "a\u{a0}b",
            "a\u{202e}b",
            "a\u{200b}b",
            "a\u{0}",
            "😀",
            "a/ş",
            "ş*",
            "${ş}",
            "a:b",
        ] {
            assert!(new_name("user", bad).is_err(), "{bad:?}");
        }
        assert!(new_name("user", &"ə".repeat(64)).is_ok());
        assert!(new_name("user", &"ə".repeat(65)).is_err());
        assert!(validate_name("user", "a/b").is_err());
        assert!(validate_name("user", "a*").is_err());
        assert!(validate_name("user", &"a".repeat(65)).is_err());
    }
}
