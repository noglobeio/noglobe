# Failure Recovery

Principles: (1) never silently delete user data; (2) refuse to start rather
than guess; (3) every automatic action is either provably safe (operates only
on uncommitted data) or reversible (moves to quarantine, delayed GC);
(4) everything else requires an explicit, audited operator command.

## 1. Failure matrix

| Failure | Detection | Automatic action | Operator action |
|---|---|---|---|
| Process crash | Restart | Startup recovery (§2) | None |
| Power loss | Restart | Same as crash; torn log tail truncated (not if it had been flushed, ADR-029, or was written completely, ADR-030) | None, if storage honours flushes |
| Disk unreadable / missing | Open failure, I/O errors | Startup fails (standalone, M1). Later: disk marked `Offline`, reads served by other replicas, repair queued after `offline_grace` (default 15 min) | Replace: format new disk, `noglobe disk replace OLD NEW` (planned) |
| Disk returns corrupt data | Block CRC / BLAKE3 mismatch | Read served from another replica; bad chunk moved to `quarantine/`; repair queued | Inspect SMART; replace if recurring |
| Superblock copy corrupt | Open | Opens degraded, warns | `noglobe disk repair-superblock` (planned) |
| Both superblocks corrupt | Open | Refuse to open disk | Forensics; never auto-reformat |
| Cloned disk / duplicate mount | Duplicate `DiskId` at startup | Refuse to start (implemented) | Fix mounts |
| Disk from other deployment | `ClusterId` mismatch | Refuse to start (implemented) | Fix config |
| Node failure | Heartbeat timeout | Node `Unreachable`; repair of its chunks queued after `node_grace` (default 30 min) | Decommission or bring back |
| Network partition | Raft | Minority side unavailable (503) | None |
| Metadata quorum loss | Raft cannot elect | Cluster unavailable for metadata | `noglobe cluster recover --force-new-quorum` (planned): explicit, audited, warns that uncommitted entries on lost nodes are lost |
| Metadata log corruption (mid-log) | Record CRC | That group replica stops (other groups keep running) | Replica rebuilt from peers via snapshot (distributed) or from the mirrored log (standalone with `meta.mirror_disks`) |
| Range leader failure | Raft election timeout | New leader elected among the majority; gateways refresh routing on `RangeMoved`/`NotLeader` | None |

## 2. Crash consistency: standalone PUT

| Crash after step | On-disk state | Recovery |
|---|---|---|
| Intent commit | Intent record, no chunks | Intent expires → resolved, nothing to delete |
| Partial chunk in staging | `staging/*.tmp` | Deleted at startup (uncommitted, this disk's own temp files) |
| Chunk renamed into `chunks/` | Durable chunk, intent open | Intent expiry → GC deletes chunks whose header `intent_id` matches an expired intent |
| Publish committed, response lost | Visible object | None; client may retry |
| GC deleting superseded chunks | Some deleted | GC entries idempotent; resumes |

**Startup recovery order** (M3):
1. Open all disks (lock, superblock checks).
2. Open every hosted Raft group: verify log segments, truncate only a torn
   tail, load vote.
3. Re-apply committed entries to the redb state machine past its last applied
   index (single voter: all durable entries are committed; multi-voter: wait
   for the leader's commit index).
4. Clean `staging/` on each disk.
5. Expire overdue intents → enqueue their chunks to GC.
6. Mark ready.

Orphan scan (background, rate-limited): for each chunk file, check its
`intent_id`/`object_id` back-reference against metadata. Referenced → keep.
Intent known and aborted/expired → GC. **Unknown** (no intent, no manifest)
→ move to `quarantine/orphans/` and report. Quarantine is emptied only by
`noglobe disk purge-quarantine --older-than … --confirm` (planned).

## 3. Disk failure (replicated policy)

1. I/O errors over threshold or failed open → disk `Offline`.
2. Reads skip the disk; writes place elsewhere.
3. After `offline_grace` without recovery → disk `Failed`; reverse index
   `r/{disk}` enumerates affected chunks → repair queue (prioritized by
   remaining redundancy: chunks with 1 remaining replica first).
4. Repair: read verified source → write new replica (placement honouring
   spread) → commit manifest location change → drop the failed location.
5. A returning `Failed` disk is **not** trusted automatically: it becomes
   `ReadOnly` and its chunks are verified (BLAKE3) before they count again.
   Nothing on it is wiped.

## 4. Corruption handling

- Every read verifies block CRCs; scrub verifies full-chunk BLAKE3 against the
  manifest digest, at a configurable rate (default: entire dataset every 30
  days, I/O-throttled).
- Corrupt replica → move file to `quarantine/corrupt/` (not delete) →
  repair from a good source. If no good source exists, the object is marked
  **damaged**, GET returns `500 InternalError` with a distinct log/audit
  event and metric `noglobe_objects_damaged`; data is never fabricated or
  silently dropped.

## 5. Node drain and removal

`noglobe node drain N` → state `Draining` → jobs move every chunk (copy →
verify → commit → delayed GC) → when the reverse index is empty, the node may
be decommissioned with `noglobe node remove N --confirm N`. Removal with
remaining references is refused unless `--accept-data-loss` is given and the
cluster can prove each affected chunk still meets `read_minimum` elsewhere.

## 6. Upgrades

See ADR-011: no destructive migrations; unknown versions refused; feature
flags gate new formats.

## 7. Test plan

- Crash injection: a `FailPoint` facility (compiled only with
  `--features failpoints`) at every step of §2; a test harness kills/aborts
  at each point and verifies invariants after restart: no visible partial
  object, every visible object reads back bit-exact, no unreferenced chunk
  outside GC/quarantine after the orphan scan.
- Power-loss simulation: run on a `dm-flakey`/`dm-log-writes` device in
  Linux CI to replay writes up to each flush boundary.
- Corruption: bit flips in chunk bodies, headers, footers, superblocks, log
  records; verify detection and correct handling.
- Distributed: Jepsen-style partition/kill/clock-skew tests with
  linearizability checking (M6+).
