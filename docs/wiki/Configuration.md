# Configuration

One TOML file, given with `--config` or the variable `NOGLOBE_CONFIG`. Unknown
settings are errors, so a spelling mistake never goes unnoticed. Changes need a
restart, except for replaced TLS certificates.

```toml
mode = "standalone"              # or "distributed", with a [cluster] section

[s3]
listen = "127.0.0.1:9000"        # S3 API and web console
region = "us-east-1"             # clients must sign with the same region
tls_cert_file = "/etc/noglobe/tls.crt"
tls_key_file  = "/etc/noglobe/tls.key"

[admin]
listen = "127.0.0.1:9001"        # health and metrics, without sign-in: keep it private

[[disk]]                         # one section per disk
path = "/srv/noglobe/disk1"

[[disk]]
path = "/srv/noglobe/disk2"

[security]
master_key_file = "/etc/noglobe/master.key"

[auth]
public_url = "https://storage.example.com"

[log]
format = "text"                  # or "json"
access = false                   # true: one line for every S3 request
```

## Ports and addresses

| Port | What | Who needs it | Setting |
|---|---|---|---|
| **9000** | **S3 API**, at `http://HOST:9000`: the endpoint for tools and applications | clients | `[s3] listen` |
| 9000 | Web console, at `/_noglobe/console/`; browsers get there from `/` | people | the same |
| 9000 | Management API, at `/_noglobe/v1/` | your scripts for users and settings | the same |
| 9001 | Health and [metrics](Monitoring.md), without sign-in | your monitoring only | `[admin] listen` |
| 9100 | Traffic between the nodes of a [cluster](Cluster.md#network-and-firewall), with certificates of its own | the other nodes only | `[cluster] listen` |

The S3 API and the console share one port, so a firewall needs one rule and a proxy one
address. All ports can be changed. For the usual HTTPS port, put a [proxy](#behind-a-reverse-proxy)
in front, or publish it with Docker (`-p 443:9000`). With `listen = "0.0.0.0:9000"` the server can be
reached from other machines; the default is this machine only.

To keep the console away from the internet while the S3 API stays public, let the proxy
refuse `/_noglobe/`. No S3 request uses that path.

## `[s3]`

| Setting | Default | Meaning |
|---|---|---|
| `listen` | `127.0.0.1:9000` | Address of the S3 API and the console |
| `region` | `us-east-1` | Region name that clients sign with |
| `tls_cert_file`, `tls_key_file` | none | PEM certificate chain and private key. With both set, the port speaks HTTPS only |
| `public_url` | none | Address in links to objects, for example `https://s3.example.com`. Without it, the one the console was opened at |
| `domains` | none | Host names under which every bucket has [a host of its own](#a-host-for-each-bucket), for example `["s3.example.com"]` |
| `sharing` | `true` | May objects be [made public or shared with links](Buckets-and-objects.md#sharing)? `false` also closes what is open already |

### A host for each bucket

```toml
[s3]
domains = ["s3.example.com"]
```

`https://photos.s3.example.com/cat.jpg` is then `cat.jpg` in the bucket `photos`. Applications that
cannot be switched to path style need this. `https://s3.example.com/photos/cat.jpg` works as before.

- **DNS:** a record for `s3.example.com` and one for `*.s3.example.com`, both to the server.
- **Certificate:** for both names. Let's Encrypt gives one for `*.` only with the DNS challenge. It
  covers one level, so a bucket with a dot in its name works in the path only.
- **Proxy:** it has to take both names (nginx: `server_name s3.example.com *.s3.example.com;`) and
  pass the `Host` header on unchanged.

The console is not reachable on the hosts of buckets. Name a domain that is used for nothing else:
every name below it is a bucket.

## TLS

Set both files. A renewed certificate is picked up without a restart, so tools
like certbot only have to replace the files. TLS 1.2 and 1.3 are accepted, with
hybrid post-quantum key exchange (X25519MLKEM768) where the client supports it.

On a network address the console refuses sign-in without TLS, because the
password would travel in the clear. If a TLS proxy stands in front of noglobe,
say so with `console_without_tls = true`. The S3 API itself still works without
TLS, and the server logs a warning.

## `[[disk]]`

`path` must be a directory formatted with `noglobe disk format`. How copies are
placed:

- one disk: one copy of each object
- two or more disks in one server: two copies, on different disks
- a cluster: see [Cluster](Cluster.md)

In a standalone server the metadata database lives on the **first** disk only.
See [Backup and recovery](Backup-and-recovery.md).

## `[security.kms]`

Optional: a key management service that keeps the master key, the transit engine of
HashiCorp Vault or OpenBao. The master key file is then useless without the service.
The nodes ask it when they start; it may be away while they run.

```toml
[security.kms]
url = "https://vault.example.com:8200"
key = "noglobe"
token_file = "/etc/noglobe/vault-token"
```

| Setting | Default | Meaning |
|---|---|---|
| `url` | | Address of the service, `https://` |
| `key` | | Name of the key in the transit engine |
| `token_file` | | File with a token that may `encrypt` and `decrypt` with this key; only readable for the server's account |
| `mount` | `transit` | Where the engine is mounted |
| `ca_file` | | Certificates to trust besides the usual ones, PEM |

With this section, `admin bootstrap` creates a wrapped key. For an existing key: back
it up, add the section, run `noglobe admin master-key wrap` and restart.

## `[storage]`

| Setting | Default | Meaning |
|---|---|---|
| `keep_deleted_hours` | 24 | Hours until the space of deleted and overwritten objects is freed, 1 to 24. Running downloads of a deleted object can finish in this time. Use the same value on every node |
| `keep_free_gib` | 2 % of the disk, 1 to 5 | GiB that stay free on each disk, so that deleting always works. See [When a disk is full](Disks-and-file-systems.md#when-a-disk-is-full) |
| `scrub_days` | 30 | Read all data on this node's disks again after this many days and replace damaged copies from good ones; 0 switches it off |
| `scrub_mib_per_second` | 32 | How fast each disk is read for that. 32 MiB/s are about 2.6 TiB a day |
| `erasure_coding` | `true` | Store objects over 1 MiB as shards when four or more nodes are online; `false` always writes copies |
| `encrypt` | `false` | Encrypt all new objects on disk. Use the same value on every node, and back up the master key: without it they are lost |

## `[auth]`

| Setting | Default | Meaning |
|---|---|---|
| `idle_timeout_secs` | 1800 | Sign-out after this time without activity |
| `session_lifetime_secs` | 43200 | Longest session |
| `lockout_threshold` | 10 | Failed attempts that lock an account |
| `lockout_window_secs` | 900 | Time in which they are counted |
| `lockout_duration_secs` | 900 | How long the lock lasts |
| `ip_threshold` | 20 | Failed attempts from one address before it is slowed down |
| `max_concurrent_password_checks` | 4 | Each check uses 64 MiB of memory |
| `public_url` | none | Address people open the console at; needed for single sign-on behind a proxy |
| `console_without_tls` | `false` | Allow the console on a network address without TLS here. Only when something else protects the connection |

## `[log]`

| Setting | Default | Meaning |
|---|---|---|
| `format` | `text` | `text`, or `json` for one JSON object per line |
| `access` | `false` | Write [one line for every S3 request](Monitoring.md#access-log) |

## `[cluster]`

Only with `mode = "distributed"`. See [Cluster](Cluster.md).

| Setting | Meaning |
|---|---|
| `node` | Number of this node |
| `listen` | Address the other nodes connect to |
| `ca_file`, `cert_file`, `key_file` | Files made by `noglobe cluster certs` |
| `[[cluster.peer]]` with `id` and `address` | Every node, this one included; the same list on every node |
| `heartbeat_ms` | How often the leader signals the others (default 100) |
| `election_timeout_min_ms`, `election_timeout_max_ms` | A follower that hears nothing for a time chosen at random in this window calls an election (default 200 and 400) |

The defaults suit a local network. Raise the three timings together where the network is slow or
the machines are busy or shared — for example a cloud VM whose virtual CPUs are paused for tens of
milliseconds, which otherwise causes needless leader changes. Longer timings mean slower failover.
Try `election_timeout_min_ms = 1000`, `election_timeout_max_ms = 2000`, `heartbeat_ms = 300`. The
election window must stay longer than the heartbeat, and use the same values on every node.

## Behind a reverse proxy

The proxy must pass on the `Host` header, the path and all headers unchanged, because clients sign
them. nginx and Caddy drop headers with `_` or `.` in their name; metadata such as
`x-amz-meta-my_name` then ends in `SignatureDoesNotMatch`. Use `-` in names of metadata, or in
nginx `underscores_in_headers on;`.

So the login throttle and the audit log see the real client address rather than the proxy's, set
`s3.trusted_proxies` to the proxy's own address(es) and have the proxy send `X-Forwarded-For` (or
`X-Real-IP`):

```toml
[s3]
trusted_proxies = ["127.0.0.1/32"]   # or the proxy's address on a container network
```

Only connections from these ranges are believed; a direct client cannot forge its address. Left
empty (the default), the forwarded headers are ignored and the socket address is used.

Pass the original `Host` header and do not change paths or decode them: S3
signatures cover both. Do not limit body sizes, and turn off request buffering.
For nginx:

```nginx
server {
    listen 443 ssl;
    server_name storage.example.com;
    client_max_body_size 0;
    location / {
        proxy_pass http://127.0.0.1:9000;
        proxy_http_version 1.1;
        proxy_set_header Host $http_host;
        proxy_set_header Connection "";
        proxy_request_buffering off;
        proxy_buffering off;
    }
}
```

### Traefik

A complete example, which also gets the certificate, is
[`deploy/compose/traefik.yaml`](https://github.com/noglobeio/noglobe/blob/main/deploy/compose/traefik.yaml).
Traefik passes on the `Host` header, does not limit the size of a request and does not buffer
unless the `buffering` middleware is added. Two of its defaults have to be changed for the entry
point:

```yaml
# traefik.yaml, the static configuration
entryPoints:
  https:
    address: ":443"
    transport:
      respondingTimeouts:
        readTimeout: 0        # the default ends every upload that takes more than a minute
    http:
      sanitizePath: false     # names of objects may contain // or /../, and the path is signed
```

```yaml
# a file of the file provider
http:
  routers:
    noglobe:
      rule: Host(`storage.example.com`)
      entryPoints: [https]
      service: noglobe
      tls: {}
  services:
    noglobe:
      loadBalancer:
        servers: [{ url: "http://127.0.0.1:9000" }]
```

`sanitizePath` is for all routers of the entry point. If others rely on rules for paths, give
noglobe an entry point of its own.

### The API and the console under different names

Everything of the console, its pages and its API, is below `/_noglobe/`, and no S3 request
uses that path. So one port is enough for two names, each with rules of its own. Here
applications use `s3.example.com`, and the console is open to the office network only:

```nginx
# /etc/nginx/conf.d/noglobe.conf
proxy_http_version 1.1;
proxy_set_header Host $http_host;
proxy_set_header Connection "";
proxy_request_buffering off;
proxy_buffering off;
proxy_read_timeout 300s;
client_max_body_size 0;
ssl_certificate     /etc/nginx/tls/example.com.crt;
ssl_certificate_key /etc/nginx/tls/example.com.key;

server {                                   # the S3 API
    listen 443 ssl;
    server_name s3.example.com;
    location /_noglobe/ { return 404; }
    location / { proxy_pass http://127.0.0.1:9000; }
}

server {                                   # the web console and its API
    listen 443 ssl;
    server_name console.example.com;
    allow 192.0.2.0/24;                    # who may open it
    deny all;
    location = / { return 302 /_noglobe/console/; }
    location /_noglobe/ { proxy_pass http://127.0.0.1:9000; }
    location / { return 404; }
}
```

In `noglobe.toml`, set `public_url = "https://console.example.com"` under `[auth]` for single
sign-on, and `public_url = "https://s3.example.com"` under `[s3]` for links to files. For several nodes, name them in an `upstream` block and use that in `proxy_pass`.

Without `trusted_proxies`, `aws:SourceIp` in policies and the per-address sign-in limit see
the proxy's address.
