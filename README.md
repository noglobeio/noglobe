<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.svg">
  <img src="docs/assets/logo-light.svg" alt="noglobe" width="300">
</picture>

**Self-hosted, S3-compatible object storage, written in Rust**

[![CI](https://github.com/noglobeio/noglobe/actions/workflows/ci.yml/badge.svg)](https://github.com/noglobeio/noglobe/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/noglobeio/noglobe?color=2B7259)](https://github.com/noglobeio/noglobe/releases/latest)
[![Docker](https://img.shields.io/docker/v/noglobe/noglobe?label=docker&sort=semver&color=2B7259)](https://hub.docker.com/r/noglobe/noglobe)
[![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/noglobeio/noglobe/badge)](https://scorecard.dev/viewer/?uri=github.com/noglobeio/noglobe)
[![Licence: AGPL-3.0](https://img.shields.io/badge/licence-AGPL--3.0-2B7259)](LICENSING.md)

[Website](https://noglobe.io) · [Documentation](https://noglobe.io/docs/) ·
[Quick start](https://noglobe.io/docs/quick-start.html) ·
[S3 compatibility](https://noglobe.io/docs/s3-api.html) ·
[Benchmarks](https://noglobe.io/docs/performance.html)

**Look around first:** [demo.noglobe.io](https://demo.noglobe.io), sign in as `demo` with `look-around-here`<br>
<sub>Read-only, with sample files, reset every hour</sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/console-dark.webp">
  <img src="docs/assets/console-light.webp" alt="The web console of noglobe with the files in a bucket" width="860">
</picture>

</div>

noglobe stores files on your own servers behind the API of Amazon S3. The storage engine,
the replicated metadata, the S3 API and a full web console are one program. It runs on a
single server or on a cluster of three to seven.

> [!NOTE]
> **Status: early.** What is described here works and is tested, also with killed nodes
> and disks that lose power. But nobody has run noglobe in production for years. Read the
> [limits](docs/wiki/Limits.md) first, and keep a backup.

## Start

**Try it with one command.** It prints an address and a password, and deletes everything when you stop it:

```sh
docker run --rm -p 127.0.0.1:9000:9000 noglobe/noglobe:0.10.0 --try
```

**Docker, to keep your data**

```sh
docker run --rm -v noglobe-config:/etc/noglobe -v noglobe-data:/data \
  --entrypoint noglobe noglobe/noglobe:0.10.0 \
  setup --disk /data/disk1 --listen 0.0.0.0:9000 --without-tls     # prints the password

docker run -d --name noglobe --init --stop-timeout 40 -p 127.0.0.1:9000:9000 \
  -v noglobe-config:/etc/noglobe:ro -v noglobe-data:/data noglobe/noglobe:0.10.0
```

**Debian, Ubuntu, RHEL, Rocky Linux, Fedora, SUSE** (x86-64 and ARM64)

```sh
curl -fsSL https://noglobe.io/install.sh | sudo sh
sudo -u noglobe noglobe setup --disk /var/lib/noglobe/disk1        # prints the password
sudo systemctl enable --now noglobed
```

Port 9000 has both the S3 API and the web console ([all ports](docs/wiki/Configuration.md#ports-and-addresses)).
Open <http://localhost:9000>, sign in as `root`, create an access key, and use any S3 tool:

```sh
aws --endpoint-url http://localhost:9000 s3 mb s3://photos
aws --endpoint-url http://localhost:9000 s3 cp cat.jpg s3://photos/
```

TLS, own disks, upgrades, building from source: [installation](docs/wiki/Installation.md).
Three nodes, also on one computer to try it: [cluster](docs/wiki/Cluster.md).

## Send a file to someone without an account

Upload it, choose how long the link works, send the link:

<img src="docs/assets/tour.gif" alt="Uploading a file in the console, making a link that works for 7 days, and opening it as a visitor" width="860">

## What it does

| | |
|---|---|
| **S3 API** | Multipart uploads, presigned URLs, conditional writes, checksums, versioning, object lock, lifecycle rules, tags, CORS. Tested with the AWS CLI, boto3, the AWS SDKs for JavaScript and Go, and rclone. [All operations](docs/wiki/S3-API.md) |
| **Files for people** | Links that open one private file without an account and end by themselves, files that the server deletes when their time is over. [Send a file to a customer](docs/wiki/Clients.md#send-a-file-to-a-customer) |
| **Survives failures** | Three copies, or erasure coding for large objects from four nodes. Raft for the metadata, automatic failover and repair, regular checks of all stored data. [How a cluster works](docs/wiki/Cluster.md) |
| **Consistent and durable** | A confirmed write is on stable storage and visible on every node, listings included. There is no switch to turn that off. [Details](docs/architecture/consistency-and-durability.md) |
| **Access control** | Users, groups, service accounts and JSON policies in the AWS format, a policy simulator, OpenID Connect, two-factor sign-in, an audit log. [Users and policies](docs/wiki/Users-and-policies.md) |
| **Encryption** | TLS 1.3 with a post-quantum key exchange, mutual TLS between nodes, AES-256 on disk, keys of the client (SSE-C), a KMS for the master key. [Security](docs/wiki/Security.md) |
| **Connections** | Signed web hooks when objects change, replication to a second site. [Notifications and replication](docs/wiki/Notifications-and-replication.md) |
| **Web console** | Files with previews, links to share them, users, policies, security findings, state of the cluster. Same program, same port. [Console](docs/wiki/Console.md) |
| **Operation** | Prometheus metrics, health checks, one configuration file. [Monitoring](docs/wiki/Monitoring.md) |

## Speed

One server with 4 CPUs and 4 GiB of memory, 32 parallel requests (8 for 16 MiB):

<!-- table:readme -->

|  | Requests/s | MiB/s | Mean ms | p99 ms |
|---|---:|---:|---:|---:|
| PUT 4 KiB | **16,862** | 65.9 | 2.4 | 6.7 |
| GET 4 KiB | **74,575** | 291 | 0.51 | 1.9 |
| PUT 64 KiB | **6,306** | 394 | 6.7 | 16 |
| GET 64 KiB | **65,306** | 4,082 | 0.59 | 1.8 |
| PUT 1 MiB | **1,168** | 1,168 | 34.8 | 83.7 |
| GET 1 MiB | **9,588** | 9,588 | 4.3 | 7.4 |
| PUT 16 MiB | **80.1** | 1,282 | 96.6 | 225 |
| GET 16 MiB | **768** | 12,282 | 9.7 | 16.6 |

<!-- end -->

Every write is flushed to disk before it is confirmed. Measured by us on a laptop:
[all results, clusters, up to 16,000 connections, and how to repeat them](docs/wiki/Performance.md).

## How it works

```mermaid
flowchart LR
  C["S3 clients, SDKs,<br>browsers"] -->|any node| A
  subgraph N1["Node 1"]
    A["S3 API and console"] --> P["Users, policies,<br>signatures"]
    P --> M["Metadata<br>Raft and a key-value store"]
    P --> D["Object data<br>checksums, encryption"]
  end
  M <-->|mutual TLS| N2["Node 2"]
  M <-->|mutual TLS| N3["Node 3"]
  D -->|copies or<br>erasure-coded parts| N2
  D --> N3
```

One server is a cluster of one: the same engine, the same formats. Objects up to 16 KiB
travel with the metadata, larger ones are written to several disks first and appear only
once the metadata is confirmed, so there are no half-written objects.

[Overview](docs/architecture/overview.md) ·
[data model](docs/architecture/data-model.md) ·
[storage format](docs/architecture/storage-format.md) ·
[recovery](docs/architecture/recovery.md) ·
[security](docs/architecture/security.md) ·
[why it is built this way](docs/adr/README.md)

## Client libraries

Store a file, keep it for 90 days, and mail a link that works for 30. The customer opens it
without an account:

```js
await storage.upload("statements", "2026/customer-1842.pdf", pdf, { expiresIn: 90 * DAY });
const link = await storage.createLink("statements", "2026/customer-1842.pdf", 30 * DAY);
```

The libraries also administer the storage. [All about them](docs/wiki/Clients.md). They exist for
[JavaScript](https://github.com/noglobeio/noglobe-js),
[Python](https://github.com/noglobeio/noglobe-python),
[Go](https://github.com/noglobeio/noglobe-go),
[Rust](https://github.com/noglobeio/noglobe-rust),
[Java](https://github.com/noglobeio/noglobe-java) (also for Kotlin),
[C#](https://github.com/noglobeio/noglobe-csharp),
[PHP](https://github.com/noglobeio/noglobe-php),
[Ruby](https://github.com/noglobeio/noglobe-ruby) and
[Swift](https://github.com/noglobeio/noglobe-swift). Every S3 tool and SDK works as well, and there
is a [management API](docs/wiki/Console-API.md) ([OpenAPI](docs/api/openapi.json)).

## Take part

[Report a problem or a wish](https://github.com/noglobeio/noglobe/issues/new/choose) ·
[contribute](CONTRIBUTING.md) ·
[report a security problem in private](SECURITY.md) ·
[roadmap](docs/implementation/roadmap.md)

## Licence

[AGPL-3.0](LICENSE): free to use, also in companies. Your applications are not affected, and
the client libraries are under Apache-2.0. Commercial licences are available for those who
want to build noglobe into a closed product: [licensing](LICENSING.md).
