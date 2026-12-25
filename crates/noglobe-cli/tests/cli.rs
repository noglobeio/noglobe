//! Black-box tests of the `noglobe` binary.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;

fn noglobe() -> Command {
    Command::new(env!("CARGO_BIN_EXE_noglobe"))
}

#[test]
fn version() {
    let out = noglobe().arg("version").output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("noglobe "));
}

#[test]
fn format_requires_confirm() {
    let d = tempfile::tempdir().unwrap();
    let out = noglobe()
        .args(["disk", "format"])
        .arg(d.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
}

#[test]
fn format_inspect_and_refuse_reformat() {
    let d = tempfile::tempdir().unwrap();
    let out = noglobe()
        .args(["disk", "format"])
        .arg(d.path())
        .arg("--confirm")
        .arg(d.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = noglobe()
        .args(["disk", "inspect", "--json"])
        .arg(d.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["primary"]["status"], "valid");
    assert_eq!(v["backup"]["status"], "valid");

    let out = noglobe()
        .args(["disk", "format"])
        .arg(d.path())
        .arg("--confirm")
        .arg(d.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already formatted"));
}

#[test]
fn verify_detects_and_quarantines_corruption() {
    let d = tempfile::tempdir().unwrap();
    noglobe_disk::format(
        d.path(),
        &noglobe_disk::FormatOptions {
            cluster_id: noglobe_core::id::ClusterId::generate(),
            confirm_path: d.path().to_path_buf(),
        },
    )
    .unwrap();
    let path = {
        let store = noglobe_chunk::ChunkStore::new(noglobe_disk::open(d.path()).unwrap()).unwrap();
        let mut w = store
            .create(
                noglobe_core::id::ChunkId::generate(),
                noglobe_core::id::ObjectId::generate(),
                noglobe_core::id::IntentId::generate(),
                1 << 20,
            )
            .unwrap();
        w.write(&[7u8; 100_000]).unwrap();
        w.finish().unwrap().path
    };

    let out = noglobe()
        .args(["disk", "verify"])
        .arg(d.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    let mut bytes = std::fs::read(&path).unwrap();
    bytes[5000] ^= 0x01;
    std::fs::write(&path, &bytes).unwrap();

    let out = noglobe()
        .args(["disk", "verify"])
        .arg(d.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4));
    assert!(
        path.exists(),
        "verify without --quarantine must not move anything"
    );

    let out = noglobe()
        .args(["disk", "verify", "--quarantine"])
        .arg(d.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4));
    assert!(!path.exists());
    assert_eq!(
        std::fs::read_dir(d.path().join("quarantine/corrupt"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn inspect_unformatted_exits_nonzero() {
    let d = tempfile::tempdir().unwrap();
    let out = noglobe()
        .args(["disk", "inspect"])
        .arg(d.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
}
