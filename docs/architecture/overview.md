# Noglobe Storage — Architecture Overview

> This describes version 0.5. What does not exist yet is marked "planned" in
> [Implementation status](#7-implementation-status), which counts if anything here disagrees. A short
> introduction for contributors is [ARCHITECTURE.md](../ARCHITECTURE.md).

## 1. Goals

A Rust-native, self-hosted, S3-compatible object store that runs as a single
process on one disk, scales to many disks and many nodes with the *same
engine*, and never trades correctness for features or benchmarks.

Non-goals for the MVP: POSIX filesystem, block storage, multi-site
replication, tiering to external backends (all designed for, see ADR-012).

## 2. Naming

**The product name is "noglobe"** (decided 2026-12-25; it replaced the
working codename "VIRGIL", renamed throughout the code, docs and on-disk
magic bytes the same day). Written `noglobe` in identifiers, binaries and
paths; `Noglobe` at the start of a sentence in prose.

Where the name appears:

| Item | Where | Change cost |
|---|---|---|
| Crate names `noglobe-*`, binaries `noglobed`/`noglobe` | Cargo manifests | Mechanical rename |
| Metric prefix `noglobe_`, `x-amz`-unrelated headers, reserved path `/_noglobe/` | `metrics.rs`, `s3.rs` | One constant each |
| Config/env names (`NOGLOBE_CONFIG`, `NOGLOBE_LOG`) | `main.rs` | Mechanical |
| On-disk magic `NOGLOBSB`, `NOGLOBCK`, `NOGLOBLG`, `NOGLOBSN` (footers `VCFOOTER`, `VSFOOTER`) | `noglobe-disk`, `noglobe-chunk` | Permanent |

Rule: the name, magic bytes and reserved path are **frozen** since the first public release, 0.4.0.

## 3. System context

```
        S3 clients (aws-cli, SDKs, rclone)     operators (browser console, noglobe CLI)
                         │  HTTPS, one port per node (S3 + /_noglobe/{v1,console})
┌────────────────────────▼───────────────────────────────────────────────────┐
│ noglobed (every node; roles enabled per node)                                 │
│ ┌─────────────────────────────────────────────────────────────────────────┐ │
│ │ Gateway: S3 API · admin API · embedded web console · auth (IAM/SigV4)   │ │
│ │          request routing via cached range directory                     │ │
│ └───────────────┬───────────────────────────────────┬─────────────────────┘ │
│                 │ metadata (Raft RPC)               │ chunks (streaming RPC)│
│ ┌───────────────▼──────────────────┐ ┌──────────────▼──────────────────────┐│
│ │ Meta: control group (topology,   │ │ Storage: local disks, chunk engine,  ││
│ │ range directory, buckets, IAM,   │ │ verify/scrub, heartbeats             ││
│ │ scheduler) + metadata ranges     │ │                                      ││
│ │ (Multi-Raft, redb state machine) │ │                                      ││
│ └──────────────────────────────────┘ └──────────────────────────────────────┘│
└──────────────────────────────────────────────────────────────────────────────┘
```

The model is defined in **[ADR-014](../adr/ADR-014-distributed-architecture.md)**:
range-partitioned Multi-Raft metadata, a chunk storage layer with explicit,
failure-domain-aware placement, and stateless gateways. All three roles ship
in one binary.

**Control plane**: membership, topology, range directory, buckets, IAM,
scheduler (repair, rebalance, drain, range moves), admin API. **Data plane**:
S3 requests and chunk I/O. They share a process but use separate task pools,
metrics and RPC services.

**Metadata vs. payload**: metadata (buckets, versions, manifests) lives in
the metadata ranges. Payload lives in chunk files, except objects of at most
16 KiB, which are stored in the metadata (ADR-017). A manifest is the
bridge.

**UI is not a separate product.** The web console is embedded in `noglobed`
and served by every node on the same port under `/_noglobe/console/` (ADR-013).
There is no console service to deploy, and any node can serve it.

## 4. Execution paths

The same code runs in both paths. Standalone is a one-node cluster.

### Standalone (1 node, 1..N disks)

- All roles in one process. The control group and the metadata range are
  **single-voter Raft groups**: commit = local fsync, no network, no peers.
- Payload: `SINGLE_COPY` on 1 disk; replication or EC across disks
  (`spread = disk`) when ≥ 2 disks.
- Failure model: tolerates disk failures up to the policy's guarantee. The
  node is a single point of failure, and so is the disk holding the Raft log
  and metadata store.
- **Grows online into a cluster**: add nodes; the scheduler adds voters to
  every group and an explicit job widens data redundancy.

### Distributed (≥ 3 nodes)

- Control group and every metadata range on 3 (or 5) voters across failure
  domains.
- Any node accepts S3, admin and console requests; gateways route metadata
  operations to range leaders and stream chunks to storage nodes chosen by
  placement (ADR-007) over the cluster transport (ADR-016).
- Failure model: each Raft group tolerates the loss of a minority of its
  voters; payload tolerates failures up to the policy's guarantee. A
  partition makes only the groups without a majority on the reachable side
  unavailable (CP, partial).

## 5. Workspace

A crate depends only on those below it. The drawing is in [ARCHITECTURE.md](../ARCHITECTURE.md).

| Crate | Responsibility | I/O |
|---|---|---|
| `noglobe-core` | Identifiers, validated names, manifests, topology, durability policy | none |
| `noglobe-disk` | Superblock, disk layout, explicit format, exclusive open, crash-safe file primitives | sync fs |
| `noglobe-chunk` | Chunk files and packs, streaming crash-safe writer, verified range reads, staging recovery, quarantine | sync fs |
| `noglobe-iam` | Identities, credentials, policy engine and simulator, sessions, second factors | none |
| `noglobe-meta` | Raft log, state machine, snapshots, reads on every node | sync fs, async |
| `noglobe-s3` | Signatures, S3 documents and errors | none |
| `noglobe-console` | The web console (`web/`, React and TypeScript), compiled into the server and served at `/_noglobe/console/` (ADR-013) | none |
| `noglobe-server` | Config, startup checks, S3 and management API, cluster transport, background work, metrics; the program `noglobed` | async |
| `noglobe-cli` | Commands for operators; the program `noglobe` | sync |

## 6. Technology choices

| Concern | Choice | Notes |
|---|---|---|
| Language | Rust stable (MSRV 1.89, built with 1.101) | `unsafe_code = forbid` workspace-wide |
| Async | Tokio | Blocking fs work on `spawn_blocking` / dedicated I/O pool |
| HTTP | Axum 0.8 / hyper 1 | |
| Between nodes | HTTP/1.1 over mutual TLS 1.3, postcard bodies | ADR-016 |
| Embedded metadata | redb 5 | ADR-002 |
| Consensus | OpenRaft 0.10, one group today; Multi-Raft is planned | ADR-002, ADR-014 |
| Integrity | CRC32C (blocks, records), BLAKE3 (chunks) | ADR-001 |
| Observability | tracing, Prometheus/OpenMetrics (`prometheus-client`), OpenTelemetry export (planned) | |
| CLI | clap 4 | |

## 7. Implementation status

| Capability | Status |
|---|---|
| Disks: guarded format, redundant superblock, exclusive lock | **Done** |
| Chunk engine: crash-safe writes, checksums on every read, quarantine, offline check | **Done** |
| Metadata: Raft log, state machine, snapshots, linearizable reads on every node | **Done** |
| S3: buckets, objects, multipart, copy, conditional writes, checksums, bucket policies, SigV4 | **Done**; see [S3 API](../wiki/S3-API.md) |
| Users, groups, policies, access keys, service accounts, simulator | **Done** |
| Sign-in: password, TOTP, recovery codes, OpenID Connect | **Done**; OpenID Connect tested against a mock provider only |
| Console: buckets, preview, identities, security center, cluster | **Done** |
| TLS on the S3 port, mutual TLS between nodes | **Done** (ADR-016) |
| Cluster: automatic joining, failover, three copies, repair, lost disks, removing nodes | **Done** (ADR-016), one metadata group |
| Moving data to new disks and nodes, background check of all data | **Done** (ADR-022) |
| Draining a node | Planned |
| Splitting the metadata (Multi-Raft) | Planned (ADR-014 P4) |
| Erasure coding | **Done** (ADR-006) |
| Versioning, object lock, lifecycle rules (ADR-020), encryption at rest (ADR-019) | **Done** |
| Tags, CORS, notifications, replication between sites | **Done** (ADR-021) |
| Client keys (SSE-C), several master keys, KMS for the master key | **Done** (ADR-023) |
| A KMS key for each bucket (SSE-KMS), MFA delete | Not planned yet |

## 8. Document map

- [data-model.md](data-model.md) — entities, identifiers, metadata key layout
- [consistency-and-durability.md](consistency-and-durability.md) — guarantees, quorums, publication
- [storage-format.md](storage-format.md) — on-disk structures
- [recovery.md](recovery.md) — crash, disk, node, partition, corruption handling
- [security.md](security.md) — threat model, auth, encryption, audit
- [console-and-iam.md](console-and-iam.md) — web console, login, MFA, sessions, IAM policies
- [s3-compatibility.md](s3-compatibility.md) — S3 API matrix
- [../adr/](../adr/README.md) — decisions
- [../implementation/roadmap.md](../implementation/roadmap.md) — milestones, acceptance criteria, test plans
