# ADR-010: Deployment topology and process model

- **Status:** Accepted
- **Date:** 2026-12-25

## Decision

- **One server binary (`noglobed`)** with roles enabled by configuration:
  `gateway` (S3 API, admin API, embedded web console, request routing),
  `storage` (owns local disks), `meta` (hosts Raft replicas of the control
  group and metadata ranges; ADR-014). Standalone = all roles in one process
  with single-voter groups, no network hops. Distributed = typically all
  roles on every node; the scheduler places Raft replicas on `meta` nodes
  across failure domains.
- **The web console is not a separate deployable**: it is compiled into
  `noglobed` and served by every `gateway` node on the same port (ADR-013).
- Inside the process, roles talk through Rust traits; in distributed mode the
  same traits have gRPC-backed implementations. This keeps one engine and
  avoids premature microservices.
- **One operator CLI (`noglobe`)**.
- Linux-first: systemd units, container images, and (later) a Kubernetes
  operator. macOS is a development platform without durability claims.
- Configuration: TOML file, unknown keys rejected; secrets via files or env,
  never in the main config.
- Disks are explicit in configuration; Noglobe never scans for or formats
  devices.

## Crate layout

See `docs/architecture/overview.md#workspace`. Crates are split only at real
dependency boundaries (I/O-free domain, disk format, server, CLI today;
metadata, chunk engine, S3 protocol, cluster/proto as they are built).
