//! Three real nodes in one process: mutual TLS between them, real disks.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use common::ROOT_PW;
use common::client::*;
use noglobe_core::id::ClusterId;
use noglobe_core::manifest::{ChunkLayout, ObjectData, VersionBody};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_disk::FormatOptions;
use noglobe_meta::Command;
use noglobe_server::{AppState, Config, Server, cluster, identity};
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

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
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
        let dir = tempfile::tempdir().unwrap();
        certs(dir.path(), 3);
        let cluster_id = ClusterId::generate();
        let ports: Vec<_> = (0..3).map(|_| free_port()).collect();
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
