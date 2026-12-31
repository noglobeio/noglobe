//! Crash-recovery and corruption tests for the Raft log segment files.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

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
    append_all(store, range.map(ent).collect()).await;
}

async fn append_all(store: &mut LogStore, entries: Vec<Entry>) {
    let (tx, rx) = TypeConfig::oneshot();
    store.append(entries, IOFlushed::signal(tx)).await.unwrap();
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

const HEADER: usize = 20;

/// Offsets of all records, and the end of the last one.
fn records(b: &[u8]) -> Vec<usize> {
    let mut at = vec![32];
    loop {
        let i = *at.last().unwrap();
        match b.get(i + 4..i + 8) {
            Some(len) if b[i..i + 4] != [0; 4] => {
                let len = u32::from_le_bytes(len.try_into().unwrap()) as usize;
                at.push(i + HEADER + len);
            }
            _ => return at,
        }
    }
}

fn change(path: &Path, f: impl FnOnce(&mut [u8], Vec<usize>)) {
    let mut b = fs::read(path).unwrap();
    let at = records(&b);
    f(&mut b, at);
    fs::write(path, b).unwrap();
}

/// Flip a bit of the last byte of record `n`.
fn flip(path: &Path, n: usize) {
    change(path, |b, at| b[at[n + 1] - 1] ^= 0x40);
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
    let end = *records(&fs::read(&seg).unwrap()).last().unwrap() as u64;
    let file = fs::OpenOptions::new().write(true).open(&seg).unwrap();
    assert!(file.metadata().unwrap().len() > end, "space is prepared");
    file.set_len(end - 3).unwrap();

    let mut s = LogStore::open(d.path()).unwrap();
    assert_eq!(indexes(&mut s).await, (0..9).collect::<Vec<_>>());
    append(&mut s, 9..12).await;
    drop(s);
    let mut s = LogStore::open(d.path()).unwrap();
    assert_eq!(indexes(&mut s).await, (0..12).collect::<Vec<_>>());
}

#[tokio::test]
async fn damage_to_the_final_record_is_fatal() {
    let d = tempfile::tempdir().unwrap();
    {
        let mut s = LogStore::open(d.path()).unwrap();
        append(&mut s, 0..10).await;
    }
    let seg = segments(d.path()).pop().unwrap();
    let good = fs::read(&seg).unwrap();
    let at = records(&good);
    // A sector that was not written holds zeros. This one holds the record.
    for byte in at[9]..at[10] {
        fs::write(&seg, &good).unwrap();
        change(&seg, |b, _| b[byte] ^= 0x40);
        let err = LogStore::open(d.path()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData, "{err}");
    }
    // A changed bit in unused space is no lost record.
    fs::write(&seg, &good).unwrap();
    change(&seg, |b, at| b[at[10] + 5] ^= 0x40);
    let mut s = LogStore::open(d.path()).unwrap();
    assert_eq!(indexes(&mut s).await, (0..10).collect::<Vec<_>>());
}

/// An entry of about `len` bytes, none of them zero.
fn large(i: u64, len: usize) -> Entry {
    use noglobe_core::manifest::ChunkLayout;
    let mut data = common::object_data(len as u64, &i.to_string());
    data.manifest.parts[0].chunks[0].layout = ChunkLayout::Inline {
        payload: (0..len)
            .map(|n| (n * 7) as u8 | 1)
            .collect::<Vec<_>>()
            .into(),
    };
    let mut e = ent(i);
    e.payload = openraft::EntryPayload::Normal(noglobe_meta::Command::PutInline {
        bucket: common::bucket("bkt"),
        key: common::key("k"),
        created_at: common::ts(1),
        data: Box::new(data),
        condition: None,
    });
    e
}

/// A log whose last write is `last`, its contents, and where that write begins.
async fn log_with(dir: &Path, last: Vec<Entry>) -> (PathBuf, Vec<u8>, usize) {
    let mut s = LogStore::open(dir).unwrap();
    append(&mut s, 0..3).await;
    append_all(&mut s, last).await;
    drop(s);
    let seg = segments(dir).pop().unwrap();
    let good = fs::read(&seg).unwrap();
    let from = records(&good)[3];
    (seg, good, from)
}

fn random(seed: &mut u64) -> usize {
    // SplitMix64
    *seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *seed;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (z ^ (z >> 31)) as usize >> 1
}

const SECTOR: usize = 512;

/// The server must start whatever sectors of the last write a crash has kept.
#[tokio::test]
async fn any_sectors_of_the_last_write_may_be_missing() {
    let mut seed = 66;
    for round in 0..12 {
        let d = tempfile::tempdir().unwrap();
        let last = (3..9).map(|i| match random(&mut seed) % 3 {
            0 => ent(i),
            _ => large(i, random(&mut seed) % 5000),
        });
        let (seg, good, from) = log_with(d.path(), last.collect()).await;
        let at = records(&good);
        let end = at[9];
        for _ in 0..25 {
            let mut b = good.clone();
            let mut lost = end;
            let one_in = 1 + random(&mut seed) % 12;
            for sector in from / SECTOR..=(end - 1) / SECTOR {
                if random(&mut seed).is_multiple_of(one_in) {
                    // What an earlier write put into the sector stays.
                    let start = (sector * SECTOR).max(from);
                    let part = start..((sector + 1) * SECTOR).min(end);
                    if b[part.clone()].iter().any(|x| *x != 0) {
                        lost = lost.min(start);
                    }
                    b[part].fill(0);
                }
            }
            fs::write(&seg, &b).unwrap();
            let mut s = LogStore::open(d.path()).unwrap_or_else(|e| panic!("{round}: {e}"));
            let whole = at[1..].iter().filter(|e| **e <= lost).count() as u64;
            assert_eq!(indexes(&mut s).await, (0..whole).collect::<Vec<_>>());
        }
    }
}

/// Damage to the last write is noticed, unless it leaves a sector of zeros.
#[tokio::test]
async fn damage_to_a_large_last_write_is_fatal() {
    let d = tempfile::tempdir().unwrap();
    let last = vec![large(3, 3000), ent(4), large(5, 1700)];
    let (seg, good, from) = log_with(d.path(), last).await;
    let at = records(&good);
    let mut seed = 7;
    let mut fatal = 0;
    for _ in 0..200 {
        let byte = from + random(&mut seed) % (at[6] - from);
        let mut b = good.clone();
        b[byte] ^= 1 << (random(&mut seed) % 8);
        fs::write(&seg, &b).unwrap();
        match LogStore::open(d.path()) {
            Err(e) => {
                assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{e}");
                fatal += 1;
            }
            Ok(_) => {
                let n = at.iter().rposition(|a| *a <= byte).unwrap();
                let zeros = (at[n]..at[n + 1])
                    .collect::<Vec<_>>()
                    .chunk_by(|a, b| a / SECTOR == b / SECTOR)
                    .any(|s| s.iter().all(|i| b[*i] == 0));
                assert!(zeros, "damage at {byte} went unnoticed");
            }
        }
    }
    assert!(fatal > 190, "{fatal}");
}

#[tokio::test]
async fn mid_log_corruption_is_fatal() {
    let d = tempfile::tempdir().unwrap();
    {
        let mut s = LogStore::open(d.path()).unwrap();
        append(&mut s, 0..5).await;
        append(&mut s, 5..10).await;
    }
    // The second write proves that the first one had been flushed.
    let seg = segments(d.path()).pop().unwrap();
    let good = fs::read(&seg).unwrap();
    for n in 0..5 {
        flip(&seg, n);
        let err = LogStore::open(d.path()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData, "{err}");
        // Nor may it vanish or lose its header.
        for len in [HEADER, 1] {
            fs::write(&seg, &good).unwrap();
            change(&seg, |b, at| b[at[n]..at[n] + len].fill(0));
            assert!(LogStore::open(d.path()).is_err(), "{n} {len}");
        }
        fs::write(&seg, &good).unwrap();
    }
    let mut s = LogStore::open(d.path()).unwrap();
    assert_eq!(indexes(&mut s).await, (0..10).collect::<Vec<_>>());
}

/// Wait until it is noted how far the log is flushed; returns the note.
async fn noted(dir: &Path, before: Option<&[u8]>) -> Vec<u8> {
    for _ in 0..100 {
        if let Ok(b) = fs::read(dir.join("flushed"))
            && Some(&b[..]) != before
        {
            return b;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("no note");
}

/// No later record proves that the last write had been flushed. The note does.
#[tokio::test]
async fn damage_to_the_last_write_is_fatal_after_a_pause() {
    let d = tempfile::tempdir().unwrap();
    {
        let mut s = LogStore::open(d.path()).unwrap();
        append(&mut s, 0..5).await;
        let first = noted(d.path(), None).await;
        append(&mut s, 5..10).await;
        noted(d.path(), Some(&first)).await;
    }
    let seg = segments(d.path()).pop().unwrap();
    let good = fs::read(&seg).unwrap();
    for n in 5..10 {
        flip(&seg, n);
        let err = LogStore::open(d.path()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData, "{err}");
        // Zeros look like unused space, a short file like a write cut short.
        fs::write(&seg, &good).unwrap();
        change(&seg, |b, at| b[at[n]..].fill(0));
        assert!(LogStore::open(d.path()).is_err(), "{n} zeros");
        let end = records(&good)[n];
        fs::write(&seg, &good[..end]).unwrap();
        assert!(LogStore::open(d.path()).is_err(), "{n} short");
        fs::write(&seg, &good).unwrap();
    }
    // What comes after the note may still be cut short.
    let mut s = LogStore::open(d.path()).unwrap();
    append(&mut s, 10..12).await;
    drop(s);
    change(&seg, |b, at| b[at[11]..].fill(0));
    let mut s = LogStore::open(d.path()).unwrap();
    assert_eq!(indexes(&mut s).await, (0..11).collect::<Vec<_>>());
    drop(s);
    // A damaged note proves nothing, and does no harm.
    fs::write(d.path().join("flushed"), b"damaged").unwrap();
    let mut s = LogStore::open(d.path()).unwrap();
    assert_eq!(indexes(&mut s).await, (0..11).collect::<Vec<_>>());
}

/// Raft may shorten the log: that is not damage.
#[tokio::test]
async fn truncation_takes_the_note_back() {
    let d = tempfile::tempdir().unwrap();
    let mut s = LogStore::open(d.path()).unwrap();
    append(&mut s, 0..10).await;
    let first = noted(d.path(), None).await;
    s.truncate_after(Some(log_id::<TypeConfig>(1, 1, 3)))
        .await
        .unwrap();
    assert!(!d.path().join("flushed").exists());
    drop(s);
    let mut s = LogStore::open(d.path()).unwrap();
    assert_eq!(indexes(&mut s).await, (0..4).collect::<Vec<_>>());
    append(&mut s, 4..6).await;
    noted(d.path(), Some(&first)).await;
    drop(s);
    let mut s = LogStore::open(d.path()).unwrap();
    assert_eq!(indexes(&mut s).await, (0..6).collect::<Vec<_>>());
}

/// The note may belong to a segment that is no longer the last one.
#[tokio::test]
async fn the_note_survives_rotation_and_purge() {
    let d = tempfile::tempdir().unwrap();
    let mut s = LogStore::open_with(d.path(), TINY).unwrap();
    append(&mut s, 0..5).await;
    noted(d.path(), None).await;
    append(&mut s, 5..40).await;
    s.purge(log_id::<TypeConfig>(1, 1, 30)).await.unwrap();
    drop(s);
    let mut s = LogStore::open_with(d.path(), TINY).unwrap();
    assert_eq!(indexes(&mut s).await, (31..40).collect::<Vec<_>>());
}

/// A power failure may lose any part of a write that was not yet flushed,
/// and keep what follows.
#[tokio::test]
async fn holes_in_the_last_write_end_the_log() {
    for damaged in 5..10 {
        for lost in [HEADER, usize::MAX] {
            let d = tempfile::tempdir().unwrap();
            {
                let mut s = LogStore::open(d.path()).unwrap();
                append(&mut s, 0..5).await;
                append(&mut s, 5..10).await;
            }
            let seg = segments(d.path()).pop().unwrap();
            change(&seg, |b, at| {
                let record = &mut b[at[damaged]..at[damaged + 1]];
                let lost = lost.min(record.len());
                record[..lost].fill(0);
            });
            let mut s = LogStore::open(d.path()).unwrap();
            let end = damaged as u64;
            assert_eq!(indexes(&mut s).await, (0..end).collect::<Vec<_>>());
            // What was cut off does not come back.
            append(&mut s, end..end + 1).await;
            drop(s);
            let mut s = LogStore::open(d.path()).unwrap();
            assert_eq!(indexes(&mut s).await, (0..=end).collect::<Vec<_>>());
        }
    }
}

#[tokio::test]
async fn segments_of_version_1_are_read_and_continued() {
    use noglobe_meta::codec;
    for entries in [0, 6] {
        let d = tempfile::tempdir().unwrap();
        let mut b = b"NOGLOBLG\x01\0\0\0\0\0\0\0".to_vec();
        b.extend([0; 12]);
        b.extend(crc32c::crc32c(&b).to_le_bytes());
        for i in 0..entries {
            b.extend(codec::frame(&codec::encode(&ent(i)).unwrap()).unwrap());
        }
        let old = d.path().join(format!("{:020}.seg", 0));
        fs::write(&old, &b).unwrap();
        let mut s = LogStore::open(d.path()).unwrap();
        assert_eq!(indexes(&mut s).await, (0..entries).collect::<Vec<_>>());
        append(&mut s, entries..entries + 4).await;
        if entries > 0 {
            assert_eq!(fs::read(&old).unwrap(), b, "not appended to");
        }
        drop(s);
        let mut s = LogStore::open(d.path()).unwrap();
        assert_eq!(indexes(&mut s).await, (0..entries + 4).collect::<Vec<_>>());
        s.truncate_after(Some(log_id::<TypeConfig>(1, 1, 2)))
            .await
            .unwrap();
        append(&mut s, 3..8).await;
        drop(s);
        let mut s = LogStore::open(d.path()).unwrap();
        assert_eq!(indexes(&mut s).await, (0..8).collect::<Vec<_>>());
    }
}

/// Far more than is prepared at once.
#[tokio::test]
async fn a_long_log_survives() {
    let d = tempfile::tempdir().unwrap();
    let mut s = LogStore::open_with(d.path(), 3_000_000).unwrap();
    for i in 0..60 {
        append(&mut s, i * 2000..(i + 1) * 2000).await;
        if i % 20 == 7 {
            drop(s);
            s = LogStore::open_with(d.path(), 3_000_000).unwrap();
        }
    }
    drop(s);
    let mut s = LogStore::open_with(d.path(), 3_000_000).unwrap();
    assert_eq!(indexes(&mut s).await, (0..120_000).collect::<Vec<_>>());
    assert!(segments(d.path()).len() > 1);
}

#[tokio::test]
async fn damage_in_non_final_segment_is_fatal() {
    let d = tempfile::tempdir().unwrap();
    {
        let mut s = LogStore::open_with(d.path(), TINY).unwrap();
        append(&mut s, 0..30).await;
    }
    let first = segments(d.path()).remove(0);
    flip(&first, 0);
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
    flip(&seg, 5);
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
