# Noglobe Storage — Architecture Overview

> Status: **milestone 2** (architecture baseline, skeleton, local chunk engine). Most of what this document
> describes is *planned*. The "Implementation status" table is the source of
> truth for what exists today.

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
| On-disk magic `NOGLOBSB`, `NOGLOBCK`, `NOGLOBLG`, `NOGLOBSN` (footers `VCFOOTER`, `VSFOOTER`) | `noglobe-disk`, `noglobe-chunk` | **Free until the first release, permanent afterwards** |

Rule: the name, magic bytes and reserved path are **frozen at the first
tagged release**; until then they may change with a disk-format version
bump and no migration (there are no production disks).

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
4 KiB, which are stored inline in their version record. A manifest is the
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
  placement (ADR-007) over gRPC (ADR-008).
- Failure model: each Raft group tolerates the loss of a minority of its
  voters; payload tolerates failures up to the policy's guarantee. A
  partition makes only the groups without a majority on the reachable side
  unavailable (CP, partial).

## 5. Workspace

Current crates (milestone 1):

```
noglobe-cli ─────────┐
   (bin noglobe)     ├──▶ noglobe-chunk ──▶ noglobe-disk ──▶ noglobe-core
noglobe-server ──────┘
   (lib + bin noglobed)   (every crate also depends on noglobe-core directly)
```

| Crate | Responsibility | I/O |
|---|---|---|
| `noglobe-core` | Identifiers, validated names, manifests, topology, durability policy | none |
| `noglobe-disk` | Superblock, disk layout, explicit format, exclusive open, crash-safe file primitives | sync fs |
| `noglobe-chunk` | Chunk file format v1, streaming crash-safe writer, verified range reads, staging recovery, quarantine | sync fs |
| `noglobe-server` | Config, startup checks, S3 and admin listeners, metrics | async |
| `noglobe-cli` | Operator commands | sync |

Planned crates, added only when their implementation starts:

| Crate | Milestone | Purpose |
|---|---|---|
| `noglobe-meta` | M3 | Raft log storage, redb state machine, command set, single-voter groups (ADR-014 P1) |
| `noglobe-iam` | M4 | Identities, credentials, policy engine and simulator, SigV4, login/sessions/MFA |
| `noglobe-s3` | M5 | S3 protocol: routing, XML, error mapping |
| `web/console` (not a crate) | M4 onwards | Web console, compiled into `noglobed` and served at `/_noglobe/console/` (ADR-013) |
| `noglobe-proto` | M6 | Protobuf/gRPC definitions |
| `noglobe-cluster` | M6 | Membership, multi-voter Raft transport (mTLS), range directory and routing, scheduler, remote chunk transport |

## 6. Technology choices

| Concern | Choice | Notes |
|---|---|---|
| Language | Rust stable (MSRV 1.89, built with 1.101) | `unsafe_code = forbid` workspace-wide |
| Async | Tokio | Blocking fs work on `spawn_blocking` / dedicated I/O pool |
| HTTP | Axum 0.8 / hyper 1 | |
| RPC | Tonic + Prost (planned) | ADR-008 |
| Embedded metadata | redb 5 (proposed) | ADR-002, behind trait |
| Consensus | OpenRaft 0.10 (proposed), Multi-Raft | ADR-002, ADR-014; behind trait |
| Integrity | CRC32C (blocks, records), BLAKE3 (chunks) | ADR-001 |
| Observability | tracing, Prometheus/OpenMetrics (`prometheus-client`), OpenTelemetry export (planned) | |
| CLI | clap 4 | |

## 7. Implementation status

| Capability | Status |
|---|---|
| Domain types (ids, names, manifest validation, policies) | **Implemented**, unit + property tested |
| Disk superblock, layout, guarded format, exclusive open, degraded detection | **Implemented**, tested |
| `noglobed`: config, startup safety checks, graceful shutdown | **Implemented**, tested |
| Admin API: `/health/live`, `/health/ready`, `/v1/info`, `/metrics` | **Implemented** (unauthenticated, loopback default) |
| Reserved `/_noglobe/` namespace on the S3 port | **Implemented** for health only; API and console are mounted there once authentication exists (M4) |
| S3 listener | **Stub**: every request → `501 NotImplemented` S3 error |
| `noglobe` CLI: `version`, `disk format`, `disk inspect`, `disk verify [--quarantine]` | **Implemented** |
| Local chunk engine: format v1, crash-safe writes, verified range reads, staging recovery, quarantine | **Implemented**, crash-injection and corruption property tested; not yet used by any S3 path |
| Metadata engine (Raft log, redb state machine, snapshots, metadata commands, linearizable reads) | **Implemented** (M3 core), conformance + cluster + crash + property tested; not yet opened by `noglobed` (M4) |
| S3 operations | Planned (M5) |
| IAM library (policy language, Argon2id, TOTP, sealed secrets) and IAM state in metadata; `noglobe admin bootstrap`; master key file | **Implemented** (M4a, M4b), tested |
| Console auth API: login, MFA (TOTP + recovery codes), sessions, CSRF, lockout, policy simulator | **Implemented** (M4c), tested; loopback-only until TLS |
| Web console (React/TS, embedded): sign-in, MFA enrollment/challenge, overview, policy simulator, account | **Implemented** (M4d first slice), verified in Chrome |
| Console IAM pages (users, groups, policies, keys, sessions) | **Implemented** (M4d), tested, verified in Chrome |
| OIDC single sign-on: provider administration, sign-in, group mapping | **Implemented** (M4d), tested against a mock provider only — ADR-015 |
| Buckets UI, SigV4, TLS, audit sink | Planned (M4e–M5) — specified in console-and-iam.md |
| Web console (integrated, same port) | Planned; first pages in M4, every later milestone ships its pages — ADR-013 |
| Distributed mode | Model decided (ADR-014); multi-node from M6 |
| Encryption at rest | Planned (M10) |
| Replication, EC, placement, healing, scrub, rebalance, drain | Planned |
| Distributed mode in config | Rejected at startup until M6 |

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
