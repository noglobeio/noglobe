//! Chunk write/read throughput on the local filesystem.
//!
//! Run: `cargo bench -p noglobe-chunk`. Results depend on the disk and on
//! whether fsync reaches stable storage; on macOS fsync does not flush the
//! drive cache, so numbers there overstate durable throughput.

#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use noglobe_chunk::ChunkStore;
use noglobe_core::id::{ChunkId, ClusterId, IntentId, ObjectId};
use noglobe_disk::FormatOptions;

const SIZE: usize = 8 * 1024 * 1024;

fn bench(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    noglobe_disk::format(
        dir.path(),
        &FormatOptions {
            cluster_id: ClusterId::generate(),
            confirm_path: dir.path().to_path_buf(),
        },
    )
    .unwrap();
    let store = ChunkStore::new(noglobe_disk::open(dir.path()).unwrap()).unwrap();
    let data = vec![0x5Au8; SIZE];
    let piece = 256 * 1024;

    let mut g = c.benchmark_group("chunk_8MiB");
    g.throughput(Throughput::Bytes(SIZE as u64));
    g.sample_size(20);

    g.bench_function("write_fsync", |b| {
        b.iter(|| {
            let mut w = store
                .create(
                    ChunkId::generate(),
                    ObjectId::generate(),
                    IntentId::generate(),
                    SIZE as u64,
                )
                .unwrap();
            for p in data.chunks(piece) {
                w.write(p).unwrap();
            }
            w.finish().unwrap()
        });
    });

    let mut w = store
        .create(
            ChunkId::generate(),
            ObjectId::generate(),
            IntentId::generate(),
            SIZE as u64,
        )
        .unwrap();
    w.write(&data).unwrap();
    let id = w.finish().unwrap().chunk_id;
    let mut sink = Vec::with_capacity(SIZE);
    g.bench_function("read_verified", |b| {
        b.iter(|| {
            sink.clear();
            let mut r = store.open(id).unwrap();
            r.read_range(0, SIZE as u64, &mut sink).unwrap();
        });
    });
    g.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
