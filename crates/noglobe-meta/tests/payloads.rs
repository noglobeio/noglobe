//! Payloads of small objects stay in the log (payloads.rs): they are readable
//! after restarts, reach new members, and their space is reclaimed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::time::Duration;

use common::*;
use noglobe_core::manifest::{ChunkLayout, VersionBody};
use noglobe_meta::group::GroupConfig;
use noglobe_meta::network::LocalRouter;
use noglobe_meta::{Command, MetaGroup};
use openraft::async_runtime::WatchReceiver;

fn config() -> GroupConfig {
    GroupConfig {
        snapshot_every: 50,
        log_max: 0,
        keep_after_snapshot: 0,
        segment_bytes: 100_000,
        collect_every: Duration::from_millis(50),
        collect_grace: Duration::from_millis(100),
        ..fast_config()
    }
}

fn body(i: usize, len: usize) -> Vec<u8> {
    (0..len).map(|n| (n * 7 + i * 31) as u8).collect()
}

fn put(i: usize, len: usize) -> Command {
    let mut data = object_data(len as u64, &i.to_string());
    let c = &mut data.manifest.parts[0].chunks[0];
    let payload = body(i, len);
    c.digest.digest = blake3::hash(&payload).as_bytes().to_vec();
    c.layout = ChunkLayout::Inline {
        payload: payload.into(),
    };
    Command::PutInline {
        bucket: bucket("bkt"),
        key: key(&format!("k{i:04}")),
        created_at: ts(1),
        data: Box::new(data),
        condition: None,
    }
}

fn delete(i: usize) -> Command {
    Command::DeleteObject {
        bucket: bucket("bkt"),
        key: key(&format!("k{i:04}")),
        at: ts(2),
    }
}

fn check(g: &MetaGroup, i: usize, len: usize) {
    let o = g
        .read_local(|v| v.object(&bucket("bkt"), &key(&format!("k{i:04}"))))
        .unwrap();
    let Some(VersionBody::Data(d)) = o.map(|o| o.body) else {
        panic!("object {i} is missing");
    };
    let ChunkLayout::Inline { payload } = &d.manifest.parts[0].chunks[0].layout else {
        panic!("not inline");
    };
    assert!(payload[..] == body(i, len)[..], "object {i}");
}

/// Purged segments: how many, and their bytes.
fn segments(dir: &Path) -> (usize, u64) {
    let files = std::fs::read_dir(dir.join("n1/log"))
        .unwrap()
        .map(Result::unwrap);
    let old = files.filter(|f| f.path().extension().is_some_and(|x| x == "data"));
    old.fold((0, 0), |(n, b), f| (n + 1, b + f.metadata().unwrap().len()))
}

async fn until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..500 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("never happened: {what}");
}

const LENS: [usize; 5] = [1, 1023, 1024, 4096, 16_384];

fn len(i: usize) -> usize {
    LENS[i % LENS.len()]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn payloads_survive_restart_growth_and_cleaning() {
    let d = tempfile::tempdir().unwrap();
    let (cfg, router) = (config(), LocalRouter::new());
    let g = open(d.path(), 1, &cfg, &router).await;
    g.initialize(members(&[1])).await.unwrap();
    g.write(create_bucket("bkt")).await.unwrap().unwrap();
    for i in 0..300 {
        g.write(put(i, len(i))).await.unwrap().unwrap();
        check(&g, i, len(i));
    }
    until("purged segments are kept", || segments(d.path()).0 > 5).await;
    (0..300).for_each(|i| check(&g, i, len(i)));

    g.shutdown().await.unwrap();
    router.unregister(1);
    drop(g);
    let g = open(d.path(), 1, &cfg, &router).await;
    wait_leader(&[&g], None).await;
    (0..300).for_each(|i| check(&g, i, len(i)));

    // A new member gets the bytes and not references into a foreign log.
    let g2 = open(d.path(), 2, &cfg, &router).await;
    let m = members(&[1, 2]);
    g.raft().add_learner(2, m[&2].clone(), true).await.unwrap();
    assert!(g2.raft().metrics().borrow_watched().snapshot.is_some());
    (0..300).for_each(|i| check(&g2, i, len(i)));
    let dump = |g: &MetaGroup| g.read_local(|v| v.dump()).unwrap();
    assert!(dump(&g) == dump(&g2));

    // Delete nine of ten: the rest moves, and the old segments go.
    let before = segments(d.path()).1;
    for i in (0..300).filter(|i| i % 10 != 3) {
        g.write(delete(i)).await.unwrap().unwrap();
    }
    for i in 300..360 {
        g.write(put(i, 1)).await.unwrap().unwrap();
    }
    until("the space is reclaimed", || {
        segments(d.path()).1 * 4 < before
    })
    .await;
    let left = || (0..300).filter(|i| i % 10 == 3);
    left().for_each(|i| check(&g, i, len(i)));

    g.shutdown().await.unwrap();
    g2.shutdown().await.unwrap();
    router.unregister(1);
    drop(g);
    let g = open(d.path(), 1, &cfg, &router).await;
    left().for_each(|i| check(&g, i, len(i)));
    drop(g);
}
