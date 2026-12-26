//! IAM bootstrap and master-key handling.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use noglobe_core::id::ClusterId;
use noglobe_disk::FormatOptions;
use noglobe_server::identity::{self, RootPassword};
use noglobe_server::{Config, Server};

const GOOD_PW: &str = "correct horse battery staple";

struct Env {
    _disk: tempfile::TempDir,
    secrets: tempfile::TempDir,
    disk: PathBuf,
}

impl Env {
    fn new() -> Self {
        let disk = tempfile::tempdir().unwrap();
        noglobe_disk::format(
            disk.path(),
            &FormatOptions {
                cluster_id: ClusterId::generate(),
                confirm_path: disk.path().to_path_buf(),
            },
        )
        .unwrap();
        let path = disk.path().to_path_buf();
        Self {
            _disk: disk,
            secrets: tempfile::tempdir().unwrap(),
            disk: path,
        }
    }

    fn key_path(&self) -> PathBuf {
        self.secrets.path().join("master.key")
    }

    fn config(&self, with_key: bool) -> Config {
        let mut t = format!(
            "[s3]\nlisten = \"127.0.0.1:0\"\nregion = \"us-east-1\"\n[admin]\nlisten = \"127.0.0.1:0\"\n[[disk]]\npath = {:?}\n",
            self.disk.display().to_string()
        );
        if with_key {
            t.push_str(&format!(
                "[security]\nmaster_key_file = {:?}\n",
                self.key_path().display().to_string()
            ));
        }
        Config::parse(&t).unwrap()
    }
}

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bootstrap_creates_root_and_key_once() {
    let env = Env::new();
    let cfg = env.config(true);
    let report = identity::bootstrap(&cfg, "root", RootPassword::Given(GOOD_PW.into()))
        .await
        .unwrap();
    assert!(report.master_key_created);
    assert_eq!(mode(&env.key_path()), 0o600);
    let err = identity::bootstrap(&cfg, "root", RootPassword::Given(GOOD_PW.into()))
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("already bootstrapped"),
        "{err:#}"
    );

    // The server starts, reports the bootstrap and sees an Argon2id root.
    let server = Server::bind(cfg.clone()).await.unwrap();
    let addr = server.admin_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(server.serve(async move {
        let _ = rx.await;
    }));
    let info = http_get(addr, "/v1/info").await;
    assert!(info.contains("\"iam_bootstrapped\":true"), "{info}");
    tx.send(()).unwrap();
    task.await.unwrap().unwrap();

    // While the server is down, read the stored record directly.
    let disks = noglobe_server::startup::open_disks(&cfg).unwrap();
    let g = identity::open_group(&disks[0]).await.unwrap();
    let root = g.read(|v| v.user("root")).await.unwrap().unwrap();
    assert!(root.is_root);
    let hash = root.password_hash.unwrap();
    assert!(hash.starts_with("$argon2id$") && hash.contains("m=65536,t=3,p=1"));
    assert!(noglobe_iam::password::verify(GOOD_PW, &hash));
    assert_eq!(
        g.read(|v| v.policies()).await.unwrap().len(),
        noglobe_iam::policy::builtin::ALL.len()
    );
    g.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bootstrap_refuses_while_server_runs_and_weak_passwords() {
    let env = Env::new();
    let cfg = env.config(true);
    let err = identity::bootstrap(&cfg, "root", RootPassword::Given("password123!".into()))
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("rejected"), "{err:#}");
    assert!(!env.key_path().exists(), "nothing created on rejection");
    let err = identity::bootstrap(&env.config(false), "root", RootPassword::Generate)
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("master_key_file"), "{err:#}");

    let server = Server::bind(cfg.clone()).await.unwrap();
    let err = identity::bootstrap(&cfg, "root", RootPassword::Generate)
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").to_lowercase().contains("lock"),
        "{err:#}"
    );
    drop(server);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_refuses_missing_wrong_or_exposed_key() {
    let env = Env::new();
    let cfg = env.config(true);
    let r = identity::bootstrap(&cfg, "admin", RootPassword::Generate)
        .await
        .unwrap();
    assert!(r.generated_password.as_ref().is_some_and(|p| p.len() >= 40));

    // Key not configured.
    let err = Server::bind(env.config(false)).await.unwrap_err();
    assert!(format!("{err:#}").contains("master_key_file"), "{err:#}");

    // World-readable key file.
    std::fs::set_permissions(env.key_path(), std::fs::Permissions::from_mode(0o644)).unwrap();
    let err = Server::bind(cfg.clone()).await.unwrap_err();
    assert!(format!("{err:#}").contains("chmod 600"), "{err:#}");
    std::fs::set_permissions(env.key_path(), std::fs::Permissions::from_mode(0o600)).unwrap();

    // A different key (e.g. from another cluster).
    let original = std::fs::read(env.key_path()).unwrap();
    std::fs::remove_file(env.key_path()).unwrap();
    noglobe_server::keyfile::create(&env.key_path(), None)
        .await
        .unwrap();
    let err = Server::bind(cfg.clone()).await.unwrap_err();
    assert!(format!("{err:#}").contains("does not belong"), "{err:#}");

    // The right key again: starts.
    std::fs::remove_file(env.key_path()).unwrap();
    std::fs::write(env.key_path(), original).unwrap();
    std::fs::set_permissions(env.key_path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    drop(Server::bind(cfg).await.unwrap());
}

#[test]
fn key_file_must_not_live_on_a_data_disk() {
    let env = Env::new();
    let t = format!(
        "[[disk]]\npath = {:?}\n[security]\nmaster_key_file = {:?}\n",
        env.disk.display().to_string(),
        env.disk.join("master.key").display().to_string()
    );
    assert!(Config::parse(&t).is_err());
}

async fn http_get(addr: std::net::SocketAddr, path: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}
