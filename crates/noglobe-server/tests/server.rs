//! Server integration tests: startup safety checks, router behaviour, and an
//! end-to-end run over real TCP sockets.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use noglobe_core::id::ClusterId;
use noglobe_disk::FormatOptions;
use noglobe_server::{AppState, Config, Server, admin, s3, startup};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

fn format_disk(path: &Path, cluster: ClusterId) {
    noglobe_disk::format(
        path,
        &FormatOptions {
            cluster_id: cluster,
            confirm_path: path.to_path_buf(),
        },
    )
    .unwrap();
}

fn config_for(paths: &[&Path]) -> Config {
    let mut toml = String::from(
        "[s3]\nlisten = \"127.0.0.1:0\"\nregion = \"us-east-1\"\n[admin]\nlisten = \"127.0.0.1:0\"\n",
    );
    for p in paths {
        toml.push_str(&format!("[[disk]]\npath = {:?}\n", p.display().to_string()));
    }
    Config::parse(&toml).unwrap()
}

async fn body_string(resp: axum::response::Response) -> String {
    String::from_utf8(
        resp.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap()
}

/// What `noglobed` says when it cannot start with this configuration file.
fn complaint(config: &Path) -> String {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_noglobed"))
        .arg("--config")
        .arg(config)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    String::from_utf8(out.stderr).unwrap()
}

#[test]
fn points_to_the_setup_only_if_there_is_no_configuration() {
    let d = tempfile::tempdir().unwrap();
    let file = d.path().join("noglobe.toml");
    let said = complaint(&file);
    let lines: Vec<_> = said.lines().collect();
    assert_eq!(lines.len(), 2, "{said}");
    assert!(lines[0].contains("noglobe.toml"), "{said}");
    assert!(lines[1].contains("noglobe setup"), "{said}");

    // It exists but is wrong, or cannot be read: a setup would not help.
    std::fs::write(&file, "nonsense = ").unwrap();
    assert!(!complaint(&file).contains("noglobe setup"));
    assert!(!complaint(d.path()).contains("noglobe setup"));
}

#[test]
fn refuses_unformatted_disk_and_does_not_format_it() {
    let d = tempfile::tempdir().unwrap();
    let err = startup::open_disks(&config_for(&[d.path()])).unwrap_err();
    assert!(format!("{err:#}").contains("not a Noglobe disk"), "{err:#}");
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
}

#[test]
fn startup_recovers_staging_but_check_config_does_not() {
    let d = tempfile::tempdir().unwrap();
    format_disk(d.path(), ClusterId::generate());
    let leftover = d
        .path()
        .join("staging")
        .join(format!("{}.vc.tmp", noglobe_core::id::ChunkId::generate()));
    std::fs::write(&leftover, b"torn write").unwrap();
    let config = config_for(&[d.path()]);

    drop(startup::open_disks(&config).unwrap());
    assert!(
        leftover.exists(),
        "--check-config path must not modify disks"
    );

    drop(startup::open_stores(&config).unwrap());
    assert!(
        !leftover.exists(),
        "server start removes in-flight staging files"
    );
}

#[test]
fn refuses_mixed_clusters() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    format_disk(a.path(), ClusterId::generate());
    format_disk(b.path(), ClusterId::generate());
    let err = startup::open_disks(&config_for(&[a.path(), b.path()])).unwrap_err();
    assert!(format!("{err:#}").contains("refusing to mix"), "{err:#}");
}

#[test]
fn refuses_cloned_disk() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let cluster = ClusterId::generate();
    format_disk(a.path(), cluster);
    // Simulate a block-level clone: identical superblocks and layout.
    for entry in std::fs::read_dir(a.path()).unwrap() {
        let entry = entry.unwrap();
        let dst = b.path().join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir(dst).unwrap();
        } else {
            std::fs::copy(entry.path(), dst).unwrap();
        }
    }
    let err = startup::open_disks(&config_for(&[a.path(), b.path()])).unwrap_err();
    assert!(format!("{err:#}").contains("cloned disk"), "{err:#}");
}

async fn state_with_disks(n: usize) -> (Vec<tempfile::TempDir>, Arc<AppState>) {
    let cluster = ClusterId::generate();
    let dirs: Vec<_> = (0..n).map(|_| tempfile::tempdir().unwrap()).collect();
    for d in &dirs {
        format_disk(d.path(), cluster);
    }
    let paths: Vec<&Path> = dirs.iter().map(|d| d.path()).collect();
    let config = config_for(&paths);
    let stores = startup::open_stores(&config).unwrap();
    let meta = noglobe_server::identity::open_group(stores[0].disk())
        .await
        .unwrap();
    let ident = noglobe_server::identity::load(&config, &meta)
        .await
        .unwrap();
    (dirs, Arc::new(AppState::new(config, stores, meta, ident)))
}

