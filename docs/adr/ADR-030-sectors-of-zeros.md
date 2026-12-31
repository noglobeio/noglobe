# ADR-030: A write that was cut short leaves zeros

- **Status:** Accepted
- **Date:** 2026-12-31
- **Refines:** ADR-029

## Context

After a crash, a damaged record at the end of the Raft log is either a write that was cut short
and never confirmed, or a confirmed record that was damaged later. ADR-029 tells them apart when no
write came for a second. A write in the last second before a crash was still always taken for one
that was cut short ([#66](https://github.com/noglobeio/noglobe/issues/66)).

Nothing that is written after the flush can close this gap without a second flush: whatever says
"this is confirmed" has to be on the disk before the client hears of it. So only the record itself
can tell.

And it does. A disk writes a sector completely or not at all, and records go into space that held
only zeros before: it was filled with them, or it lies behind the old end of the file. After a
write that was cut short, every sector is therefore either as intended or still zero. A record
that fails its checksum although none of its sectors is zero was written completely, and changed
afterwards.

## Decision

1. When the log ends with a damaged record, recovery looks at each part of 512 bytes of it. If
   none consists of zeros only, the log is corrupt and does not open.
2. If the header itself is damaged, the length is unknown and only the header is looked at. It
   counts as a header if none of its five fields is zero, so that a changed bit in space that was
   never used does not stop a server.
3. If a part is zero, the record is cut off as before.

Larger sectors, of 4096 bytes for example, consist of several such parts, so the rule holds for
them too. The format of the log does not change, and nothing more is written.

## Consequences

- Changed bits, and sectors overwritten with something else, are now noticed in the last write too.
- What stays open: a sector of the last write that turned into zeros, or was never written although
  the disk had confirmed the flush. On the disk that looks exactly like a write that was cut short.
  The same holds for a record that has 512 zeros in its contents. After a second without writes,
  ADR-029 covers these as well.
- The rule needs a file system that never shows old contents of other files after a crash. ext4
  does that with its default `data=ordered`, XFS always; with `data=writeback` on ext4, a server
  may refuse to start after a power failure although nothing confirmed is damaged.
- Segments of version 1, which were not filled with zeros, are read as before.
