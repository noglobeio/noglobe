# ADR-004: Transactional object publication

- **Status:** Accepted
- **Date:** 2026-12-25

## Decision

Every write follows **intent → durable payload → atomic metadata commit**:

1. **Intent**: commit a `WriteIntent { intent_id, bucket, key, expires_at }`
   to metadata. (Optimisation allowed for standalone single-chunk PUTs:
   intent may be implicit via the staging-file back-reference; see below.)
2. **Payload**: stream chunks to their placement targets. Each chunk is
   written to `staging/`, fsynced, renamed into `chunks/`, directory fsynced.
   Every chunk file header carries a back-reference (`intent_id`, `object_id`).
3. **Commit**: a single metadata command validates preconditions (bucket
   exists, conditional headers, versioning state), inserts the
   `ObjectVersion` with its manifest, updates the "latest" pointer, and
   resolves the intent — atomically.
4. **Respond** only after the commit is durable (log committed).

Multipart: each `UploadPart` is a sub-intent whose chunks become durable and
whose `PartManifest` is recorded in the `MultipartUpload` record (still
invisible). `CompleteMultipartUpload` is the single atomic publication.

Orphans: chunks whose intent is aborted/expired are reclaimed by GC after a
grace period. Chunks with **no** resolvable intent and no referencing manifest
are moved to `quarantine/` and reported — never deleted automatically.
Superseded data (overwritten in unversioned buckets, deleted versions) is
enqueued in a GC queue *in the same commit* that unreferences it and removed
after a configurable delay (default 24 h) to give operators a recovery window.

## Consequences

- A crash at any point leaves either no visible change or a complete change.
- Storage can temporarily exceed logical usage by in-flight and pending-GC data.
- The commit command must be idempotent (keyed by intent id) so client or
  internal retries cannot publish twice.
