//! Shared helpers for metadata-group tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use openraft::async_runtime::WatchReceiver;

use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
use noglobe_core::id::{ChunkId, DiskId, IntentId, NodeId, ObjectId};
use noglobe_core::manifest::{
    ChunkLayout, ChunkRef, MANIFEST_FORMAT_VERSION, ObjectData, ObjectManifest, PartManifest,
};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::policy::DurabilityPolicy;
use noglobe_core::time::Timestamp;
use noglobe_core::topology::PlacementTarget;
use noglobe_meta::group::GroupConfig;
use noglobe_meta::network::{LocalNetwork, LocalRouter};
use noglobe_meta::{Command, CommandError, MetaError, MetaGroup, MetaNode, RaftNodeId};

pub fn fast_config() -> GroupConfig {
    GroupConfig {
        heartbeat_ms: 50,
        // Shorter ones make a busy machine elect a new leader for no reason.
        election_timeout_min_ms: 500,
        election_timeout_max_ms: 1000,
        ..GroupConfig::default()
    }
}

pub async fn open(
    dir: &Path,
    id: RaftNodeId,
    cfg: &GroupConfig,
    router: &LocalRouter,
) -> MetaGroup {
    // After an in-process shutdown the state machine task releases the redb
    // file lock asynchronously; retry briefly when reopening.
    let mut attempt = 0;
    let g = loop {
        let net = LocalNetwork {
            router: router.clone(),
            from: id,
        };
        match MetaGroup::open(&dir.join(format!("n{id}")), id, cfg, net).await {
            Ok(g) => break g,
            Err(e) if attempt < 100 && e.to_string().contains("already open") => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => panic!("open failed: {e}"),
        }
    };
    router.register(id, g.raft().clone());
    g
}

pub fn members(ids: &[RaftNodeId]) -> BTreeMap<RaftNodeId, MetaNode> {
    ids.iter()
        .map(|&i| {
            (
                i,
                MetaNode {
                    addr: format!("node-{i}"),
                },
            )
        })
        .collect()
}

pub fn bucket(n: &str) -> BucketName {
    BucketName::new(n).unwrap()
}

pub fn key(k: &str) -> ObjectKey {
    ObjectKey::new(k).unwrap()
}

pub fn ts(n: i64) -> Timestamp {
    Timestamp(n)
}

pub fn create_bucket(name: &str) -> Command {
    Command::CreateBucket {
        name: bucket(name),
        created_at: ts(1),
        default_policy: DurabilityPolicy::SINGLE_COPY,
    }
}

/// A valid one-chunk object of `size` bytes (or an empty object for 0).
pub fn object_data(size: u64, etag: &str) -> ObjectData {
    let parts = if size == 0 {
        Vec::new()
    } else {
        vec![PartManifest {
            part_number: 1,
            size,
            md5: Checksum::new(ChecksumAlgorithm::Md5, vec![0; 16]).unwrap(),
            chunks: vec![ChunkRef {
                chunk_id: ChunkId::generate(),
                offset: 0,
                len: size,
                digest: Checksum::new(ChecksumAlgorithm::Blake3, vec![0; 32]).unwrap(),
                layout: ChunkLayout::Replicated {
                    replicas: vec![PlacementTarget {
                        node_id: NodeId::generate(),
                        disk_id: DiskId::generate(),
                    }],
                },
            }],
        }]
    };
    ObjectData {
        etag: format!("\"{etag}\""),
        content_type: None,
        user_metadata: BTreeMap::new(),
        headers: BTreeMap::new(),
        checksums: Vec::new(),
        manifest: ObjectManifest {
            format_version: MANIFEST_FORMAT_VERSION,
            object_id: ObjectId::generate(),
            size,
            policy: DurabilityPolicy::SINGLE_COPY,
            parts,
        },
    }
}

/// BeginIntent + PublishVersion pair for `bucket/key`.
pub fn put(b: &str, k: &str, data: ObjectData) -> (Command, Command) {
    let intent_id = IntentId::generate();
    (
        Command::BeginIntent {
            intent_id,
            bucket: bucket(b),
            key: key(k),
            expires_at: ts(i64::MAX),
        },
        Command::PublishVersion {
            intent_id,
            bucket: bucket(b),
            key: key(k),
            created_at: ts(2),
            data: Box::new(data),
            condition: None,
        },
    )
}

/// Wait until some node reports itself leader; returns its id.
pub async fn wait_leader(groups: &[&MetaGroup], exclude: Option<RaftNodeId>) -> RaftNodeId {
    for _ in 0..200 {
        for g in groups {
            if Some(g.id()) == exclude {
                continue;
            }
            let m = g.raft().metrics().borrow_watched().clone();
            if m.current_leader == Some(g.id()) && m.state.is_leader() {
                return g.id();
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("no leader elected");
}

/// Wait until `g` has applied at least `index`.
pub async fn wait_applied(g: &MetaGroup, index: u64) {
    g.raft()
        .wait(Some(Duration::from_secs(10)))
        .applied_index_at_least(Some(index), "applied")
        .await
        .unwrap();
}

/// Commits through whoever leads, as a client does: a leader can lose its place
/// at any time, and then nobody knows if the write is done, so it is repeated.
pub async fn commit(
    groups: &[&MetaGroup],
    except: Option<RaftNodeId>,
    bucket: &str,
) -> (RaftNodeId, u64) {
    for _ in 0..20 {
        let id = wait_leader(groups, except).await;
        let g = groups.iter().find(|g| g.id() == id).unwrap();
        match g.write_indexed(create_bucket(bucket)).await {
            Ok((at, Ok(_) | Err(CommandError::BucketAlreadyExists))) => return (id, at),
            Ok((_, Err(e))) => panic!("{e}"),
            Err(MetaError::NotLeader { .. } | MetaError::Unavailable(_)) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => panic!("{e}"),
        }
    }
    panic!("no leader stays");
}
