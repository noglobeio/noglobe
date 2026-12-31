# Storage Format

Format version described: **disk format 1**. Sections marked *(implemented)*
exist in `crates/noglobe-disk`; others are specifications for upcoming
milestones and may change until their first release (they are unreleased, so
no compatibility promise applies yet).

## 1. Disk directory layout *(implemented)*

```
<root>/                 dedicated mount point, filesystem XFS or ext4
  noglobe.sb             primary superblock — commit point of `format`
  noglobe.sb.backup      backup superblock (identical bytes)
  noglobe.lock           advisory exclusive lock (flock) held by the owning process
  chunks/               committed chunk files
  packs/                small chunks, many to a file (since disk format 2)
  staging/              in-flight writes; never referenced by committed metadata
  meta/                 Raft logs + redb state machines of the groups hosted on this node (when this disk is a meta disk)
  quarantine/           corrupt/orphaned data moved aside; never auto-deleted
```

## 2. Superblock *(implemented)*

```
offset  size  field
0       8     magic b"NOGLOBSB"
8       4     container version, u32 LE = 1
12      4     body length N, u32 LE, N ≤ 65536
16      N     JSON body (below)
16+N    4     CRC32C (Castagnoli) of bytes [0, 16+N), u32 LE
```

Body (`deny_unknown_fields`):

```json
{
  "format_version": 1,
  "disk_id": "uuid",
  "cluster_id": "uuid",
  "created_at": 1766680000000000000,
  "created_by": "noglobe 0.1.0",
  "chunk_block_size": 65536
}
```

Decode order: length ≥ 20 → magic → body length bound → exact file length →
CRC → container version → JSON → semantic checks (non-nil ids, power-of-two
block size). Tested: every single-bit flip is detected (property test);
arbitrary input never panics.

### Format procedure
1. Canonicalize path; must be a directory; `--confirm` must canonicalize to
   the same path.
2. Refuse if any superblock file exists (valid or not).
3. Refuse unless the directory is empty, ignoring `lost+found`, **or** it
   contains only empty layout directories and `.noglobe.sb*.tmp` leftovers
   (resuming an interrupted format).
4. Create layout dirs, fsync each and the root.
5. Write primary superblock atomically (tmp → fsync → rename → fsync dir).
   **Commit point.**
6. Write backup the same way.
7. Emit `audit` event `disk.format`.

### Open procedure
1. Read both slots → `Valid | Missing | Corrupt`.
2. Both valid and different → refuse (`SuperblockMismatch`), unless only
   `format_version` differs: an upgrade was interrupted, the newer one counts.
3. Neither valid → `CorruptSuperblock` if any slot is corrupt, else
   `NotFormatted`. **Never reformat.**
4. Exactly one valid → open, health `Degraded`, warning logged, metric
   label `superblock="degraded"`. No automatic rewrite (explicit repair
   command planned, M7).
5. Unsupported `format_version` → refuse.
6. Any layout dir missing → refuse (`LayoutDamaged`).
7. Take `flock` on `noglobe.lock` (non-blocking) → `InUse` if held.

## 3. Chunk files *(implemented, `crates/noglobe-chunk`)*

Path: `chunks/{hex(id[0])}/{chunk_id}.vc` (256 directories, created when needed
and fsynced on creation). Files written before ADR-017 lie one level deeper,
`chunks/{hex(id[0])}/{hex(id[1])}/`; they are still found.

```
Header (4096 bytes, fixed):
  0    8   magic b"NOGLOBCK"
  8    2   chunk format version (u16 LE) = 1
  10   2   flags (bit0 encrypted, bit1 ec-shard)
  12   4   block size B (u32 LE; equals superblock chunk_block_size)
  16   16  chunk_id
  32   16  object_id          (back-reference for orphan analysis)
  48   16  intent_id          (back-reference to WriteIntent)
  64   2   shard index        (EC only; 0xFFFF otherwise)
  66   …   reserved, must be zero (checked)
  4092 4   CRC32C of bytes [0, 4092)
Body:
  for i in 0..ceil(L/B):  data_i (B bytes, last may be shorter)  ‖  crc32c(data_i) (4 bytes)
Footer (64 bytes):
  0    8   magic b"VCFOOTER"
  8    8   block count (u64 LE)
  16   8   logical length L (repeated)
  24   32  BLAKE3 of the logical bytes (plaintext, pre-encryption)
  56   4   reserved, must be zero (checked)
  60   4   CRC32C of footer bytes [0, 60)

The logical length is stored only in the footer, so the header can be
written before the length is known (streaming). Readers accept block sizes
that are powers of two in 4 KiB..=16 MiB; format v1 writers set flags = 0 and
readers reject other flags. Shards (ADR-006) and encrypted payloads (ADR-019) are
ordinary chunk files: the metadata knows what they contain.
```

