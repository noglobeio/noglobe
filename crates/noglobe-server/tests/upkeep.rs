//! The background check of stored data, and spreading it over new disks.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use axum::http::StatusCode;
use common::client::*;
use common::*;
use noglobe_core::id::{ChunkId, ClusterId};
use noglobe_disk::FormatOptions;
use noglobe_server::identity::{self, RootPassword};
use noglobe_server::{AppState, Config, maintenance, rebalance, scrub, startup};
use serde_json::json;

const HOUR: i64 = 3600;

fn config(dir: &Path, disks: usize) -> Config {
    let disk = |i| format!("[[disk]]\npath = {:?}\n", dir.join(format!("d{i}")));
    let disks: String = (0..disks).map(disk).collect();
    Config::parse(&format!(
        "[s3]\nlisten = \"127.0.0.1:0\"\nregion = \"us-east-1\"\n[admin]\nlisten = \"127.0.0.1:0\"\n\
         [auth]\nip_threshold = 1000\n[storage]\nscrub_mib_per_second = 4000\n\
         [security]\nmaster_key_file = {:?}\n{disks}",
        dir.join("master.key")
    ))
    .unwrap()
}

fn format(dir: &Path, i: usize, cluster_id: ClusterId) {
    let path = dir.join(format!("d{i}"));
    fs::create_dir(&path).unwrap();
    let o = FormatOptions {
        cluster_id,
        confirm_path: path.clone(),
    };
    noglobe_disk::format(&path, &o).unwrap();
}

async fn open(dir: &Path, disks: usize) -> Arc<AppState> {
    let config = config(dir, disks);
    let stores = startup::open_stores(&config).unwrap();
    let meta = identity::open_group(stores[0].disk()).await.unwrap();
    let ident = identity::load(&config, &meta).await.unwrap();
    Arc::new(AppState::new(config, stores, meta, ident))
}

async fn begin(dir: &Path, disks: usize) -> (ClusterId, Arc<AppState>) {
    let id = ClusterId::generate();
    (0..disks).for_each(|i| format(dir, i, id));
    let pw = RootPassword::Given(ROOT_PW.into());
    identity::bootstrap(&config(dir, disks), "root", pw)
        .await
        .unwrap();
    (id, open(dir, disks).await)
}

/// Every object is over 1 MiB, so that each has files of its own.
fn body(i: usize) -> Vec<u8> {
    (0..1_100_000 + i)
        .map(|n| (n * (i + 3) % 251) as u8)
        .collect()
}

fn chunks(s: &AppState, disk: usize) -> Vec<ChunkId> {
    s.stores[disk].list().unwrap()
}

fn damage(s: &AppState, disk: usize, chunk: ChunkId) {
    let path = s.stores[disk].chunk_path(chunk);
    let mut b = fs::read(&path).unwrap();
    let at = b.len() / 2;
    b[at] ^= 1;
    fs::write(&path, b).unwrap();
}

async fn check(s: &Arc<AppState>, disk: usize) -> scrub::Progress {
    let mut p = scrub::Progress::default();
    scrub::run_once(s, disk, &mut p).await.unwrap();
    assert!(p.finished.is_some());
    p
}

