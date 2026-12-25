//! Crash-recovery and corruption tests for the Raft log segment files.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use noglobe_meta::TypeConfig;
use noglobe_meta::log_store::LogStore;
use noglobe_meta::types::Entry;
use openraft::storage::{IOFlushed, RaftLogReader, RaftLogStorage};
use openraft::testing::{blank_ent, log_id};
use openraft::type_config::TypeConfigExt;

const TINY: u64 = 200;

fn ent(i: u64) -> Entry {
    blank_ent::<TypeConfig>(1, 1, i)
}

async fn append(store: &mut LogStore, range: std::ops::Range<u64>) {
    let (tx, rx) = TypeConfig::oneshot();
    store
        .append(range.map(ent), IOFlushed::signal(tx))
        .await
        .unwrap();
    rx.await.unwrap().unwrap();
}

async fn indexes(store: &mut LogStore) -> Vec<u64> {
    store
        .try_get_log_entries(..)
        .await
        .unwrap()
        .iter()
        .map(|e| e.log_id.index)
        .collect()
}

fn segments(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "seg"))
        .collect();
    v.sort();
    v
}

fn flip(path: &Path, from_end: usize) {
    let mut b = fs::read(path).unwrap();
    let i = b.len() - from_end;
    b[i] ^= 0x40;
    fs::write(path, b).unwrap();
}

#[tokio::test]
async fn reopen_preserves_entries_vote_purge_and_truncation() {
    let d = tempfile::tempdir().unwrap();
    {
        let mut s = LogStore::open_with(d.path(), TINY).unwrap();
        append(&mut s, 0..50).await;
        let vote = openraft::impls::Vote::new(3, 2);
        s.save_vote(&vote).await.unwrap();
        s.purge(log_id::<TypeConfig>(1, 1, 10)).await.unwrap();
        s.truncate_after(Some(log_id::<TypeConfig>(1, 1, 40)))
            .await
            .unwrap();
        assert!(segments(d.path()).len() > 2, "tiny segments must rotate");
    }
    let mut s = LogStore::open_with(d.path(), TINY).unwrap();
    assert_eq!(indexes(&mut s).await, (11..=40).collect::<Vec<_>>());
    assert_eq!(
        s.read_vote().await.unwrap(),
        Some(openraft::impls::Vote::new(3, 2))
    );
    let state = s.get_log_state().await.unwrap();
    assert_eq!(state.last_purged_log_id.unwrap().index, 10);
    assert_eq!(state.last_log_id.unwrap().index, 40);
    append(&mut s, 41..45).await;
    drop(s);
    let mut s = LogStore::open_with(d.path(), TINY).unwrap();
    assert_eq!(indexes(&mut s).await, (11..45).collect::<Vec<_>>());
}

#[tokio::test]
async fn torn_tail_short_record_is_truncated() {
    let d = tempfile::tempdir().unwrap();
    {
        let mut s = LogStore::open(d.path()).unwrap();
        append(&mut s, 0..10).await;
    }
    let seg = segments(d.path()).pop().unwrap();
    let len = fs::metadata(&seg).unwrap().len();
    fs::OpenOptions::new()
        .write(true)
        .open(&seg)
        .unwrap()
        .set_len(len - 3)
        .unwrap();

    let mut s = LogStore::open(d.path()).unwrap();
    assert_eq!(indexes(&mut s).await, (0..9).collect::<Vec<_>>());
    append(&mut s, 9..12).await;
    drop(s);
    let mut s = LogStore::open(d.path()).unwrap();
    assert_eq!(indexes(&mut s).await, (0..12).collect::<Vec<_>>());
}

#[tokio::test]
async fn torn_tail_bad_checksum_on_final_record_is_truncated() {
    let d = tempfile::tempdir().unwrap();
    {
        let mut s = LogStore::open(d.path()).unwrap();
        append(&mut s, 0..10).await;
    }
    flip(&segments(d.path()).pop().unwrap(), 2);
    let mut s = LogStore::open(d.path()).unwrap();
    assert_eq!(indexes(&mut s).await, (0..9).collect::<Vec<_>>());
}

#[tokio::test]
async fn mid_log_corruption_is_fatal() {
    let d = tempfile::tempdir().unwrap();
    {
        let mut s = LogStore::open(d.path()).unwrap();
        append(&mut s, 0..10).await;
    }
    let seg = segments(d.path()).pop().unwrap();
    let len = fs::metadata(&seg).unwrap().len() as usize;
    flip(&seg, len / 2);
    let err = LogStore::open(d.path()).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData, "{err}");
}

#[tokio::test]
async fn damage_in_non_final_segment_is_fatal() {
    let d = tempfile::tempdir().unwrap();
    {
        let mut s = LogStore::open_with(d.path(), TINY).unwrap();
        append(&mut s, 0..30).await;
    }
    let first = segments(d.path()).remove(0);
    flip(&first, 2);
    assert!(LogStore::open_with(d.path(), TINY).is_err());
}

#[tokio::test]
async fn lost_leading_segment_is_detected() {
    let d = tempfile::tempdir().unwrap();
    {
        let mut s = LogStore::open_with(d.path(), TINY).unwrap();
        append(&mut s, 5..30).await; // empty log may start past 0; start marker = 5
    }
    fs::remove_file(segments(d.path()).remove(0)).unwrap();
    let err = LogStore::open_with(d.path(), TINY).unwrap_err();
    assert!(err.to_string().contains("gap"), "{err}");
}

#[tokio::test]
async fn bit_rot_is_detected_on_read() {
    let d = tempfile::tempdir().unwrap();
    let mut s = LogStore::open(d.path()).unwrap();
    append(&mut s, 0..10).await;
    let seg = segments(d.path()).pop().unwrap();
    let len = fs::metadata(&seg).unwrap().len() as usize;
    flip(&seg, len / 2);
    let err = s.try_get_log_entries(..).await.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[tokio::test]
async fn incomplete_new_segment_is_removed() {
    let d = tempfile::tempdir().unwrap();
    {
        let mut s = LogStore::open(d.path()).unwrap();
        append(&mut s, 0..5).await;
    }
    // Crash while creating the next segment: partial header only.
    fs::write(d.path().join(format!("{:020}.seg", 5)), b"VIRG").unwrap();
    let mut s = LogStore::open(d.path()).unwrap();
    assert_eq!(indexes(&mut s).await, (0..5).collect::<Vec<_>>());
    assert_eq!(segments(d.path()).len(), 1);
}

#[tokio::test]
async fn append_refuses_holes() {
    let d = tempfile::tempdir().unwrap();
    let mut s = LogStore::open(d.path()).unwrap();
    append(&mut s, 0..5).await;
    let (tx, _rx) = TypeConfig::oneshot();
    assert!(s.append([ent(7)], IOFlushed::signal(tx)).await.is_err());
}
