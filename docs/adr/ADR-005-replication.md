# ADR-005: Replication and write quorums

- **Status:** Accepted
- **Date:** 2026-12-25

## Decision

- Replication is **per chunk**: `copies` full replicas on distinct failure
  domains at the policy's `spread` level.
- The coordinator (the node handling the S3 request) streams each chunk to all
  targets in parallel (fan-out, not chain), with bounded per-target buffers.
- A chunk is durable when `write_quorum` targets report fsync complete. The
  manifest records **exactly** the replicas that succeeded; missing replicas
  are queued for repair in the same commit.
- The durability Noglobe reports for an acknowledged write is
  `write_quorum − 1` failures (`DurabilityPolicy::failures_tolerated_at_ack`),
  and `copies − 1` only after repair completes. Both are exposed.
- Default distributed policy: `copies = 3, write_quorum = 2, spread = host`.
  Standalone multi-disk default: `copies = 2, write_quorum = 2, spread = disk`
  (requires ≥ 2 disks); single-disk standalone is `SINGLE_COPY` and reported
  as tolerating zero failures.
- Reads pick one replica (prefer local, then least-loaded), verify block
  CRCs, and fall back to other replicas on error, scheduling repair
  (read-repair) of the bad replica.

## Alternatives

Chain replication (lower coordinator bandwidth, higher latency, harder failure
handling); primary-backup at node level (coarser repair units).

## Consequences

Coordinator egress bandwidth is `copies ×` ingress; EC (ADR-006) is the answer
for capacity/bandwidth-efficient durability.
