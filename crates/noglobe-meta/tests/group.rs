//! M3 acceptance tests: single-voter (standalone) and in-process clusters.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use noglobe_core::manifest::VersionBody;
use noglobe_meta::group::{Barrier, BoxFuture, Forward, Reply};
use noglobe_meta::network::{LocalNetwork, LocalRouter};
use noglobe_meta::{
    Command, CommandError, CommandResult, MetaError, MetaGroup, Outcome, RaftNodeId, WriteCondition,
};
use openraft::async_runtime::WatchReceiver;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn standalone_commit_read_and_restart() {
    let d = tempfile::tempdir().unwrap();
    let cfg = fast_config();
    let router = LocalRouter::new();
    {
        let g = open(d.path(), 1, &cfg, &router).await;
        g.initialize_single().await.unwrap();
        g.initialize_single().await.unwrap(); // idempotent
        assert_eq!(
            g.write(create_bucket("photos")).await.unwrap(),
            Ok(Outcome::Done)
        );
        assert_eq!(
            g.write(create_bucket("photos")).await.unwrap(),
            Err(CommandError::BucketAlreadyExists)
        );
        let (begin, publish) = put("photos", "a/1.jpg", object_data(100, "e1"));
        g.write(begin).await.unwrap().unwrap();
        let r = g.write(publish.clone()).await.unwrap().unwrap();
        assert_eq!(
            r,
            Outcome::Published {
                replaced: false,
                idempotent_replay: false
            }
        );
        // Replaying the same publish (client retry after a lost reply) is idempotent.
        let r = g.write(publish).await.unwrap().unwrap();
        assert_eq!(
            r,
            Outcome::Published {
                replaced: false,
                idempotent_replay: true
            }
        );
        g.shutdown().await.unwrap();
        router.unregister(1);
    }
    let g = open(d.path(), 1, &cfg, &router).await;
    g.initialize_single().await.unwrap(); // no-op on restart
    wait_leader(&[&g], None).await;
    let obj = g
        .read(|v| v.object(&bucket("photos"), &key("a/1.jpg")))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(obj.created_at, ts(2));
    assert_eq!(g.read(|v| v.buckets()).await.unwrap().len(), 1);
    g.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn object_lifecycle_rules() {
    let d = tempfile::tempdir().unwrap();
    let router = LocalRouter::new();
    let g = open(d.path(), 1, &fast_config(), &router).await;
    g.initialize_single().await.unwrap();
    g.write(create_bucket("bkt1")).await.unwrap().unwrap();

    // Publish without a prior intent is refused.
    let (_, orphan) = put("bkt1", "k", object_data(10, "x"));
    assert_eq!(
        g.write(orphan).await.unwrap(),
        Err(CommandError::NoSuchIntent)
    );

    // Unknown bucket.
    let (begin, _) = put("nope", "k", object_data(10, "x"));
    assert_eq!(
        g.write(begin).await.unwrap(),
        Err(CommandError::NoSuchBucket)
    );

    // First version.
    let (b, p) = put("bkt1", "k", object_data(10, "v1"));
    g.write(b).await.unwrap().unwrap();
    g.write(p).await.unwrap().unwrap();
    assert!(g.read(|v| v.gc_all(10)).await.unwrap().is_empty());

    // Conditional overwrite.
    let (b, p) = put("bkt1", "k", object_data(10, "v2"));
    let Command::PublishVersion {
        intent_id,
        bucket: bk,
        key: ky,
        created_at,
        data,
        ..
    } = p
    else {
        unreachable!()
    };
    g.write(b).await.unwrap().unwrap();
    let cond = |c| Command::PublishVersion {
        intent_id,
        bucket: bk.clone(),
        key: ky.clone(),
        created_at,
        data: data.clone(),
        condition: Some(c),
    };
    assert_eq!(
        g.write(cond(WriteCondition::IfNoneMatch)).await.unwrap(),
        Err(CommandError::PreconditionFailed)
    );
    assert_eq!(
        g.write(cond(WriteCondition::IfMatch("\"wrong\"".into())))
            .await
            .unwrap(),
        Err(CommandError::PreconditionFailed)
    );
    let r = g
        .write(cond(WriteCondition::IfMatch("\"v1\"".into())))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        r,
        Outcome::Published {
            replaced: true,
            idempotent_replay: false
        }
    );
    let gc = g.read(|v| v.gc_all(10)).await.unwrap();
    assert_eq!(gc.len(), 1, "superseded chunk queued for delayed GC");
    assert!(gc[0].due > ts(2));
    assert!(
        g.read(|v| v.gc_due(ts(3), 10)).await.unwrap().is_empty(),
        "GC is delayed"
    );
    let current = g
        .read(|v| v.object(&bucket("bkt1"), &key("k")))
        .await
        .unwrap()
        .unwrap();
    match current.body {
        VersionBody::Data(d) => assert_eq!(d.etag, "\"v2\""),
        other => panic!("unexpected body {other:?}"),
    }

    // Non-empty bucket cannot be deleted.
    let del_bucket = || Command::DeleteBucket {
        name: bucket("bkt1"),
    };
    assert_eq!(
        g.write(del_bucket()).await.unwrap(),
        Err(CommandError::BucketNotEmpty)
    );
    let del = |at| Command::DeleteObject {
        bucket: bucket("bkt1"),
        key: key("k"),
        at: ts(at),
    };
    assert_eq!(
        g.write(del(5)).await.unwrap(),
        Ok(Outcome::Deleted { existed: true })
    );
    assert_eq!(g.read(|v| v.gc_all(10)).await.unwrap().len(), 2);
    assert_eq!(
        g.write(del(6)).await.unwrap(),
        Ok(Outcome::Deleted { existed: false })
    );
    assert_eq!(g.write(del_bucket()).await.unwrap(), Ok(Outcome::Done));
    g.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn intents_expire_and_are_recorded_as_aborted() {
    let d = tempfile::tempdir().unwrap();
    let router = LocalRouter::new();
    let g = open(d.path(), 1, &fast_config(), &router).await;
    g.initialize_single().await.unwrap();
    g.write(create_bucket("bkt1")).await.unwrap().unwrap();
    for i in 0..5 {
        let cmd = Command::BeginIntent {
            intent_id: noglobe_core::id::IntentId::generate(),
            bucket: bucket("bkt1"),
            key: key(&format!("k{i}")),
            expires_at: ts(100 + i),
        };
        g.write(cmd).await.unwrap().unwrap();
    }
    // A bucket with live intents is not empty.
    let r = g
        .write(Command::DeleteBucket {
            name: bucket("bkt1"),
        })
        .await
        .unwrap();
    assert_eq!(r, Err(CommandError::BucketNotEmpty));
    let r = g
        .write(Command::ExpireIntents {
            now: ts(102),
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(r, Ok(Outcome::Expired { count: 3 }));
    let r = g
        .write(Command::ExpireIntents {
            now: ts(1000),
            limit: 1,
        })
        .await
        .unwrap();
    assert_eq!(r, Ok(Outcome::Expired { count: 1 }));
    assert_eq!(g.read(|v| v.aborted_intents(10)).await.unwrap().len(), 4);
    g.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn listing_is_ordered_and_paginated() {
    let d = tempfile::tempdir().unwrap();
    let router = LocalRouter::new();
    let g = open(d.path(), 1, &fast_config(), &router).await;
    g.initialize_single().await.unwrap();
    g.write(create_bucket("bkt1")).await.unwrap().unwrap();
    g.write(create_bucket("bkt2")).await.unwrap().unwrap();
    for k in ["a", "a/x", "a/y", "b", "ab"] {
        let (b, p) = put("bkt1", k, object_data(0, k));
        g.write(b).await.unwrap().unwrap();
        g.write(p).await.unwrap().unwrap();
    }
    let (b, p) = put("bkt2", "a", object_data(0, "other"));
    g.write(b).await.unwrap().unwrap();
    g.write(p).await.unwrap().unwrap();

    let names = |v: Vec<noglobe_meta::read::ListedObject>| {
        v.into_iter().map(|o| o.key.to_string()).collect::<Vec<_>>()
    };
    let all = g
        .read(|v| v.list_objects(&bucket("bkt1"), "", None, 100))
        .await
        .unwrap();
    assert_eq!(names(all), ["a", "a/x", "a/y", "ab", "b"]);
    let pre = g
        .read(|v| v.list_objects(&bucket("bkt1"), "a/", None, 100))
        .await
        .unwrap();
    assert_eq!(names(pre), ["a/x", "a/y"]);
    let page = g
        .read(|v| v.list_objects(&bucket("bkt1"), "", Some("a"), 2))
        .await
        .unwrap();
    assert_eq!(names(page), ["a/x", "a/y"]);
    let page = g
        .read(|v| v.list_objects(&bucket("bkt1"), "", Some("a/y"), 2))
        .await
        .unwrap();
    assert_eq!(names(page), ["ab", "b"]);
    let other = g
        .read(|v| v.list_objects(&bucket("bkt2"), "", None, 100))
        .await
        .unwrap();
    assert_eq!(names(other), ["a"]);
    g.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_voters_replicate_and_survive_leader_loss() {
    let d = tempfile::tempdir().unwrap();
    let cfg = fast_config();
    let router = LocalRouter::new();
    let g1 = open(d.path(), 1, &cfg, &router).await;
    let g2 = open(d.path(), 2, &cfg, &router).await;
    let g3 = open(d.path(), 3, &cfg, &router).await;
    g1.initialize(members(&[1, 2, 3])).await.unwrap();
    let all = [&g1, &g2, &g3];
    let leader_id = wait_leader(&all, None).await;
    let leader = *all.iter().find(|g| g.id() == leader_id).unwrap();

    let (last, r) = leader.write_indexed(create_bucket("bkt1")).await.unwrap();
    r.unwrap();
    for g in all {
        wait_applied(g, last).await;
        assert!(
            g.read_local(|v| v.bucket(&bucket("bkt1")))
                .unwrap()
                .is_some()
        );
    }

    // Writes to a follower are redirected to the leader.
    let follower = *all.iter().find(|g| g.id() != leader_id).unwrap();
    match follower.write(create_bucket("nope")).await {
        Err(MetaError::NotLeader {
            leader_id: Some(l),
            leader_node: Some(n),
        }) => {
            assert_eq!(l, leader_id);
            assert_eq!(n.addr, format!("node-{leader_id}"));
        }
        other => panic!("expected NotLeader, got {other:?}"),
    }

    // Partition the leader away: the other two elect a new leader and keep committing.
    router.isolate(leader_id);
    let new_leader_id = wait_leader(&all, Some(leader_id)).await;
    let new_leader = *all.iter().find(|g| g.id() == new_leader_id).unwrap();
    let (last2, r) = new_leader
        .write_indexed(create_bucket("bkt2"))
        .await
        .unwrap();
    r.unwrap();
    // The isolated old leader must not serve a linearizable read.
    let stale = tokio::time::timeout(Duration::from_secs(3), leader.read(|v| v.buckets())).await;
    assert!(
        !matches!(stale, Ok(Ok(_))),
        "isolated node served a linearizable read"
    );

    // Heal: the old leader catches up.
    router.heal(leader_id);
    wait_applied(leader, last2).await;
    assert!(
        leader
            .read_local(|v| v.bucket(&bucket("bkt2")))
            .unwrap()
            .is_some()
    );
    for g in all {
        g.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn standalone_grows_to_three_voters_via_snapshot() {
    let d = tempfile::tempdir().unwrap();
    let cfg = noglobe_meta::group::GroupConfig {
        snapshot_every: 20,
        log_max: 0,
        keep_after_snapshot: 0,
        ..fast_config()
    };
    let router = LocalRouter::new();
    let g1 = open(d.path(), 1, &cfg, &router).await;
    g1.initialize_single().await.unwrap();
    for i in 0..60 {
        g1.write(create_bucket(&format!("bucket-{i:03}")))
            .await
            .unwrap()
            .unwrap();
    }
    // Snapshot and purge so that new members cannot catch up from the log alone.
    // (Automatic snapshots every 20 entries; nothing kept behind them.)
    g1.raft()
        .wait(Some(Duration::from_secs(10)))
        .metrics(
            |m| m.snapshot.is_some_and(|s| s.index >= 40),
            "snapshot taken",
        )
        .await
        .unwrap();
    g1.raft()
        .wait(Some(Duration::from_secs(10)))
        .metrics(|m| m.purged.is_some_and(|p| p.index > 1), "log purged")
        .await
        .unwrap();

    let g2 = open(d.path(), 2, &cfg, &router).await;
    let g3 = open(d.path(), 3, &cfg, &router).await;
    let m = members(&[1, 2, 3]);
    g1.raft().add_learner(2, m[&2].clone(), true).await.unwrap();
    g1.raft().add_learner(3, m[&3].clone(), true).await.unwrap();
    g1.raft().change_membership([1, 2, 3], false).await.unwrap();

    let (last, r) = g1
        .write_indexed(create_bucket("after-growth"))
        .await
        .unwrap();
    r.unwrap();
    for g in [&g2, &g3] {
        wait_applied(g, last).await;
        assert_eq!(g.read_local(|v| v.buckets()).unwrap().len(), 61);
        assert!(
            g.raft().metrics().borrow_watched().snapshot.is_some(),
            "caught up via snapshot install"
        );
    }
    // Identical state on every replica.
    let dump1 = g1.read_local(|v| v.dump()).unwrap();
    assert_eq!(dump1, g2.read_local(|v| v.dump()).unwrap());
    assert_eq!(dump1, g3.read_local(|v| v.dump()).unwrap());
    for g in [&g1, &g2, &g3] {
        g.shutdown().await.unwrap();
    }
}

/// Hands requests of a follower to the leader, as the server does.
#[derive(Debug, Clone, Default)]
struct ToLeader(Arc<Mutex<BTreeMap<RaftNodeId, MetaGroup>>>);

impl ToLeader {
    fn member(&self, id: RaftNodeId) -> Option<MetaGroup> {
        self.0.lock().unwrap().get(&id).cloned()
    }
}

impl Forward for ToLeader {
    fn write(
        &self,
        leader: RaftNodeId,
        cmd: Command,
    ) -> BoxFuture<'_, Reply<(u64, CommandResult)>> {
        Box::pin(async move {
            match self.member(leader) {
                Some(g) => g.write_here(&cmd).await,
                None => Reply::NotLeader,
            }
        })
    }

    fn barrier(&self, leader: RaftNodeId) -> BoxFuture<'_, Reply<Barrier>> {
        Box::pin(async move {
            match self.member(leader) {
                Some(g) => g.barrier_here().await,
                None => Reply::NotLeader,
            }
        })
    }
}

/// Reads of one request share a barrier round. They must still see every
/// write that finished before the request, and the request's own writes, on
/// every member.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reads_of_one_request_are_never_stale() {
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let (router, cfg) = (LocalRouter::new(), fast_config());
    let (mut groups, to_leader) = (Vec::new(), ToLeader::default());
    for (id, d) in (1..).zip(&dirs) {
        let net = LocalNetwork {
            router: router.clone(),
            from: id,
        };
        let forward = Some(Arc::new(to_leader.clone()) as Arc<dyn Forward>);
        let g = MetaGroup::open_with(d.path(), id, &cfg, net, forward)
            .await
            .unwrap();
        router.register(id, g.raft().clone());
        to_leader.0.lock().unwrap().insert(id, g.clone());
        groups.push(g);
    }
    groups[0].initialize(members(&[1, 2, 3])).await.unwrap();
    let leader = wait_leader(&groups.iter().collect::<Vec<_>>(), None).await;
    let w = groups.iter().find(|g| g.id() == leader).unwrap();

    for n in 0..60 {
        let before = w.read(|v| v.buckets()).await.unwrap().len();
        w.write(create_bucket(&format!("before-{n}")))
            .await
            .unwrap()
            .unwrap();
        for g in &groups {
            noglobe_meta::one_request(async {
                for _ in 0..3 {
                    let seen = g.read(|v| v.buckets()).await.unwrap().len();
                    assert_eq!(seen, before + 1, "stale read on member {}", g.id());
                }
            })
            .await;
        }
        noglobe_meta::one_request(async {
            w.read(|v| v.buckets()).await.unwrap();
            w.write(create_bucket(&format!("inside-{n}")))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(w.read(|v| v.buckets()).await.unwrap().len(), before + 2);
        })
        .await;
    }
}
