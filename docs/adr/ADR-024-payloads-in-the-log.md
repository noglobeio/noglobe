# ADR-024: Small payloads stay in the log

- **Status:** Accepted
- **Date:** 2026-12-26
- **Refines:** ADR-017

## Context

Objects up to 16 KiB are part of the Raft log. Each was written three times: to the
log, into the pages of the database, which are about half full, and again into every
snapshot. 4 KiB became 23 KiB on the disk, twice as much as with RustFS and MinIO, and
the disk was what limited writing.

## Decision

1. **The database stores where the payload is in the log**, not the payload. Smaller
   ones than 1 KiB are stored as before.
2. **A purged log segment is kept as long as objects refer to it.** If less than half
   of it is in use, the rest moves into the database and the file is deleted. A segment
   nobody refers to is deleted 30 seconds later, for readers that are on their way.
3. **Snapshots are not written in advance.** The database holds the same state. A
   snapshot is read from it when a member needs one.
4. **The log is purged once it is as large as the state, at the latest at 256 MiB.**

References are local. Other nodes and snapshots see the bytes, and a node may have
either form for the same key.

## Consequences

- 4 KiB objects with 512 clients: 30,961 to 52,863 writes per second, 23.3 to 6.1 KiB
  written for each (one node, the same machine and limits).
- Up to half of a kept segment can be garbage.
- A data directory that was opened by 0.4 cannot be opened by 0.3 any more.
- The checksum of the log record protects the payload a second time, beside the digest
  that every read checks.
