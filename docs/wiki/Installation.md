# Installation

| | Good for |
|---|---|
| [Linux package](#linux) | servers; includes the systemd service |
| [Docker](#docker) | containers, trying it out, macOS and Windows |
| [Docker Compose](#docker-compose) | the same, in a file |
| [By hand](#by-hand) | systems without deb or rpm packages |
| [From source](#from-source) | development |

For several machines, install it on each of them and go on with [Cluster](Cluster.md).

## Requirements

- Linux on x86-64 or ARM64 with glibc 2.31 or newer: Debian 11, Ubuntu 20.04, RHEL 9,
  Rocky Linux 9, Amazon Linux 2023, openSUSE Leap 15.3, Fedora, and everything newer.
- A local filesystem with working `fsync`: ext4 or XFS. Do not use NFS, SMB or
  other network filesystems.
- One directory per physical disk. Two "disks" on the same device protect
  against nothing.
- 1 GiB of memory is enough for a small server; 4 GiB or more is sensible under
  load.
- Correct time on every machine (NTP). Requests with a clock that is more than
  15 minutes off are refused, as with AWS.

## Linux

**1. Install.** This picks the package for your system, compares its checksum and
installs it with `apt`, `dnf`, `yum` or `zypper`:

```sh
curl -fsSL https://noglobe.io/install.sh | sudo sh
```

You can [read the script](https://noglobe.io/install.sh) first, or download the package
yourself from `https://noglobe.io/download/0.4.0/`:

| | x86-64 | ARM64 |
|---|---|---|
| Debian, Ubuntu | `noglobe-0.4.0-linux-amd64.deb` | `noglobe-0.4.0-linux-arm64.deb` |
| RHEL, Fedora, SUSE | `noglobe-0.4.0-linux-amd64.rpm` | `noglobe-0.4.0-linux-arm64.rpm` |
| Others | `noglobe-0.4.0-linux-amd64.tar.gz` | `noglobe-0.4.0-linux-arm64.tar.gz` |

`SHA256SUMS` in the same place has the checksums. Install with
`sudo apt install ./FILE.deb` or `sudo dnf install ./FILE.rpm`.

The package creates the user `noglobe` and the directories `/etc/noglobe` and
`/var/lib/noglobe`. It formats no disk and starts nothing.

**2. Set it up, once:**

```sh
sudo -u noglobe noglobe setup --disk /var/lib/noglobe/disk1
```

This writes `/etc/noglobe/noglobe.toml`, prepares the directory, and prints the
password of the user `root`, **once**. It also creates `/etc/noglobe/master.key`:
[keep a copy](Backup-and-recovery.md) somewhere else.

To use disks of their own, mount them, not below `/home`, which the service cannot see. Give
them to the server's user and name each:

```sh
sudo chown noglobe: /srv/disk1 /srv/disk2
sudo -u noglobe noglobe setup --disk /srv/disk1 --disk /srv/disk2
```

**3. Start:**

```sh
sudo systemctl enable --now noglobed
systemctl status noglobed        # is it running?
journalctl -u noglobed -f        # its log
```

Open <http://localhost:9000> and sign in as `root`.

### Reach it from other machines

Without a certificate noglobe listens on localhost only. With one, for example from
Let's Encrypt, put the files where the server can read them and run the setup like this:

```sh
sudo install -o noglobe -g noglobe -m 0400 fullchain.pem privkey.pem /etc/noglobe/
sudo -u noglobe noglobe setup --disk /srv/disk1 --listen 0.0.0.0:443 \
  --tls-cert /etc/noglobe/fullchain.pem --tls-key /etc/noglobe/privkey.pem
```

If a proxy in front ends TLS, use `--listen 0.0.0.0:9000 --without-tls` and let only the
proxy reach that port. On a server that is set up already, change the same settings in
[`noglobe.toml`](Configuration.md#tls) and restart it. Remember the firewall.

## Docker

The image [`noglobe/noglobe`](https://hub.docker.com/r/noglobe/noglobe) exists for x86-64
and ARM64. Set it up once, which prints the password of `root`:

```sh
docker run --rm -v noglobe-config:/etc/noglobe -v noglobe-data:/data \
  --entrypoint noglobe noglobe/noglobe:0.4.0 \
  setup --disk /data/disk1 --listen 0.0.0.0:9000 --without-tls
```

Then start it:

```sh
docker run -d --name noglobe --init --restart unless-stopped --stop-timeout 40 \
  -p 127.0.0.1:9000:9000 \
  -v noglobe-config:/etc/noglobe:ro -v noglobe-data:/data noglobe/noglobe:0.4.0
```

Open <http://localhost:9000>. The port is published on this computer only, which is why
no TLS is needed. To reach it from others, set it up with a certificate as
[above](#reach-it-from-other-machines) and publish the port normally.

The image runs as user 10001, never as root. If you mount directories instead of volumes,
give them to that user: `sudo chown 10001:10001 DIR`.

## Docker Compose

```yaml
# compose.yaml
services:
  noglobe:
    image: noglobe/noglobe:0.4.0
    init: true
    restart: unless-stopped
    stop_grace_period: 40s
    ports: ["127.0.0.1:9000:9000"]
    volumes: ["config:/etc/noglobe", "data:/data"]
volumes:
  config:
  data:
```

```sh
docker compose run --rm --entrypoint noglobe noglobe \
  setup --disk /data/disk1 --listen 0.0.0.0:9000 --without-tls
docker compose up -d
```

Three nodes on one computer, to try a cluster: [Cluster](Cluster.md#try-it-with-docker-compose).

## By hand

The archive has both programs and the service:

```sh
tar -xzf noglobe-0.4.0-linux-amd64.tar.gz
sudo install -m 0755 noglobed noglobe /usr/bin/
sudo install -m 0644 noglobed.service /etc/systemd/system/
sudo useradd --system --home-dir /var/lib/noglobe --shell /usr/sbin/nologin noglobe
sudo install -d -o noglobe -g noglobe -m 0750 /etc/noglobe /var/lib/noglobe
sudo systemctl daemon-reload
```

The package `ca-certificates` has to be installed for identity providers, web hooks,
replication and a KMS. The packages and the image bring it along.

Go on with step 2 [above](#linux).

## From source

Rust 1.89 or newer, Node.js 24 or newer, a C++ compiler and CMake:

```sh
npm --prefix crates/noglobe-console/web ci
npm --prefix crates/noglobe-console/web run build
cargo build --release      # target/release/noglobed and noglobe
```

`docker build -t noglobe:dev .` makes an image without any of them. macOS works for
development, but do not rely on it for durability.

## Upgrades

Read what is new first, and have a [backup](Backup-and-recovery.md).

- **Package:** run the install command again. A running server is restarted.
- **Docker:** `docker pull`, remove the container and start it again with the new
  version. The data is in the volumes.

On-disk formats carry version numbers. A version that does not know a format refuses to
open the disk instead of guessing, so **there is no way back** to a version before 0.4
once 0.4 has opened the data.

In a cluster, upgrade one node at a time and wait until the **Cluster** page shows every
node online and nothing waiting for repair.

## Uninstall

```sh
sudo apt remove noglobe      # or: sudo dnf remove noglobe
```

This stops the server and removes the programs. Configuration, master key and all
objects stay. To delete them too, **for good**:

```sh
sudo rm -r /etc/noglobe /var/lib/noglobe     # and the directories on your own disks
sudo userdel noglobe
```
