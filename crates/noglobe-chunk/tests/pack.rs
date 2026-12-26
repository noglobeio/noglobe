//! Packs: many small chunks in one file (ADR-018).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs::{self, OpenOptions};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use noglobe_chunk::{ChunkError, ChunkStore, PACK_MAX};
use noglobe_core::id::{ChunkId, ClusterId, IntentId, ObjectId};
use noglobe_disk::FormatOptions;

const PAGE: u64 = 4096;

fn format(dir: &Path) {
    let o = FormatOptions {
        cluster_id: ClusterId::generate(),
        confirm_path: dir.to_path_buf(),
    };
    noglobe_disk::format(dir, &o).unwrap();
}

fn open(dir: &Path) -> ChunkStore {
    let s = ChunkStore::new(noglobe_disk::open(dir).unwrap()).unwrap();
    s.with_packs().unwrap()
}

fn data(len: usize, seed: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i * 31 + seed * 7) % 251) as u8)
        .collect()
}

fn put(s: &ChunkStore, d: &[u8]) -> ChunkId {
    let id = ChunkId::generate();
    let mut w = s
        .create(id, ObjectId::generate(), IntentId::generate(), 16 << 20)
        .unwrap();
    d.chunks(50_000).for_each(|p| w.write(p).unwrap());
    w.finish().unwrap();
    id
}

fn get(s: &ChunkStore, id: ChunkId) -> Result<Vec<u8>, ChunkError> {
    let mut r = s.open(id)?;
    r.verify()?;
    let n = r.len();
    r.read(0, n).map(Into::into)
}

fn files(dir: &Path, sub: &str) -> Vec<PathBuf> {
    let mut v: Vec<_> = fs::read_dir(dir.join(sub))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_none_or(|e| e != "redb"))
        .collect();
    v.sort();
    v
}

/// What a crash leaves: the pack as it is, the index at some older state.
fn copy(from: &Path, to: &Path) {
    for e in fs::read_dir(from).unwrap() {
        let p = e.unwrap().path();
        let t = to.join(p.file_name().unwrap());
        if p.is_dir() {
            fs::create_dir_all(&t).unwrap();
            copy(&p, &t);
        } else {
            fs::copy(&p, &t).unwrap();
        }
    }
}

#[test]
fn small_chunks_share_a_pack_and_large_ones_have_files() {
    let d = tempfile::tempdir().unwrap();
    format(d.path());
    let max = usize::try_from(PACK_MAX).unwrap();
    let sizes = [
        1,
        3935,
        3936,
        65_535,
        65_536,
        65_537,
        300_000,
        max,
        max + 1,
        3 * max,
    ];
    let ids: Vec<_> = {
        let s = open(d.path());
        let ids: Vec<_> = sizes.iter().map(|&n| put(&s, &data(n, n))).collect();
        assert_eq!(files(d.path(), "packs").len(), 1);
        assert_eq!(
            files(d.path(), "chunks")
                .iter()
                .map(|p| files(p, "").len())
                .sum::<usize>(),
            2
        );
        assert!(files(d.path(), "staging").is_empty());
        for (id, n) in ids.iter().zip(sizes) {
            assert_eq!(get(&s, *id).unwrap(), data(n, n), "{n}");
        }
        let r = s.open(ids[6]).unwrap();
        assert_eq!(
            r.read(65_000, 70_000).unwrap(),
            data(300_000, 300_000)[65_000..135_000]
        );
        ids
    };
    let s = open(d.path());
    let mut want = ids.clone();
    want.sort();
    assert_eq!(s.list().unwrap(), want);
    for (id, n) in ids.iter().zip(sizes) {
        assert_eq!(get(&s, *id).unwrap(), data(n, n), "{n}");
        assert!(matches!(
            s.create(*id, ObjectId::generate(), IntentId::generate(), 1),
            Err(ChunkError::AlreadyExists(_))
        ));
    }
}

#[test]
fn many_writers_at_once() {
    let d = tempfile::tempdir().unwrap();
    format(d.path());
    let s = open(d.path());
    let (tx, rx) = mpsc::channel();
    let all: Vec<_> = (0..300)
        .map(|i| (ChunkId::generate(), data(20_000 + i, i)))
        .collect();
    std::thread::scope(|t| {
        for part in all.chunks(50) {
            let (s, tx) = (&s, tx.clone());
            t.spawn(move || {
                for (id, d) in part {
                    let tx = tx.clone();
                    let (a, b) = d.split_at(777);
                    s.append(
                        (*id, ObjectId::generate(), IntentId::generate()),
                        *blake3::hash(d).as_bytes(),
                        &[a, b],
                        Box::new(move |r| tx.send(r).unwrap()),
                    );
                }
            });
        }
    });
    drop(tx);
    assert_eq!(rx.iter().map(Result::unwrap).count(), 300);
    for (id, d) in &all {
        assert_eq!(&get(&s, *id).unwrap(), d);
    }
}

