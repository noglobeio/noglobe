# ADR-007: Placement and failure domains

- **Status:** Accepted
- **Date:** 2026-12-25

## Decision

- Topology is a hierarchy `zone > rack > host > disk`, declared by operators
  (undeclared levels collapse; Noglobe never claims spreading at an undeclared
  level).
- Placement of a new chunk uses **weighted rendezvous hashing (HRW)** over
  eligible disks (state `Online`, not full), keyed by `chunk_id`, with weights
  proportional to free capacity, under the constraint that at most one
  replica/shard lands in any failure domain at the policy's `spread` level.
  If fewer distinct domains than the stripe width exist, the write is
  **rejected** (`InsufficientFailureDomains`) unless the policy explicitly
  allows degraded placement — never silently co-located.
- **The manifest stores explicit locations.** Placement is computed once at
  write time; reads never recompute it. Topology changes therefore never make
  data unreadable, and rebalancing is an explicit *move* (copy → verify →
  commit new location in manifest → GC old copy after delay).
- Each topology change bumps a **topology epoch** in the control group;
  placement decisions record the epoch they used for diagnostics.

## Alternatives

CRUSH-style computed placement without stored locations (Ceph): no per-chunk
location metadata, but every topology change moves data implicitly and the
mapping must be bit-exact across versions forever. Stored locations cost
~40 bytes per replica per chunk and buy simplicity and safety.

## Consequences

- Expansion is safe: new disks receive new writes immediately; existing data
  moves only through rebalancing jobs that are rate-limited and resumable.
- Draining = mark `Draining` + move all chunks off + verify zero references
  before `Retired`. Removal of a disk with references is refused.
- Reverse index (disk → chunks) is maintained in metadata for repair/drain.
