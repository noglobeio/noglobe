//! Versioning, delete markers, object lock and lifecycle expiry.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use noglobe_core::bucket::{
    DefaultRetention, Expiration, LOCK_HOLD, LOCK_MODE, LOCK_UNTIL, LifecycleRule, Lock,
    ObjectLock, Retention, RetentionMode,
};
use noglobe_core::id::VersionId;
use noglobe_core::manifest::{ObjectVersion, VersionBody, VersioningState};
use noglobe_core::policy::DurabilityPolicy;
use noglobe_core::time::Timestamp;
use noglobe_meta::apply::BucketUsage;
use noglobe_meta::network::LocalRouter;
use noglobe_meta::read::{ListEntry, VersionEntry, VersionPosition};
use noglobe_meta::{
    Command, CommandError, CommandResult, Expired, ExpiredKind, LockChange, MetaGroup, Outcome,
    WhichVersion,
};

struct T {
    _dir: tempfile::TempDir,
    g: MetaGroup,
}

const DAY: i64 = 24 * 3600 * 1_000_000_000;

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
    async fn versioning(&self, enabled: bool) {
        self.ok(Command::SetVersioning {
            bucket: bucket("bkt"),
            enabled,
        })
        .await;
    }
    /// Id of the new version, if the bucket has versioning.
    async fn put(&self, k: &str, size: u64, etag: &str) -> Option<VersionId> {
        let (a, b) = put("bkt", k, object_data(size, etag));
        self.ok(a).await;
        let first = self.ok(b.clone()).await;
        // The answer got lost and the command is sent again.
        let again = self.ok(b).await;
        match (first, again) {
            (Outcome::PublishedVersion { version }, again) => {
                assert_eq!(again, Outcome::PublishedVersion { version });
                version
            }
            (
                Outcome::Published { .. },
                Outcome::Published {
                    idempotent_replay, ..
                },
            ) => {
                assert!(idempotent_replay);
                None
            }
            other => panic!("{other:?}"),
        }
    }
    async fn delete(&self, k: &str) -> Outcome {
        self.ok(Command::DeleteObject {
            bucket: bucket("bkt"),
            key: key(k),
            at: ts(5),
        })
        .await
    }
    fn del(k: &str, version: Option<VersionId>, bypass: bool, at: i64) -> Command {
        Command::DeleteVersion {
            bucket: bucket("bkt"),
            key: key(k),
            version,
            bypass,
            at: ts(at),
        }
    }
    async fn current(&self, k: &str) -> Option<ObjectVersion> {
        let k = key(k);
        let r = self.g.read(move |v| v.object(&bucket("bkt"), &k)).await;
        r.unwrap()
    }
    /// `(key, id, etag or "marker", is latest)`, read in pages of `limit`.
    async fn versions(&self, limit: usize) -> Vec<(String, Option<VersionId>, String, bool)> {
        let (mut out, mut after) = (Vec::new(), None::<VersionPosition>);
        loop {
            let a = after.clone();
            let page = self
                .g
                .read(move |v| v.list_versions(&bucket("bkt"), "", None, a.as_ref(), limit))
                .await
                .unwrap();
            after = page.entries.last().map(VersionEntry::position);
            for e in page.entries {
                let VersionEntry::Version {
                    is_latest, version, ..
                } = e
                else {
                    panic!("no delimiter was given");
                };
                let what = etag(&version);
                out.push((
                    version.key.as_str().to_string(),
                    version.version_id,
                    what,
                    is_latest,
                ));
            }
            if !page.truncated {
                return out;
            }
        }
    }
    async fn listed(&self) -> Vec<String> {
        let page = self
            .g
            .read(|v| v.list_page(&bucket("bkt"), "", None, None, 1000))
            .await
            .unwrap();
        page.entries.iter().map(|e| e.name().to_string()).collect()
    }
    async fn usage(&self) -> BucketUsage {
        let r = self.g.read(|v| v.bucket_usage(&bucket("bkt"))).await;
        r.unwrap()
    }
}

fn etag(v: &ObjectVersion) -> String {
    match &v.body {
        VersionBody::Data(d) => d.etag.trim_matches('"').to_string(),
        VersionBody::DeleteMarker => "marker".into(),
    }
}

