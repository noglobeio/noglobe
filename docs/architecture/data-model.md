# Data Model

Rust definitions live in `crates/noglobe-core`. This document is the
normative description; code and doc must agree (tests reference both).

## 1. Identifiers (`noglobe_core::id`)

All identifiers are 128-bit UUIDs in distinct newtypes. Nil ids are invalid.
Ids are never reused.

| Type | UUID | Scope / lifetime | Where persisted |
|---|---|---|---|
| `ClusterId` | v4 | One deployment (standalone or cluster), forever | Every disk superblock; node identity; every internal RPC |
| `NodeId` | v4 | One node installation; a reinstalled node gets a new id | Node identity file, topology |
| `DiskId` | v4 | One formatted disk; replacement disk gets a new id | Superblock; topology; every placement target |
| `ObjectId` | v7 | One object version's data (internal) | Manifest; chunk header back-reference |
| `VersionId` | v7 | S3-visible version id | Object version record |
| `UploadId` | v7 | One multipart upload | Upload record |
| `IntentId` | v7 | One write intent (in-flight chunk writes until publish/abort) | Intent record; chunk header back-reference |
| `ChunkId` | v4 | One immutable chunk (or EC stripe of a chunk) | Manifest; chunk file name/header |

UUIDv7 gives time-ordered ids within a node, which keeps version listings and
upload listings naturally ordered; correctness never depends on cross-node
clock order.

## 2. Names (`noglobe_core::name`)

- `BucketName`: S3 general-purpose bucket rules (3–63 chars, `[a-z0-9.-]`,
  alnum at both ends, no `..`, not an IPv4 address, reserved prefixes
  `xn--`, `sthree-`, `amzn-s3-demo-` and suffixes `-s3alias`, `--ol-s3`,
  `.mrap`, `--x-s3`, `--table-s3` rejected).
- `ObjectKey`: 1–1024 bytes UTF-8. **Deviation**: U+0000 is rejected because
  NUL is the separator in metadata keys (§6). Documented in the S3 matrix.

## 3. Entities

```
BucketRecord 1───* ObjectVersion (by key, newest first)
                       │ body = DeleteMarker | Data(ObjectData)
                       └── ObjectData ── ObjectManifest 1──* PartManifest 1──* ChunkRef
                                                                               └── ChunkLayout
                                                                                    Replicated{replicas: [PlacementTarget]}
                                                                                    ErasureCoded{shard_len, shards: [Option<PlacementTarget>]}
BucketRecord 1───* MultipartUpload 1──* PartManifest (by part number)
NodeDescriptor 1──* DiskDescriptor
```

### BucketRecord
`name`, `created_at`, `versioning` (`Unversioned | Enabled | Suspended`),
`default_policy` (`DurabilityPolicy`), `generation` (bumped on delete +
recreate so stale references to an old incarnation are detectable).
Lifecycle rules, object lock and default encryption are records of their own next
to the bucket (ADR-019, ADR-020). Tags, CORS rules, notifications and
replication are settings of their own beside the record (ADR-021).

### ObjectVersion
`bucket`, `key`, `version_id` (`None` = S3 "null" version), `created_at`,
`body`. `ObjectData` holds the client-visible ETag, content type,
`x-amz-meta-*`, verified client checksums, and the manifest.

### ObjectManifest (format v1)
`format_version`, `object_id`, `size`, `policy`, `parts`. Invariants enforced
by `ObjectManifest::validate` (unit + property tested):

1. `format_version` is supported (else reject — never guess).
2. Policy is valid.
3. `size == 0` ⇔ no parts.
4. Part numbers strictly increasing in `1..=10000`; no empty part in a
   multi-part object.
5. In each part, chunks are contiguous from offset 0, non-empty, and cover
   exactly `part.size`.
6. Sum of part sizes equals `size`; no arithmetic overflow.
7. Chunk ids are unique within the manifest.
8. Layout matches policy: replicated chunks list between `write_quorum` and
   `copies` replicas; EC chunks list exactly `data+parity` shard slots with
   `shard_len = ceil(len/data)` and at least `write_quorum` present.
9. No two replicas/shards of a chunk on the same disk.

Single-PUT objects have one part numbered 1. Part MD5s are kept so multipart
ETags (`md5(concat(part_md5s))-N`) are reproducible.

### MultipartUpload
`upload_id`, `bucket`, `key`, `initiated_at`, `policy`, content type, user
metadata, `parts: BTreeMap<u32, PartManifest>`. Re-uploading a part number
replaces the map entry and enqueues the old part's chunks for GC in the same
commit.

### Topology
`NodeDescriptor { node_id, cluster_id, internal_addr, failure_domain, state }`,
`DiskDescriptor { disk_id, node_id, path, capacity_bytes, state, format_version }`,
`FailureDomain { zone?, rack?, host }`, `PlacementTarget { node_id, disk_id }`.
Node states: `Joining → Active ⇄ Draining → Decommissioned`, plus
`Unreachable` (detector-driven, reversible). Disk states: `Online`,
`ReadOnly`, `Draining`, `Offline`, `Failed`, `Retired`. Transitions to
`Decommissioned`/`Retired` require zero chunk references.