Properties:
- Range read of `[a, b)`: read blocks `⌊a/B⌋..⌈b/B⌉` at
  `4096 + i·(B+4)`, verify each CRC, return the slice. No whole-file read.
- A file without a valid footer is incomplete and never referenced.
- File length must equal `4096 + L + 4·⌈L/B⌉ + 64`; mismatches are
  corruption. The header must name the chunk id the file is stored under.
- Zero-length chunks are invalid (zero-byte objects have no chunks).
- Maximum logical length per chunk: 1 GiB (`MAX_CHUNK_LEN`); the configured
  `chunk_size` (default 8 MiB) is the writer's `max_len`.

### Write protocol
1. Refuse if `chunks/xx/{id}.vc` exists; create
   `staging/{chunk_id}.vc.tmp` with `O_CREAT|O_EXCL`.
2. Write header, stream records (one block buffered in memory), write footer.
3. `fsync(file)`.
4. Create fan-out directories if missing, fsyncing each parent that changed.
5. `link(staging, final)`: a create-exclusive, atomic publication that
   **never replaces** an existing file (POSIX `rename` would).
6. `fsync(chunks/xx)`. **The chunk is now durable**; report it.
7. `unlink(staging)` (best effort; a leftover is harmless).

Startup recovery (`ChunkStore::recover_staging`, run by `noglobed` before it
becomes ready): delete files named `{chunk_id}.vc.tmp` in `staging/`. This is
safe because the disk lock guarantees no concurrent writer and staging files
are never referenced by metadata. Any other entry in `staging/` is left
untouched and reported. `--check-config` and `noglobe disk inspect` never
run recovery.

### 3.1 Packs *(implemented, `crates/noglobe-chunk/src/pack.rs`, [ADR-018](../adr/ADR-018-packs.md))*

Chunks of up to 1 MiB are appended to `packs/{number:010}.pack`. A pack is
complete at 256 MiB. Records begin at multiples of 4096.

```
Pack header (one page):
  0    8   magic b"NOGLOBPK"
  8    2   version (u16 LE) = 1
  16   4   number (u32 LE), equal to the file name
  24   16  salt: random, never leaves the server
  60   4   CRC32C of bytes [0, 60)
Record header (160 bytes):
  0    8   magic b"NOGLOBPR"
  8    2   version = 1
  10   2   flags (bit0: removed)
  12   4   block size
  16   16  chunk_id      32  16  object_id      48  16  intent_id
  64   8   logical length (1 to 1 MiB)
  72   32  BLAKE3 of the logical bytes
  104  2   shard index (0xFFFF)
  120  16  salt of the pack
  156  4   CRC32C of bytes [0, 156)
Record body: data_i ‖ crc32c(data_i), as in a chunk file; zeros up to the next page
```

`packs/index.redb` maps a chunk id to pack, page and length. It is derived data:
its checkpoint says up to where the packs are indexed, and at start everything
behind it is read from the packs again. A missing or unreadable index is rebuilt
(the unreadable one is kept as `index.redb.damaged-*`).

Rules:
- An append is acknowledged after `fdatasync` of the pack and the update of the
  index in memory.
- A record that is incomplete after a crash was never acknowledged. It is not
  indexed; its pack is marked as damaged, is never deleted, and gets no more
  appends.
- The salt keeps recovery from taking uploaded bytes for a record.
- Removing a chunk punches a hole (Linux) or sets the removed flag, flushes,
  then updates the index. A pack is deleted when it is complete, undamaged and
  holds no live record.

### Quarantine
A damaged chunk from a pack is copied to `quarantine/` before its record is freed.
`ChunkStore::quarantine` renames a chunk to
`quarantine/corrupt/{id}.vc.{unix_nanos}` (fsyncing both directories) and
emits an `audit` event. Nothing in Noglobe deletes quarantined files.

## 4. Metadata files *(implemented in M3, `noglobe-meta`)*

Per Raft group hosted on this node (in P1: one group holding both the
control and object keyspaces, ADR-014):

