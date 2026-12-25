//! Chunk engine acceptance tests (roadmap M2).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;

use noglobe_chunk::format::{FOOTER_LEN, HEADER_LEN};
use noglobe_chunk::{ChunkError, ChunkInfo, ChunkStore, CrashPoint};
use noglobe_core::id::{ChunkId, ClusterId, IntentId, ObjectId};
use noglobe_disk::FormatOptions;
use proptest::prelude::*;

const MIB: u64 = 1024 * 1024;

fn store(dir: &Path) -> ChunkStore {
    noglobe_disk::format(
        dir,
        &FormatOptions {
            cluster_id: ClusterId::generate(),
            confirm_path: dir.to_path_buf(),
        },
    )
    .unwrap();
    ChunkStore::new(noglobe_disk::open(dir).unwrap()).unwrap()
}

/// Deterministic pseudo-random payload.
fn payload(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

fn write_chunk(s: &ChunkStore, data: &[u8], piece: usize) -> ChunkInfo {
    let mut w = s
        .create(
            ChunkId::generate(),
            ObjectId::generate(),
            IntentId::generate(),
            16 * MIB,
        )
        .unwrap();
    for part in data.chunks(piece.max(1)) {
        w.write(part).unwrap();
    }
    w.finish().unwrap()
}

fn read_all(s: &ChunkStore, id: ChunkId) -> Result<Vec<u8>, ChunkError> {
    let mut r = s.open(id)?;
    let mut out = Vec::new();
    r.read_range(0, r.len(), &mut out)?;
    Ok(out)
}

fn count_files(dir: &Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let p = e.unwrap().path();
            if p.is_dir() { count_files(&p) } else { 1 }
        })
        .sum()
}

#[test]
fn roundtrip_boundary_sizes() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    let b = s.block_size() as usize;
    for (i, len) in [
        1,
        b - 1,
        b,
        b + 1,
        3 * b,
        8 * MIB as usize,
        8 * MIB as usize + 1,
    ]
    .into_iter()
    .enumerate()
    {
        let data = payload(len, i as u64);
        let info = write_chunk(&s, &data, 100_003);
        assert_eq!(info.len, len as u64);
        assert_eq!(info.digest.digest, blake3::hash(&data).as_bytes().to_vec());
        assert_eq!(read_all(&s, info.chunk_id).unwrap(), data, "len {len}");
        let mut r = s.open(info.chunk_id).unwrap();
        r.verify().unwrap();
        assert_eq!(r.digest(), info.digest);
        assert_eq!(
            fs::metadata(&info.path).unwrap().len(),
            noglobe_chunk::format::file_len(len as u64, s.block_size()).unwrap()
        );
    }
    assert_eq!(count_files(&d.path().join("staging")), 0);
}

#[test]
fn header_back_references_persist() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    let (cid, oid, iid) = (
        ChunkId::generate(),
        ObjectId::generate(),
        IntentId::generate(),
    );
    let mut w = s.create(cid, oid, iid, MIB).unwrap();
    w.write(b"hello").unwrap();
    w.finish().unwrap();
    let r = s.open(cid).unwrap();
    assert_eq!(r.header().object_id, oid);
    assert_eq!(r.header().intent_id, iid);
}

#[test]
fn writer_memory_is_bounded_by_block_size() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    let mut w = s
        .create(
            ChunkId::generate(),
            ObjectId::generate(),
            IntentId::generate(),
            64 * MIB,
        )
        .unwrap();
    let piece = vec![0xAB; 1024 * 1024];
    for _ in 0..32 {
        w.write(&piece).unwrap();
        // One block and its checksum.
        assert_eq!(w.buffer_capacity(), s.block_size() as usize + 4);
    }
    w.finish().unwrap();
}

#[test]
fn empty_chunk_rejected_and_cleaned() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    let w = s
        .create(
            ChunkId::generate(),
            ObjectId::generate(),
            IntentId::generate(),
            MIB,
        )
        .unwrap();
    assert!(matches!(w.finish(), Err(ChunkError::Empty)));
    assert_eq!(count_files(&d.path().join("staging")), 0);
    assert_eq!(count_files(&d.path().join("chunks")), 0);
}

