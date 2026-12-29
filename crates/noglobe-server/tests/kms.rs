//! The master key: several of them, and a service that keeps it. The service
//! is a small imitation of Vault's transit engine.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use axum::Json;
use axum::extract::Path as Param;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use common::client::*;
use common::{HOST, ROOT_PW};
use noglobe_core::id::ClusterId;
use noglobe_disk::FormatOptions;
use noglobe_server::identity::{self, RootPassword};
use noglobe_server::keyfile::{KeyFile, Stored};
use noglobe_server::{AppState, Config, kms, startup};
use serde_json::{Value, json};

/// Refuses other tokens, and fails as often as `down` says.
async fn vault(down: Arc<AtomicU32>) -> String {
    let answer = move |Param((what, key)): Param<(String, String)>,
                       h: HeaderMap,
                       Json(b): Json<Value>| {
        let down = down.clone();
        async move {
            let left = down.load(Ordering::SeqCst);
            if left > 0 {
                down.store(left - 1, Ordering::SeqCst);
                return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
            }
            if h["x-vault-token"] != "the-token" || key != "noglobe" {
                let e = json!({"errors": ["permission denied"]});
                return (StatusCode::FORBIDDEN, Json(e));
            }
            let turned = |v: &Value| v.as_str().unwrap().chars().rev().collect::<String>();
            let data = match what.as_str() {
                "encrypt" => json!({"ciphertext": format!("vault:v1:{}", turned(&b["plaintext"]))}),
                _ => {
                    let c = json!(b["ciphertext"].as_str().unwrap().replace("vault:v1:", ""));
                    json!({ "plaintext": turned(&c) })
                }
            };
            (StatusCode::OK, Json(json!({ "data": data })))
        }
    };
    let app = axum::Router::new().route("/v1/transit/{what}/{key}", post(answer));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

fn private(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

struct Lab {
    dir: tempfile::TempDir,
}

impl Lab {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let disk = dir.path().join("disk");
        std::fs::create_dir(&disk).unwrap();
        let o = FormatOptions {
            cluster_id: ClusterId::generate(),
            confirm_path: disk.clone(),
        };
        noglobe_disk::format(&disk, &o).unwrap();
        private(&dir.path().join("token"), "the-token\n");
        Self { dir }
    }

    fn key_file(&self) -> PathBuf {
        self.dir.path().join("master.key")
    }

    fn config(&self, kms: Option<&str>) -> Config {
        let d = self.dir.path().display();
        let kms = kms.map(|url| {
            format!(
                "[security.kms]\nurl = \"{url}\"\nkey = \"noglobe\"\ntoken_file = \"{d}/token\"\n"
            )
        });
        Config::parse(&format!(
            "[s3]\nlisten = \"127.0.0.1:0\"\nregion = \"us-east-1\"\n[admin]\nlisten = \"127.0.0.1:0\"\n\
             [[disk]]\npath = \"{d}/disk\"\n[security]\nmaster_key_file = \"{d}/master.key\"\n{}",
            kms.unwrap_or_default()
        ))
        .unwrap()
    }

    async fn bootstrap(&self, c: &Config) {
        let pw = RootPassword::Given(ROOT_PW.into());
        identity::bootstrap(c, "root", pw).await.unwrap();
    }

    async fn open(&self, c: &Config) -> anyhow::Result<Arc<AppState>> {
        let stores = startup::open_stores(c)?;
        let meta = identity::open_group(stores[0].disk()).await?;
        match identity::load(c, &meta).await {
            Ok(i) => Ok(Arc::new(AppState::new(c.clone(), stores, meta, i))),
            Err(e) => {
                meta.shutdown().await?;
                Err(e)
            }
        }
    }
}

const SSE: [(&str, &str); 1] = [("x-amz-server-side-encryption", "AES256")];

#[tokio::test]
async fn a_new_key_seals_and_the_old_one_still_opens() {
    let lab = Lab::new();
    let config = lab.config(None);
    lab.bootstrap(&config).await;
    let s = lab.open(&config).await.unwrap();
    let c = key(&s, "root", None).await;
    let (id, secret) = (c.id.clone(), c.secret.clone());
    c.put("/bkt", b"").await;
    c.send("PUT", "/bkt/old", &SSE, b"old secret").await;
    s.meta.shutdown().await.unwrap();
    drop((c, s));

    let mut f = KeyFile::read(&lab.key_file()).unwrap();
    assert_eq!(f.add().unwrap(), 2);
    f.replace(&lab.key_file()).unwrap();
    f.activate(2).unwrap();
    f.replace(&lab.key_file()).unwrap();
    let s = lab.open(&config).await.unwrap();
    assert_eq!(s.identity.master_keys.last().unwrap().id(), 2);
    // The access key is sealed with the old one as well.
    let state = s.clone();
    let c = Client {
        state,
        id,
        secret,
        host: HOST.into(),
    };
    assert_eq!(c.get("/bkt/old").await.body, b"old secret");
    c.send("PUT", "/bkt/new", &SSE, b"new secret").await;
    assert_eq!(c.get("/bkt/new").await.body, b"new secret");
    // So are the two-factor secret and the access keys that people create now.
    let e = common::Env {
        _dirs: (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()),
        state: s.clone(),
    };
    let (cookie, csrf, _) = common::root_full_session(&e).await;
    let o = common::with(&cookie, &csrf);
    let r = common::call(&e, "POST", "/v1/iam/users/root/keys", json!({}), o).await;
    let new = r.json["access_key_id"].as_str().unwrap().to_string();
    let sealed = s.meta.read(move |v| v.access_key(&new)).await.unwrap();
    // Version, then the number of the key.
    assert_eq!(sealed.unwrap().sealed_secret[..5], [1, 0, 0, 0, 2]);
    drop(e);
    s.meta.shutdown().await.unwrap();
    drop((c, s));

    // Without the first key it is not the file of this deployment.
    f.keys.retain(|(id, _)| *id == 2);
    f.replace(&lab.key_file()).unwrap();
    let e = lab.open(&config).await.unwrap_err().to_string();
    assert!(e.contains("does not belong"), "{e}");
}

#[tokio::test]
async fn the_service_keeps_the_key() {
    let down = Arc::new(AtomicU32::new(0));
    let url = vault(down.clone()).await;
    let lab = Lab::new();
    let config = lab.config(Some(&url));
    lab.bootstrap(&config).await;
    let text = std::fs::read_to_string(lab.key_file()).unwrap();
    assert!(text.contains("key 1 vault vault:v1:"), "{text}");

    // It may come up a little later than the node.
    down.store(2, Ordering::SeqCst);
    let s = lab.open(&config).await.unwrap();
    let c = key(&s, "root", None).await;
    c.put("/bkt", b"").await;
    down.store(u32::MAX, Ordering::SeqCst);
    c.send("PUT", "/bkt/k", &SSE, b"secret").await;
    assert_eq!(c.get("/bkt/k").await.body, b"secret", "not asked again");
    s.meta.shutdown().await.unwrap();
    drop((c, s));
    down.store(0, Ordering::SeqCst);

    let e = lab.open(&lab.config(None)).await.unwrap_err().to_string();
    assert!(e.contains("[security.kms] is not configured"), "{e}");
    private(&lab.dir.path().join("token"), "another");
    let e = lab.open(&config).await.unwrap_err().to_string();
    assert!(e.contains("permission denied"), "{e}");
    assert!(!e.contains("another"), "the token is not shown");
}

#[tokio::test]
async fn an_existing_key_is_wrapped_and_unwrapped() {
    let url = vault(Arc::default()).await;
    let lab = Lab::new();
    lab.bootstrap(&lab.config(None)).await;
    let config = lab.config(Some(&url));
    let kms = kms::of(&config).unwrap().unwrap();
    let plain = KeyFile::read(&lab.key_file()).unwrap();
    let mut f = plain.clone();
    assert_eq!(f.wrap(&kms).await.unwrap(), 1);
    assert_eq!(f.wrap(&kms).await.unwrap(), 0, "once is enough");
    f.replace(&lab.key_file()).unwrap();
    assert!(matches!(f.keys[0].1, Stored::Wrapped(_)));
    let s = lab.open(&config).await.unwrap();
    s.meta.shutdown().await.unwrap();
    f.unwrap_all(Some(&kms)).await.unwrap();
    assert_eq!(f, plain);
}

#[test]
fn the_service_is_only_asked_over_tls() {
    let lab = Lab::new();
    let toml = |url: &str| {
        format!(
            "[s3]\nlisten = \"127.0.0.1:1\"\nregion = \"r\"\n[admin]\nlisten = \"127.0.0.1:2\"\n[[disk]]\npath = \"/d\"\n\
             [security]\nmaster_key_file = \"/k\"\n[security.kms]\nurl = \"{url}\"\nkey = \"k\"\ntoken_file = \"/t\"\n"
        )
    };
    drop(lab);
    for good in [
        "https://vault.example.com:8200",
        "http://127.0.0.1:8200",
        "http://[::1]:1",
    ] {
        Config::parse(&toml(good)).unwrap();
    }
    for bad in [
        "http://vault.example.com",
        "vault",
        "file:///x",
        "http://127.0.0.1.evil.net",
    ] {
        assert!(Config::parse(&toml(bad)).is_err(), "{bad}");
    }
}