```
meta/groups/{group_id}/
  log/
    {first_index:020}.seg   Raft log segment
    {first_index:020}.data  purged segment, kept while objects refer to it
    vote                    postcard(Vote) ‖ crc32c          (atomic replace)
    purged                  postcard(LogId) ‖ crc32c         (atomic replace)
    start                   u64 first index appended into an empty log ‖ crc32c
    flushed                 postcard(first_index, mark, offset) ‖ crc32c: how far
                            the last segment is flushed (atomic replace, ADR-029)
  sm/
    store.redb              state machine: tables `kv` (metadata keys,
                            data-model.md §6) and `sys` (applied log id,
                            membership)
    snapshot-{nanos}.tmp    unnamed while a snapshot is sent or received
```

**Log segment** (`log_store.rs`), version 2: a 32-byte header, `NOGLOBLG` ‖
version u16 ‖ reserved (6) ‖ first_index u64 ‖ mark u32 ‖ crc32c of bytes
[0, 28). Then records: mark u32 ‖ length u32 ‖ synced u32 ‖ crc32c of the payload
u32 ‖ crc32c of these 16 bytes u32 ‖ postcard(entry). The mark is random for each
segment; `synced` is the offset up to which the segment had been flushed when the
record was written. Up to 4 MiB after the last record are filled with zeros in
advance and end the log. Records of a segment have contiguous indexes starting at
`first_index`; a new segment is started at 64 MiB. Version 1 (records of
length ‖ crc32c ‖ payload up to the end of the file) is read, not appended to.

**Recovery rules.**
- The log ends at the first incomplete or damaged record of the **last** segment
  if neither a later record nor `flushed` says that this place had been flushed,
  and at least one of the 512-byte parts of the record holds only zeros (ADR-030).
  Such a write was never confirmed; a power failure may have kept any of its sectors,
  and the others still hold the zeros from before. What follows is cut off.
  `flushed` is written when no write follows for a second, so a sector that turned
  into zeros in the last second before a crash is not told apart.
- A last segment shorter than its header (crash during creation) is removed.
- Anything else (bad CRC followed by more data, damage in a non-final
  segment, an index gap, a missing leading segment detected through
  `start`/`purged`) is **corruption**: the log refuses to open. Nothing is
  guessed or skipped.

**State machine durability.** Apply transactions commit atomically (effects
+ applied log id + membership) but mostly without fsync; one in every 4096
entries or 500 ms is durable, a durable commit is forced before every
snapshot, and graceful shutdown flushes. After a crash redb returns to a
consistent earlier commit and OpenRaft re-applies committed entries from the
log. Log entries are only purged behind a snapshot, i.e. behind durable state.

**Payloads in the log** (`payloads.rs`, ADR-024). A payload of 1 to 16 KiB that came
with a log entry is not copied into the database. Its value there has schema version 2
and is a reference: first index of the segment, offset, length, crc32c. When Raft purges
the segment, the file is renamed to `.data`. A counter in the database says how many of
its bytes are in use: without any it is deleted, below half the rest moves into the
database. References never leave the node.

**Snapshots are made on demand.** The database is what replaces the purged log. A file
exists only while another member receives the whole state. The directory `snapshots/` of
versions before 0.4 is removed at the first start, after a check that the database is
at least as new.

**Snapshot format** (`snapshot.rs`): `NOGLOBSN` ‖ version u16 ‖ 6 reserved;
a framed record holding postcard(SnapshotMeta); one framed record per KV pair
(`u32 key_len ‖ key ‖ value`, key order); footer `VSFOOTER` ‖ pair count u64 ‖
crc32c of every preceding byte. A file without a valid footer is never
selected or installed; installation copies to a temp file, verifies it
completely, then replaces the `kv` table in one durable transaction.

**Metadata values** (`codec.rs`): `u16 schema version (1) ‖ postcard(value)`.
postcard is positional, so value types may not use internally tagged serde
enums, and fields are only ever appended with a schema version bump.

## 5. Version table

| Structure | Current version | Where |
|---|---|---|
| Superblock container | 1 | `superblock::CONTAINER_VERSION` |
| Disk format | 2 (opens 1) | `superblock::DISK_FORMAT_VERSION` |
| Manifest | 1 | `manifest::MANIFEST_FORMAT_VERSION` |
| Chunk file | 1 | `noglobe_chunk::format::CHUNK_FORMAT_VERSION` |
| Pack | 1 | `noglobe_chunk::pack` (`VERSION`) |
| Metadata value schema | 1; 2 for references to the log | `noglobe_meta::codec::VALUE_SCHEMA_VERSION` |
| Raft log segment | 2 (reads 1) | `noglobe_meta::log_store` (`SEG_VERSION`) |
| State-machine snapshot | 1 | `noglobe_meta::snapshot` (`VERSION`) |
