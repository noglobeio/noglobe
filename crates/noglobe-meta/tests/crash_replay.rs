//! Crash recovery with non-durable state-machine commits: state lost from
//! redb is rebuilt from the fsynced Raft log.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::path::Path;

use common::*;
use noglobe_meta::network::LocalRouter;
use noglobe_meta::state_machine::StateMachine;
use openraft::storage::RaftStateMachine;

/// Copy a live group directory: what a crash leaves behind when the OS
/// survives (page cache contents present, nothing more made durable).
fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            fs::copy(e.path(), &target).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn non_durable_state_is_replayed_from_the_log() {
    let live = tempfile::tempdir().unwrap();
    let router = LocalRouter::new();
    let g = open(live.path(), 1, &fast_config(), &router).await;
    g.initialize_single().await.unwrap();
    let mut last = 0;
    for i in 0..50 {
        let (idx, r) = g
            .write_indexed(create_bucket(&format!("bucket-{i:02}")))
            .await
            .unwrap();
        r.unwrap();
        last = idx;
    }

    // "Crash": snapshot the files while the group is running.
    let crashed = tempfile::tempdir().unwrap();
    let probe = tempfile::tempdir().unwrap();
    copy_dir(live.path(), crashed.path());
    copy_dir(live.path(), probe.path());
    g.shutdown().await.unwrap();

    // The copied redb really is behind the log (otherwise this test proves nothing).
    let mut sm = StateMachine::open(probe.path().join("n1/sm")).unwrap();
    let (applied, _) = sm.applied_state().await.unwrap();
    assert!(
        applied.map_or(0, |l| l.index) < last,
        "state machine copy unexpectedly up to date: {applied:?}"
    );

    // Restart from the crashed copy: every acknowledged write is back.
    let router = LocalRouter::new();
    let g = open(crashed.path(), 1, &fast_config(), &router).await;
    g.initialize_single().await.unwrap();
    wait_leader(&[&g], None).await;
    let buckets = g.read(|v| v.buckets()).await.unwrap();
    assert_eq!(buckets.len(), 50);
    g.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn graceful_shutdown_makes_state_durable() {
    let live = tempfile::tempdir().unwrap();
    let router = LocalRouter::new();
    let g = open(live.path(), 1, &fast_config(), &router).await;
    g.initialize_single().await.unwrap();
    let (last, r) = g.write_indexed(create_bucket("bucket-x")).await.unwrap();
    r.unwrap();
    g.shutdown().await.unwrap();
    router.unregister(1);
    drop(g);
    // Copy after shutdown; the state machine alone must be current.
    let copy = tempfile::tempdir().unwrap();
    let mut tries = 0;
    let mut sm = loop {
        copy_dir(live.path(), copy.path());
        match StateMachine::open(copy.path().join("n1/sm")) {
            Ok(sm) => break sm,
            Err(e) if tries < 50 => {
                tries += 1;
                let _ = e;
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(e) => panic!("{e}"),
        }
    };
    let (applied, _) = sm.applied_state().await.unwrap();
    assert_eq!(applied.unwrap().index, last);
}
