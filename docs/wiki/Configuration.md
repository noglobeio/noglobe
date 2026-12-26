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
```

## `[s3]`

| Setting | Default | Meaning |
|---|---|---|
| `listen` | `127.0.0.1:9000` | Address of the S3 API and the console |
| `region` | `us-east-1` | Region name that clients sign with |
| `tls_cert_file`, `tls_key_file` | none | PEM certificate chain and private key. With both set, the port speaks HTTPS only |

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

## `[cluster]`

Only with `mode = "distributed"`. See [Cluster](Cluster.md).

| Setting | Meaning |
|---|---|
| `node` | Number of this node |
| `listen` | Address the other nodes connect to |
| `ca_file`, `cert_file`, `key_file` | Files made by `noglobe cluster certs` |
| `[[cluster.peer]]` with `id` and `address` | Every node, this one included; the same list on every node |

## Behind a reverse proxy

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

noglobe does not trust `X-Forwarded-For`. Behind a proxy, `aws:SourceIp` in
policies and the per-address sign-in limit see the proxy's address.
