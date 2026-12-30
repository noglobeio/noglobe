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
fn completions_for_each_shell() {
    for (shell, begins) in [
        ("bash", "_noglobe()"),
        ("zsh", "#compdef noglobe"),
        ("fish", "# Print an optspec"),
    ] {
        let out = noglobe().args(["completions", shell]).output().unwrap();
        assert!(out.status.success(), "{shell}");
        let script = String::from_utf8(out.stdout).unwrap();
        assert!(script.starts_with(begins), "{shell}: {script:.80}");
        assert!(script.contains("bootstrap"), "{shell}");
    }
    let out = noglobe().args(["completions", "tcsh"]).output().unwrap();
    assert!(!out.status.success());
}

#[test]
fn manual_pages_for_every_command() {
    let d = tempfile::tempdir().unwrap();
    let out = noglobe().arg("man").arg(d.path()).output().unwrap();
    assert!(out.status.success());
    let page = |name: &str| {
        let text = std::fs::read_to_string(d.path().join(name)).unwrap();
        text.replace("\\-", "-")
    };
    assert!(page("noglobe.1").contains(".TH noglobe 1"));
    assert!(page("noglobe-setup.1").contains("--without-tls"));
    assert!(page("noglobe-admin-bootstrap.1").contains("--generate-password"));
    // The command that makes them is of no use to anybody else.
    assert!(!page("noglobe.1").contains("noglobe-man"));
    assert!(!d.path().join("noglobe-man.1").exists());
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

#[test]
fn setup_does_everything_once() {
    let d = tempfile::tempdir().unwrap();
    let at = |p: &str| d.path().join(p);
    let run = |disks: &[&str], more: &[&str]| {
        let mut c = noglobe();
        c.arg("setup").arg("--config").arg(at("conf/noglobe.toml"));
        for p in disks {
            c.arg("--disk").arg(at(p));
        }
        let out = c.args(more).output().unwrap();
        let text = [out.stdout, out.stderr].concat();
        (
            out.status.success(),
            String::from_utf8_lossy(&text).into_owned(),
        )
    };
    // Nothing is left behind when something is wrong.
    std::fs::create_dir(at("used")).unwrap();
    std::fs::write(at("used/photo.jpg"), "x").unwrap();
    for (disks, more, why) in [
        (&["d1", "used"][..], &[][..], "is not empty"),
        (&["d1"], &["--listen", "0.0.0.0:9000"], "--tls-cert"),
        (&["none/d1"], &[], "creating"),
        (&["d1", "d1"], &[], ""),
    ] {
        let (ok, text) = run(disks, more);
        assert!(!ok && text.contains(why), "{text}");
        assert!(
            !at("conf/noglobe.toml").exists() && !at("d1").exists(),
            "{text}"
        );
    }

    let (ok, text) = run(
        &["d1", "d2"],
        &["--listen", "0.0.0.0:9000", "--without-tls"],
    );
    assert!(ok, "{text}");
    assert!(text.contains("Generated root password"), "{text}");
    let config = noglobe_server::Config::load(&at("conf/noglobe.toml")).unwrap();
    assert_eq!(config.disks.len(), 2);
    assert!(config.auth.console_without_tls);
    assert!(at("conf/master.key").exists());

    let before = std::fs::read(at("conf/noglobe.toml")).unwrap();
    let (ok, text) = run(&["d3"], &[]);
    assert!(!ok && text.contains("noglobe.toml"), "{text}");
    assert_eq!(std::fs::read(at("conf/noglobe.toml")).unwrap(), before);
    assert!(!at("d3").exists());
}
