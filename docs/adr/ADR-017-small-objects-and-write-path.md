# ADR-017: Small objects in the metadata, fewer flushes per write

- **Status:** Accepted
- **Date:** 2026-12-26
- **Refines:** ADR-001, ADR-004
- **Point 5 (snapshots):** replaced by [ADR-024](ADR-024-payloads-in-the-log.md)

## Context

The first S3 data path needed six to eight separate `fsync` calls for each
object, one after the other: 40 ms for one kilobyte. Most of them protected
steps that need not be ordered.

## Decision

1. **Objects up to 16 KiB are stored in the metadata** (`ChunkLayout::Inline`,
   command `PutInline`). One Raft commit makes them durable; commits of
   concurrent writers share a flush. The payload has its own key, so listings do
   not read it. The hard limit of the format is 64 KiB.
2. **The intent is committed while the data is being staged.** Only the step that
   makes a chunk visible to recovery, its rename out of `staging/`, waits for the
   intent. The guarantee of ADR-004 is unchanged: every chunk file outside
   `staging/` has an intent or a manifest.
3. **Replicas are written at the same time, and hashing runs beside the disk
   writes.**
4. **One directory level, `chunks/xx/`,** instead of two. New directories need a
   flush of their parent; 256 directories exist after a short while, 65,536 do
   not. Files in the old place are still found.
5. **Snapshots wait until the log has grown to the size of the last snapshot,** so
   the total written stays proportional to the data.

Nothing was made faster by confirming earlier: a write is still answered only
after the data and the metadata are on stable storage.

## Consequences

- Small payloads are copied to every node, not to three.
- An overwritten or deleted inline object is gone at once; the 24-hour delay of
  ADR-004 applies to chunk files only.
- The metadata grows with small objects. 16 KiB keeps that acceptable.
