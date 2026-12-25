//! Metadata commit throughput on a single-voter group (ADR-002 gate:
//! ≥ 5k commits/s with group commit on NVMe).
//!
//! `cargo run --release -p noglobe-meta --example commit_bench -- [dir] [writers] [commits]`
//!
//! Each commit is a `BeginIntent` (one Raft entry, one fsynced log append,
//! one durable redb transaction). The directory defaults to a temp dir; pass
//! a path on the device you want to measure.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use std::time::{Duration, Instant};

use noglobe_core::id::IntentId;
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::policy::DurabilityPolicy;
use noglobe_core::time::Timestamp;
use noglobe_meta::group::GroupConfig;
use noglobe_meta::network::{LocalNetwork, LocalRouter};
use noglobe_meta::{Command, MetaGroup};

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let tmp = tempfile::tempdir().unwrap();
    let dir = args
        .get(1)
        .filter(|s| !s.is_empty())
        .map_or_else(|| tmp.path().to_path_buf(), std::path::PathBuf::from);
    let writers: usize = args.get(2).map_or(64, |s| s.parse().unwrap());
    let commits: usize = args.get(3).map_or(20_000, |s| s.parse().unwrap());

    let router = LocalRouter::new();
    let g = MetaGroup::open(
        &dir.join("bench-group"),
        1,
        &GroupConfig::default(),
        LocalNetwork { router, from: 1 },
    )
    .await
    .unwrap();
    g.initialize_single().await.unwrap();
    let bucket = BucketName::new("bench").unwrap();
    let _ = g
        .write(Command::CreateBucket {
            name: bucket.clone(),
            created_at: Timestamp(1),
            default_policy: DurabilityPolicy::SINGLE_COPY,
        })
        .await
        .unwrap();

    let per = commits / writers;
    let start = Instant::now();
    let mut tasks = Vec::new();
    for w in 0..writers {
        let g = g.clone();
        let bucket = bucket.clone();
        tasks.push(tokio::spawn(async move {
            let mut lat = Vec::with_capacity(per);
            for i in 0..per {
                let cmd = Command::BeginIntent {
                    intent_id: IntentId::generate(),
                    bucket: bucket.clone(),
                    key: ObjectKey::new(format!("w{w}/k{i}")).unwrap(),
                    expires_at: Timestamp(i64::MAX),
                };
                let t = Instant::now();
                g.write(cmd).await.unwrap().unwrap();
                lat.push(t.elapsed());
            }
            lat
        }));
    }
    let mut lat: Vec<Duration> = Vec::new();
    for t in tasks {
        lat.extend(t.await.unwrap());
    }
    let elapsed = start.elapsed();
    lat.sort();
    let pct = |p: f64| lat[((lat.len() as f64 * p) as usize).min(lat.len() - 1)];
    println!(
        "writers={writers} commits={} elapsed={:.2?} throughput={:.0}/s p50={:.2?} p99={:.2?}",
        lat.len(),
        elapsed,
        lat.len() as f64 / elapsed.as_secs_f64(),
        pct(0.50),
        pct(0.99)
    );
    g.shutdown().await.unwrap();
}
