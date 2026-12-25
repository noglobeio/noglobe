# Consistency and Durability

## 1. Definitions

- **Durable** (chunk replica): file data and directory entry fsynced on a
  disk whose filesystem honours flushes.
- **Committed** (metadata): the Raft log entry is durable on a majority of
  the group's voters (standalone: the single voter's local fsync; ADR-014).
- **Acknowledged**: the client received a success response. Noglobe
  acknowledges only after commit.
- **Visible**: readable through the S3 API. Visible ⇔ committed.

## 2. Guarantees

| Property | Guarantee |
|---|---|
| Read-after-write (new objects, overwrites, deletes) | Strong |
| LIST after write | Strong |
| Bucket config changes | Strong |
| Atomic object visibility | Always — no partial objects |
| Concurrent PUT same key | Last commit wins (log order); conditional writes race-free |
| Multi-object atomicity | Not provided |
| Cross-site | Not provided (future async replication) |

## 3. Publication protocol (ADR-004)

```
client ─PUT─▶ coordinator
  1. validate request, auth, bucket exists (read)
  2. commit WriteIntent{intent_id, bucket, key, expires_at}
  3. for each chunk (streamed, bounded buffer = chunk_size × in-flight window):
       pick targets (ADR-007), fan-out write to staging/, fsync, rename, fsync dir
       chunk durable when write_quorum targets confirm
       compute MD5 / client checksum / BLAKE3 while streaming
  4. verify client checksums (Content-MD5, x-amz-checksum-*); mismatch → abort intent, 400
  5. commit PublishVersion{intent_id, version, manifest, preconditions}
       atomically: check preconditions, insert version, move latest pointer,
       enqueue superseded data to GC (unversioned overwrite), resolve intent
  6. respond 200 with ETag / version id
```

Failure at any step before 5 leaves no visible change; the intent expires and
GC reclaims chunks. Step 5 is idempotent by `intent_id`. If the client loses
the response after 5, retry semantics are those of S3 (a new PUT creates a
new version).

### Bounded memory

Each request holds at most `inflight_chunks × chunk_size` of payload buffer
(default 2 × 8 MiB), plus per-target block buffers. Large objects never
reside in memory. Global admission control bounds total buffer memory and
returns `503 SlowDown` when exhausted.

## 4. Quorums

| Operation | Requirement |
|---|---|
| Metadata write | Log commit (see §1) |
| Metadata read (distributed) | Leader with valid lease, or ReadIndex round |
| Chunk write (replicated) | `write_quorum` replicas durable |
| Chunk write (EC) | `write_quorum > data` shards durable |
| Chunk read | 1 verified replica, or `data` verified shards |

Failures tolerated by an acknowledged write before repair:
`write_quorum − read_minimum`. Reported by policy APIs, admin API, and docs.
**Noglobe never reports `copies − 1` or `parity` as the guarantee while a
chunk is below full width.**

## 5. Standalone semantics

- A one-node cluster (ADR-014): the control group and metadata range are
  single-voter Raft groups. Commit = local fsync of the Raft log.
- Single-disk: `SINGLE_COPY` policy, **0 failures tolerated**. `/v1/info`
  will expose `failures_tolerated: 0` (M3).
- Multi-disk: disk-level spreading for payload. The Raft log and metadata
  store live on one disk. They are copied to a second disk when
  `meta.mirror_disks` is set (mirrored log writes, commit waits for both).
  Without mirroring, losing that disk loses the metadata. This is reported
  in `/v1/info`.
- Node loss = total unavailability, not data loss, provided the disks
  survive.

## 6. Distributed semantics

- CP per Raft group: a request whose keys belong to a range (or need the
  control group) without a reachable majority fails with
  `503 ServiceUnavailable`. Possibly-stale metadata is never served. Ranges
  that still have a majority keep working, so a partition degrades service
  partially rather than globally.
- Chunk reads during partition are safe only via a manifest obtained from
  committed metadata, so the same rule applies to GET.
- Leader leases depend on bounded clock drift (configured max drift, default
  500 ms); clocks must be NTP-synchronized. If drift cannot be bounded,
  `read_mode = read-index` disables leases at a latency cost.

## 7. What durability claims are not made

- No protection against simultaneous loss of more domains than the policy
  tolerates.
- No protection if the storage stack lies about flushes (disabled barriers,
  volatile write caches without power-loss protection).
- No durability claims on macOS (development only; `fsync` ≠ `F_FULLFSYNC`).
- Single-node deployments do not survive loss of the disk holding the Raft
  log and metadata store unless `meta.mirror_disks` is configured.
