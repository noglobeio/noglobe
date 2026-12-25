# Installation

## Requirements

- Linux on x86-64 or ARM64. macOS works for development, but do not rely on it
  for durability.
- A local filesystem with working `fsync`: ext4 or XFS. Do not use NFS, SMB or
  other network filesystems.
- One directory per physical disk. Two "disks" on the same device protect
  against nothing.
- 1 GiB of memory is enough for a small server; 4 GiB or more is sensible under
  load.
- Correct time on every machine (NTP). Requests with a clock that is more than
  15 minutes off are refused, as with AWS.

## Docker

```sh
docker build -t noglobe:dev .
docker volume create noglobe-data
docker volume create noglobe-config
```

The image runs as user 10001, never as root. The configuration is read from
`/etc/noglobe/noglobe.toml` and data belongs in `/data`. Prepare both once, as
in the [quick start](Quick-start.md):

```sh
docker run --rm -it --entrypoint bash -v noglobe-data:/data -v noglobe-config:/etc/noglobe noglobe:dev
# inside the container:
mkdir /data/disk1
noglobe disk format /data/disk1 --confirm /data/disk1
cat > /etc/noglobe/noglobe.toml <<'EOF'
[s3]
listen = "0.0.0.0:9000"
region = "us-east-1"
[[disk]]
path = "/data/disk1"
[security]
master_key_file = "/etc/noglobe/master.key"
[auth]
console_without_tls = true   # the port is published on localhost only, see below
EOF
noglobe admin bootstrap --config /etc/noglobe/noglobe.toml --generate-password
exit
```

```sh
docker run -d --name noglobe --init --stop-timeout 40 -p 127.0.0.1:9000:9000 \
  -v noglobe-data:/data -v noglobe-config:/etc/noglobe:ro noglobe:dev
```

To reach it from other machines, use TLS (see
[Configuration](Configuration.md#tls)) and publish the port normally.

A ready-made three-node cluster for evaluation is in
[`deploy/compose`](Cluster.md#try-it-with-docker-compose).

## systemd

```ini
# /etc/systemd/system/noglobed.service
[Unit]
Description=noglobe object storage
After=network-online.target
Wants=network-online.target
RequiresMountsFor=/srv/noglobe

[Service]
User=noglobe
ExecStart=/usr/local/bin/noglobed --config /etc/noglobe/noglobe.toml
Restart=on-failure
TimeoutStopSec=60
LimitNOFILE=1048576
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ReadWritePaths=/srv/noglobe

[Install]
WantedBy=multi-user.target
```

`RequiresMountsFor` matters: if a disk is not mounted, the server must not start
on the empty mount point. noglobe checks this too and refuses to start when a
configured disk has no noglobe superblock.

## Upgrades

Stop the server, replace both programs, start it again. On-disk formats carry
version numbers; a version that does not know a format refuses to open the disk
instead of guessing. In a cluster, upgrade one node at a time and wait until the
**Cluster** page shows every node online and nothing waiting for repair.