#[tokio::test]
async fn versions_are_kept_hidden_and_restored() {
    let t = T::new().await;
    t.put("k", 10, "old").await;
    t.versioning(true).await;
    let v1 = t.put("k", 20, "one").await;
    let v2 = t.put("k", 30, "two").await;
    assert!(v1.is_some() && v2.is_some() && v1 != v2);
    let marker = match t.delete("k").await {
        Outcome::MarkerCreated { version } => version,
        o => panic!("{o:?}"),
    };
    assert!(t.listed().await.is_empty(), "a delete marker hides the key");
    let all: Vec<_> = t
        .versions(1)
        .await
        .into_iter()
        .map(|v| (v.1, v.2))
        .collect();
    let want = [(marker, "marker"), (v2, "two"), (v1, "one"), (None, "old")];
    assert_eq!(all, want.map(|(i, e)| (i, e.to_string())));
    assert_eq!(
        t.usage().await,
        BucketUsage {
            objects: 3,
            bytes: 60
        }
    );
    let e = t
        .w(Command::DeleteBucket {
            name: bucket("bkt"),
        })
        .await;
    assert_eq!(e, Err(CommandError::BucketNotEmpty));

    // Every version can still be read, the null one too.
    for (id, want) in [(v1, "one"), (v2, "two"), (None, "old")] {
        let v =
            t.g.read(move |v| v.object_version(&bucket("bkt"), &key("k"), id));
        assert_eq!(etag(&v.await.unwrap().unwrap()), want);
    }
    // Without the marker the object is back.
    let gone = t.ok(T::del("k", marker, false, 6)).await;
    let was = |existed, marker| Outcome::DeletedVersion { existed, marker };
    assert_eq!(gone, was(true, true));
    assert_eq!(etag(&t.current("k").await.unwrap()), "two");
    assert_eq!(t.listed().await, ["k"]);
    // Deleting the current version uncovers the one before it.
    assert_eq!(t.ok(T::del("k", v2, false, 6)).await, was(true, false));
    assert_eq!(etag(&t.current("k").await.unwrap()), "one");
    assert_eq!(t.ok(T::del("k", v2, false, 6)).await, was(false, false));
    for id in [None, v1] {
        t.ok(T::del("k", id, false, 6)).await;
    }
    assert!(t.current("k").await.is_none());
    assert_eq!(t.usage().await, BucketUsage::default());
    t.ok(Command::DeleteBucket {
        name: bucket("bkt"),
    })
    .await;
}

#[tokio::test]
async fn suspended_buckets_replace_only_the_null_version() {
    let t = T::new().await;
    t.versioning(true).await;
    let v1 = t.put("k", 1, "one").await;
    t.versioning(false).await;
    assert_eq!(t.put("k", 2, "n1").await, None);
    assert_eq!(t.put("k", 3, "n2").await, None);
    let names = |v: Vec<(String, Option<VersionId>, String, bool)>| {
        v.into_iter().map(|v| (v.1, v.2)).collect::<Vec<_>>()
    };
    let have = names(t.versions(10).await);
    assert_eq!(have, [(None, "n2".to_string()), (v1, "one".into())]);
    assert_eq!(
        t.delete("k").await,
        Outcome::MarkerCreated { version: None }
    );
    let have = names(t.versions(10).await);
    assert_eq!(have, [(None, "marker".to_string()), (v1, "one".into())]);
    assert_eq!(
        t.usage().await,
        BucketUsage {
            objects: 1,
            bytes: 1
        }
    );
}

