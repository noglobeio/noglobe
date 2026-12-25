//! Multipart uploads, bucket policies, usage counters, listings with
//! delimiters and garbage-collection bookkeeping.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;

use common::*;
use noglobe_core::checksum::{Checksum, ChecksumAlgorithm};
use noglobe_core::id::{IntentId, UploadId};
use noglobe_core::manifest::{MultipartUpload, UploadedPart, VersionBody};
use noglobe_core::policy::DurabilityPolicy;
use noglobe_meta::apply::{BucketUsage, GC_DELAY_NANOS, MIN_PART_SIZE};
use noglobe_meta::network::LocalRouter;
use noglobe_meta::read::ListEntry;
use noglobe_meta::{Command, CommandError, CommandResult, MetaGroup, Outcome, WriteCondition};

struct T {
    _dir: tempfile::TempDir,
    g: MetaGroup,
}

impl T {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let g = open(dir.path(), 1, &fast_config(), &LocalRouter::default()).await;
        g.initialize(members(&[1])).await.unwrap();
        let t = Self { _dir: dir, g };
        t.ok(create_bucket("bkt")).await;
        t
    }
    async fn w(&self, c: Command) -> CommandResult {
        self.g.write(c).await.unwrap()
    }
    async fn ok(&self, c: Command) -> Outcome {
        self.w(c).await.unwrap()
    }
    async fn put(&self, k: &str, size: u64) {
        let (a, b) = put("bkt", k, object_data(size, k));
        self.ok(a).await;
        self.ok(b).await;
    }
    async fn usage(&self) -> BucketUsage {
        self.g
            .read(|v| v.bucket_usage(&bucket("bkt")))
            .await
            .unwrap()
    }
    async fn create_upload(&self, k: &str) -> UploadId {
        let upload_id = UploadId::generate();
        self.ok(Command::CreateUpload {
            upload: Box::new(MultipartUpload {
                upload_id,
                bucket: bucket("bkt"),
                key: key(k),
                initiated_at: ts(1),
                policy: DurabilityPolicy::SINGLE_COPY,
                content_type: Some("text/plain".into()),
                user_metadata: BTreeMap::new(),
                headers: BTreeMap::new(),
            }),
        })
        .await;
        upload_id
    }
    /// Upload a part; returns it and the command that recorded it.
    async fn part(&self, k: &str, id: UploadId, n: u32, size: u64) -> (UploadedPart, Command) {
        let mut manifest = object_data(size, "x").manifest.parts.remove(0);
        manifest.part_number = n;
        manifest.md5 = md5(u8::try_from(n).unwrap());
        let part = UploadedPart {
            manifest,
            checksum: None,
            uploaded_at: ts(5),
        };
        let intent_id = IntentId::generate();
        self.ok(Command::BeginIntent {
            intent_id,
            bucket: bucket("bkt"),
            key: key(k),
            expires_at: ts(i64::MAX),
        })
        .await;
        let cmd = Command::PutPart {
            intent_id,
            bucket: bucket("bkt"),
            key: key(k),
            upload_id: id,
            part: Box::new(part.clone()),
        };
        self.ok(cmd.clone()).await;
        (part, cmd)
    }
    async fn gc(&self) -> Vec<(i64, noglobe_core::id::ChunkId)> {
        let e = self.g.read(|v| v.gc_all(100)).await.unwrap();
        e.into_iter().map(|e| (e.due.0, e.chunk_id)).collect()
    }
}

fn md5(b: u8) -> Checksum {
    Checksum::new(ChecksumAlgorithm::Md5, vec![b; 16]).unwrap()
}

fn complete(k: &str, id: UploadId, parts: &[u32]) -> Command {
    Command::CompleteUpload {
        bucket: bucket("bkt"),
        key: key(k),
        upload_id: id,
        parts: parts
            .iter()
            .map(|n| (*n, md5(u8::try_from(*n).unwrap())))
            .collect(),
        etag: "\"done-2\"".into(),
        condition: None,
        at: ts(9),
    }
}

