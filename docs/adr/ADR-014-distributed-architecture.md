# ADR-014: Distributed architecture model

- **Status:** Accepted
- **Date:** 2026-12-25
- **Supersedes:** ADR-002 §"Partitioning" and the `LocalLog` standalone
  design; refines ADR-007 and ADR-010.

## Context

Noglobe is primarily a distributed system. The model must deliver strong
consistency, fast ordered listing (S3 LIST, versions, lifecycle scans), safe
online expansion and rebalancing, healing, failure-domain awareness, and a
future filesystem layer. It must also run as a single process without a
separate consensus cluster.

## Options evaluated

| Model | Examples | Strengths | Why not for Noglobe |
|---|---|---|---|
| **A. Hash-to-erasure-set, metadata stored next to data, no metadata service** | MinIO | Simple; no metadata tier | LIST is scatter-gather over every set; expansion needs new "pools" and data never rebalances freely; consistency depends on distributed locks; metadata I/O amplifies small-object workloads; no global ordered view for lifecycle/versioning; poor base for a filesystem |
| **B. Computed placement (CRUSH) + placement groups + monitors** | Ceph RADOS | Proven at huge scale; no per-object location table | Very high complexity (PG peering, OSD maps); topology changes move data implicitly; S3 bucket indexes become hot objects; a decade of engineering to get right |
| **C. Dynamo-style leaderless, eventually consistent** | Garage, Riak CS | Geo-friendly; highly available under partition | No strong read-after-write or race-free conditional writes; versioning and multipart edge cases; contradicts ADR-003 |
| **D. External transactional KV for metadata (FoundationDB/TiKV) + chunk servers** | Tectonic-like on FDB | Strong, scalable metadata for free | Not Rust-native, operational dependency, violates "own engine" |
| **E. Disaggregated: sharded Multi-Raft metadata (range-partitioned) + chunk storage layer with explicit placement + stateless gateways** | Google Colossus, Meta Tectonic, CockroachDB/TiKV metadata patterns | Strong consistency; ordered keys make LIST a range scan; metadata and data scale independently; data moves safely because locations are explicit; same substrate serves objects now and files later | Most engineering upfront (Multi-Raft, range splits, scheduler) — mitigated by phasing |

## Decision: model E

```
               clients (S3, console, CLI)  ──▶ any node, one port
┌──────────────────────────────────────────────────────────────────────────┐
│ Gateway role (stateless): S3 + admin API + web console, auth, routing     │
├───────────────────────────────┬──────────────────────────────────────────┤
│ Metadata role                 │ Storage role                              │
│  • Control group (Raft, 3/5)  │  • owns local disks (noglobe-disk)         │
│    topology, range directory, │  • chunk engine (noglobe-chunk)            │
│    buckets, IAM, scheduler    │  • chunk RPC: write/read/verify/delete    │
│  • Metadata ranges (Raft, 3/5 │  • heartbeats + disk stats to control     │
│    each), contiguous key spans│                                           │
└───────────────────────────────┴──────────────────────────────────────────┘
        all roles live in one binary (noglobed); a node runs any subset
```

1. **Metadata = range-partitioned Multi-Raft.** The ordered metadata keyspace
   (data-model §6) is split into contiguous *ranges*. Each range is a Raft
   group (OpenRaft, ADR-002) with 3 replicas by default (5 for higher
   tolerance), spread across failure domains. The state machine of every
   group is the redb store.
2. **Object records are co-located.** All records of one object key (its
   versions, latest pointer, upload state, write intents, GC entries) share a
   key prefix. **Range split points never fall inside an object's prefix.**
   Therefore PUT, DELETE, Complete-Multipart and conditional writes are
   single-range Raft transactions: no distributed transactions on the hot
   path.
3. **Control group** (one Raft group, 3 or 5 voters): cluster membership, node
   and disk descriptors, failure domains, the **range directory**
   (range → replicas, epoch), buckets, IAM, cluster settings. Its leader runs
   the **scheduler**: range split/merge/move, replica repair, chunk healing,
   rebalancing and drain jobs, like TiKV's PD, but built in.
