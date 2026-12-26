//! Property test: command application is deterministic and independent of
//! how entries are grouped into apply batches (replica convergence).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use noglobe_core::id::IntentId;
use noglobe_meta::apply::{KV, apply_command};
use noglobe_meta::{Command, CommandResult, WriteCondition};
use proptest::prelude::*;
use redb::{Database, Durability, ReadableDatabase, ReadableTable};

#[derive(Debug, Clone)]
enum Op {
    CreateBucket(u8),
    DeleteBucket(u8),
    Begin {
        slot: u8,
        bucket: u8,
        key: u8,
        expires: i64,
    },
    Abort {
        slot: u8,
    },
    Publish {
        slot: u8,
        size: u64,
        cond: u8,
    },
    Delete {
        bucket: u8,
        key: u8,
    },
    Expire {
        now: i64,
        limit: u32,
    },
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0u8..3).prop_map(Op::CreateBucket),
        (0u8..3).prop_map(Op::DeleteBucket),
        (0u8..6, 0u8..3, 0u8..4, 0i64..50).prop_map(|(slot, bucket, key, expires)| Op::Begin {
            slot,
            bucket,
            key,
            expires
        }),
        (0u8..6).prop_map(|slot| Op::Abort { slot }),
        (0u8..6, 0u64..3, 0u8..3).prop_map(|(slot, size, cond)| Op::Publish { slot, size, cond }),
        (0u8..3, 0u8..4).prop_map(|(bucket, key)| Op::Delete { bucket, key }),
        (0i64..60, 1u32..4).prop_map(|(now, limit)| Op::Expire { now, limit }),
    ]
}

/// Turn ops into concrete commands; ids and payloads are generated once so
/// every run sees identical commands.
fn commands(ops: &[Op]) -> Vec<Command> {
    let bname = |b: u8| format!("bucket-{b}");
    let kname = |k: u8| format!("key/{k}");
    let mut slots: Vec<Option<(IntentId, u8, u8)>> = vec![None; 6];
    let mut etags: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for (i, o) in ops.iter().enumerate() {
        let cmd = match o {
            Op::CreateBucket(b) => create_bucket(&bname(*b)),
            Op::DeleteBucket(b) => Command::DeleteBucket {
                name: bucket(&bname(*b)),
            },
            Op::Begin {
                slot,
                bucket: b,
                key: k,
                expires,
            } => {
                let id = IntentId::generate();
                slots[*slot as usize] = Some((id, *b, *k));
                Command::BeginIntent {
                    intent_id: id,
                    bucket: bucket(&bname(*b)),
                    key: key(&kname(*k)),
                    expires_at: ts(*expires),
                }
            }
            Op::Abort { slot } => {
                let Some((id, b, k)) = slots[*slot as usize] else {
                    continue;
                };
                Command::AbortIntent {
                    intent_id: id,
                    bucket: bucket(&bname(b)),
                    key: key(&kname(k)),
                    at: ts(i as i64),
                }
            }
            Op::Publish { slot, size, cond } => {
                let Some((id, b, k)) = slots[*slot as usize] else {
                    continue;
                };
                let etag = format!("e{i}");
                let condition = match cond {
                    0 => None,
                    1 => Some(WriteCondition::IfNoneMatch),
                    _ => Some(WriteCondition::IfMatch(
                        etags
                            .last()
                            .map_or("\"none\"".into(), |e| format!("\"{e}\"")),
                    )),
                };
                etags.push(etag.clone());
                Command::PublishVersion {
                    intent_id: id,
                    bucket: bucket(&bname(b)),
                    key: key(&kname(k)),
                    created_at: ts(i as i64),
                    data: Box::new(object_data(*size * 7, &etag)),
                    condition,
                }
            }
            Op::Delete { bucket: b, key: k } => Command::DeleteObject {
                bucket: bucket(&bname(*b)),
                key: key(&kname(*k)),
                at: ts(i as i64),
            },
            Op::Expire { now, limit } => Command::ExpireIntents {
                now: ts(*now),
                limit: *limit,
            },
        };
        out.push(cmd);
    }
    out
}

/// Apply `cmds` (log indexes 1..) in batches of `batch` per transaction.
type Dump = Vec<(Vec<u8>, Vec<u8>)>;

fn run(cmds: &[Command], batch: usize) -> (Vec<CommandResult>, Dump) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::create(dir.path().join("t.redb")).unwrap();
    let mut results = Vec::new();
    for (chunk_no, chunk) in cmds.chunks(batch.max(1)).enumerate() {
        let mut txn = db.begin_write().unwrap();
        txn.set_durability(Durability::None).unwrap();
        for (j, c) in chunk.iter().enumerate() {
            let index = (chunk_no * batch.max(1) + j + 1) as u64;
            results.push(apply_command(&txn, c, index, None).unwrap());
        }
        txn.commit().unwrap();
    }
    let txn = db.begin_read().unwrap();
    let dump = match txn.open_table(KV) {
        Ok(t) => t
            .iter()
            .unwrap()
            .map(|r| {
                r.map(|(k, v)| (k.value().to_vec(), v.value().to_vec()))
                    .unwrap()
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    (results, dump)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 96, ..ProptestConfig::default() })]

    #[test]
    fn apply_is_deterministic_across_batching(ops in prop::collection::vec(op(), 1..80), batch in 2usize..9) {
        let cmds = commands(&ops);
        let (r1, d1) = run(&cmds, 1);
        let (r2, d2) = run(&cmds, batch);
        let (r3, d3) = run(&cmds, cmds.len());
        prop_assert_eq!(&r1, &r2);
        prop_assert_eq!(&r1, &r3);
        prop_assert_eq!(&d1, &d2);
        prop_assert_eq!(&d1, &d3);
    }
}