#[tokio::test(flavor = "multi_thread")]
async fn damage_is_found_and_repaired() {
    let dir = tempfile::tempdir().unwrap();
    let (_, s) = begin(dir.path(), 2).await;
    let c = key(&s, "root", None).await;
    c.put("/bkt", b"").await;
    for i in 0..4 {
        c.put(&format!("/bkt/k{i}"), &body(i)).await;
    }
    c.put("/bkt/packed", &body(0)[..50_000]).await;
    let all = chunks(&s, 0);
    assert_eq!((all.len(), &all), (5, &chunks(&s, 1)));
    let p = check(&s, 0).await;
    assert_eq!((p.chunks, p.replaced, p.lost), (5, 0, 0));
    assert!(p.bytes > 4_400_000);

    let files: Vec<_> = all
        .iter()
        .filter(|c| s.stores[0].chunk_path(**c).is_file())
        .copied()
        .collect();
    assert_eq!(files.len(), 4);
    damage(&s, 0, files[0]);
    fs::remove_file(s.stores[0].chunk_path(files[1])).unwrap();
    let p = check(&s, 0).await;
    assert_eq!((p.replaced, p.lost), (2, 0), "{p:?}");
    let r = maintenance::run_once(&s).await.unwrap();
    assert_eq!(r.repaired, 2);
    assert_eq!(chunks(&s, 0), all);
    assert_eq!(check(&s, 0).await.replaced, 0, "all good again");
    let kept = dir.path().join("d0/quarantine/corrupt");
    assert_eq!(
        fs::read_dir(kept).unwrap().count(),
        1,
        "nothing is thrown away"
    );

    // The same chunk damaged on both disks: the last copy is never given up.
    damage(&s, 0, files[2]);
    damage(&s, 1, files[2]);
    assert_eq!(check(&s, 0).await.replaced, 1);
    let p = check(&s, 1).await;
    assert_eq!((p.replaced, p.lost, p.lost_objects.len()), (0, 1, 1));
    assert!(p.lost_objects[0].starts_with("bkt/k"));
    assert!(s.stores[1].chunk_path(files[2]).is_file());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disk_that_is_gone_is_not_emptied_from_the_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let (_, s) = begin(dir.path(), 2).await;
    let c = key(&s, "root", None).await;
    c.put("/bkt", b"").await;
    for i in 0..30 {
        c.put(&format!("/bkt/k{i}"), &body(i)).await;
    }
    let (here, away) = (dir.path().join("d1/chunks"), dir.path().join("away"));
    fs::rename(&here, &away).unwrap();
    let p = check(&s, 1).await;
    assert!(p.stopped.is_some());
    assert_eq!(p.replaced, 15);
    fs::remove_dir_all(&here).ok();
    fs::rename(&away, &here).unwrap();
    maintenance::run_once(&s).await.unwrap();
    let p = check(&s, 1).await;
    assert_eq!((p.stopped, p.chunks, p.replaced), (None, 30, 0));
}

/// How many chunks each disk should hold by the metadata; every copy that is
/// named there must be readable.
async fn spread(s: &Arc<AppState>) -> BTreeMap<usize, usize> {
    let mut n = BTreeMap::new();
    for (i, store) in s.stores.iter().enumerate() {
        let disk = store.disk().superblock().disk_id;
        let page = s.meta.read(move |v| v.chunks_on(disk, None, 10_000)).await;
        for (chunk, _) in page.unwrap() {
            store.open(chunk).unwrap().verify().unwrap();
            *n.entry(i).or_default() += 1;
        }
    }
    n
}

async fn balance(s: &Arc<AppState>) -> rebalance::Progress {
    assert!(rebalance::switch(s, true).await.unwrap());
    assert!(!rebalance::switch(s, true).await.unwrap(), "runs already");
    while rebalance::step(s).await.unwrap() {}
    let p = rebalance::load(s).await.unwrap();
    assert_eq!(
        (p.running, p.failed, &p.waiting),
        (false, 0, &None),
        "{p:?}"
    );
    p
}

