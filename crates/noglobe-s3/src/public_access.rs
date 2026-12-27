//! S3 Public Access Block and bucket policy status.
//!
//! noglobe has no ACLs and its bucket policies grant access to signed-in users
//! only, never anonymously; anonymous public access is a separate feature
//! ("sharing"). So the two ACL flags are stored and returned for compatibility
//! but have no effect, and the two policy flags gate that sharing: see the
//! server documentation.

use serde::{Deserialize, Serialize};

use crate::S3Error;
use crate::xml::{Writer, parse};

/// The four flags of an S3 `PublicAccessBlockConfiguration`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PublicAccessBlock {
    pub block_public_acls: bool,
    pub ignore_public_acls: bool,
    pub block_public_policy: bool,
    pub restrict_public_buckets: bool,
}

impl PublicAccessBlock {
    /// Whether new public access to the bucket's objects is forbidden.
    #[must_use]
    pub fn blocks_making_public(self) -> bool {
        self.block_public_policy || self.restrict_public_buckets
    }

    /// Whether access to objects that are already public is restricted to
    /// signed-in users (anonymous visitors are turned away).
    #[must_use]
    pub fn restricts_public(self) -> bool {
        self.restrict_public_buckets
    }
}

/// Parse a `PutPublicAccessBlock` request body. Missing flags default to false.
pub fn from_xml(body: &[u8]) -> Result<PublicAccessBlock, S3Error> {
    let n = parse(body, "PublicAccessBlockConfiguration")?;
    let flag = |name: &str| {
        n.child(name)
            .is_some_and(|s| s.eq_ignore_ascii_case("true"))
    };
    Ok(PublicAccessBlock {
        block_public_acls: flag("BlockPublicAcls"),
        ignore_public_acls: flag("IgnorePublicAcls"),
        block_public_policy: flag("BlockPublicPolicy"),
        restrict_public_buckets: flag("RestrictPublicBuckets"),
    })
}

/// Render a `GetPublicAccessBlock` response body.
#[must_use]
pub fn to_xml(c: PublicAccessBlock) -> String {
    let mut w = Writer::new("PublicAccessBlockConfiguration");
    w.leaf("BlockPublicAcls", c.block_public_acls)
        .leaf("IgnorePublicAcls", c.ignore_public_acls)
        .leaf("BlockPublicPolicy", c.block_public_policy)
        .leaf("RestrictPublicBuckets", c.restrict_public_buckets);
    w.finish()
}

/// Render a `GetBucketPolicyStatus` response body.
#[must_use]
pub fn policy_status_xml(is_public: bool) -> String {
    let mut w = Writer::new("PolicyStatus");
    w.leaf("IsPublic", is_public);
    w.finish()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_defaults() {
        let c = PublicAccessBlock {
            block_public_policy: true,
            restrict_public_buckets: true,
            ..Default::default()
        };
        let parsed = from_xml(to_xml(c).as_bytes()).unwrap();
        assert_eq!(parsed, c);
        assert!(parsed.blocks_making_public());
        assert!(parsed.restricts_public());
        // A body with only some flags: the rest default to false.
        let partial = from_xml(
            br#"<PublicAccessBlockConfiguration><BlockPublicPolicy>true</BlockPublicPolicy></PublicAccessBlockConfiguration>"#,
        )
        .unwrap();
        assert!(partial.block_public_policy && !partial.restrict_public_buckets);
        assert!(partial.blocks_making_public() && !partial.restricts_public());
    }

    #[test]
    fn status_xml() {
        assert!(policy_status_xml(true).contains("<IsPublic>true</IsPublic>"));
    }
}