#[tokio::test]
async fn multipart_publishes_only_the_listed_parts() {
    let t = T::new().await;
    let id = t.create_upload("big").await;
    t.part("big", id, 1, MIN_PART_SIZE).await;
    let (old2, _) = t.part("big", id, 2, 100).await;
    let (p2, _) = t.part("big", id, 2, 200).await;
    let (p3, _) = t.part("big", id, 3, 300).await;
    // The superseded part is reclaimable at once: it was never visible.
    assert_eq!(t.gc().await, [(5, old2.manifest.chunks[0].chunk_id)]);
    let none = t.g.read(|v| v.object(&bucket("bkt"), &key("big"))).await;
    assert!(none.unwrap().is_none(), "invisible before completion");

    let cmd = complete("big", id, &[1, 2]);
    assert!(matches!(
        t.ok(cmd.clone()).await,
        Outcome::Published {
            replaced: false,
            idempotent_replay: false
        }
    ));
    let v = t.g.read(|v| v.object(&bucket("bkt"), &key("big"))).await;
    let VersionBody::Data(d) = v.unwrap().unwrap().body else {
        panic!("no data")
    };
    assert_eq!(d.manifest.size, MIN_PART_SIZE + 200);
    assert_eq!(d.content_type.as_deref(), Some("text/plain"));
    // Part 3 was uploaded but not listed.
    assert!(t.gc().await.contains(&(9, p3.manifest.chunks[0].chunk_id)));
    let c = &p2.manifest.chunks[0];
    let noglobe_core::manifest::ChunkLayout::Replicated { replicas } = &c.layout else {
        panic!("layout")
    };
    let (disk, chunk) = (replicas[0].disk_id, c.chunk_id);
    assert!(
        t.g.read(move |v| v.chunk_in_use(disk, chunk))
            .await
            .unwrap()
    );

    // Repeating the completion is recognised; the upload itself is gone.
    assert!(matches!(
        t.ok(cmd).await,
        Outcome::Published {
            idempotent_replay: true,
            ..
        }
    ));
    let up = t.g.read(|v| v.uploads(&bucket("bkt"), "", None, 10)).await;
    assert!(up.unwrap().is_empty());
    assert_eq!(
        t.usage().await,
        BucketUsage {
            objects: 1,
            bytes: MIN_PART_SIZE + 200
        }
    );
}

#[tokio::test]
async fn bad_completions_change_nothing() {
    let t = T::new().await;
    let id = t.create_upload("k").await;
    t.part("k", id, 1, 10).await;
    t.part("k", id, 2, 10).await;
    for (parts, want) in [
        (vec![], CommandError::InvalidPart(0)),
        (vec![1, 3], CommandError::PartTooSmall(1)),
        (vec![3], CommandError::InvalidPart(3)),
        (vec![2, 1], CommandError::PartTooSmall(2)),
        (vec![1, 1], CommandError::PartTooSmall(1)),
    ] {
        assert_eq!(t.w(complete("k", id, &parts)).await, Err(want));
    }
    let mut wrong = complete("k", id, &[1]);
    if let Command::CompleteUpload { parts, .. } = &mut wrong {
        parts[0].1 = md5(99);
    }
    assert_eq!(t.w(wrong).await, Err(CommandError::InvalidPart(1)));
    let mut cond = complete("k", id, &[2]);
    if let Command::CompleteUpload { condition, .. } = &mut cond {
        *condition = Some(WriteCondition::IfMatch("\"nope\"".into()));
    }
    assert_eq!(t.w(cond).await, Err(CommandError::PreconditionFailed));
    let left =
        t.g.read(move |v| v.upload_parts(&bucket("bkt"), &key("k"), id, 0, 10))
            .await
            .unwrap();
    assert_eq!(left.len(), 2);
    assert!(t.gc().await.is_empty());
    t.ok(complete("k", id, &[2])).await;
}

#[tokio::test]
async fn abort_reclaims_parts_and_refuses_late_ones() {
    let t = T::new().await;
    let id = t.create_upload("k").await;
    let (_, cmd) = t.part("k", id, 1, 10).await;
    // The same part command again is a replay, not an error.
    assert_eq!(t.w(cmd.clone()).await, Ok(Outcome::Done));
    let abort = Command::AbortUpload {
        bucket: bucket("bkt"),
        key: key("k"),
        upload_id: id,
        at: ts(7),
    };
    t.ok(abort.clone()).await;
    assert_eq!(t.gc().await.len(), 1);
    assert_eq!(t.w(abort).await, Err(CommandError::NoSuchUpload));
    assert_eq!(t.w(cmd).await, Err(CommandError::NoSuchIntent));
    assert_eq!(
        t.w(complete("k", id, &[1])).await,
        Err(CommandError::NoSuchUpload)
    );
    t.ok(Command::DeleteBucket {
        name: bucket("bkt"),
    })
    .await;
}

