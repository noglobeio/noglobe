//! Validated bucket names and object keys.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::ValidationError;

/// An S3 bucket name validated against the general-purpose bucket naming
/// rules. Noglobe accepts dots (for compatibility) but warns in docs that dotted
/// names break virtual-hosted-style TLS.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BucketName(String);

const RESERVED_PREFIXES: &[&str] = &["xn--", "sthree-", "amzn-s3-demo-"];
const RESERVED_SUFFIXES: &[&str] = &["-s3alias", "--ol-s3", ".mrap", "--x-s3", "--table-s3"];

impl BucketName {
    pub fn new(name: impl Into<String>) -> Result<Self, ValidationError> {
        let name = name.into();
        Self::validate(&name)?;
        Ok(Self(name))
    }

    fn validate(s: &str) -> Result<(), ValidationError> {
        use ValidationError::BucketName as E;
        if s.len() < 3 || s.len() > 63 {
            return Err(E("length must be between 3 and 63 characters"));
        }
        if !s
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        {
            return Err(E("only lowercase letters, digits, '.' and '-' are allowed"));
        }
        let (first, last) = (s.as_bytes()[0], s.as_bytes()[s.len() - 1]);
        if !first.is_ascii_alphanumeric() || !last.is_ascii_alphanumeric() {
            return Err(E("must begin and end with a letter or digit"));
        }
        if s.contains("..") {
            return Err(E("must not contain adjacent periods"));
        }
        if s.parse::<std::net::Ipv4Addr>().is_ok() {
            return Err(E("must not be formatted as an IP address"));
        }
        if RESERVED_PREFIXES.iter().any(|p| s.starts_with(p)) {
            return Err(E("uses a reserved prefix"));
        }
        if RESERVED_SUFFIXES.iter().any(|p| s.ends_with(p)) {
            return Err(E("uses a reserved suffix"));
        }
        Ok(())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for BucketName {
    type Error = ValidationError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(s)
    }
}

impl From<BucketName> for String {
    fn from(b: BucketName) -> Self {
        b.0
    }
}

impl fmt::Display for BucketName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for BucketName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BucketName({:?})", self.0)
    }
}

/// An S3 object key: 1..=1024 bytes of UTF-8.
///
/// Compatibility deviation: Noglobe rejects U+0000 because the metadata key
/// encoding reserves the NUL byte as a separator (see data-model.md). S3 also
/// discourages control characters; no other restriction is applied.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ObjectKey(String);

impl ObjectKey {
    pub const MAX_LEN: usize = 1024;

    pub fn new(key: impl Into<String>) -> Result<Self, ValidationError> {
        let key = key.into();
        if key.is_empty() {
            return Err(ValidationError::ObjectKey("must not be empty"));
        }
        if key.len() > Self::MAX_LEN {
            return Err(ValidationError::ObjectKey("must be at most 1024 bytes"));
        }
        if key.contains('\0') {
            return Err(ValidationError::ObjectKey("must not contain NUL"));
        }
        Ok(Self(key))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ObjectKey {
    type Error = ValidationError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(s)
    }
}

impl From<ObjectKey> for String {
    fn from(k: ObjectKey) -> Self {
        k.0
    }
}

impl fmt::Display for ObjectKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for ObjectKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ObjectKey({:?})", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn valid_bucket_names() {
        for n in ["abc", "my-bucket", "my.bucket.1", "a1b2c3", &"a".repeat(63)] {
            assert!(BucketName::new(n).is_ok(), "{n}");
        }
    }

    #[test]
    fn invalid_bucket_names() {
        for n in [
            "ab",
            &"a".repeat(64),
            "My-Bucket",
            "-abc",
            "abc-",
            "a..b",
            "192.168.1.1",
            "xn--abc",
            "sthree-x",
            "abc-s3alias",
            "abc--ol-s3",
            "under_score",
            "abc.mrap",
        ] {
            assert!(BucketName::new(n).is_err(), "{n}");
        }
    }

    #[test]
    fn object_key_limits() {
        assert!(ObjectKey::new("").is_err());
        assert!(ObjectKey::new("a".repeat(1024)).is_ok());
        assert!(ObjectKey::new("a".repeat(1025)).is_err());
        // 1024 bytes, multi-byte chars: 'é' is 2 bytes.
        assert!(ObjectKey::new("é".repeat(512)).is_ok());
        assert!(ObjectKey::new("é".repeat(513)).is_err());
        assert!(ObjectKey::new("a\0b").is_err());
        assert!(ObjectKey::new("dir/sub dir/ключ.txt").is_ok());
    }

    #[test]
    fn serde_validates() {
        assert!(serde_json::from_str::<BucketName>("\"Bad\"").is_err());
        assert!(serde_json::from_str::<BucketName>("\"good\"").is_ok());
    }

    proptest! {
        #[test]
        fn accepted_names_satisfy_invariants(s in "[a-z0-9.-]{0,70}") {
            if let Ok(b) = BucketName::new(s.clone()) {
                prop_assert!((3..=63).contains(&b.as_str().len()));
                prop_assert!(!b.as_str().contains(".."));
                prop_assert!(b.as_str().as_bytes()[0].is_ascii_alphanumeric());
            }
        }

        #[test]
        fn key_validation_matches_rule(s in "\\PC{0,600}") {
            let ok = !s.is_empty() && s.len() <= 1024 && !s.contains('\0');
            prop_assert_eq!(ObjectKey::new(s).is_ok(), ok);
        }
    }
}
