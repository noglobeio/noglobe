# ADR-012: Filesystem extensibility

- **Status:** Accepted
- **Date:** 2026-12-25

## Decision

POSIX filesystem semantics are **out of scope** for the MVP. To keep the door
open without paying for it now:

- The **chunk layer** knows nothing about objects or S3: it stores immutable
  chunks addressed by `ChunkId` with manifests listing them. A future file
  layer can reference chunks the same way (files = manifests of chunk extents).
- **Metadata namespaces** are typed. Object metadata lives in the `obj/`
  keyspace; a future filesystem would add `fs/` (inodes, directory entries)
  as separate shards, with its own consistency rules (e.g. rename atomicity),
  not by overloading S3 keys with `/` semantics.
- The metadata log command set is versioned and extensible (new command
  families without changing existing ones).
- **Immutability of chunks** is preserved; file overwrites will be
  copy-on-write extents, keeping scrub/repair/GC identical for both layers.
- Block storage (virtual volumes) follows the same pattern: a volume is a
  manifest of fixed-size extents.

## Alternatives

Building S3 on top of a filesystem layer (e.g. JuiceFS style) or emulating
directories in S3 keys: both force filesystem complexity into the MVP.

## Consequences

The name and positioning question (object store first vs. "FS") does not
affect the core layering; see `overview.md` § Naming.
