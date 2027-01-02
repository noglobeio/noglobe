# Cluster

A cluster keeps working when a machine fails. Use three nodes, or five to
survive two failures; up to seven are supported.

## How it works

- **Metadata** (buckets, object records, users, policies) and objects up to
  16 KiB are copied to **every** node through the Raft protocol. A change counts
  once a majority has stored it durably.
- **Larger objects** are cut into chunks. Each chunk is stored on **three
  different nodes**; a write is confirmed when at least two of them have it
  safely on disk. With five nodes, each object lives on three of the five.
- **Objects over 1 MiB** are erasure-coded as soon as there are four nodes: cut
  into data and parity shards on different nodes, of which any two may be lost. That
  takes less space than copies. With fewer than four nodes online, new objects are
  written as copies.
- **Every node answers every request.** Clients can use any address, or a load
  balancer in front. A finished write is visible on all nodes immediately.
- If a node fails, the others stop waiting for it within half a second or so. If it
  was the leader, they elect a new one, which takes about a second altogether.
  Requests wait during that time; those that ran on the failed node itself are
  repeated by S3 clients.
- When a node returns, it catches up and receives the copies it missed.

| Nodes | May fail | Usable space |
|---|---|---|
| 1 | 0 | all of it (half with two or more disks) |
| 3 | 1 | one third |
| 4 | 1 | half for objects over 1 MiB, one third for smaller ones |
| 5 | 2 | half, one third |
| 6, 7 | 2, 3 for metadata; 2 for objects | two thirds, one third |

## Set it up

You need three machines that can reach each other on one extra port (9100
here), and [noglobe installed](Installation.md) on each. Do not run `noglobe setup`; it
is for single servers. With the Linux package, run the commands below as the server's
user, for example `sudo -u noglobe noglobe disk format ...`, and give it the files:
`sudo chown noglobe: /srv/noglobe/disk1`.

**1. Certificates.** The nodes identify each other with certificates of their
own small authority. On any machine:

```sh
noglobe cluster certs ./certs --nodes 1,2,3
```

Give each node `ca.crt` and its own `node-N.crt` and `node-N.key`. Keep
`ca.key` offline; you need it only to add nodes later.

**2. Disks.** Format the first disk, then use its cluster ID for all others:

```sh
# node 1: prints cluster_id: 6f1c...
noglobe disk format /srv/noglobe/disk1 --confirm /srv/noglobe/disk1
# nodes 2 and 3
noglobe disk format /srv/noglobe/disk1 --confirm /srv/noglobe/disk1 --cluster-id 6f1c...
```

**3. Configuration.** The same on each node except for `node` and the
certificate files:

```toml
mode = "distributed"

[s3]
listen = "0.0.0.0:9000"
region = "us-east-1"
tls_cert_file = "/etc/noglobe/tls.crt"
tls_key_file  = "/etc/noglobe/tls.key"

[[disk]]
path = "/srv/noglobe/disk1"

[security]
master_key_file = "/etc/noglobe/master.key"

[cluster]
node = 1
listen = "0.0.0.0:9100"
ca_file   = "/etc/noglobe/ca.crt"
cert_file = "/etc/noglobe/node-1.crt"
key_file  = "/etc/noglobe/node-1.key"

[[cluster.peer]]
id = 1
address = "storage1.example.com:9100"
[[cluster.peer]]
id = 2
address = "storage2.example.com:9100"
[[cluster.peer]]
id = 3
address = "storage3.example.com:9100"
```

**4. Bootstrap on node 1 only**, then copy the master key it created to the
same path on the other nodes:

```sh
noglobe admin bootstrap --config /etc/noglobe/noglobe.toml --generate-password
```

**5. Start all nodes**, with the package by `sudo systemctl enable --now noglobed`. Nodes 2 and 3 join by themselves. The **Cluster** page
of the console shows when all three are online.

> Never bootstrap a second node. That would create a second, separate cluster.

## Network and firewall