#[tokio::test]
async fn s3_refuses_anonymous_requests_with_xml() {
    let (_dirs, state) = state_with_disks(1).await;
    let app = s3::router(state.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/bucket/a&b")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(resp.headers()["content-type"], "application/xml");
    assert!(resp.headers().contains_key("x-amz-request-id"));
    let body = body_string(resp).await;
    assert!(body.contains("<Code>AccessDenied</Code>"));
    assert!(
        body.contains("<Resource>/bucket/a&amp;b</Resource>"),
        "{body}"
    );
    let metrics = state
        .metrics
        .render(&noglobe_server::metrics::ClusterGauges::default())
        .unwrap();
    assert!(
        metrics.contains("noglobe_s3_requests_total{status=\"403\"} 1"),
        "{metrics}"
    );
}

#[tokio::test]
async fn reserved_namespace_on_s3_port() {
    let (_dirs, state) = state_with_disks(1).await;
    let app = s3::router(state.clone());
    let get = |uri: &str| Request::builder().uri(uri).body(Body::empty()).unwrap();

    let resp = app
        .clone()
        .oneshot(get("/_noglobe/health/live"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = app
        .clone()
        .oneshot(get("/_noglobe/health/ready"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    state.ready.store(true, Ordering::SeqCst);
    let resp = app
        .clone()
        .oneshot(get("/_noglobe/health/ready"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // The unauthenticated admin endpoints stay on the admin listener only;
    // the public port serves the console and the authenticated API.
    for path in ["/_noglobe/v1/info", "/_noglobe/metrics"] {
        let resp = app.clone().oneshot(get(path)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
    }
    // Everything else is still S3.
    let resp = app.oneshot(get("/noglobe/health/live")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn s3_head_has_no_body() {
    let (_dirs, state) = state_with_disks(1).await;
    let resp = s3::router(state)
        .oneshot(
            Request::builder()
                .method(Method::HEAD)
                .uri("/b/k")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(body_string(resp).await.is_empty());
}

#[tokio::test]
async fn admin_endpoints() {
    let (_dirs, state) = state_with_disks(2).await;
    let app = admin::router(state.clone());
    let get = |uri: &str| Request::builder().uri(uri).body(Body::empty()).unwrap();

    let resp = app.clone().oneshot(get("/health/live")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = app.clone().oneshot(get("/health/ready")).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "not ready before serve()"
    );
    state.ready.store(true, Ordering::SeqCst);
    let resp = app.clone().oneshot(get("/health/ready")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = app.clone().oneshot(get("/v1/info")).await.unwrap();
    let info: serde_json::Value = serde_json::from_str(&body_string(resp).await).unwrap();
    assert_eq!(info["disks"].as_array().unwrap().len(), 2);
    assert_eq!(info["s3_operations_implemented"], true);
    assert_eq!(info["disks"][0]["superblock"]["state"], "healthy");

    let resp = app.oneshot(get("/metrics")).await.unwrap();
    let text = body_string(resp).await;
    assert!(text.contains("noglobe_build_info"));
    assert!(text.contains("noglobe_disk_info"));
}

async fn http_get(addr: std::net::SocketAddr, path: &str) -> String {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n").as_bytes(),
    )
    .await
    .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}

#[tokio::test]
async fn metrics_say_when_the_certificate_ends() {
    let d = tempfile::tempdir().unwrap();
    format_disk(d.path(), ClusterId::generate());
    let name = "noglobe_tls_certificate_not_after_seconds";
    let shown = async |config| {
        let server = Server::bind(config).await.unwrap();
        let app = admin::router(server.state().clone());
        let req = Request::get("/metrics").body(Body::empty()).unwrap();
        body_string(app.oneshot(req).await.unwrap()).await
    };
    let plain = shown(config_for(&[d.path()])).await;
    assert!(!plain.contains(name), "{plain}");

    let d = tempfile::tempdir().unwrap();
    format_disk(d.path(), ClusterId::generate());
    let files = tempfile::tempdir().unwrap();
    let (cert, key) = (files.path().join("crt"), files.path().join("key"));
    let pair = rcgen::KeyPair::generate().unwrap();
    let mut p = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap();
    p.not_after = rcgen::date_time_ymd(2030, 1, 1);
    std::fs::write(&cert, p.self_signed(&pair).unwrap().pem()).unwrap();
    std::fs::write(&key, pair.serialize_pem()).unwrap();
    let mut config = config_for(&[d.path()]);
    config.s3.tls_cert_file = Some(cert);
    config.s3.tls_key_file = Some(key);
    let text = shown(config).await;
    assert!(text.contains(&format!("\n{name} 1893456000\n")), "{text}");
}

#[tokio::test]
async fn end_to_end_serve_and_graceful_shutdown() {
    let d = tempfile::tempdir().unwrap();
    format_disk(d.path(), ClusterId::generate());
    let server = Server::bind(config_for(&[d.path()])).await.unwrap();
    let (s3_addr, admin_addr) = (server.s3_addr().unwrap(), server.admin_addr().unwrap());

    // While bound, the disk is locked against a second process/opener.
    assert!(matches!(
        noglobe_disk::open(d.path()),
        Err(noglobe_disk::DiskError::InUse(_))
    ));

    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(server.serve(async {
        let _ = stop_rx.await;
    }));

    let mut ready = String::new();
    for _ in 0..50 {
        ready = http_get(admin_addr, "/health/ready").await;
        if ready.starts_with("HTTP/1.1 200") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(ready.starts_with("HTTP/1.1 200"), "{ready}");
    let s3 = http_get(s3_addr, "/").await;
    assert!(s3.starts_with("HTTP/1.1 403"), "{s3}");

    stop_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
    // After shutdown the disk lock is released.
    noglobe_disk::open(d.path()).unwrap();
}
