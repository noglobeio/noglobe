# Architecture Decision Records

Each ADR records one decision: context, the decision, alternatives considered,
consequences, and status. ADRs are immutable once **Accepted**; a later ADR may
supersede an earlier one. Status values: *Proposed*, *Accepted*, *Superseded*.

| ADR | Title | Status |
|-----|-------|--------|
| [ADR-001](ADR-001-storage-format.md) | On-disk storage format and chunking | Accepted |
| [ADR-002](ADR-002-metadata-and-consensus.md) | Metadata storage and consensus | Accepted; partitioning and LocalLog superseded by ADR-014; libraries Proposed pending spike |
| [ADR-003](ADR-003-consistency-model.md) | Consistency model | Accepted |
| [ADR-004](ADR-004-transactional-publication.md) | Transactional object publication | Accepted |
| [ADR-005](ADR-005-replication.md) | Replication and write quorums | Accepted |
| [ADR-006](ADR-006-erasure-coding.md) | Erasure coding | Accepted |
| [ADR-007](ADR-007-placement.md) | Placement and failure domains | Accepted |
| [ADR-008](ADR-008-networking.md) | Networking and RPC | Accepted |
| [ADR-009](ADR-009-security.md) | Security model | Accepted |
| [ADR-010](ADR-010-deployment.md) | Deployment topology and process model | Accepted |
| [ADR-011](ADR-011-upgrades-and-versioning.md) | Upgrades and format versioning | Accepted |
| [ADR-012](ADR-012-filesystem-extensibility.md) | Filesystem extensibility | Accepted |
| [ADR-013](ADR-013-web-console-and-identity.md) | Web console, login and identity (integrated in `noglobed`) | Accepted (frontend framework: Proposed) |
| [ADR-014](ADR-014-distributed-architecture.md) | Distributed architecture model (Multi-Raft metadata + chunk layer) | Accepted |
| [ADR-015](ADR-015-oidc-single-sign-on.md) | Single sign-on with OpenID Connect | Accepted |
| [ADR-016](ADR-016-cluster-transport-and-membership.md) | Cluster transport, membership and repair | Accepted |
| [ADR-017](ADR-017-small-objects-and-write-path.md) | Small objects in the metadata, fewer flushes per write | Accepted |
| [ADR-018](ADR-018-packs.md) | Packs: many small chunks share a file and a flush | Accepted |
| [ADR-019](ADR-019-encryption-at-rest.md) | Encryption at rest | Accepted |
| [ADR-020](ADR-020-versioning-lock-lifecycle.md) | Versioning, object lock and lifecycle rules | Accepted |
| [ADR-021](ADR-021-events-and-replication.md) | Events, notifications and replication | Accepted |
| [ADR-022](ADR-022-scrub-and-rebalance.md) | Checking and moving stored data | Accepted |
| [ADR-023](ADR-023-keys.md) | Master keys, key management service, keys of the client | Accepted |
| [ADR-024](ADR-024-payloads-in-the-log.md) | Small payloads stay in the log | Accepted |
| [ADR-025](ADR-025-sharing.md) | Public objects and links | Accepted |
| [ADR-026](ADR-026-applications.md) | Files that end, long links, and keys for administration | Accepted |
| [ADR-027](ADR-027-browser-uploads.md) | Browser uploads and streaming ingest | Accepted |
| [ADR-028](ADR-028-trial.md) | A server to try out, without setup | Accepted |
| [ADR-029](ADR-029-flushed-note.md) | The end of the Raft log is noted in a pause | Accepted |
| [ADR-030](ADR-030-sectors-of-zeros.md) | A write that was cut short leaves zeros | Accepted |