4. **Routing.** Gateways cache the range directory. A request to a stale
   replica returns `RangeMoved{epoch, hint}` and the gateway refreshes and
   retries. Reads are served by the range leader under a lease (or ReadIndex).
5. **Data plane.** Payload lives in chunks (ADR-001) on storage-role nodes.
   The gateway coordinating a request streams chunks directly to the chosen
   storage nodes (ADR-005/006). The metadata layer never carries payload,
   except **inline small objects**: objects ≤ 4 KiB (configurable) are stored
   inside the version record, replicated by Raft. This avoids one chunk file
   per tiny object.
6. **Placement** is computed at write time (ADR-007: weighted rendezvous
   hashing under failure-domain constraints) and **stored in the manifest**.
   Moving data = copy → verify → commit new location → delayed GC.
7. **Default redundancy** (configurable per bucket):
   - ≥ 6 hosts: EC 4+2, `write_quorum` 5, spread host.
   - 3–5 hosts: replication ×3, `write_quorum` 2, spread host.
   - 1 node with N disks: replication across disks, or EC across disks when
     N ≥ 4. **Durability reports always state disk-level, not host-level,
     tolerance in this case.**
   - Inline objects: Raft replication of their range (3× by default).
8. **Standalone = a one-node cluster.** The same engine runs with every Raft
   group as a single voter. A single-voter group commits on local fsync, with
   no network and no peers, so standalone needs no consensus cluster, yet it
   is not a separate code path. **A standalone deployment can grow into a
   cluster online**: add nodes, the scheduler adds Raft voters and rewrites
   data to a wider policy as an explicit job. This replaces the `LocalLog`
   design.
9. **CP under partition** (ADR-003): a side without a group's majority cannot
   read or write that group's keys. Gateways return `503` for affected keys.
   Other ranges keep working, so failures are partial, not global.
10. **Scale-out targets** (design, to be validated by benchmarks): thousands
    of ranges per cluster; range size target 256 MiB of metadata or a
    load-based split; hundreds of storage nodes.

## Phasing (no format change between phases)

| Phase | Milestone | Scope |
|---|---|---|
| P1 | M3 | Single node, **one** single-voter Raft group holding both the control (`c/`) and object (`o/`) keyspaces (amended 2026-12-25: avoids cross-group checks before the cluster layer exists). Key layout already range-ready. |
| P1→P2 | M6 | The control keyspace is split off into the control group at the `o/` boundary, using the same split mechanism as ranges (no format change). |
| P2 | M6 | Multi-node: membership, Raft replication (3/5 voters), gRPC transport with mTLS, range directory, gateway routing. Still one metadata range. |
| P3 | M7 | Remote chunk I/O, placement across nodes, healing, drain. |
| P4 | M8.5 | Range splitting/merging and load-based rebalancing of ranges (Multi-Raft at scale): batched heartbeats and quiescent idle groups. |

## Risks and mitigations

- **Multi-Raft at scale.** OpenRaft runs one group per instance; thousands of
  groups need batched heartbeats and transport multiplexing over one
  connection per node pair. Mitigation: Noglobe owns the network layer
  (`RaftNetwork` impl) from P2; quiescence for idle ranges in P4.
- **Bucket-wide operations** (DeleteBucket emptiness, bucket-level settings)
  span ranges. Mitigation: buckets live in the control group with a state
  machine (`Active → Deleting → Deleted`, generation number); range-level
  writes check the bucket generation cached under the leaseholder protocol;
  emptiness is checked after the control group has fenced new writes.
- **Hot keys or prefixes.** Load-based splits (P4); by-design limits
  documented until then.
- **Complexity.** Every phase ships independently testable acceptance
  criteria. Jepsen-style linearizability testing starts at P2.

## Consequences

- ADR-002 keeps the `MetaLog`/`MetaStore` split, but `MetaLog` is now always
  Raft (one voter in standalone).
- ADR-010 roles map directly: `gateway`, `meta`, `storage`.
- A future filesystem (ADR-012) gets an `fs/` keyspace in the same
  range-partitioned store. Rename atomicity within a directory is a
  single-range transaction if directory entries are keyed by parent inode.
