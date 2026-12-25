# ADR-003: Consistency model

- **Status:** Accepted
- **Date:** 2026-12-25

## Decision

Noglobe provides **strong consistency** for all S3 operations, matching AWS S3
since 2020:

- **Read-after-write**: after a successful PUT/Complete/DELETE response, every
  subsequent GET, HEAD and LIST (from any client, any node) reflects it.
- **Linearizable metadata**: every metadata mutation is a single committed log
  entry; reads are served from the leader with a lease or a read-index check
  (distributed) or the local store (standalone).
- **Atomic visibility**: an object version is either fully visible with all
  its bytes durable, or not visible.
- **Concurrent writers to the same key**: last-committed-wins by log order.
  Conditional writes (`If-None-Match: *`, `If-Match`) are evaluated inside
  the commit and are therefore race-free.
- **Bucket configuration** (versioning, lifecycle, policy) is strongly
  consistent as well.

Not provided: multi-object transactions; cross-site consistency (multi-site
replication, when built, is asynchronous and documented as such).

## Alternatives

Eventual consistency (Dynamo-style) would give availability under partition
but breaks S3 client expectations and greatly complicates versioning and
multipart semantics.

## Consequences

- Under partition, the minority side returns `503 SlowDown`/`ServiceUnavailable`
  for metadata operations rather than serving stale data.
- Payload (chunk) reads do not need consensus: chunks are immutable and the
  manifest names exact locations.
- Details: `docs/architecture/consistency-and-durability.md`.
