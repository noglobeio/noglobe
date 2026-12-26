# ADR-018: Packs, prepared space and cheaper flushes

- **Status:** Accepted
- **Date:** 2026-12-26
- **Refines:** ADR-001, ADR-004, ADR-017

## Context

A write is confirmed only after everything it needs is flushed to the disk. That
stays. Profiling on Linux (4 processors, 4 GiB, ext4) showed what it cost:

- An object of 64 KiB had a chunk file of its own: create, write, flush, link,
  flush the directory, unlink. 15 context switches for each request, and hundreds
  of threads that waited.
- Flushing an append makes the file system commit its journal. The same flush
  into space that already exists takes 105 µs instead of 654 µs.
- Data went through the page cache, only to be flushed at once. That limited
  writing to about 1 GB/s on a disk that takes 5 GB/s.
- Half of the processor time of a 1 MiB upload was MD5, which S3 demands for the
  ETag.
- The cache of the metadata database could grow to 1 GiB, its default.
- With 16,000 uploading clients the server read from too few of them. Their data
  filled the TCP memory of the kernel, and everything stood still.

## Decision

1. **Chunks of up to 1 MiB are appended to packs**, files of 256 MiB. One thread
   for each disk writes whatever has arrived and flushes once for all of it. The
   format is in [storage-format.md](../architecture/storage-format.md).
2. **Space is prepared.** The Raft log and the packs are written into pages that
   were filled with zeros before.
3. **New data bypasses the page cache** (`O_DIRECT`) where the system allows it.
4. **MD5 is computed for four uploads side by side** in vector registers, in
   safe Rust. Uploads share a queue.
5. **Memory for uploads has a budget** made from the memory the process may use:
   a quarter for small uploads, which are received completely and at once, and a
   quarter for large ones. Whoever does not fit waits. The metadata cache is
   limited to 128 MiB.
6. **Buffers of 1 MiB are shared by all threads** and used again. Every allocator
   we tried keeps freed blocks for the thread that allocated them. In a cluster
   node 100 MiB in use had become 950 MiB, and nodes with 1 GiB were killed.
   Data for other nodes is now sent without extra threads.

Raft log segments therefore have a new version (2). The log no longer ends with
the file, so each record says how much of the segment had been flushed when it
was written. Recovery can then tell a write that a power failure cut short from
damage to something that had been confirmed: it ends the log at the first, and
refuses to start with the second. Version 1 segments are still read.

Disks get format version 2 when a server first opens them. Older builds refuse
such a disk instead of overlooking the packs.

## Results

Same machine and limits, every write flushed before it is confirmed:

| | Before | After |
|---|---|---|
| PUT 64 KiB, 1 client | 434/s | 1,138/s |
| PUT 64 KiB, 512 clients | 4,409/s | 10,322/s |
| PUT 64 KiB, 16,000 clients | stalled, 72 % failed | 8,900 to 11,400/s, none failed |
| PUT 1 MiB, 64 clients | 537/s | 1,177/s |
| Context switches for a 64 KiB PUT | 17.5 | 1.5 |
| Memory, 4 KiB PUTs with 512 clients | 1,248 MiB | 285 MiB |

"Before" for 1 MiB, for one client and for the memory is a build that already had
packs but none of the other changes, or, for one client, no prepared space.

## Considered and dropped

- mimalloc instead of the allocator of the C library. It was 6 % faster at first.
  With the shared buffers there is no difference in speed left, and it needs more
  memory, because it asks the system for huge pages.
- A shorter interval between the durable commits of the state machine (every 512
  entries instead of 4096). The 99th percentile of small writes fell from 23 to
  14 ms, but 12 % fewer writes were possible.

## Consequences

- Removing a small object punches a hole into its pack. Without support for that
  (macOS), its space returns when the whole pack is unused.
- A pack that a crash cut off is never appended to again and never deleted. Its
  other contents stay usable.
- Up to 4 MiB of prepared space is unused in the current log segment and in the
  current pack of each disk.
- The intent of ADR-004 is still committed before a chunk is written. Doing both
  at once would save a third of the latency of a single client, but a crash
  could leave a chunk that nothing refers to.
