//! `noglobed --try`: works without a second factor, leaves nothing behind, and
//! cannot be switched on for a real server.

#![allow(clippy::unwrap_used)]

mod common;

use axum::http::StatusCode;
use common::{Env, Opts, call, login, with};
use noglobe_server::{Config, trial};
use serde_json::json;

#[test]
fn a_configuration_file_cannot_ask_for_it() {
    let disk = "[[disk]]\npath = \"/d\"\n";
    assert!(!Config::parse(disk).unwrap().auth.trial);
    for value in ["true", "false"] {
        let text = format!("{disk}[auth]\ntrial = {value}\n");
        assert!(Config::parse(&text).is_err());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn everything_works_and_nothing_is_left() {
    let parent = tempfile::tempdir().unwrap();
    let listen = "127.0.0.1:0".parse().unwrap();
    let t = trial::start(parent.path(), listen).await.unwrap();
    let dir = t.directory.path().to_path_buf();
    assert_eq!(dir.parent().unwrap(), parent.path());
    // A second one does not get in the way.
    let other = trial::start(parent.path(), listen).await.unwrap();
    assert_ne!(other.password, t.password);
    assert_ne!(other.directory.path(), dir);

    let e = Env {
        _dirs: (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()),
        state: t.server.state().clone(),
    };
    let wrong = login(&e, "root", &other.password).await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    let r = login(&e, "root", &t.password).await;
    assert_eq!(r.json["status"], "ok", "{:?}", r.json);
    let o = with(&r.cookie().unwrap(), &r.csrf());
    let s = call(&e, "GET", "/v1/auth/session", json!({}), o.clone()).await;
    assert_eq!(s.json["trial"], true);
    // Administration, which elsewhere demands a second factor.
    let u = json!({"name": "anna", "password": "a long enough passphrase"});
    let r = call(&e, "POST", "/v1/iam/users", u, o).await;
    assert!(r.status.is_success(), "{:?}", r.json);
    // Not without signing in.
    let r = call(&e, "GET", "/v1/iam/users", json!({}), Opts::default()).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    drop(e);
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let served = tokio::spawn(t.server.serve(async {
        let _ = rx.await;
    }));
    tx.send(()).unwrap();
    served.await.unwrap().unwrap();
    drop(t.directory);
    assert!(!dir.exists());
    assert!(other.directory.path().exists());
}
