# ADR-006: Erasure coding

- **Status:** Proposed (implementation milestone M8; library choice pending spike)
- **Date:** 2026-12-25

## Decision

- **Systematic Reed–Solomon over GF(2^8)**, per chunk: a chunk of `L` bytes is
  split into `data` shards of `ceil(L / data)` bytes (zero-padded), plus
  `parity` shards. Shards are stored as ordinary chunk files (with shard index
  in the header) on distinct failure domains.
- Acknowledge when `write_quorum` shards are durable; `write_quorum > data`
  is enforced so an acknowledged write always tolerates ≥ 1 failure.
- Reads of healthy objects read only data shards (no decode). Degraded reads
  decode from any `data` shards and trigger repair.
- Range reads map to shard ranges; block CRCs are per shard file.
- Candidate library: `reed-solomon-simd` (MIT); alternative
  `reed-solomon-erasure`. To be verified (maintenance, licence, SIMD on
  x86_64/aarch64, correctness via property tests against a reference
  implementation) before acceptance.
- Policies are immutable per object; changing a bucket policy affects new
  writes only, and a migration job rewrites old objects explicitly.

## Alternatives

LRC (lower repair bandwidth, more complex); regenerating codes (research
grade). Revisit LRC for wide stripes.

## Consequences

Small objects are inefficient under EC (padding, many tiny files); policies
may set a threshold below which objects are replicated instead.
