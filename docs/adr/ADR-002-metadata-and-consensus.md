# ADR-002: Metadata storage and consensus

- **Status:** Accepted for the architecture; library choices *Proposed* until
  the spikes listed below pass. **§Partitioning and the `LocalLog` standalone
  implementation are superseded by [ADR-014](ADR-014-distributed-architecture.md)**:
  metadata is range-partitioned Multi-Raft, and standalone runs single-voter
  Raft groups.
- **Date:** 2026-12-25
- **Spike result (M3, 2026-12-25): GO for redb 5.0 + OpenRaft 0.10.2** for
  phase P1 — see "Spike results" below. The Jepsen-style adoption gate for
  multi-node (M6) is still open.

## Context

Metadata (buckets, object versions with embedded manifests, multipart state,
IAM, topology, GC intents) must be transactional and durable. Standalone mode
must not need a consensus cluster; distributed mode needs replicated,
linearizable metadata. The prompt asks us to evaluate the embedded store and
consensus separately.

## Decision

Metadata is a **replicated state machine**: an ordered **metadata log** of
commands applied to an **embedded transactional store**. The two are behind
separate traits:

- `MetaLog` — append a command, wait until it is committed, read committed
  entries. Implementations:
  - `LocalLog` (standalone): commits when fsynced. Phase 1 stores it on one
    designated metadata disk; phase 2 mirrors it synchronously to up to three
    local disks and commits on majority.
  - `RaftLog` (distributed): commits on Raft majority.
- `MetaStore` — the applied state: an ordered, transactional KV store.

The same command types, state-machine apply code and key layout are used in
both modes. This is the "one engine" requirement in practice.

### Embedded store: **redb** (proposed default)

Verified 2026-12-25: `redb` 5.0.1, MIT OR Apache-2.0, pure Rust, ACID with
copy-on-write B-trees, MVCC read transactions, actively released.

| Option | Pros | Cons |
|---|---|---|
| **redb** | Pure Rust, no C toolchain; simple ACID API; crash-safe by design; snapshot reads | Single writer; whole-DB write lock limits write concurrency; **major versions have arrived quickly (4.x→5.x in Nov 2026)** — we must pin and test file-format upgrades ourselves |
| RocksDB (`rocksdb` 0.25) | Proven at scale; high write throughput; column families | C++ build dependency, long compile, complex tuning, big attack surface |
| fjall 3.x | Pure-Rust LSM, good write throughput | Younger; smaller user base |
| SQLite | Extremely mature | SQL layer overhead; C dependency; less natural for ordered-key scans at scale |

Mitigation: the store sits behind `MetaStore`; the log, not the store, is
the source of truth, so the store can be rebuilt from a snapshot + log on a
format change. A benchmark spike (M3) must show ≥ 5k metadata commits/s with
group commit on NVMe before acceptance; otherwise fjall/RocksDB are evaluated.

### Consensus: **OpenRaft** (proposed default)

Verified 2026-12-25: `openraft` 0.10.2 (MIT OR Apache-2.0); 0.10.0 left
alpha on 2026-11-10 after a long alpha series. Actively maintained.

| Option | Pros | Cons |
|---|---|---|
| **OpenRaft** | Async/Tokio-native; pluggable storage and network; joint-consensus membership changes; leader leases | API churn across 0.8→0.9→0.10; 0.10 stable is very recent |
| raft-rs (TiKV) | Battle-tested in TiKV | Sans-IO, more glue; prost version coupling |
| Own Raft | Full control | Unjustifiable risk |

Mitigation: Noglobe code depends on `MetaLog`, never on OpenRaft types
directly; OpenRaft is wrapped in one crate (`noglobe-meta`, since M3). Adoption gate:
Jepsen-style linearizability checks (via a Rust port of Knossos-style checking,
or exported histories checked with an external checker) under partitions,
crashes and membership change must pass.

### Partitioning

Metadata is split into a **control group** (topology, buckets, IAM, policies)
and **object-metadata shards** (object versions, uploads), keyed by hash of
`(bucket, key-prefix-range)`. A fixed number of virtual shards (default 256)
is chosen at cluster creation and mapped onto Raft groups. Phase 1 maps all
shards to one group; shard-splitting into more groups is a later milestone.
Listing across shards is a merge of ordered scans.

## Consequences

- Standalone phase 1 metadata tolerates **zero** metadata-disk failures; this
  is reported by `/v1/info` and documented. Phase 2 (mirrored log) tolerates
  minority loss of mirrors.
- All metadata mutations are commands with deterministic apply; no wall-clock
  reads during apply (timestamps are part of the command).
- Distributed metadata is CP: a partition minority cannot read or write.

## Spike results (M3)

- OpenRaft's own storage conformance suite (`openraft::testing::log::Suite`)
  passes against Noglobe's log store and state machine, with default and with
  256-byte segments (forcing rotation, multi-segment truncate and purge).
- In-process clusters: 3 voters replicate; an isolated leader is replaced
  and cannot serve linearizable reads; it catches up after healing; a
  single-voter group grows to 3 voters, new members catching up via
  snapshot installation, with byte-identical state on all replicas.
- Crash: state-machine commits lost from redb are re-applied from the log.
- Commit throughput (macOS, APFS, `F_FULLFSYNC` = durable): 244/s with one
  writer (one flush per commit), 1.9k/s with 16, **6.3k/s with 64**, 17k/s
  with 256, 35k/s with 1024. The gate (≥ 5k/s with group commit) is met with
  ≥ 64 concurrent writers. Two design changes were needed to get there: a
  dedicated log IO thread (on macOS a write blocks while the same file is
  being flushed, which stalled the Raft core) and non-durable apply commits
  backed by the log (storage-format.md §4). Linux/NVMe numbers are pending.
- OpenRaft 0.10 behaviours we depend on and handle: a new leader refuses
  writes until its lease is valid (`ForwardReason::LeaseExpired`, retried
  inside `MetaGroup::write`); a follower may know the leader id before it
  knows its address (`NotLeader` without a leader, to be retried).