#[test]
fn too_large_rejected() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    let mut w = s
        .create(
            ChunkId::generate(),
            ObjectId::generate(),
            IntentId::generate(),
            10,
        )
        .unwrap();
    w.write(&[0; 10]).unwrap();
    assert!(matches!(
        w.write(&[0]),
        Err(ChunkError::TooLarge { max: 10 })
    ));
    assert_eq!(w.len(), 10, "rejected write must not be partially applied");
    assert!(
        s.create(
            ChunkId::generate(),
            ObjectId::generate(),
            IntentId::generate(),
            0
        )
        .is_err()
    );
}

#[test]
fn dropping_unfinished_writer_removes_staging() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    let id = ChunkId::generate();
    let mut w = s
        .create(id, ObjectId::generate(), IntentId::generate(), MIB)
        .unwrap();
    w.write(&[1; 200_000]).unwrap();
    drop(w);
    assert_eq!(count_files(&d.path().join("staging")), 0);
    assert!(!s.contains(id).unwrap());
}

#[test]
fn chunks_are_immutable() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    let info = write_chunk(&s, b"original", 3);
    let err = s
        .create(
            info.chunk_id,
            ObjectId::generate(),
            IntentId::generate(),
            MIB,
        )
        .unwrap_err();
    assert!(matches!(err, ChunkError::AlreadyExists(_)));

    // Two concurrent writers for the same id: the second cannot even start.
    let id = ChunkId::generate();
    let _w1 = s
        .create(id, ObjectId::generate(), IntentId::generate(), MIB)
        .unwrap();
    assert!(matches!(
        s.create(id, ObjectId::generate(), IntentId::generate(), MIB),
        Err(ChunkError::AlreadyExists(_))
    ));
    assert_eq!(read_all(&s, info.chunk_id).unwrap(), b"original");
}

#[test]
fn publication_never_replaces_existing_file() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    let id = ChunkId::generate();
    let mut w = s
        .create(id, ObjectId::generate(), IntentId::generate(), MIB)
        .unwrap();
    w.write(b"new").unwrap();
    // A file appears at the final path after the writer started (bug or race).
    let path = s.chunk_path(id);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"existing").unwrap();
    assert!(matches!(w.finish(), Err(ChunkError::AlreadyExists(_))));
    assert_eq!(fs::read(&path).unwrap(), b"existing");
}

#[test]
fn range_reads_and_bounds() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    let data = payload(300_000, 9);
    let info = write_chunk(&s, &data, 7777);
    let mut r = s.open(info.chunk_id).unwrap();
    let mut out = Vec::new();
    r.read_range(65_530, 20, &mut out).unwrap();
    assert_eq!(out, &data[65_530..65_550]);
    out.clear();
    r.read_range(300_000, 0, &mut out).unwrap();
    assert!(out.is_empty());
    assert!(matches!(
        r.read_range(299_999, 2, &mut out),
        Err(ChunkError::RangeOutOfBounds { .. })
    ));
    assert!(matches!(
        r.read_range(u64::MAX, 2, &mut out),
        Err(ChunkError::RangeOutOfBounds { .. })
    ));
}

#[test]
fn whole_and_partial_reads_agree() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    let data = payload(300_000, 9);
    let r = s.open(write_chunk(&s, &data, 7000).chunk_id).unwrap();
    let block = u64::from(s.block_size());
    let ends = [
        0,
        1,
        block - 1,
        block,
        block + 1,
        2 * block,
        299_999,
        300_000,
    ];
    for from in ends {
        for to in ends.into_iter().filter(|t| *t >= from) {
            assert_eq!(
                r.read(from, to - from).unwrap(),
                &data[from as usize..to as usize],
                "{from}..{to}"
            );
        }
    }
    for (offset, len) in [(299_999, 2), (u64::MAX, 2)] {
        assert!(matches!(
            r.read(offset, len),
            Err(ChunkError::RangeOutOfBounds { .. })
        ));
    }
}

