//! Three real nodes in one process: mutual TLS between them, real disks.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use axum::http::StatusCode;
use common::ROOT_PW;
use common::client::*;
use noglobe_core::id::ClusterId;
use noglobe_core::manifest::{ChunkLayout, ObjectData, VersionBody};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_disk::FormatOptions;
use noglobe_meta::Command;
use noglobe_server::{AppState, Config, Server, cluster, identity, rebalance, scrub};
use openraft::async_runtime::watch::WatchReceiver;
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

fn certs(dir: &Path, nodes: u64) {
    let key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(vec![]).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    std::fs::write(dir.join("ca.crt"), ca.self_signed(&key).unwrap().pem()).unwrap();
    let issuer = Issuer::new(ca, key);
    for id in 1..=nodes {
        let key = KeyPair::generate().unwrap();
        let p = CertificateParams::new(vec![cluster::node_name(id)]).unwrap();
        let crt = p.signed_by(&key, &issuer).unwrap();
        std::fs::write(dir.join(format!("{id}.crt")), crt.pem()).unwrap();
        std::fs::write(dir.join(format!("{id}.key")), key.serialize_pem()).unwrap();
    }
}

/// A port that is still free when the node starts, and when it starts again.
/// Below those the system gives to outgoing connections (32768 and up on Linux):
/// one of these can be taken at any time.
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let first = std::process::id() as u16 % 100 * 100;
    loop {
        let port = 20_000 + (first + NEXT.fetch_add(1, Ordering::Relaxed)) % 12_000;
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

struct Node {
    state: Arc<AppState>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl Node {
    async fn stop(self) {
        self.stop.send(()).unwrap();
        self.task.await.unwrap().unwrap();
    }
}

struct Lab {
    dir: tempfile::TempDir,
    configs: Vec<Config>,
}

impl Lab {
    async fn new() -> Self {
        Self::with(3).await
    }

    async fn with(nodes: u64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        certs(dir.path(), nodes);
        let cluster_id = ClusterId::generate();
        let ports: Vec<_> = (0..nodes).map(|_| free_port()).collect();
        let peers: String = ports
            .iter()
            .enumerate()
            .map(|(i, p)| {
                format!(
                    "[[cluster.peer]]\nid = {}\naddress = \"localhost:{p}\"\n",
                    i + 1
                )
            })
            .collect();
        let mut configs = Vec::new();
        for (i, port) in ports.iter().enumerate() {
            let id = i + 1;
            let disk = dir.path().join(format!("disk{id}"));
            std::fs::create_dir(&disk).unwrap();
            let o = FormatOptions {
                cluster_id,
                confirm_path: disk.clone(),
            };
            noglobe_disk::format(&disk, &o).unwrap();
            let d = dir.path().display();
            configs.push(
                Config::parse(&format!(
                    "mode = \"distributed\"\n[s3]\nlisten = \"127.0.0.1:0\"\nregion = \"us-east-1\"\n\
                     [admin]\nlisten = \"127.0.0.1:0\"\n[[disk]]\npath = \"{d}/disk{id}\"\n\
                     [security]\nmaster_key_file = \"{d}/master.key\"\n\
                     [cluster]\nnode = {id}\nlisten = \"127.0.0.1:{port}\"\nca_file = \"{d}/ca.crt\"\n\
                     cert_file = \"{d}/{id}.crt\"\nkey_file = \"{d}/{id}.key\"\n{peers}"
                ))
                .unwrap(),
            );
        }
        let pw = identity::RootPassword::Given(ROOT_PW.into());
        identity::bootstrap(&configs[0], "root", pw).await.unwrap();
        Self { dir, configs }
    }

    async fn start(&self, id: usize) -> Node {
        // The metadata file lock of a stopped node is released with a delay.
        let mut tries = 0;
        let server = loop {
            match Server::bind(self.configs[id - 1].clone()).await {
                Ok(s) => break s,
                Err(e) if tries < 50 => {
                    tries += 1;
                    assert!(format!("{e:#}").contains("open"), "{e:#}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(e) => panic!("{e:#}"),
            }
        };
        let state = server.state().clone();
        let (stop, rx) = oneshot::channel();
        let task = tokio::spawn(server.serve(async {
            let _ = rx.await;
        }));
        Node { state, stop, task }
    }
}

async fn eventually(what: &str, mut f: impl AsyncFnMut() -> bool) {
    for _ in 0..300 {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("never happened: {what}");
}

async fn manifest(s: &AppState, key: &str) -> ObjectData {
    let k = ObjectKey::new(key).unwrap();
    let v = s
        .meta
        .read(move |v| v.object(&BucketName::new("bkt").unwrap(), &k))
        .await
        .unwrap()
        .unwrap();
    match v.body {
        VersionBody::Data(d) => *d,
        VersionBody::DeleteMarker => panic!("deleted"),
    }
}

/// Fewest replicas any chunk of the object has.
async fn replicas(s: &AppState, key: &str) -> usize {
    let d = manifest(s, key).await;
    let chunks = d.manifest.parts.iter().flat_map(|p| &p.chunks);
    chunks
        .map(|c| match &c.layout {
            ChunkLayout::Replicated { replicas } => replicas.len(),
            _ => panic!("not replicated"),
        })
        .min()
        .unwrap()
}

fn data(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 31 % 251) as u8).collect()
}

fn chunk_files(s: &AppState) -> usize {
    s.stores.iter().map(|s| s.list().unwrap().len()).sum()
}

fn on(c: &Client, n: &Node) -> Client {
    Client {
        state: n.state.clone(),
        ..c.clone()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_cluster_replicates_survives_a_node_and_heals() {
    let lab = Lab::new().await;
    let (n1, n2, n3) = tokio::join!(lab.start(1), lab.start(2), lab.start(3));
    let c1 = key(&n1.state, "root", None).await;
    let (c2, c3) = (on(&c1, &n2), on(&c1, &n3));

    // Any node takes requests, and every node sees a finished write at once.
    c2.put("/bkt", b"").await;
    let big = data(9 * 1024 * 1024 + 7);
    c3.put("/bkt/big", &big).await;
    c2.put("/bkt/small", b"small").await;
    for c in [&c1, &c2, &c3] {
        assert!(c.get("/bkt/big").await.body == big);
        assert_eq!(c.get("/bkt/small").await.body, b"small");
    }
    for i in 0..20 {
        let body = format!("v{i}");
        let (w, r) = if i % 2 == 0 { (&c1, &c3) } else { (&c3, &c2) };
        w.put("/bkt/seq", body.as_bytes()).await;
        assert_eq!(r.get("/bkt/seq").await.body, body.as_bytes());
    }
    assert_eq!(replicas(&n1.state, "big").await, 3);
    for n in [&n1, &n2, &n3] {
        assert_eq!(chunk_files(&n.state), 2, "every node holds both chunks");
    }

    // Exactly one of several racing creations wins.
    let once = [("if-none-match", "*")];
    let (a, b, c) = tokio::join!(
        c1.send("PUT", "/bkt/once", &once, b"1"),
        c2.send("PUT", "/bkt/once", &once, b"2"),
        c3.send("PUT", "/bkt/once", &once, b"3"),
    );
    let won = [&a, &b, &c]
        .iter()
        .filter(|r| r.status == StatusCode::OK)
        .count();
    assert_eq!(won, 1, "{} {} {}", a.text(), b.text(), c.text());

    // Reads survive the loss of the local copy.
    let id = manifest(&n2.state, "big").await.manifest.parts[0].chunks[0].chunk_id;
    std::fs::remove_file(n2.state.stores[0].chunk_path(id)).unwrap();
    assert!(c2.get("/bkt/big").await.body == big);

    // The leader goes away: the others elect a new one and carry on.
    let leader = n1.state.meta.leader().unwrap();
    assert_eq!(leader, 1, "the bootstrapped node leads first");
    drop(c1); // holds the node's state, and with it the disk lock
    n1.stop().await;
    let degraded = data(300_000);
    eventually("writes work without the old leader", async || {
        c2.send("PUT", "/bkt/degraded", &[], &degraded).await.status == StatusCode::OK
    })
    .await;
    assert!(c3.get("/bkt/degraded").await.body == degraded);
    assert!(c3.get("/bkt/big").await.body == big);
    assert_eq!(replicas(&n2.state, "degraded").await, 2);

    // Back again, it catches up and gets the replica it missed.
    let n1 = lab.start(1).await;
    let c1 = on(&c2, &n1);
    assert!(c1.get("/bkt/degraded").await.body == degraded);
    eventually("the missing replica is restored", async || {
        replicas(&n1.state, "degraded").await == 3
    })
    .await;
    let id = manifest(&n1.state, "degraded").await.manifest.parts[0].chunks[0].chunk_id;
    let mut copy = n1.state.stores[0].open(id).unwrap();
    copy.verify().unwrap();

    // With a majority gone nothing is served rather than something wrong.
    n2.stop().await;
    n3.stop().await;
    let (r, g) = tokio::join!(
        c1.send("PUT", "/bkt/alone", &[], b"x"),
        c1.get("/bkt/small")
    );
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert_eq!(g.status, StatusCode::SERVICE_UNAVAILABLE, "{}", g.text());
    n1.stop().await;
    drop(lab.dir);
}

/// Shards each chunk of the object has; panics if it is stored as copies.
async fn shards(s: &AppState, key: &str) -> Vec<usize> {
    let d = manifest(s, key).await;
    let chunks = d.manifest.parts.iter().flat_map(|p| &p.chunks);
    chunks
        .map(|c| match &c.layout {
            ChunkLayout::ErasureCoded { shards, .. } => shards.iter().flatten().count(),
            _ => panic!("not erasure-coded"),
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn large_objects_are_erasure_coded_and_survive_two_nodes() {
    let lab = Lab::with(4).await;
    let (n1, n2, n3, n4) = tokio::join!(lab.start(1), lab.start(2), lab.start(3), lab.start(4));
    let c1 = key(&n1.state, "root", None).await;
    let (c2, c3, c4) = (on(&c1, &n2), on(&c1, &n3), on(&c1, &n4));
    c1.put("/bkt", b"").await;
    eventually("all nodes see each other", async || {
        [&n1, &n2, &n3, &n4].iter().all(|n| {
            let peers = &n.state.cluster.as_ref().unwrap().peers;
            peers.values().all(|p| p.is_alive())
        })
    })
    .await;

    // Two chunks and an odd end; small objects are still copied.
    let big = data(9 * 1024 * 1024 + 7);
    c2.put("/bkt/big", &big).await;
    c2.put("/bkt/medium", &data(200_000)).await;
    assert_eq!(shards(&n1.state, "big").await, [4, 4]);
    assert_eq!(replicas(&n1.state, "medium").await, 3);
    let stored: u64 = [&n1, &n2, &n3, &n4]
        .iter()
        .flat_map(|n| {
            let s = &n.state.stores[0];
            let ids = s.list().unwrap().into_iter();
            ids.map(|id| s.open(id).unwrap().len())
        })
        .sum();
    assert_eq!(stored, 2 * (big.len() as u64 + 1) + 3 * 200_000);
    for c in [&c1, &c2, &c3, &c4] {
        assert!(c.get("/bkt/big").await.body == big);
    }
    // Encrypted on one node, read on the others; shards are ciphertext.
    let sse = [("x-amz-server-side-encryption", "AES256")];
    let r = c4.send("PUT", "/bkt/sealed", &sse, &big).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(shards(&n1.state, "sealed").await, [4, 4]);
    for c in [&c1, &c2, &c3, &c4] {
        assert!(c.get("/bkt/sealed").await.body == big);
    }
    let range = [("range", "bytes=1048570-8388700")];
    let r = c2.send("GET", "/bkt/sealed", &range, b"").await;
    assert!(r.body == big[1_048_570..=8_388_700]);
    // Ranges across units, stripes and chunks.
    let mib = 1024 * 1024;
    for (a, b) in [
        (0, 0),
        (mib / 2 - 3, mib / 2 + 3),
        (mib - 1, mib),
        (8 * mib - 5, 9 * mib + 2),
        (big.len() - 2, big.len() - 1),
    ] {
        let range = format!("bytes={a}-{b}");
        let r = c3.send("GET", "/bkt/big", &[("range", &range)], b"").await;
        assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
        assert!(r.body == big[a..=b], "{range}");
    }

    // Parts are coded as well, a small last one included.
    let start = c1.send("POST", "/bkt/parts?uploads", &[], b"").await;
    let text = start.text();
    let id = text.split("<UploadId>").nth(1).unwrap();
    let id = id.split('<').next().unwrap();
    let (first, last) = (data(5 * mib), data(1001));
    let mut list = String::new();
    for (n, body) in [(1, &first), (2, &last)] {
        let r = c4
            .send(
                "PUT",
                &format!("/bkt/parts?partNumber={n}&uploadId={id}"),
                &[],
                body,
            )
            .await;
        let etag = r.headers["etag"].to_str().unwrap();
        list += &format!("<Part><PartNumber>{n}</PartNumber><ETag>{etag}</ETag></Part>");
    }
    let doc = format!("<CompleteMultipartUpload>{list}</CompleteMultipartUpload>");
    let done = format!("/bkt/parts?uploadId={id}");
    let r = c1.send("POST", &done, &[], doc.as_bytes()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let whole = [&first[..], &last].concat();
    assert_eq!(shards(&n1.state, "parts").await, [4, 4]);
    assert!(c2.get("/bkt/parts").await.body == whole);

    // A damaged and a missing shard: computed from the other two.
    let id = manifest(&n1.state, "big").await.manifest.parts[0].chunks[0].chunk_id;
    std::fs::remove_file(n2.state.stores[0].chunk_path(id)).unwrap();
    let path = n3.state.stores[0].chunk_path(id);
    let mut file = std::fs::read(&path).unwrap();
    let middle = file.len() / 2;
    file[middle] ^= 1;
    std::fs::write(&path, file).unwrap();
    for c in [&c1, &c2, &c3, &c4] {
        assert!(c.get("/bkt/big").await.body == big);
    }

    // With one node gone, new objects are stored as copies until it returns.
    // Shards on a disk that never comes back are computed again.
    drop(c4); // holds the node's state, and with it the disk lock
    n4.stop().await;
    eventually("the others notice", async || {
        let peers = &n1.state.cluster.as_ref().unwrap().peers;
        !peers[&4].is_alive()
    })
    .await;
    c1.put("/bkt/meanwhile", &big).await;
    assert_eq!(replicas(&n1.state, "meanwhile").await, 3);
    assert!(c3.get("/bkt/parts").await.body == whole);
    let n4 = lab.start(4).await;
    let c4 = on(&c1, &n4);
    assert!(c4.get("/bkt/meanwhile").await.body == big);
    for n in [n1, n2, n3, n4] {
        n.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn lost_shards_are_computed_again() {
    let lab = Lab::with(5).await;
    let (n1, n2, n3, n4, n5) = tokio::join!(
        lab.start(1),
        lab.start(2),
        lab.start(3),
        lab.start(4),
        lab.start(5)
    );
    let c = key(&n1.state, "root", None).await;
    c.put("/bkt", b"").await;
    eventually("all nodes see each other", async || {
        let peers = &n1.state.cluster.as_ref().unwrap().peers;
        peers.values().all(|p| p.is_alive())
    })
    .await;
    let big = data(3 * 1024 * 1024 + 11);
    c.put("/bkt/big", &big).await;
    let before = manifest(&n1.state, "big").await.manifest.parts[0].chunks[0].clone();
    let ChunkLayout::ErasureCoded { shards: old, .. } = &before.layout else {
        panic!("not erasure-coded");
    };
    // One that holds a shard, but not the node we are talking to.
    let mut nodes = vec![n2, n3, n4, n5];
    let holds = |n: &Node| {
        let id = n.state.stores[0].disk().superblock().disk_id;
        old.iter().flatten().any(|s| s.target.disk_id == id)
    };
    let gone = nodes.remove(nodes.iter().position(holds).unwrap());
    let disk_id = gone.state.stores[0].disk().superblock().disk_id;
    gone.stop().await;
    let lost = Command::MarkDiskLost {
        disk_id,
        at: n1.state.clock.now(),
    };
    eventually("the group has a leader", async || {
        matches!(n1.state.meta.write(lost.clone()).await, Ok(Ok(_)))
    })
    .await;
    eventually("the shard is on another node", async || {
        let c = manifest(&n1.state, "big").await.manifest.parts[0].chunks[0].clone();
        let ChunkLayout::ErasureCoded { shards, .. } = &c.layout else {
            return false;
        };
        let all = shards.iter().flatten().count() == 4;
        all && shards.iter().flatten().all(|s| s.target.disk_id != disk_id)
    })
    .await;
    let after = manifest(&n1.state, "big").await.manifest.parts[0].chunks[0].clone();
    let ChunkLayout::ErasureCoded { shards: new, .. } = &after.layout else {
        panic!("not erasure-coded");
    };
    for (a, b) in old.iter().flatten().zip(new.iter().flatten()) {
        assert_eq!(a.digest, b.digest, "the same bytes as before");
    }
    let queue = n1.state.meta.read(|v| v.repair_queue(10)).await.unwrap();
    assert!(queue.is_empty());
    assert!(c.get("/bkt/big").await.body == big);
    for n in nodes {
        n.stop().await;
    }
    drop(c);
    n1.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn shards_move_to_a_node_that_was_away() {
    let lab = Lab::with(5).await;
    let (n1, n2, n3, n4, n5) = tokio::join!(
        lab.start(1),
        lab.start(2),
        lab.start(3),
        lab.start(4),
        lab.start(5)
    );
    let c = key(&n1.state, "root", None).await;
    c.put("/bkt", b"").await;
    let others = |up: usize| {
        let peers = &n1.state.cluster.as_ref().unwrap().peers;
        peers.values().filter(|p| p.is_alive()).count() == up
    };
    eventually("all nodes see each other", async || others(4)).await;
    let id = n5.state.stores[0].disk().superblock().disk_id;
    n5.stop().await;
    eventually("the node is missed", async || others(3)).await;
    let body = |i: usize| data(2_000_000 + i);
    for i in 0..12 {
        c.put(&format!("/bkt/k{i}"), &body(i)).await;
    }
    let n5 = lab.start(5).await;
    eventually("the node is back", async || others(4)).await;
    let there = async || {
        let page = n1.state.meta.read(move |v| v.chunks_on(id, None, 100));
        page.await.unwrap().len()
    };
    assert_eq!(there().await, 0);
    assert!(rebalance::switch(&n1.state, true).await.unwrap());
    eventually("the shards are spread", async || {
        !rebalance::load(&n1.state).await.unwrap().running
    })
    .await;
    let p = rebalance::load(&n1.state).await.unwrap();
    assert_eq!((p.failed, p.moved as usize), (0, there().await), "{p:?}");
    assert!((5..=12).contains(&there().await), "{p:?}");
    for i in 0..12 {
        assert_eq!(shards(&n1.state, &format!("k{i}")).await, [4]);
        assert!(on(&c, &n5).get(&format!("/bkt/k{i}")).await.body == body(i));
    }
    let mut p = scrub::Progress::default();
    scrub::run_once(&n5.state, 0, &mut p).await.unwrap();
    assert_eq!((p.chunks as usize, p.replaced), (there().await, 0));
    for n in [n2, n3, n4, n5] {
        n.stop().await;
    }
    drop(c);
    n1.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn data_moves_off_a_lost_disk() {
    let lab = Lab::new().await;
    let (n1, n2, n3) = tokio::join!(lab.start(1), lab.start(2), lab.start(3));
    let c = key(&n1.state, "root", None).await;
    c.put("/bkt", b"").await;
    let body = data(100_000);
    c.put("/bkt/k", &body).await;
    assert_eq!(replicas(&n1.state, "k").await, 3);
    let disk_id = n3.state.stores[0].disk().superblock().disk_id;
    n3.stop().await;
    let lost = Command::MarkDiskLost {
        disk_id,
        at: n1.state.clock.now(),
    };
    n1.state.meta.write(lost).await.unwrap().unwrap();
    eventually("the lost replica is forgotten", async || {
        replicas(&n1.state, "k").await == 2
    })
    .await;
    // No third node is left to take a copy; the chunk stays queued.
    let queue = n1.state.meta.read(|v| v.repair_queue(10)).await.unwrap();
    assert_eq!(queue.len(), 1);
    assert!(on(&c, &n2).get("/bkt/k").await.body == body);

    // The node itself is removed too, asked for on a follower; with two
    // members left the cluster still works.
    let leader = n1.state.meta.leader().unwrap();
    let (l, f) = if leader == 1 { (&n1, &n2) } else { (&n2, &n1) };
    let ask = f.state.cluster.as_ref().unwrap();
    assert_eq!(ask.ask_removal(leader, 9).await, cluster::Removal::Unknown);
    assert_eq!(ask.ask_removal(leader, 3).await, cluster::Removal::Done);
    let voters = || {
        let m = l.state.meta.raft().metrics();
        let m = m.borrow_watched();
        m.membership_config.voter_ids().collect::<Vec<_>>()
    };
    assert_eq!(voters(), [1, 2]);
    assert!(l.state.meta.read(|v| v.disks_in_use()).await.unwrap().len() == 2);
    c.put("/bkt/after", &body).await;
    n2.stop().await;
    n1.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strangers_cannot_talk_to_the_cluster_port() {
    let lab = Lab::new().await;
    let (n1, n2, n3) = tokio::join!(lab.start(1), lab.start(2), lab.start(3));
    let c = lab.configs[0].cluster.as_ref().unwrap();
    let url = format!("https://node-1.noglobe.internal:{}/node", c.listen.port());
    let ca = reqwest::Certificate::from_pem(&std::fs::read(&c.ca_file).unwrap()).unwrap();
    let plain = || {
        reqwest::Client::builder()
            .tls_certs_only([ca.clone()])
            .resolve("node-1.noglobe.internal", c.listen)
    };
    // No certificate.
    assert!(plain().build().unwrap().post(&url).send().await.is_err());
    // A certificate from another authority, with the right name.
    let other = tempfile::tempdir().unwrap();
    certs(other.path(), 1);
    let id = |d: &Path| {
        let mut pem = std::fs::read(d.join("1.crt")).unwrap();
        pem.extend(std::fs::read(d.join("1.key")).unwrap());
        reqwest::Identity::from_pem(&pem).unwrap()
    };
    let forged = plain().identity(id(other.path())).build().unwrap();
    assert!(forged.post(&url).send().await.is_err());
    // A genuine certificate, but a request for another cluster.
    let genuine = plain().identity(id(lab.dir.path())).build().unwrap();
    let r = genuine.post(&url).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 421);
    for n in [n1, n2, n3] {
        n.stop().await;
    }
}

/// Every node refuses an object whose time is over, also before the leader has
/// deleted it, and afterwards nothing of it is left on any of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_object_ends_on_every_node() {
    let lab = Lab::new().await;
    let (n1, n2, n3) = tokio::join!(lab.start(1), lab.start(2), lab.start(3));
    let nodes = [&n1, &n2, &n3];
    let root = key(&n1.state, "root", None).await;
    root.put("/bkt", b"").await;
    let body = data(100_000);
    let h = [("x-noglobe-expires-in", "60")];
    let r = on(&root, &n2).send("PUT", "/bkt/a", &h, &body).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    for n in nodes {
        assert!(on(&root, n).get("/bkt/a").await.body == body);
        n.state.clock.advance_secs(61);
    }
    for n in nodes {
        assert_eq!(on(&root, n).get("/bkt/a").await.code(), "NoSuchKey");
    }
    eventually("the leader deletes it", async || {
        for n in nodes {
            let _ = noglobe_server::lifecycle::end_objects(&n.state).await;
        }
        let (b, k) = (
            BucketName::new("bkt").unwrap(),
            ObjectKey::new("a").unwrap(),
        );
        let left = n1.state.meta.read(move |v| v.current_seq(&b, &k)).await;
        matches!(left, Ok(None))
    })
    .await;
    drop(root);
    for n in [n1, n2, n3] {
        n.stop().await;
    }
}