/// Random operations against a list that does the same in the obvious way.
#[tokio::test]
async fn behaves_like_a_simple_model() {
    let t = T::new().await;
    let mut seed = 42u64;
    let mut random = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    // (key, id, etag), newest first within a key.
    let mut model: Vec<(String, Option<VersionId>, String)> = Vec::new();
    let mut state = VersioningState::Unversioned;
    for i in 0..400 {
        let k = format!("k{}", random(3));
        let nulls = |k: &str| {
            let k = k.to_string();
            move |v: &(String, Option<VersionId>, String)| !(v.0 == k && v.1.is_none())
        };
        match random(10) {
            0 if i > 60 => {
                let on = random(2) == 0;
                t.versioning(on).await;
                state = if on {
                    VersioningState::Enabled
                } else {
                    VersioningState::Suspended
                };
            }
            0..=4 => {
                let id = t.put(&k, 1, &i.to_string()).await;
                assert_eq!(id.is_some(), state == VersioningState::Enabled);
                if id.is_none() {
                    model.retain(nulls(&k));
                }
                model.insert(0, (k, id, i.to_string()));
            }
            5..=6 => {
                let o = t.delete(&k).await;
                if state != VersioningState::Enabled {
                    model.retain(nulls(&k));
                }
                if let Outcome::MarkerCreated { version } = o {
                    model.insert(0, (k, version, "marker".into()));
                }
            }
            _ if !model.is_empty() => {
                let n = usize::try_from(random(model.len() as u64)).unwrap();
                let (k, id, _) = model.remove(n);
                t.ok(T::del(&k, id, false, 9)).await;
            }
            _ => {}
        }
        let mut want: Vec<_> = model.clone();
        want.sort_by(|a, b| a.0.cmp(&b.0));
        let have = t.versions(1 + i % 5).await;
        for (n, v) in have.iter().enumerate() {
            let first = n == 0 || have[n - 1].0 != v.0;
            // A page that begins within a key does not know better.
            assert!(first || !v.3);
        }
        let have: Vec<_> = have.into_iter().map(|v| (v.0, v.1, v.2)).collect();
        assert_eq!(have, want, "after operation {i}");
        let mut visible = Vec::new();
        for (n, v) in want.iter().enumerate() {
            if (n == 0 || want[n - 1].0 != v.0) && v.2 != "marker" {
                visible.push(v.0.clone());
            }
        }
        assert_eq!(t.listed().await, visible);
        let objects = want.iter().filter(|v| v.2 != "marker").count() as u64;
        assert_eq!(t.usage().await.objects, objects);
    }
    for (k, id, _) in model {
        t.ok(T::del(&k, id, false, 9)).await;
    }
    t.ok(Command::DeleteBucket {
        name: bucket("bkt"),
    })
    .await;
    let left = t.g.read(|v| v.dump()).await.unwrap();
    let left = left.iter().filter(|(k, _)| k.starts_with(b"o/")).count();
    assert_eq!(left, 0, "no record of an object is left behind");
}

#[tokio::test]
async fn long_histories_do_not_hide_other_keys() {
    let t = T::new().await;
    t.versioning(true).await;
    for k in ["a", "b/1", "b/2", "c"] {
        for i in 0..40 {
            t.put(k, 1, &i.to_string()).await;
        }
    }
    t.delete("b/2").await;
    assert_eq!(t.listed().await, ["a", "b/1", "c"]);
    t.delete("b/1").await;
    let page =
        t.g.read(|v| v.list_page(&bucket("bkt"), "", Some("/"), None, 2))
            .await
            .unwrap();
    let names: Vec<_> = page.entries.iter().map(ListEntry::name).collect();
    assert_eq!(names, ["a", "c"], "nothing visible is below b/");
    assert!(!page.truncated);
}

#[tokio::test]
async fn locked_versions_cannot_be_deleted() {
    let t = T::new().await;
    t.ok(Command::CreateLockedBucket {
        name: bucket("safe"),
        created_at: ts(1),
        default_policy: DurabilityPolicy::SINGLE_COPY,
    })
    .await;
    let off = Command::SetVersioning {
        bucket: bucket("safe"),
        enabled: false,
    };
    assert!(matches!(
        t.w(off).await,
        Err(CommandError::InvalidSetting(_))
    ));
    let publish = async |data| {
        let (a, b) = put("safe", "k", data);
        t.ok(a).await;
        match t.ok(b).await {
            Outcome::PublishedVersion { version } => version,
            o => panic!("{o:?}"),
        }
    };
    let del = |version, bypass, at| Command::DeleteVersion {
        bucket: bucket("safe"),
        key: key("k"),
        version,
        bypass,
        at: ts(at),
    };
    let mut data = object_data(5, "e");
    for (k, v) in [(LOCK_MODE, "COMPLIANCE"), (LOCK_UNTIL, "1000")] {
        data.headers.insert(k.into(), v.into());
    }
    let id = publish(data).await;
    let v = t.g.read(|v| v.object(&bucket("safe"), &key("k"))).await;
    let VersionBody::Data(d) = v.unwrap().unwrap().body else {
        panic!("no data")
    };
    assert!(
        d.headers.is_empty(),
        "the lock is not a header of the object"
    );
    for bypass in [false, true] {
        assert_eq!(
            t.w(del(id, bypass, 999)).await,
            Err(CommandError::ObjectLocked)
        );
    }
    // A plain delete only hides it.
    let hide = Command::DeleteObject {
        bucket: bucket("safe"),
        key: key("k"),
        at: ts(9),
    };
    assert!(matches!(t.ok(hide).await, Outcome::MarkerCreated { .. }));

    let change = |change, bypass| Command::ChangeLock {
        bucket: bucket("safe"),
        key: key("k"),
        version: WhichVersion::Id(id),
        change,
        bypass,
        at: ts(500),
    };
    let sooner = Retention {
        mode: RetentionMode::Compliance,
        until: ts(600),
    };
    let r = t.w(change(LockChange::Retention(Some(sooner)), true)).await;
    assert_eq!(r, Err(CommandError::ObjectLocked));
    t.ok(change(LockChange::LegalHold(true), false)).await;
    assert_eq!(
        t.w(del(id, true, 2000)).await,
        Err(CommandError::ObjectLocked)
    );
    t.ok(change(LockChange::LegalHold(false), false)).await;
    t.ok(del(id, false, 1000)).await;

    // The default of the bucket applies to objects without settings.
    let lock = ObjectLock {
        default: Some(DefaultRetention {
            mode: RetentionMode::Governance,
            period: 2,
            years: false,
        }),
    };
    t.ok(Command::SetObjectLock {
        bucket: bucket("safe"),
        lock,
    })
    .await;
    let id = publish(object_data(5, "f")).await;
    let have =
        t.g.read(move |v| v.lock(&bucket("safe"), &key("k"), id))
            .await
            .unwrap();
    let until = Timestamp(have.retention.unwrap().until.0 - 2 * DAY);
    assert_eq!(until, ts(2), "from the time of creation");
    assert_eq!(
        t.w(del(id, false, 9)).await,
        Err(CommandError::ObjectLocked)
    );
    t.ok(del(id, true, 9)).await;

    // Settings without a bucket that supports them are an error, and leave
    // nothing behind.
    let mut data = object_data(5, "e");
    data.headers.insert(LOCK_HOLD.into(), "ON".into());
    let (a, b) = put("bkt", "k", data);
    t.ok(a).await;
    assert!(matches!(t.w(b).await, Err(CommandError::InvalidSetting(_))));
    assert!(t.current("k").await.is_none());
    let none = t.g.read(|v| v.lock(&bucket("bkt"), &key("k"), None)).await;
    assert_eq!(none.unwrap(), Lock::default());
}

