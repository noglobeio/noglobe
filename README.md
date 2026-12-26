# noglobe

Self-hosted object storage with an S3-compatible API. One program, written in
Rust, contains the storage engine, the replicated metadata store, the S3 API and
the web console. It runs on one server or on a cluster of three to seven.

- **Works with S3 tools:** AWS CLI, boto3 and other SDKs, multipart uploads,
  presigned addresses, conditional writes, checksums, versioning, object lock,
  lifecycle rules, tags, CORS
- **Connects to the rest:** signed web hooks for changes, replication to another site
- **Keeps working when a machine fails:** three copies or erasure coding, Raft for
  the metadata, automatic failover and repair, regular checks of all stored data, every
  node serves every request
- **Consistent:** a finished write is on stable storage and visible everywhere
- **Safe by default:** no default password, two-factor authentication for
  administrators, AWS-style policies, OpenID Connect, no anonymous access,
  mutual TLS between nodes, encryption on disk if you turn it on, also with your own keys
- **A console that is part of the server:** buckets, uploads, previews, users,
  policies with a simulator, security findings, cluster state

> **Status: early.** The features above work and are tested, but nobody has run
> noglobe in production for years. Read [Limits](docs/wiki/Limits.md) first, and
> keep a backup.

## Start

```sh
npm --prefix crates/noglobe-console/web ci
npm --prefix crates/noglobe-console/web run build
cargo build --release
```

Then follow the [quick start](docs/wiki/Quick-start.md), or try a three-node cluster:

```sh
docker build -t noglobe:dev .
cd deploy/compose
docker compose run --rm setup     # prints the root password once
docker compose up -d              # http://localhost:9101
```

## Documentation

- **Using and operating it:** [docs/wiki](docs/wiki/Home.md)
- **APIs:** [S3 API](docs/wiki/S3-API.md), [console API](docs/wiki/Console-API.md)
  ([OpenAPI](docs/api/openapi.json)); libraries for
  [JavaScript](clients/js/README.md), [Python](clients/python/README.md),
  [Go](clients/go/README.md), [Rust](clients/rust/README.md) and [Java](clients/java/README.md)
- **How it works:** [overview](docs/architecture/overview.md),
  [data model](docs/architecture/data-model.md),
  [consistency and durability](docs/architecture/consistency-and-durability.md),
  [storage format](docs/architecture/storage-format.md),
  [recovery](docs/architecture/recovery.md),
  [security](docs/architecture/security.md)
- **Why it works that way:** [decision records](docs/adr/README.md)
- **What comes next:** [roadmap](docs/implementation/roadmap.md)
- **Measurements:** [performance](docs/wiki/Performance.md), made with [bench/](bench/README.md)

## Development

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Linux is the target platform. macOS works for development.

## Licence

Not chosen yet. Until then, all rights are reserved.