#[test]
fn chunks_kept_open_are_still_verified_and_forgotten_in_time() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path()).keep_open(4);
    let data = payload(200_000, 3);
    let infos: Vec<_> = (0..20).map(|_| write_chunk(&s, &data, 9000)).collect();
    for _ in 0..3 {
        for i in &infos {
            let r = s.open_shared(i.chunk_id).unwrap();
            assert_eq!(r.read(0, r.len()).unwrap(), data);
            let r = s.already_open(i.chunk_id).unwrap();
            // Whether it is in memory is up to the system; never wrong data.
            assert!(
                r.read_from_memory(5, 150_000)
                    .is_none_or(|b| b == data[5..150_005])
            );
        }
    }
    let open = infos
        .iter()
        .filter(|i| s.already_open(i.chunk_id).is_some());
    assert!(open.count() <= 4);

    // Damage to a file that is open is noticed by the next read.
    let damaged = infos.last().unwrap();
    let mut bytes = fs::read(&damaged.path).unwrap();
    let at = bytes.len() / 2;
    bytes[at] ^= 1;
    fs::write(&damaged.path, &bytes).unwrap();
    let r = s.open_shared(damaged.chunk_id).unwrap();
    assert!(r.read(0, r.len()).unwrap_err().is_corruption());
    assert!(r.read_from_memory(0, r.len()).is_none());

    // Neither quarantined nor removed chunks are served from an open file.
    s.quarantine(damaged.chunk_id, "test").unwrap();
    let removed = infos[18].chunk_id;
    s.open_shared(removed).unwrap();
    s.remove(removed).unwrap();
    for id in [damaged.chunk_id, removed] {
        assert!(s.already_open(id).is_none());
        assert!(matches!(s.open_shared(id), Err(ChunkError::NotFound(_))));
    }
}

#[test]
fn missing_chunk_is_not_found() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    assert!(matches!(
        s.open(ChunkId::generate()),
        Err(ChunkError::NotFound(_))
    ));
}

#[test]
fn truncation_and_extension_detected() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    let info = write_chunk(&s, &payload(100_000, 1), 4096);
    let bytes = fs::read(&info.path).unwrap();
    for len in [0, HEADER_LEN - 1, HEADER_LEN + FOOTER_LEN, bytes.len() - 1] {
        fs::write(&info.path, &bytes[..len]).unwrap();
        assert!(
            s.open(info.chunk_id).unwrap_err().is_corruption(),
            "len {len}"
        );
    }
    let mut longer = bytes.clone();
    longer.extend_from_slice(&[0; 4]);
    fs::write(&info.path, &longer).unwrap();
    assert!(s.open(info.chunk_id).unwrap_err().is_corruption());
}

#[test]
fn file_under_wrong_name_detected() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    let a = write_chunk(&s, b"aaaa", 4);
    let b = write_chunk(&s, b"bbbb", 4);
    fs::copy(&a.path, &b.path).unwrap();
    assert!(s.open(b.chunk_id).unwrap_err().is_corruption());
}

#[test]
fn crash_at_every_point_preserves_invariants() {
    for point in CrashPoint::ALL {
        let d = tempfile::tempdir().unwrap();
        let data = payload(200_000, 3);
        let id = ChunkId::generate();
        {
            let s = store(d.path());
            let mut w = s
                .create(id, ObjectId::generate(), IntentId::generate(), MIB)
                .unwrap();
            w.crash_at(point);
            let result = w.write(&data).and_then(|()| w.finish().map(|_| ()));
            assert!(
                matches!(result, Err(ChunkError::InjectedCrash(p)) if p == point),
                "{point:?}"
            );
            // Process "dies": store and disk lock dropped without cleanup.
        }

        let s = ChunkStore::new(noglobe_disk::open(d.path()).unwrap()).unwrap();
        let report = s.recover_staging().unwrap();
        assert!(report.unknown.is_empty());
        assert_eq!(count_files(&d.path().join("staging")), 0, "{point:?}");

        // Invariant: every file in chunks/ is a complete, valid chunk.
        for listed in s.list().unwrap() {
            s.open(listed).unwrap().verify().unwrap();
        }
        let linked = matches!(
            point,
            CrashPoint::AfterLinkBeforeDirSync | CrashPoint::BeforeStagingUnlink
        );
        assert_eq!(s.contains(id).unwrap(), linked, "{point:?}");
        if linked {
            assert_eq!(read_all(&s, id).unwrap(), data);
        }
    }
}

