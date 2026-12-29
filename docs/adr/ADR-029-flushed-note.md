# ADR-029: The end of the Raft log is noted in a pause

- **Status:** Accepted
- **Date:** 2026-12-29
- **Refines:** ADR-018, ADR-024

## Context

The Raft log is written into space filled with zeros in advance, because that makes a flush
several times faster. So the end of the file is not the end of the log. After a crash, a damaged
record at the end is one of two things:

- a write that was cut short and never confirmed, which is dropped, or
- damage to a confirmed record, after which the log must not open.

Every record says how far the segment had been flushed when it was written, so a later record
proves that an earlier one was confirmed. Nothing comes after the last write. Damage to it was
taken for a write that was cut short: the server started, dropped a confirmed entry and only
logged a warning. On a server that nobody writes to at night, that was possible for hours.

## Decision

1. When no write follows within one second, the IO thread notes in the file `flushed` the
   segment, its mark and the offset up to which it is flushed. The file is replaced atomically.
2. A last segment whose sound records end before that offset is corrupt: the log does not open.
3. Raft may shorten the log. The note is removed, durably, before that happens.
4. A note that cannot be read proves nothing. It is ignored with a warning.

Flushing a second time after every write would leave no gap, but give back much of what the
prepared space gains. Under load the note is not needed, and none is written.

## Consequences

- The gap is now the last second before a crash, not the time since the last write.
- One more small file is written, once in each pause.
- In a cluster the other nodes still have the entry, but the damaged node has to be replaced
  instead of starting with a shorter log. That is the safer of the two.
- Versions before 0.9.1 do not know the file. If one of them has run in between and shortened
  the log, a newer version may refuse to open it. Going back to an older version is not supported.