| Port | Who has to reach it |
|---|---|
| 9000, or what `[s3] listen` says | clients and browsers |
| 9100, or what `[cluster] listen` says | only the other nodes. It accepts nobody without a certificate of the cluster |
| 9001, `[admin] listen` | only this machine and your monitoring |

The nodes should be in one place: a write waits for a majority, so the time between nodes
is added to every write. For a second place, use
[replication](Notifications-and-replication.md).

## A load balancer in front

Every node answers every request, so clients may use any address. A load balancer gives
them one address and leaves out a node that is down. For HAProxy, passing TLS through to
the nodes:

```haproxy
defaults
    mode tcp
    timeout connect 3s
    timeout client 5m
    timeout server 5m

frontend s3
    bind :443
    default_backend noglobe

backend noglobe
    balance leastconn
    # The same browser stays on the same node, for single sign-on.
    stick-table type ip size 100k expire 30m
    stick on src
    option httpchk GET /_noglobe/health/ready
    default-server check check-ssl verify none inter 2s fall 2 rise 2
    server node1 storage1.example.com:9000
    server node2 storage2.example.com:9000
    server node3 storage3.example.com:9000
```

`stick on src` sends everything from one address to one node. If most requests come from a
few busy applications, leave those two lines out and give the console an address of its own.

## Docker on several machines

The same steps, with the image instead of the package. On each machine keep the
configuration in `/etc/noglobe` and the disk in `/srv/disk1`, owned by the user of the
image (`sudo chown -R 10001:10001 /etc/noglobe /srv/disk1`), and define a shortcut for the
commands above:

```sh
noglobe() { docker run --rm -v /etc/noglobe:/etc/noglobe -v /srv:/srv --entrypoint noglobe noglobe/noglobe:0.10.1 "$@"; }
```

Then start each node with the network of its machine:

```sh
docker run -d --name noglobe --init --restart unless-stopped --stop-timeout 40 \
  --network host -v /etc/noglobe:/etc/noglobe:ro -v /srv:/srv noglobe/noglobe:0.10.1
```

## Try it with Docker Compose

Three nodes on one computer, for evaluation:

```sh
git clone https://github.com/noglobeio/noglobe && cd noglobe/deploy/compose
docker compose run --rm setup     # prints the root password once
docker compose up -d
```

The nodes are at <http://localhost:9101>, 9102 and 9103. Stop one with
`docker compose stop node1` and keep working on another.

## Add a node

Create its certificate with the `ca.key` you kept (`noglobe cluster certs
./certs --nodes 4`), format its disks with the cluster ID, add it to the peer
list of **every** node and restart them one at a time. New objects use the new node
at once. To move existing ones as well, press **Start** next to **Spread data evenly**
on the **Cluster** page. The same goes for a disk added to a node.

Moving runs in the background and only while all nodes answer. A new copy is on
stable storage before the old one is given up, so nothing is less safe meanwhile. The
space on the old disks becomes free a day later.

## Check stored data

Each node reads all of its disks again within 30 days
([`scrub_days`](Configuration.md#storage)) and replaces damaged or missing copies
from good ones. The **Cluster** page shows the last result for each disk, and
**Check now** starts one at once. If an object has no good copy left, it is named
there; restore it from a backup.

## Replace a failed node

First ask whether the machine will come back with its disks. If yes, do
nothing: it catches up by itself.

If it is gone for good, on the **Cluster** page:

1. **Remove** the node. It no longer counts towards the majority.
2. **Declare lost** each of its disks. noglobe makes new copies of everything
   that was on them, as long as there is a node that does not have one yet.
3. Set up the new machine like any other node, with an empty disk. After the
   old one was removed, it may use the same number.

Never start a machine with an empty disk under the number of a node that has
not been removed. The cluster would believe that it still has data it promised
to keep.

## If the majority is lost

With two of three nodes gone, the remaining one refuses reads and writes,
because it cannot know whether its state is the latest. Bring one of the others
back. Copies and shards on the missing nodes are not lost by this. There is no command yet to force a single node to continue; see
[Limits](Limits.md).
