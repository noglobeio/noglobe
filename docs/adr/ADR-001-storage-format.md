# ADR-001: On-disk storage format and chunking

- **Status:** Accepted
- **Date:** 2026-12-25

## Context

Noglobe owns its data layout (no wrapping of another object store). We must
choose: raw block devices vs. files on a local filesystem; object-per-file vs.
chunk files vs. large append-only segment files; chunk sizing; and the
integrity scheme.

## Decision

1. **Files on a local POSIX filesystem** (XFS or ext4 recommended), one
   *disk directory* per physical device, normally a dedicated mount point.
   Noglobe does not manage raw block devices in the MVP.
2. Each disk directory carries a **versioned, checksummed superblock**
   (`noglobe.sb` + `noglobe.sb.backup`) binding it to a `DiskId` and
   `ClusterId`. A directory without a valid superblock is not a Noglobe disk.
   Formatting is an explicit operator command (`noglobe disk format`) that
   refuses non-empty directories. **The server never formats.**
3. Object payload is split into **chunks**: immutable files of up to
   `chunk_size` logical bytes (default **8 MiB**, configurable per deployment
   at creation, fixed per chunk). Small objects are one chunk.
4. Chunk files use **interleaved block checksums**: the payload is divided
   into blocks of `chunk_block_size` (default 64 KiB, recorded in the
   superblock), each followed by its CRC32C. A footer records block count,
   logical length and a **BLAKE3** digest of the logical bytes, protected by
   its own CRC32C. A chunk file without a valid footer is incomplete by
   definition.
5. Chunk ids are **random 128-bit ids, not content hashes**. No deduplication
   in the MVP.
6. Writes go to `staging/`, are fsynced, renamed into `chunks/`, and the
   directory is fsynced before the write is reported durable.

## Alternatives considered

| Option | Why not (now) |
|---|---|
| Raw block device with own allocator | Highest performance ceiling, but requires an allocator, free-space map and crash-consistent allocator journal — months of work with high data-loss risk. Revisit after the format is proven (format version bump). |
| One file per object (MinIO-style `xl.meta` + parts) | Simple, but very large objects become single huge files that cannot be spread or erasure-coded independently, and small-object metadata explodes inodes. |
| Large append-only segment files (Haystack/SeaweedFS-style) | Excellent for small objects; needs compaction/GC with rewrite amplification and a more complex crash model. Planned as a *small-object packing* extension (format v2) once the chunk path is correct. |
| Content-addressed chunks (dedup) | Requires distributed reference counting, conflicts with per-object encryption keys, and makes deletion semantics (legal/compliance) much harder. Can be added later as an opt-in bucket feature. |
| Whole-chunk checksum only | Range reads would have to read and hash the whole chunk to verify; per-block CRC allows verified partial reads. |

## Consequences

- Durability depends on the filesystem honouring `fsync`/rename semantics.
  This is documented; ext4 `data=ordered`/XFS defaults are supported,
  filesystems mounted with `nobarrier` are unsupported.
- Many small objects cost one file each until segment packing exists.
- Every byte read is verified (CRC32C) before being returned; BLAKE3 is used
  by scrub and repair to compare replicas and verify reconstruction.
- Format details: `docs/architecture/storage-format.md`. Implemented:
  superblock, layout, format/open (M1); chunk files (M2).
- Implementation note (M2): publication uses `link()` + `unlink()` rather
  than `rename()`, because `rename` silently replaces an existing target.