#[tokio::test(flavor = "multi_thread")]
async fn existing_data_moves_to_new_disks() {
    const N: usize = 40;
    let dir = tempfile::tempdir().unwrap();
    let (id, s) = begin(dir.path(), 2).await;
    let c = key(&s, "root", None).await;
    c.put("/bkt", b"").await;
    for i in 0..N {
        c.put(&format!("/bkt/k{i}"), &body(i)).await;
    }
    s.meta.shutdown().await.unwrap();
    drop((c, s));
    format(dir.path(), 2, id);
    format(dir.path(), 3, id);
    let s = open(dir.path(), 4).await;
    let c = key(&s, "root", None).await;
    assert_eq!(spread(&s).await, [(0, N), (1, N)].into());

    let p = balance(&s).await;
    let now = spread(&s).await;
    assert_eq!(now.values().sum::<usize>(), 2 * N, "two copies of each");
    assert!(
        now.len() == 4 && now.values().all(|n| (8..=32).contains(n)),
        "{now:?}"
    );
    assert_eq!(p.moved as usize, now[&2] + now[&3], "nothing else moved");
    let read = async || {
        for i in 0..N {
            assert!(c.get(&format!("/bkt/k{i}")).await.body == body(i));
        }
    };
    read().await;
    // Old copies stay for running downloads and then go.
    let files = |s: &AppState| (0..4).map(|i| chunks(s, i).len()).sum::<usize>();
    assert_eq!(files(&s), 2 * N + p.moved as usize);
    assert_eq!(balance(&s).await.moved, 0);
    s.clock.advance_secs(25 * HOUR);
    maintenance::run_once(&s).await.unwrap();
    assert_eq!(files(&s), 2 * N);
    read().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chunk_that_came_back_is_not_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let (_, s) = begin(dir.path(), 3).await;
    let c = key(&s, "root", None).await;
    c.put("/bkt", b"").await;
    c.put("/bkt/k", &body(1)).await;
    let id = |i: usize| s.stores[i].disk().superblock().disk_id;
    let (chunk, owner) = {
        let mut found = None;
        for i in 0..3 {
            let d = id(i);
            let page = s.meta.read(move |v| v.chunks_on(d, None, 1)).await.unwrap();
            found = page.into_iter().next().or(found);
        }
        found.unwrap()
    };
    let has = |i: usize| chunks(&s, i).contains(&chunk);
    let from = (0..3).find(|i| has(*i)).unwrap();
    let empty = (0..3).find(|i| !has(*i)).unwrap();
    // Somebody moves it to the wrong disk, and rebalancing moves it back.
    fs::copy(
        s.stores[from].chunk_path(chunk),
        s.stores[empty].chunk_path(chunk),
    )
    .or_else(|_| {
        fs::create_dir_all(s.stores[empty].chunk_path(chunk).parent().unwrap())?;
        fs::copy(
            s.stores[from].chunk_path(chunk),
            s.stores[empty].chunk_path(chunk),
        )
    })
    .unwrap();
    let cmd = noglobe_meta::Command::MoveChunk {
        bucket: owner.bucket.clone(),
        key: owner.key.clone(),
        chunk_id: chunk,
        from: id(from),
        to: s.target(id(empty)),
        at: s.clock.now(),
    };
    s.meta.write(cmd.clone()).await.unwrap().unwrap();
    s.meta.write(cmd).await.unwrap().unwrap();
    assert_eq!(s.meta.read(|v| v.gc_all(10)).await.unwrap().len(), 1);
    assert_eq!(balance(&s).await.moved, 1);
    assert_eq!(s.meta.read(|v| v.gc_all(10)).await.unwrap().len(), 2);
    s.clock.advance_secs(25 * HOUR);
    maintenance::run_once(&s).await.unwrap();
    assert!(s.meta.read(|v| v.gc_all(10)).await.unwrap().is_empty());
    assert_eq!(spread(&s).await, [(from, 1), (3 - from - empty, 1)].into());
    assert!(!has(empty));
    assert!(c.get("/bkt/k").await.body == body(1));
}

#[tokio::test]
async fn both_are_controlled_in_the_console() {
    let e = env().await;
    let (cookie, csrf, _) = root_full_session(&e).await;
    let o = with(&cookie, &csrf);
    let send = async |m: &str, p: &str, b| call(&e, m, p, b, o.clone()).await;
    let r = send("GET", "/v1/cluster", json!({})).await;
    assert_eq!(r.json["scrub"], json!({"days": 30, "disks": {}}));
    assert_eq!(r.json["rebalance"]["running"], false);
    let r = send("POST", "/v1/cluster/scrub", json!({})).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.json);
    for on in [true, false] {
        let r = send("POST", "/v1/cluster/rebalance", json!({ "running": on })).await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.json);
        let r = send("GET", "/v1/cluster", json!({})).await;
        assert_eq!(r.json["rebalance"]["running"], on);
    }
    create_user(&e, "bob", "a long enough password", Some("ReadOnly")).await;
    let l = login(&e, "bob", "a long enough password").await;
    let bob = with(&l.cookie().unwrap(), &l.csrf());
    for p in ["scrub", "rebalance"] {
        let body = json!({"running": true});
        let r = call(&e, "POST", &format!("/v1/cluster/{p}"), body, bob.clone()).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
}