#[test]
fn acknowledged_chunks_survive_a_crash() {
    let (d, after) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    format(d.path());
    let old: Vec<_> = {
        let s = open(d.path());
        (0..5).map(|i| put(&s, &data(30_000, i))).collect()
    };
    let s = open(d.path());
    // The index as it is now, the packs as they are later.
    copy(d.path(), after.path());
    let new: Vec<_> = (5..40).map(|i| put(&s, &data(30_000, i))).collect();
    s.remove(old[1]).unwrap();
    for p in files(d.path(), "packs") {
        let to = after.path().join("packs").join(p.file_name().unwrap());
        fs::copy(&p, &to).unwrap();
    }
    // The last write was cut off in the middle: its pages were never written.
    let last = files(after.path(), "packs").pop().unwrap();
    let f = OpenOptions::new().write(true).open(&last).unwrap();
    let (_, at) = s.locate(new[34]).unwrap();
    f.write_all_at(&[0; 5 * PAGE as usize], at / PAGE * PAGE + 3 * PAGE)
        .unwrap();

    let s = open(after.path());
    for (i, id) in old.iter().chain(&new[..34]).enumerate() {
        match get(&s, *id) {
            Ok(got) => assert_eq!(got, data(30_000, i)),
            Err(ChunkError::NotFound(_)) => assert_eq!(i, 1),
            Err(e) => panic!("{i}: {e}"),
        }
    }
    assert!(matches!(get(&s, new[34]), Err(ChunkError::NotFound(_))));
    // Goes on in a new pack and keeps the damaged one, whatever is removed.
    let id = put(&s, &data(9, 9));
    assert_eq!(files(after.path(), "packs").len(), 2);
    let gone: Vec<_> = old.iter().chain(&new).copied().collect();
    s.remove_all(&gone).unwrap();
    assert_eq!(s.list().unwrap(), vec![id]);
    assert!(last.exists());
}

/// After a crash without damage, prepared space is used and nothing is lost.
#[test]
fn appending_continues_where_it_ended() {
    let (d, after) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    format(d.path());
    let s = open(d.path());
    let mut ids: Vec<_> = (0..9).map(|i| put(&s, &data(30_000, i))).collect();
    copy(d.path(), after.path());
    let s = open(after.path());
    ids.extend((9..300).map(|i| put(&s, &data(30_000, i))));
    drop(s);
    let s = open(after.path());
    ids.extend((300..310).map(|i| put(&s, &data(30_000, i))));
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(get(&s, *id).unwrap(), data(30_000, i));
    }
    let packs = files(after.path(), "packs");
    assert_eq!(packs.len(), 1);
    // 310 records of 8 pages, the header, and at most 4 MiB in reserve.
    assert!(fs::metadata(&packs[0]).unwrap().len() <= (310 * 8 + 1 + 1024) * PAGE);
}

#[test]
fn a_lost_or_damaged_index_is_rebuilt() {
    let d = tempfile::tempdir().unwrap();
    format(d.path());
    let ids: Vec<_> = {
        let s = open(d.path());
        let ids: Vec<_> = (0..20).map(|i| put(&s, &data(10_000 * i + 1, i))).collect();
        s.remove_all(&ids[..3]).unwrap();
        ids
    };
    let index = d.path().join("packs/index.redb");
    for damage in [false, true] {
        if damage {
            fs::write(&index, vec![7; 100_000]).unwrap();
        } else {
            fs::remove_file(&index).unwrap();
        }
        let s = open(d.path());
        assert_eq!(s.list().unwrap().len(), 17);
        for (i, id) in ids.iter().enumerate().skip(3) {
            assert_eq!(get(&s, *id).unwrap(), data(10_000 * i + 1, i));
        }
    }
}

