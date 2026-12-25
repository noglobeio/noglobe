# noglobe

A Rust-native, self-hosted, distributed, S3-compatible object storage
platform with its own storage engine: range-partitioned Multi-Raft metadata,
a chunk storage layer with failure-domain-aware placement, and an embedded
web console, all in one binary ([ADR-014](docs/adr/ADR-014-distributed-architecture.md)).

See [overview § Naming](docs/architecture/overview.md#2-naming).

> **Status: milestone 3 core (local chunk engine, Raft metadata engine).** Noglobe cannot store objects through S3 yet. The S3 endpoint answers every request with
> `501 NotImplemented`. Do not use it for data. See the
> [implementation status](docs/architecture/overview.md#7-implementation-status)
> and the [roadmap](docs/implementation/roadmap.md).

## What works today

- `noglobe disk format` / `noglobe disk inspect`: explicit, guarded disk
  formatting with checksummed, redundant superblocks.
- Local chunk engine (`noglobe-chunk`): crash-safe streaming chunk writes,
  CRC-verified range reads, BLAKE3 digests, staging recovery, quarantine;
  `noglobe disk verify [--quarantine]` scrubs a disk offline.
- `noglobed`: loads config, opens disks (never formats), refuses cloned,
  foreign or damaged disks, holds exclusive disk locks, serves
  `/health/live`, `/health/ready`, `/v1/info`, `/metrics` on the admin
  listener (health also at `/_noglobe/health/*` on the S3 port), shuts down
  gracefully on SIGINT/SIGTERM.

## Quick start (development)

```sh
cargo build --workspace
mkdir -p /tmp/noglobe/d1
./target/debug/noglobe disk format /tmp/noglobe/d1 --confirm /tmp/noglobe/d1
cat > /tmp/noglobe/noglobe.toml <<'TOML'
[[disk]]
path = "/tmp/noglobe/d1"
TOML
./target/debug/noglobed --config /tmp/noglobe/noglobe.toml
curl -s localhost:9001/v1/info
```

## Development

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo bench -p noglobe-chunk   # chunk I/O throughput
```

Linux is the target platform; macOS works for development without
durability guarantees.

## Documentation

- Architecture: [overview](docs/architecture/overview.md),
  [data model](docs/architecture/data-model.md),
  [consistency & durability](docs/architecture/consistency-and-durability.md),
  [storage format](docs/architecture/storage-format.md),
  [recovery](docs/architecture/recovery.md),
  [security](docs/architecture/security.md),
  [web console & IAM](docs/architecture/console-and-iam.md),
  [S3 compatibility](docs/architecture/s3-compatibility.md)
- Decisions: [ADR index](docs/adr/README.md)
- Plan: [roadmap](docs/implementation/roadmap.md)

## License

Not yet chosen (open decision; candidates: Apache-2.0, AGPL-3.0).

## Web console

The console is a React + TypeScript app in `crates/noglobe-console/web`,
compiled into `noglobed` (no separate deployment). Build it before building
the server:

```sh
npm --prefix crates/noglobe-console/web ci
npm --prefix crates/noglobe-console/web run build   # UI check + type check + bundle
cargo build --release
```

Then open `http://127.0.0.1:9000/_noglobe/console/` (the S3 port). Without a
built console, that URL explains how to build it; the API still works. During
UI development, `npm run dev` proxies the API to a local `noglobed`
(`NOGLOBE_URL` overrides the target).
