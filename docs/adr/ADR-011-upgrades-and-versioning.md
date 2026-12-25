# ADR-011: Upgrades and format versioning

- **Status:** Accepted
- **Date:** 2026-12-25

## Decision

- Every persistent structure carries an explicit version: disk superblock
  (`format_version`), chunk file header, manifest (`format_version`), metadata
  schema version, metadata log entry version, RPC protocol version.
- Readers **reject** versions they do not understand (never guess). Unknown
  fields in the superblock are rejected.
- **Rolling upgrades** in distributed mode: version N+1 must read everything
  version N writes. New *written* formats are gated by a cluster-wide
  **feature flag** that is enabled only after all nodes run N+1 (and cannot be
  disabled once data was written with it).
- **No in-place destructive migrations.** Format migrations either (a) are
  lazy (old data stays readable, new writes use the new format) or (b) run as
  explicit, resumable background jobs that copy-verify-commit.
- Downgrade is supported only while no new-format feature flag is enabled.
- Metadata store engine upgrades (e.g. redb major versions) are handled by
  rebuilding the store from snapshot + log, never by trusting an upgraded
  file blindly.

## Consequences

Each release documents its format versions and feature flags in
`docs/implementation/`. CI keeps fixture disks of every released format and
verifies they still open.
