//! Integration tests for explicit formatting and safe opening.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;

use noglobe_core::id::ClusterId;
use noglobe_disk::layout::{self, Layout};
use noglobe_disk::{DiskError, FormatOptions, SlotStatus, SuperblockHealth, format, inspect, open};

fn opts(path: &Path) -> FormatOptions {
    FormatOptions {
        cluster_id: ClusterId::generate(),
        confirm_path: path.to_path_buf(),
    }
}

#[test]
fn format_then_open() {
    let dir = tempfile::tempdir().unwrap();
    let sb = format(dir.path(), &opts(dir.path())).unwrap();
    let disk = open(dir.path()).unwrap();
    assert_eq!(disk.superblock(), &sb);
    assert_eq!(disk.health(), &SuperblockHealth::Healthy);
    for d in layout::LAYOUT_DIRS {
        assert!(dir.path().join(d).is_dir());
    }
}

#[test]
fn open_unformatted_fails_and_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(open(dir.path()), Err(DiskError::NotFormatted(_))));
    assert_eq!(
        fs::read_dir(dir.path()).unwrap().count(),
        0,
        "open must not write anything"
    );
}

#[test]
fn refuses_non_empty_directory() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("precious.dat"), b"user data").unwrap();
    let err = format(dir.path(), &opts(dir.path())).unwrap_err();
    assert!(matches!(err, DiskError::NotEmpty { .. }), "{err}");
    assert_eq!(
        fs::read(dir.path().join("precious.dat")).unwrap(),
        b"user data"
    );
}

#[test]
fn ignores_lost_and_found() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("lost+found")).unwrap();
    format(dir.path(), &opts(dir.path())).unwrap();
}

#[test]
fn refuses_double_format() {
    let dir = tempfile::tempdir().unwrap();
    let sb = format(dir.path(), &opts(dir.path())).unwrap();
    let err = format(dir.path(), &opts(dir.path())).unwrap_err();
    match err {
        DiskError::AlreadyFormatted(_, id) => assert_eq!(id, sb.disk_id.to_string()),
        other => panic!("unexpected {other}"),
    }
}

#[test]
fn refuses_format_when_only_backup_survives() {
    let dir = tempfile::tempdir().unwrap();
    format(dir.path(), &opts(dir.path())).unwrap();
    fs::remove_file(dir.path().join(layout::SUPERBLOCK_PRIMARY)).unwrap();
    assert!(matches!(
        format(dir.path(), &opts(dir.path())),
        Err(DiskError::AlreadyFormatted(..))
    ));
}

#[test]
fn confirmation_must_match() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut o = opts(dir.path());
    o.confirm_path = other.path().to_path_buf();
    assert!(matches!(
        format(dir.path(), &o),
        Err(DiskError::ConfirmationMismatch { .. })
    ));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn resumes_interrupted_format() {
    let dir = tempfile::tempdir().unwrap();
    // Simulate a crash after layout dirs were created but before the
    // superblock commit point, including a torn temporary superblock.
    for d in layout::LAYOUT_DIRS {
        fs::create_dir(dir.path().join(d)).unwrap();
    }
    fs::write(dir.path().join(".noglobe.sb.tmp"), b"torn").unwrap();
    format(dir.path(), &opts(dir.path())).unwrap();
    open(dir.path()).unwrap();
}

#[test]
fn does_not_resume_if_layout_dir_has_content() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(layout::CHUNKS_DIR)).unwrap();
    fs::write(dir.path().join(layout::CHUNKS_DIR).join("x"), b"data").unwrap();
    assert!(matches!(
        format(dir.path(), &opts(dir.path())),
        Err(DiskError::NotEmpty { .. })
    ));
}

#[test]
fn degraded_when_primary_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let sb = format(dir.path(), &opts(dir.path())).unwrap();
    let primary = Layout::new(dir.path()).primary_superblock();
    let mut bytes = fs::read(&primary).unwrap();
    bytes[20] ^= 0xff;
    fs::write(&primary, &bytes).unwrap();

    let disk = open(dir.path()).unwrap();
    assert_eq!(disk.superblock(), &sb);
    match disk.health() {
        SuperblockHealth::Degraded { primary, backup } => {
            assert!(matches!(primary, SlotStatus::Corrupt { .. }));
            assert!(matches!(backup, SlotStatus::Valid { .. }));
        }
        SuperblockHealth::Healthy => panic!("expected degraded"),
    }
    // Opening must not silently repair the corrupt copy.
    assert_eq!(fs::read(&primary).unwrap(), bytes);
}

#[test]
fn both_corrupt_is_an_error_not_unformatted() {
    let dir = tempfile::tempdir().unwrap();
    format(dir.path(), &opts(dir.path())).unwrap();
    let l = Layout::new(dir.path());
    fs::write(l.primary_superblock(), b"garbage").unwrap();
    fs::write(l.backup_superblock(), b"garbage").unwrap();
    assert!(matches!(
        open(dir.path()),
        Err(DiskError::CorruptSuperblock { .. })
    ));
    // And it must still refuse to be reformatted.
    assert!(matches!(
        format(dir.path(), &opts(dir.path())),
        Err(DiskError::AlreadyFormatted(..))
    ));
}

#[test]
fn mismatched_superblocks_refused() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    format(a.path(), &opts(a.path())).unwrap();
    format(b.path(), &opts(b.path())).unwrap();
    let lb = Layout::new(b.path());
    fs::copy(
        lb.backup_superblock(),
        Layout::new(a.path()).backup_superblock(),
    )
    .unwrap();
    assert!(matches!(
        open(a.path()),
        Err(DiskError::SuperblockMismatch(_))
    ));
}

#[test]
fn missing_layout_dir_refused() {
    let dir = tempfile::tempdir().unwrap();
    format(dir.path(), &opts(dir.path())).unwrap();
    fs::remove_dir(dir.path().join(layout::STAGING_DIR)).unwrap();
    assert!(matches!(
        open(dir.path()),
        Err(DiskError::LayoutDamaged { .. })
    ));
}

#[test]
fn exclusive_lock() {
    let dir = tempfile::tempdir().unwrap();
    format(dir.path(), &opts(dir.path())).unwrap();
    let first = open(dir.path()).unwrap();
    assert!(matches!(open(dir.path()), Err(DiskError::InUse(_))));
    drop(first);
    open(dir.path()).unwrap();
}

#[test]
fn inspect_is_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let report = inspect(dir.path()).unwrap();
    assert_eq!(report.primary, SlotStatus::Missing);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}
