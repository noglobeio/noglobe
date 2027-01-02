# Installation

Find your system, install, and run `noglobe setup` once. It takes a few minutes.

| System | Way |
|---|---|
| Debian 11, Ubuntu 20.04 and newer | [Linux package](#linux), `.deb` |
| RHEL, Rocky Linux, AlmaLinux 9 and newer, Fedora, Amazon Linux 2023 | [Linux package](#linux), `.rpm` |
| openSUSE Leap 16, SLES 15 SP3 and newer | [Linux package](#linux), `.rpm` |
| Arch Linux and others with glibc 2.31 or newer | [the archive](#by-hand) |
| Alpine and others without glibc | [Docker](#docker) |
| macOS 12 and newer, Apple silicon and Intel | [programs](#macos) or [Docker](#docker) |
| Windows 10 and 11 | [WSL 2 or Docker Desktop](#windows) |
| Any system with containers | [Docker](#docker), [Docker Compose](#docker-compose), [Podman](#podman-and-systemd) |
| Kubernetes | [one server](#kubernetes) |

Before a release, the packages are installed, set up, started, replaced and removed on
Debian 11 to 13, Ubuntu 20.04 to 24.04, Rocky Linux 9, AlmaLinux 10, Fedora, Amazon Linux 2023
and openSUSE Leap 16, and the archive on Arch Linux and macOS. Windows and SLES are not part
of that.

There are builds for x86-64 (Intel, AMD) and ARM64 (Graviton, Ampere, Apple silicon).

## One server or a cluster?

| | One server | Cluster |
|---|---|---|
| Machines | 1 | 3, 5 or up to 7 |
| When a disk fails | with two or more disks, objects have a copy on another one; the metadata is on the first disk only | works on |
| When a machine fails | stops until it is back | works on, for one of three or two of five |
| Usable space | all of it with one disk, half with more | one third; up to two thirds for large objects from four nodes |
| Set up with | `noglobe setup` | [Cluster](Cluster.md) |

Start with one server for tests, a backup target or an office. Take a cluster as soon as
an application cannot wait for a machine to be repaired. One server cannot be turned into
a cluster later: copy the objects over with `rclone sync`, for example.

## Requirements

- **System:** see the table above. For production, Linux.
- **Disk:** a local ext4 or XFS file system, no NFS or SMB. What to buy and how to set it
  up: [Disks and file systems](Disks-and-file-systems.md).
- **Memory:** 1 GiB is enough for a small server; 4 GiB or more is sensible under load.
- **Processor:** two cores for a small server, four or more under load.
- **Time:** correct on every machine (NTP). Requests with a clock that is more than 15
  minutes off are refused, as with AWS.

## Linux

**1. Install.** This picks the package for your system, compares its checksum and
installs it with `apt`, `dnf`, `yum` or `zypper`:

```sh
curl -fsSL https://noglobe.io/install.sh | sudo sh
```

You can [read the script](https://noglobe.io/install.sh) first, or download the package
yourself from `https://noglobe.io/download/0.10.1/`:

| | x86-64 | ARM64 |
|---|---|---|
| Debian, Ubuntu | `noglobe-0.10.1-linux-amd64.deb` | `noglobe-0.10.1-linux-arm64.deb` |
| RHEL, Fedora, SUSE | `noglobe-0.10.1-linux-amd64.rpm` | `noglobe-0.10.1-linux-arm64.rpm` |
| Others | `noglobe-0.10.1-linux-amd64.tar.gz` | `noglobe-0.10.1-linux-arm64.tar.gz` |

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

To use [disks of their own](Disks-and-file-systems.md), mount them, not below `/home`, which the service cannot see. Give
a directory on each to the server's user:

```sh
sudo mkdir /srv/disk1/noglobe /srv/disk2/noglobe
sudo chown noglobe: /srv/disk1/noglobe /srv/disk2/noglobe
sudo -u noglobe noglobe setup --disk /srv/disk1/noglobe --disk /srv/disk2/noglobe
```

**3. Start:**

```sh
sudo systemctl enable --now noglobed
systemctl status noglobed        # is it running?
journalctl -u noglobed -f        # its log
```

Open <http://localhost:9000> and sign in as `root`.

To complete commands with the Tab key, add `source <(noglobe completions bash)` to `~/.bashrc`, or with `zsh` instead of `bash` to the end of `~/.zshrc`, after `compinit`.
For fish, run `noglobe completions fish > ~/.config/fish/completions/noglobe.fish` once.

### Ports

| Port | |
|---|---|
| **9000** | S3 API and web console |
| 9001 | health and metrics, on this machine only |
| 9100 | between the nodes of a cluster |

More about them: [Ports and addresses](Configuration.md#ports-and-addresses).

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
  --entrypoint noglobe noglobe/noglobe:0.10.1 \
  setup --disk /data/disk1 --listen 0.0.0.0:9000 --without-tls
```

Then start it:

```sh
docker run -d --name noglobe --init --restart unless-stopped --stop-timeout 40 \
  -p 127.0.0.1:9000:9000 \
  -v noglobe-config:/etc/noglobe:ro -v noglobe-data:/data noglobe/noglobe:0.10.1
```

Open <http://localhost:9000>. The port is published on this computer only, which is why
no TLS is needed. To reach it from others, set it up with a certificate as
[above](#reach-it-from-other-machines) and publish the port normally.

The image runs as user 10001, never as root. If you mount directories instead of volumes,
give them to that user: `sudo chown 10001:10001 DIR`.

### Verify the image

Every published image is signed with [cosign](https://github.com/sigstore/cosign), keyless,
and the signature is recorded in a public transparency log. Check that an image really came
from this project's release workflow before you run it:

```sh
cosign verify noglobe/noglobe:0.10.1 \
  --certificate-oidc-issuer=https://token.actions.githubusercontent.com \
  --certificate-identity-regexp='^https://github.com/noglobeio/noglobe/\.github/workflows/release\.yml@'
```

The image also carries a signed SBOM (software bill of materials) and build provenance. See
them with `cosign verify-attestation --type spdxjson ...` and
`docker buildx imagetools inspect noglobe/noglobe:0.10.1`. The same SBOM is attached to each
[GitHub release](https://github.com/noglobeio/noglobe/releases) as a file.

## Docker Compose

```yaml
# compose.yaml
services:
  noglobe:
    image: noglobe/noglobe:0.10.1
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

More files, ready to use, are in [deploy/compose](https://github.com/noglobeio/noglobe/tree/main/deploy/compose):

| File | For |
|---|---|
| `single.yaml` | One server, one disk, as above |
| `disks.yaml` | One server with several disks: survives a failed disk |
| `https.yaml` | One server on the internet; Caddy gets the certificate |
| `traefik.yaml` | The same with Traefik |
| `compose.yaml` | Three nodes on one computer, to [try a cluster](Cluster.md#try-it-with-docker-compose) |
| `node.yaml` | One node of a [cluster in production](Cluster.md#docker-on-several-machines) |

## Podman and systemd

On Fedora, RHEL and others with Podman 4.4 or newer, systemd runs the container from a
[`.container` file](https://github.com/noglobeio/noglobe/blob/main/deploy/podman/noglobe.container)
(Quadlet). Make two directories for the user of the image, and set the server up once, which
prints the password of `root`:

```sh
sudo install -d -o 10001 -g 10001 -m 0700 /etc/noglobe-container /srv/noglobe
sudo podman run --rm -v /etc/noglobe-container:/etc/noglobe:Z -v /srv/noglobe:/data:Z \
  --entrypoint noglobe docker.io/noglobe/noglobe:0.10.1 \
  setup --disk /data/disk1 --listen 0.0.0.0:9000 --without-tls
```

`:Z` gives the directories a label of SELinux that only this container may use. Then start it:

```sh
sudo curl -fsSo /etc/containers/systemd/noglobe.container \
  https://raw.githubusercontent.com/noglobeio/noglobe/main/deploy/podman/noglobe.container
sudo systemctl daemon-reload
sudo systemctl start noglobe
```

Open <http://localhost:9000>. The file system of the container is read-only, it has no
capabilities, and it starts again after a failure and after a reboot. For a new version,
change the number in the file, then `sudo systemctl daemon-reload` and
`sudo systemctl restart noglobe`.

## By hand

The archive has both programs and the service:

```sh
tar -xzf noglobe-0.10.1-linux-amd64.tar.gz
sudo install -m 0755 noglobed noglobe /usr/bin/
sudo install -m 0644 noglobed.service /etc/systemd/system/
sudo useradd --system --home-dir /var/lib/noglobe --shell /usr/sbin/nologin noglobe
sudo install -d -o noglobe -g noglobe -m 0750 /etc/noglobe /var/lib/noglobe
sudo systemctl daemon-reload
```

The package `ca-certificates` has to be installed for identity providers, web hooks,
replication and a KMS. The packages and the image bring it along.

Go on with step 2 [above](#linux).

## macOS

For development and tests. The same script puts `noglobe` and `noglobed` into `/usr/local/bin`:

```sh
curl -fsSL https://noglobe.io/install.sh | sudo sh
noglobe setup --config ~/noglobe/noglobe.toml --disk ~/noglobe/disk1     # prints the password
noglobed --config ~/noglobe/noglobe.toml                                 # Ctrl+C stops it
```

Open <http://localhost:9000>. For data that matters use Linux: power failures are tested
there only.

## Windows

There is no program for Windows itself, but two good ways to run the one for Linux:

- **WSL 2.** Run `wsl --install -d Ubuntu` in a terminal as administrator, open Ubuntu, and
  follow the steps for [Linux](#linux). Keep the data inside of Ubuntu, as in the example, not
  below `/mnt/c`.
- **Docker Desktop.** In PowerShell, each command on one line:

```powershell
docker run --rm -v noglobe-config:/etc/noglobe -v noglobe-data:/data --entrypoint noglobe noglobe/noglobe:0.10.1 setup --disk /data/disk1 --listen 0.0.0.0:9000 --without-tls
docker run -d --name noglobe --init --restart unless-stopped --stop-timeout 40 -p 127.0.0.1:9000:9000 -v noglobe-config:/etc/noglobe:ro -v noglobe-data:/data noglobe/noglobe:0.10.1
```

Open <http://localhost:9000> in Windows, either way.

## Kubernetes

One server with a volume of its own, without root rights:

```sh
kubectl create namespace noglobe
kubectl -n noglobe create secret generic noglobe-root --from-literal=password='AT-LEAST-12-CHARACTERS'
kubectl -n noglobe apply -f https://raw.githubusercontent.com/noglobeio/noglobe/main/deploy/kubernetes/noglobe.yaml
kubectl -n noglobe rollout status statefulset/noglobe
kubectl -n noglobe port-forward service/noglobe 9000
```

Or with **Helm** (the chart is in [`deploy/helm/noglobe`](https://github.com/noglobeio/noglobe/tree/main/deploy/helm/noglobe)); make the same `noglobe-root` secret first, then:

```sh
helm install noglobe ./deploy/helm/noglobe -n noglobe
```

Set volume sizes and the storage class with `--set persistence.data.size=200Gi`,
`--set persistence.data.storageClass=fast`, and so on; see the chart's values.

Open <http://localhost:9000>. In the cluster the address is
`http://noglobe.noglobe.svc:9000`. For access from outside, put an ingress or gateway with
TLS in front that does not limit the size of requests; the Helm chart makes an Ingress with
[`ingress.enabled`](https://github.com/noglobeio/noglobe/tree/main/deploy/helm/noglobe#ingress).
The volume must be a local or block
volume, not NFS. When its pod moves to another machine, Kubernetes starts it again there,
which interrupts the service for that time. Do not raise `replicas`: each pod would be a
server of its own. A noglobe cluster on Kubernetes is [not supported yet](Limits.md).

## From source

Rust 1.89 or newer, Node.js 24 or newer, a C++ compiler and CMake:

```sh
npm --prefix crates/noglobe-console/web ci
npm --prefix crates/noglobe-console/web run build
cargo build --release      # target/release/noglobed and noglobe
```

`docker build -t noglobe:dev .` makes an image without any of them. macOS works for
development.

## Upgrades

Read what is new first, and have a [backup](Backup-and-recovery.md).

- **Package:** run the install command again. A running server is restarted.
- **Docker:** `docker pull`, remove the container and start it again with the new
  version. The data is in the volumes.
- **Kubernetes:** change the version of both images in the file and apply it again.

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
