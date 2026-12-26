# ADR-022: Checking and moving stored data

- **Status:** Accepted
- **Date:** 2026-12-26

## Decision

**Every node reads its own disks again** within `scrub_days`, by default 30, with
limited speed. It compares with the metadata, so missing files are found as well.

- A damaged copy goes to quarantine, never into the void. The leader restores it from
  the others.
- The last copy is never given up. It stays where it is, and the object is named in
  the report.
- After 16 bad chunks in a row the check stops and changes nothing more: then it is
  the disk, or it is not mounted, and a person has to decide.

**Rebalancing moves data to where new data would go**: the same hashing decides, so
only what belongs on new disks or nodes moves. An administrator starts it. It waits
while a node does not answer.

- The new copy is durable before the metadata changes, in one step. There is never
  one copy less than before.
- The old file stays for a day for running downloads. Before files are deleted, the
  metadata is asked again: the chunk may have come back to the same disk.
- The command is not repeated after a lost answer. Repeated late, it could point to
  a copy that is gone.
