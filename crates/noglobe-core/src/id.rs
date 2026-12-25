//! Strongly typed identifiers.
//!
//! Every identifier is a 128-bit UUID wrapped in a distinct newtype so that a
//! `DiskId` can never be passed where a `NodeId` is expected. Identifiers that
//! benefit from time ordering (versions, uploads, objects) use UUIDv7; identity
//! records (cluster, node, disk) use UUIDv4. Identifiers are never reused.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::ValidationError;

macro_rules! define_id {
    ($(#[$meta:meta])* $name:ident, $prefix:literal, $ctor:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            /// Short human-readable prefix used in logs and the `Debug` output.
            pub const PREFIX: &'static str = $prefix;

            /// Generate a fresh identifier.
            #[must_use]
            pub fn generate() -> Self {
                Self(Uuid::$ctor())
            }

            #[must_use]
            pub const fn from_uuid(uuid: Uuid) -> Self {
                Self(uuid)
            }

            /// Rebuild from the 16 bytes returned by [`Self::as_bytes`].
            #[must_use]
            pub const fn from_bytes(bytes: [u8; 16]) -> Self {
                Self(Uuid::from_bytes(bytes))
            }

            #[must_use]
            pub const fn as_uuid(&self) -> &Uuid {
                &self.0
            }

            #[must_use]
            pub const fn as_bytes(&self) -> &[u8; 16] {
                self.0.as_bytes()
            }

            /// Is this the all-zero (nil) identifier? Nil ids are never valid
            /// persistent identities.
            #[must_use]
            pub fn is_nil(&self) -> bool {
                self.0.is_nil()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0.hyphenated(), f)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}:{}", $prefix, self.0.hyphenated())
            }
        }

        impl FromStr for $name {
            type Err = ValidationError;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                let uuid = Uuid::parse_str(s)
                    .map_err(|e| ValidationError::Identifier(format!("{}: {e}", $prefix)))?;
                if uuid.is_nil() {
                    return Err(ValidationError::Identifier(format!("{}: nil id", $prefix)));
                }
                Ok(Self(uuid))
            }
        }
    };
}

define_id!(
    /// A cluster (or standalone deployment). Every disk and node is bound to
    /// exactly one cluster for its lifetime.
    ClusterId,
    "cluster",
    new_v4
);
define_id!(
    /// A storage node process identity, persisted on the node.
    NodeId,
    "node",
    new_v4
);
define_id!(
    /// A formatted disk. Written into the disk superblock at format time and
    /// never changed; a replaced disk gets a new id.
    DiskId,
    "disk",
    new_v4
);
define_id!(
    /// Internal immutable identity of one object version's data. Distinct
    /// from the S3-visible `VersionId` so that payload layout never depends on
    /// user-visible naming.
    ObjectId,
    "obj",
    now_v7
);
define_id!(
    /// S3-visible object version id.
    VersionId,
    "ver",
    now_v7
);
define_id!(
    /// Multipart upload id.
    UploadId,
    "upload",
    now_v7
);
define_id!(
    /// A write intent: tracks in-flight chunk writes until publication or
    /// abort, so uncommitted chunks can be garbage-collected (ADR-004).
    IntentId,
    "intent",
    now_v7
);
define_id!(
    /// A chunk: an immutable, independently checksummed unit of payload.
    /// Chunk ids are random, not content-addressed (see ADR-002).
    ChunkId,
    "chunk",
    new_v4
);

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn display_parse_roundtrip() {
        let id = DiskId::generate();
        let parsed: DiskId = id.to_string().parse().unwrap();
        assert_eq!(id, parsed);
    }

    #[test]
    fn nil_rejected() {
        assert!(
            "00000000-0000-0000-0000-000000000000"
                .parse::<NodeId>()
                .is_err()
        );
    }

    #[test]
    fn debug_has_prefix() {
        let id = ChunkId::generate();
        assert!(format!("{id:?}").starts_with("chunk:"));
    }

    #[test]
    fn v7_ids_are_time_ordered() {
        let a = VersionId::generate();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = VersionId::generate();
        assert!(a < b);
    }

    proptest! {
        #[test]
        fn serde_roundtrip(bytes in any::<[u8; 16]>()) {
            let id = ObjectId::from_uuid(Uuid::from_bytes(bytes));
            let json = serde_json::to_string(&id).unwrap();
            let back: ObjectId = serde_json::from_str(&json).unwrap();
            prop_assert_eq!(id, back);
        }
    }
}