#[tokio::test]
async fn uploads_and_parts_are_listed_in_pages() {
    let t = T::new().await;
    let mut ids = Vec::new();
    for k in ["a", "a", "ab", "b"] {
        ids.push(t.create_upload(k).await);
    }
    ids[..2].sort();
    let page = |prefix: &'static str, after: Option<(&'static str, Option<UploadId>)>, n| {
        let g = &t.g;
        async move {
            g.read(move |v| v.uploads(&bucket("bkt"), prefix, after, n))
                .await
                .unwrap()
                .into_iter()
                .map(|u| u.upload_id)
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(page("", None, 10).await, ids);
    assert_eq!(page("a", None, 10).await, ids[..3]);
    assert_eq!(page("", Some(("a", Some(ids[0]))), 2).await, ids[1..3]);
    assert_eq!(page("", Some(("a", None)), 10).await, ids[2..]);
    for n in 1..=4 {
        t.part("b", ids[3], n, 10).await;
    }
    let id = ids[3];
    let p =
        t.g.read(move |v| v.upload_parts(&bucket("bkt"), &key("b"), id, 1, 2))
            .await
            .unwrap();
    let n: Vec<_> = p.iter().map(|p| p.manifest.part_number).collect();
    assert_eq!(n, [2, 3]);
}

#[tokio::test]
async fn listing_rolls_up_prefixes_and_resumes() {
    let t = T::new().await;
    for k in ["a", "d/1", "d/2", "d/e/3", "d0", "z/1"] {
        t.put(k, 1).await;
    }
    t.create_upload("pending").await;
    let list = |prefix: &'static str, delim: Option<&'static str>, n: usize| {
        let g = &t.g;
        async move {
            // Collect everything page by page.
            let (mut out, mut after) = (Vec::new(), None::<String>);
            loop {
                let a = after.clone();
                let p = g
                    .read(move |v| v.list_page(&bucket("bkt"), prefix, delim, a.as_deref(), n))
                    .await
                    .unwrap();
                assert!(p.entries.len() <= n);
                for e in &p.entries {
                    out.push(match e {
                        ListEntry::Object(o) => o.key.as_str().to_string(),
                        ListEntry::Prefix(p) => format!("[{p}]"),
                    });
                }
                after = p.entries.last().map(|e| e.name().to_string());
                if !p.truncated {
                    return out;
                }
            }
        }
    };
    for n in [1, 2, 3, 100] {
        assert_eq!(list("", Some("/"), n).await, ["a", "[d/]", "d0", "[z/]"]);
        assert_eq!(list("d/", Some("/"), n).await, ["d/1", "d/2", "[d/e/]"]);
        assert_eq!(
            list("", None, n).await,
            ["a", "d/1", "d/2", "d/e/3", "d0", "z/1"]
        );
        assert_eq!(list("d", Some("/"), n).await, ["[d/]", "d0"]);
        assert!(list("nope", Some("/"), n).await.is_empty());
    }
}

#[tokio::test]
async fn usage_follows_overwrites_and_deletes() {
    let t = T::new().await;
    t.put("a", 10).await;
    t.put("b", 5).await;
    t.put("a", 3).await;
    let u = |objects, bytes| BucketUsage { objects, bytes };
    assert_eq!(t.usage().await, u(2, 8));
    let del = |k: &str| Command::DeleteObject {
        bucket: bucket("bkt"),
        key: key(k),
        at: ts(3),
    };
    t.ok(del("a")).await;
    t.ok(del("a")).await;
    assert_eq!(t.usage().await, u(1, 5));
    // Visible data keeps its recovery window.
    assert!(t.gc().await.iter().all(|(due, _)| *due >= GC_DELAY_NANOS));
    let (due, chunk) = t.gc().await[0];
    t.ok(Command::FinishGc {
        entries: vec![(ts(due), chunk)],
    })
    .await;
    assert_eq!(t.gc().await.len(), 1);
}

#[tokio::test]
async fn bucket_policy_is_validated_and_dies_with_the_bucket() {
    let t = T::new().await;
    let doc = |res: &str| {
        format!(
            r#"{{"Version":"2012-10-17","Statement":[{{"Effect":"Allow","Principal":"*","Action":"s3:GetObject","Resource":"{res}"}}]}}"#
        )
    };
    let set = |d: Option<String>| Command::SetBucketPolicy {
        bucket: bucket("bkt"),
        document: d,
    };
    for bad in ["arn:aws:s3:::other/*", "arn:aws:s3:::bkt2", "*"] {
        assert!(matches!(
            t.w(set(Some(doc(bad)))).await,
            Err(CommandError::InvalidBucketPolicy(_))
        ));
    }
    assert!(t.w(set(Some("{".into()))).await.is_err());
    let good = doc("arn:aws:s3:::bkt/*");
    t.ok(set(Some(good.clone()))).await;
    let get = || t.g.read(|v| v.bucket_policy(&bucket("bkt")));
    assert_eq!(get().await.unwrap(), Some(good));
    t.ok(Command::DeleteBucket {
        name: bucket("bkt"),
    })
    .await;
    t.ok(create_bucket("bkt")).await;
    assert_eq!(get().await.unwrap(), None);
}

#[tokio::test]
async fn aborted_intents_are_forgotten_after_cleanup() {
    let t = T::new().await;
    let (begin, publish) = put("bkt", "k", object_data(1, "e"));
    let Command::BeginIntent { intent_id, .. } = begin else {
        panic!("begin")
    };
    t.ok(begin).await;
    let open = t.g.read(|v| v.open_intents(10)).await.unwrap();
    assert_eq!(open, [(intent_id, bucket("bkt"), key("k"))]);
    t.ok(Command::AbortIntent {
        intent_id,
        bucket: bucket("bkt"),
        key: key("k"),
        at: ts(1),
    })
    .await;
    t.ok(Command::FinishAborted {
        intents: vec![intent_id],
    })
    .await;
    assert!(t.g.read(|v| v.aborted_intents(9)).await.unwrap().is_empty());
    assert_eq!(t.w(publish).await, Err(CommandError::NoSuchIntent));
}
