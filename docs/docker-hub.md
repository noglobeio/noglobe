# noglobe: self-hosted S3-compatible object storage

[noglobe](https://noglobe.io) is open-source object storage written in Rust. It speaks the S3 API, runs as **one server or as a cluster**, and brings its web console in the same program and on the same port.

- **S3 API:** multipart uploads, versions, object lock, lifecycle rules, presigned URLs, files that expire, policies, encryption, notifications
- **Durable:** a write is confirmed when it is safely on disk; checksums on everything; copies and erasure coding
- **Cluster:** three to seven nodes, strictly consistent, every node answers every request
- **Web console:** buckets, files with preview, sharing links, users, groups, policies, access keys, cluster
- **Secure:** two-factor sign-in, single sign-on (OIDC), IAM policies, encryption at rest, never runs as root

**Look around first:** [demo.noglobe.io](https://demo.noglobe.io), sign in as `demo` with `look-around-here` (read-only, reset every hour)

**Quick links:** [Website](https://noglobe.io) · [Documentation](https://noglobe.io/docs/) · [Source code](https://github.com/noglobeio/noglobe) · [Releases](https://github.com/noglobeio/noglobe/releases) · [Issues](https://github.com/noglobeio/noglobe/issues) · [Client libraries](https://noglobe.io/docs/clients.html)

## Tags

| Tag | Meaning |
|---|---|
| `0.10.1` | This version; does not change. Use it in production |
| `latest` | The newest version |

Architectures: `linux/amd64`, `linux/arm64`. Base: distroless Debian 13, no shell and no package manager. [Dockerfile](https://github.com/noglobeio/noglobe/blob/main/packaging/Dockerfile)

## Try it

One command. It prints an address and a password, and deletes everything when you stop it:

```sh
docker run --rm -p 127.0.0.1:9000:9000 noglobe/noglobe:0.10.1 --try
```

## Quick start

To keep your data, set it up once. This prints the password of `root`, only this one time:

```sh
docker run --rm -v noglobe-config:/etc/noglobe -v noglobe-data:/data \
  --entrypoint noglobe noglobe/noglobe:0.10.1 \
  setup --disk /data/disk1 --listen 0.0.0.0:9000 --without-tls
```

Start it:

```sh
docker run -d --name noglobe --init --restart unless-stopped --stop-timeout 40 \
  -p 127.0.0.1:9000:9000 \
  -v noglobe-config:/etc/noglobe:ro -v noglobe-data:/data noglobe/noglobe:0.10.1
```

Open <http://localhost:9000> and sign in as `root`. The first sign-in sets up the second factor. Create an access key under **My access keys** and use any S3 client:

```sh
aws --endpoint-url http://localhost:9000 s3 mb s3://photos
aws --endpoint-url http://localhost:9000 s3 cp cat.jpg s3://photos/
```

## Docker Compose

All files are in [deploy/compose](https://github.com/noglobeio/noglobe/tree/main/deploy/compose). Each has a `setup` service that runs once and prints the password of `root`.

| File | For |
|---|---|
| [`single.yaml`](#one-server) | One server, one disk: development, small installations |
| [`disks.yaml`](#one-server-with-several-disks) | One server, several disks: survives a failed disk |
| [`https.yaml`](#one-server-with-https) | One server on the internet, automatic certificate |
| [`compose.yaml`](#a-cluster-on-one-machine-to-try-it) | Three nodes on one machine, to try a cluster |
| [`node.yaml`](#a-cluster-in-production) | One node of a cluster in production |

### One server

```yaml
# One server with one disk, reachable from this computer only.
#
#   docker compose -f single.yaml run --rm setup     # once; prints the password of root
#   docker compose -f single.yaml up -d              # http://localhost:9000
name: noglobe-single
services:
  noglobe:
    image: noglobe/noglobe:0.10.1
    init: true
    restart: unless-stopped
    stop_grace_period: 40s
    ports: ["127.0.0.1:9000:9000"]
    volumes: ["config:/etc/noglobe:ro", "data:/data"]
  setup:
    image: noglobe/noglobe:0.10.1
    profiles: ["setup"]
    entrypoint: ["noglobe", "setup", "--disk", "/data/disk1", "--listen", "0.0.0.0:9000", "--without-tls"]
    volumes: ["config:/etc/noglobe", "data:/data"]
volumes:
  config:
  data:
```

### One server with several disks

```yaml
# One server with several disks: every object is stored on two of them.
# Each path below is a disk of its own, mounted on the host, for example with XFS.
#
#   sudo mkdir -p /mnt/disk{1,2,3,4}/noglobe
#   sudo chown 10001:10001 /mnt/disk{1,2,3,4}/noglobe
#   docker compose -f disks.yaml run --rm setup      # once; prints the password of root
#   docker compose -f disks.yaml up -d               # http://localhost:9000
name: noglobe-disks
x-disks: &disks
  - config:/etc/noglobe
  - ${DISKS:-/mnt}/disk1/noglobe:/disks/1
  - ${DISKS:-/mnt}/disk2/noglobe:/disks/2
  - ${DISKS:-/mnt}/disk3/noglobe:/disks/3
  - ${DISKS:-/mnt}/disk4/noglobe:/disks/4
services:
  noglobe:
    image: noglobe/noglobe:0.10.1
    init: true
    restart: unless-stopped
    stop_grace_period: 40s
    ports: ["127.0.0.1:9000:9000"]
    volumes: *disks
  setup:
    image: noglobe/noglobe:0.10.1
    profiles: ["setup"]
    entrypoint: ["noglobe", "setup", "--disk", "/disks/1", "--disk", "/disks/2", "--disk", "/disks/3", "--disk", "/disks/4", "--listen", "0.0.0.0:9000", "--without-tls"]
    volumes: *disks
volumes:
  config:
```

[Which file system and which disks](https://noglobe.io/docs/disks-and-file-systems.html)

### One server with HTTPS

```yaml
# One server on the internet with HTTPS. Caddy gets and renews the certificate.
# The name must point to this machine; ports 80 and 443 must be open.
#
#   export DOMAIN=s3.example.com
#   docker compose -f https.yaml run --rm setup      # once; prints the password of root
#   docker compose -f https.yaml up -d               # https://s3.example.com
name: noglobe-https
services:
  noglobe:
    image: noglobe/noglobe:0.10.1
    init: true
    restart: unless-stopped
    stop_grace_period: 40s
    # No port is published: only the proxy reaches the server.
    volumes: ["config:/etc/noglobe:ro", "data:/data"]
  proxy:
    image: caddy:2-alpine
    restart: unless-stopped
    command: ["caddy", "reverse-proxy", "--from", "${DOMAIN:?set DOMAIN to the name of this server}", "--to", "noglobe:9000"]
    ports: ["80:80", "443:443", "443:443/udp"]
    volumes: ["certificates:/data"]
    depends_on:
      noglobe: { condition: service_healthy }
  setup:
    image: noglobe/noglobe:0.10.1
    profiles: ["setup"]
    entrypoint: ["noglobe", "setup", "--disk", "/data/disk1", "--listen", "0.0.0.0:9000", "--without-tls"]
    volumes: ["config:/etc/noglobe", "data:/data"]
volumes:
  config:
  data:
  certificates:
```

Use your own nginx or HAProxy, or separate names for the API and the console: [Behind a reverse proxy](https://noglobe.io/docs/configuration.html#behind-a-reverse-proxy)

### A cluster on one machine, to try it

```sh
mkdir noglobe && cd noglobe
curl -fsSLO https://raw.githubusercontent.com/noglobeio/noglobe/main/deploy/compose/compose.yaml
curl -fsSLO https://raw.githubusercontent.com/noglobeio/noglobe/main/deploy/compose/setup.sh
docker compose run --rm setup     # once; prints the password of root
docker compose up -d
```

Open <http://localhost:9101>, `9102` or `9103`. Stop a node with `docker compose stop node1` and keep working on another.

### A cluster in production

Three machines or more, one node on each, so that a machine may fail. Make the certificates, format the disks and write the configuration as the [cluster guide](https://noglobe.io/docs/cluster.html) describes, then start this on every machine:

```yaml
# One node of a cluster in production: the same file on each machine.
# First make the certificates, disks and /etc/noglobe/noglobe.toml of the node:
# https://noglobe.io/docs/cluster.html
#
#   docker compose -f node.yaml up -d
name: noglobe
services:
  noglobe:
    image: noglobe/noglobe:0.10.1
    init: true
    restart: unless-stopped
    stop_grace_period: 40s
    # The network of the machine: 9000 for clients, 9100 for the other nodes.
    network_mode: host
    volumes: ["/etc/noglobe:/etc/noglobe:ro", "/srv:/srv"]
    ulimits:
      nofile: 1048576
```

A [load balancer](https://noglobe.io/docs/cluster.html#a-load-balancer-in-front) gives clients one address.

## Ports, volumes, user

| | |
|---|---|
| `9000` | S3 API and web console (`/_noglobe/console/`) |
| `9100` | Between the nodes of a cluster, with certificates on both sides |
| `9001` | Health and metrics, inside the container only unless you change it |
| `/etc/noglobe` | Configuration and master key. **Back it up:** without the key, access keys and encrypted objects cannot be read |
| `/data` | Objects and metadata |
| User `10001` | Mounted directories must belong to it: `sudo chown 10001:10001 DIR` |

There is a health check in the image. Give the container 40 seconds to stop, as above, so that running requests finish.

## Update

Read the [changelog](https://github.com/noglobeio/noglobe/blob/main/CHANGELOG.md), change the tag, then:

```sh
docker compose pull && docker compose up -d
```

In a cluster, one node after the other: [Upgrades](https://noglobe.io/docs/installation.html)

## Documentation

- [Quick start](https://noglobe.io/docs/quick-start.html) · [Installation](https://noglobe.io/docs/installation.html) · [Configuration](https://noglobe.io/docs/configuration.html)
- [Cluster](https://noglobe.io/docs/cluster.html) · [Disks and file systems](https://noglobe.io/docs/disks-and-file-systems.html) · [Limits](https://noglobe.io/docs/limits.html)
- [Buckets and objects](https://noglobe.io/docs/buckets-and-objects.html) · [Users and policies](https://noglobe.io/docs/users-and-policies.html) · [Single sign-on](https://noglobe.io/docs/single-sign-on.html) · [Security](https://noglobe.io/docs/security.html)
- [S3 API](https://noglobe.io/docs/s3-api.html) · [Management API](https://noglobe.io/docs/console-api.html) · [Command line](https://noglobe.io/docs/command-line.html)
- [Monitoring](https://noglobe.io/docs/monitoring.html) · [Backup and recovery](https://noglobe.io/docs/backup-and-recovery.html) · [Performance](https://noglobe.io/docs/performance.html) · [Troubleshooting](https://noglobe.io/docs/troubleshooting.html)
- [Kubernetes manifest](https://github.com/noglobeio/noglobe/blob/main/deploy/kubernetes/noglobe.yaml)

Client libraries: [JavaScript and TypeScript](https://github.com/noglobeio/noglobe-js) · [Python](https://github.com/noglobeio/noglobe-python) · [Go](https://github.com/noglobeio/noglobe-go) · [Rust](https://github.com/noglobeio/noglobe-rust) · [Java](https://github.com/noglobeio/noglobe-java) · [C#](https://github.com/noglobeio/noglobe-csharp) · [PHP](https://github.com/noglobeio/noglobe-php) · [Ruby](https://github.com/noglobeio/noglobe-ruby) · [Swift](https://github.com/noglobeio/noglobe-swift)

## Licence

[AGPL-3.0](https://github.com/noglobeio/noglobe/blob/main/LICENSE), or a [commercial licence](https://github.com/noglobeio/noglobe/blob/main/LICENSING.md). Report a weakness in private: [security policy](https://github.com/noglobeio/noglobe/blob/main/SECURITY.md).