#[test]
fn removing_frees_space_and_damage_is_kept_aside() {
    let d = tempfile::tempdir().unwrap();
    format(d.path());
    let s = open(d.path());
    let ids: Vec<_> = (0..40).map(|i| put(&s, &data(500_000, i))).collect();
    let pack = files(d.path(), "packs").pop().unwrap();
    let full = fs::metadata(&pack).unwrap().blocks();
    s.remove_all(&ids[..30]).unwrap();
    if cfg!(target_os = "linux") {
        assert!(fs::metadata(&pack).unwrap().blocks() < full / 2);
    }
    assert!(!s.remove(ids[0]).unwrap());
    assert!(matches!(s.open(ids[0]), Err(ChunkError::NotFound(_))));

    let (path, at) = s.locate(ids[35]).unwrap();
    let f = OpenOptions::new().write(true).open(&path).unwrap();
    f.write_all_at(b"damage", at + 70_000).unwrap();
    assert!(get(&s, ids[35]).unwrap_err().is_corruption());
    assert_eq!(
        s.open(ids[35]).unwrap().read(0, 65_536).unwrap(),
        data(500_000, 35)[..65_536]
    );
    let kept = s.quarantine(ids[35], "test").unwrap();
    let kept = fs::read(kept).unwrap();
    assert_eq!(
        &kept[usize::try_from(at % PAGE).unwrap() + 70_000..][..6],
        b"damage"
    );
    assert!(matches!(s.open(ids[35]), Err(ChunkError::NotFound(_))));
    for (i, id) in ids.iter().enumerate().skip(30).filter(|(i, _)| *i != 35) {
        assert_eq!(get(&s, *id).unwrap(), data(500_000, i));
    }
}

#[test]
fn full_packs_are_deleted_once_nothing_in_them_is_alive() {
    let d = tempfile::tempdir().unwrap();
    format(d.path());
    let s = open(d.path());
    let big = data(1 << 20, 1);
    let ids: Vec<_> = (0..270).map(|_| put(&s, &big)).collect();
    assert_eq!(files(d.path(), "packs").len(), 2);
    s.remove_all(&ids[..200]).unwrap();
    assert_eq!(files(d.path(), "packs").len(), 2);
    s.remove_all(&ids[200..260]).unwrap();
    assert_eq!(files(d.path(), "packs").len(), 1);
    assert_eq!(get(&s, ids[265]).unwrap(), big);
}

/// Uploaded bytes that look like a record must not become one.
#[test]
fn payload_cannot_pose_as_a_record() {
    let (d, e) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    format(d.path());
    format(e.path());
    let forged = {
        let s = open(e.path());
        put(&s, b"forged");
        drop(s);
        fs::read(files(e.path(), "packs").pop().unwrap()).unwrap()[4096..8192].to_vec()
    };
    // The payload starts 160 bytes into a page, so shift it to a page start.
    let mut body = vec![0; 4096 - 160];
    body.extend(&forged);
    let id = {
        let s = open(d.path());
        put(&s, &body)
    };
    // Tear the real header, so that recovery walks through the payload.
    let pack = files(d.path(), "packs").pop().unwrap();
    let f = OpenOptions::new().write(true).open(&pack).unwrap();
    f.write_all_at(b"torn", 4096 + 20).unwrap();
    fs::remove_file(d.path().join("packs/index.redb")).unwrap();
    let s = open(d.path());
    assert!(s.list().unwrap().is_empty());
    assert!(matches!(s.open(id), Err(ChunkError::NotFound(_))));
    assert!(pack.exists());
}

#[test]
fn older_disks_are_upgraded_only_when_packs_are_used() {
    use noglobe_disk::superblock::Superblock;
    let d = tempfile::tempdir().unwrap();
    format(d.path());
    let names = ["noglobe.sb", "noglobe.sb.backup"].map(|n| d.path().join(n));
    let version = |p: &PathBuf| {
        Superblock::decode(&fs::read(p).unwrap())
            .unwrap()
            .format_version
    };
    let mut old = Superblock::decode(&fs::read(&names[0]).unwrap()).unwrap();
    old.format_version = 1;
    names
        .iter()
        .for_each(|n| fs::write(n, old.encode().unwrap()).unwrap());
    let id = {
        let s = ChunkStore::new(noglobe_disk::open(d.path()).unwrap()).unwrap();
        put(&s, b"old")
    };
    assert_eq!(names.each_ref().map(version), [1, 1]);
    drop(open(d.path()));
    assert_eq!(names.each_ref().map(version), [2, 2]);
    // Interrupted between the two copies.
    fs::write(&names[1], old.encode().unwrap()).unwrap();
    assert_eq!(get(&open(d.path()), id).unwrap(), b"old");
}