### DurabilityPolicy
`Redundancy::{Replicated{copies, write_quorum}, ErasureCoded{data, parity, write_quorum}}`
plus `spread: FailureDomainLevel`. Reported guarantees:
`failures_tolerated_at_ack = write_quorum − read_minimum` and
`failures_tolerated_at_full_width = width − read_minimum`.

## 4. Planned entities

| Entity | Purpose | Milestone |
|---|---|---|
| `WriteIntent` | Tracks in-flight chunk writes for orphan GC (ADR-004); keyed by `IntentId` | M3 |
| `GcEntry` | Chunk awaiting deletion after delay, with reason | M3 |
| `RepairEntry` | Chunk below full width | M7 |
| `User`, `Group`, `AccessKey`, `ServiceAccount`, `Policy`, `MfaDevice`, `Session` | IAM and console (console-and-iam.md §2) | M4 |
| `LifecycleRule` | Expiration/transition | M9 |
| `Job` | Rebalance/drain/scrub/migration with progress | M7 |

## 5. Serialization

- Domain types derive Serde. Persistent metadata values are encoded with a
  versioned envelope `{u16 schema_version}{payload}`; payload encoding is
  decided in M3 (candidates: `postcard`, protobuf via prost). JSON is used
  only for the superblock and admin API.
- Checksums serialize as `{algorithm, digest(hex)}`.

## 6. Metadata key layout (planned, M3)

Designed for range-partitioned Multi-Raft (ADR-014) from the first version,
so range splitting later needs no format change. Keys are compared
byte-wise. `\0` separates components, hence the NUL restriction on object
keys; bucket names contain no NUL.

### 6.1 Control group keyspace (`c/`)

| Key | Value |
|---|---|
| `c/bucket/{bucket}` | `BucketRecord` (state `Active/Deleting`, generation) |
| `c/iam/user/{name}`, `c/iam/group/{name}`, `c/iam/key/{access_key_id}`, `c/iam/policy/{name}` (versions inside the record) | IAM entities (console-and-iam.md §2) |
| `c/iam/session/{sha256}` | console sessions |
| `c/iam/key-owner/{user}\0{access_key_id}`, `c/iam/session-user/{user}\0{sha256}`, `c/iam/session-exp/{expires_at BE}{sha256}` | IAM indexes (keys per user, sessions per user, session expiry) |
| `c/setting/bootstrapped`, `c/setting/master-key-check` | IAM bootstrap marker; a value sealed under the master key so a server can verify its key file |
| `c/node/{node_id}`, `c/disk/{disk_id}` | topology |
| `c/range/{end_key}` | range descriptor: `[start, end)`, `RangeId`, replicas, epoch (lookup = seek to first `end_key > k`) |
| `c/setting/{name}` | cluster settings, feature flags |
| `c/job/{job_id}` | scheduler jobs (drain, rebalance, repair, migration) |

### 6.2 Object keyspace (`o/`): metadata ranges

Every record of one object key shares the **object prefix**
`P = o/{bucket}\0{key}\0`. A record type byte follows:

| Key | Value |
|---|---|
| `P` + `I` + `{intent_id}` | `WriteIntent` |
| `P` + `L` | latest-version pointer (fast GET/HEAD/LIST) |
| `P` + `U` + `{upload_id}` | `MultipartUpload` |
| `P` + `V` + `{inv_seq}` | `ObjectVersion`, newest first (inverted commit sequence) |

**Split rule:** a range boundary is always an object prefix boundary, never
inside `P`. Therefore every single-object operation (PUT, DELETE, complete
multipart, conditional write, intent resolution) is a single-range Raft
transaction. LIST is an ordered scan of `o/{bucket}\0{prefix}`, skipping to
the next object by seeking past `P` + `\xff`; it crosses range boundaries by
continuing at the next range.

### 6.3 Range-local system keys (`\x01r/{range_id}/`)

Per-range secondary indexes, replicated with the range but outside the
global ordering:

| Key | Purpose |
|---|---|
| `\x01r/{id}/intent-exp/{expires_at}{intent_id}` | find expired intents without scanning objects |
| `\x01r/{id}/gc/{due_at}{chunk_id}` | chunks awaiting deletion |
| `\x01r/{id}/disk/{disk_id}{chunk_id}` | reverse index (disk → chunks referenced by this range) for repair and drain |
| `\x01r/{id}/applied` | last applied log index and range metadata |

Every entry records the object key it belongs to. A **split** is a Raft
command on the parent range that deterministically partitions these entries
between the two halves by that object key. Background jobs that need a
cluster-wide answer (for example "all chunks on disk D") fan out to every
range.

### 6.4 Reserved

| Prefix | Purpose |
|---|---|
| `fs/` | future filesystem namespace (ADR-012), e.g. `fs/{volume}\0{parent_inode}\0{name}`, so a rename within a directory is a single-range transaction |