#[test]
fn recover_staging_leaves_unknown_files() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    fs::write(
        d.path().join("staging").join("operator-notes.txt"),
        b"keep me",
    )
    .unwrap();
    fs::write(
        d.path()
            .join("staging")
            .join(format!("{}.vc.tmp", ChunkId::generate())),
        b"x",
    )
    .unwrap();
    let report = s.recover_staging().unwrap();
    assert_eq!(report.removed, 1);
    assert_eq!(report.unknown, vec!["operator-notes.txt".to_string()]);
    assert!(d.path().join("staging/operator-notes.txt").exists());
}

#[test]
fn quarantine_moves_never_deletes() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    let info = write_chunk(&s, b"suspicious", 3);
    let original = fs::read(&info.path).unwrap();
    let moved = s.quarantine(info.chunk_id, "test").unwrap();
    assert!(moved.starts_with(d.path().canonicalize().unwrap().join("quarantine/corrupt")));
    assert_eq!(fs::read(&moved).unwrap(), original);
    assert!(matches!(
        s.open(info.chunk_id),
        Err(ChunkError::NotFound(_))
    ));
    assert!(s.list().unwrap().is_empty());
}

#[test]
fn list_skips_foreign_entries() {
    let d = tempfile::tempdir().unwrap();
    let s = store(d.path());
    let mut ids: Vec<_> = (0..20)
        .map(|i| write_chunk(&s, &payload(10, i), 10).chunk_id)
        .collect();
    fs::write(d.path().join("chunks/stray.txt"), b"x").unwrap();
    let dir = s.chunk_path(ids[0]).parent().unwrap().to_path_buf();
    fs::write(dir.join("not-a-chunk.vc"), b"x").unwrap();
    // A valid chunk file name placed in the wrong fan-out directory.
    let wrong = d.path().join("chunks/zz");
    fs::create_dir_all(&wrong).unwrap();
    fs::write(wrong.join(format!("{}.vc", ChunkId::generate())), b"x").unwrap();
    let mut listed = s.list().unwrap();
    ids.sort();
    listed.sort();
    assert_eq!(listed, ids);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn random_sizes_and_ranges(len in 1usize..400_000, piece in 1usize..70_000, seed in any::<u64>(),
                               a in any::<u64>(), b in any::<u64>()) {
        let d = tempfile::tempdir().unwrap();
        let s = store(d.path());
        let data = payload(len, seed);
        let info = write_chunk(&s, &data, piece);
        let (x, y) = ((a % len as u64) as usize, (b % (len as u64 + 1)) as usize);
        let (start, end) = (x.min(y), x.max(y));
        let mut r = s.open(info.chunk_id).unwrap();
        let mut out = Vec::new();
        r.read_range(start as u64, (end - start) as u64, &mut out).unwrap();
        prop_assert_eq!(&out[..], &data[start..end]);
    }

    /// Any single corrupted byte anywhere in the file is detected by
    /// open + full read (and by verify).
    #[test]
    fn any_corrupt_byte_detected(pos in any::<u64>(), xor in 1u8..=255) {
        let d = tempfile::tempdir().unwrap();
        let s = store(d.path());
        let data = payload(150_000, 5);
        let info = write_chunk(&s, &data, 4096);
        let mut bytes = fs::read(&info.path).unwrap();
        let i = (pos % bytes.len() as u64) as usize;
        bytes[i] ^= xor;
        fs::write(&info.path, &bytes).unwrap();
        let read = read_all(&s, info.chunk_id);
        prop_assert!(read.as_ref().is_err_and(ChunkError::is_corruption), "byte {} undetected", i);
        if let Ok(mut r) = s.open(info.chunk_id) {
            prop_assert!(r.verify().is_err());
        }
    }
}