#[tokio::test]
async fn expiry_deletes_only_what_it_was_shown() {
    let t = T::new().await;
    let rule = LifecycleRule {
        id: "r".into(),
        enabled: true,
        prefix: String::new(),
        larger_than: None,
        smaller_than: None,
        expiration: Some(Expiration::Days(1)),
        noncurrent: None,
        abort_uploads: None,
        tags: Default::default(),
    };
    let set = |rules| Command::SetLifecycle {
        bucket: bucket("bkt"),
        rules,
    };
    t.ok(set(vec![rule.clone()])).await;
    let mut bad = rule.clone();
    bad.expiration = None;
    let r = t.w(set(vec![bad])).await;
    assert!(matches!(r, Err(CommandError::InvalidSetting(_))));
    let rules = t.g.read(|v| v.lifecycle(&bucket("bkt"))).await.unwrap();
    assert_eq!(rules, [rule]);

    let seqs = async || {
        let page =
            t.g.read(|v| v.list_versions(&bucket("bkt"), "", None, None, 100))
                .await
                .unwrap();
        let seq = page.entries.iter().map(|e| e.position().seq.unwrap());
        seq.collect::<Vec<_>>()
    };
    let expire = async |seq, kind| {
        let c = Command::Expire {
            bucket: bucket("bkt"),
            items: vec![Expired {
                key: key("k"),
                seq,
                kind,
            }],
            at: ts(9),
        };
        match t.ok(c).await {
            Outcome::Expired { count } => count,
            o => panic!("{o:?}"),
        }
    };
    t.put("k", 1, "old").await;
    let old = seqs().await[0];
    t.put("k", 1, "new").await;
    assert_eq!(
        expire(old, ExpiredKind::Current).await,
        0,
        "it was replaced"
    );
    assert_eq!(etag(&t.current("k").await.unwrap()), "new");

    t.versioning(true).await;
    t.put("k", 1, "newer").await;
    let s = seqs().await;
    assert_eq!(expire(s[0], ExpiredKind::Noncurrent).await, 0);
    assert_eq!(expire(s[1], ExpiredKind::Noncurrent).await, 1);
    assert_eq!(expire(s[0], ExpiredKind::Current).await, 1);
    let s = seqs().await;
    assert_eq!(s.len(), 2, "a marker hides the expired version");
    assert_eq!(
        expire(s[0], ExpiredKind::Marker).await,
        0,
        "a version is left"
    );
    assert_eq!(expire(s[1], ExpiredKind::Noncurrent).await, 1);
    assert_eq!(expire(s[0], ExpiredKind::Marker).await, 1);
    assert!(seqs().await.is_empty());
}
