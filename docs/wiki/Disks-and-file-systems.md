# Disks and file systems

What to buy, how to set it up, and what it costs in speed. In short:

- SSDs with power-loss protection, connected directly, without RAID
- one file system per disk, **XFS** or **ext4**, mounted with `noatime`
- the fastest disk first: the first `[[disk]]` also holds the metadata
- an alert when a disk is 80 % full

## Which disks

**Every upload waits for the disk.** noglobe answers after the data is on stable
storage, so the time a disk needs for a flush (`fsync`) decides how fast small objects
are written. What to expect:

| Disk | Time for one flush | Good for |
|---|---|---|
| NVMe SSD with power-loss protection (sold for servers) | well below 0.1 ms | everything |
| NVMe or SATA SSD without it (sold for PCs) | often 0.5 to 5 ms | tests, small servers |
| Hard disk | about 10 ms | large objects, backups; put the metadata on an SSD |
| Network volume of a cloud | 0.5 to 5 ms | see [below](#cloud-volumes) |

Measure yours before you decide. This writes 4 KiB and flushes, again and again, as the
metadata does; look at the line `fsync/fdatasync/sync_file_range`:

```sh
fio --name=flush --directory=/srv/disk1 --size=256M --bs=4k --rw=write --ioengine=sync --fdatasync=1
```

noglobe lets all uploads that are waiting share one flush, so a slow disk hurts single
clients far more than many at the same time.

**The first disk is special.** The metadata of all objects, and objects up to 16 KiB
themselves, are on the first `[[disk]]` of each server. Make it the fastest one. With
hard disks, a pair of small SSDs in RAID 1 as the first disk and the hard disks after it is a good
server.

**No RAID below noglobe**, with the exception of the first disk of a single server. noglobe keeps
the copies itself: on different disks of one server, on different servers in a cluster.
RAID 5 and 6 make small writes slow, and a RAID controller hides which disk is failing.
If there is a controller, set it to pass the disks through (HBA or JBOD mode). A write
cache in the controller needs a battery.

The first disk of a single server is the exception because its metadata has no second
copy: use RAID 1 there, or [back it up](Backup-and-recovery.md). In a cluster every node has all metadata, and no
RAID is needed.

## Which file system

The same server, the same requests, each file system on the same SSD. Higher is better:

<!-- table:filesystems -->

| Requests/s | ext4 | xfs | btrfs | btrfs-nocow | zfs |
|---|---:|---:|---:|---:|---:|
| PUT 4 KiB, 128 | 30,155 | 27,625 | 30,103 | 24,128 | **31,911** |
| GET 4 KiB, 128 | **180,610** | 179,791 | 177,651 | 177,113 | 164,827 |
| PUT 64 KiB, 64 | **6,247** | 5,878 | 4,447 | 3,067 | 3,163 |
| PUT 16 MiB, 16 | 72.2 | 66.4 | 80.1 | **82** | 31.8 |

<!-- end -->

The name of a row ends with the number of connections. This was one short run inside a
virtual machine on a laptop, so differences of about a tenth mean nothing. What it shows:

- **Small objects** are written about equally fast everywhere, because noglobe puts them
  into its log one after the other, and reading comes from memory.
- **64 KiB objects** are files of their own. ext4 and XFS are 1.3 to 1.4 times as fast as btrfs
  and twice as fast as ZFS.
- **Large objects** are written at a similar speed on ext4, XFS and btrfs, and at less than
  half of it on ZFS.
- `nodatacow` made btrfs no faster here.

| File system | |
|---|---|
| **XFS** | Recommended for data disks, above all large ones |
| **ext4** | Recommended, and the simplest choice for a small server |
| btrfs | Works. It copies on write and has checksums that noglobe has anyway. `nodatacow` switches both off |
| ZFS | Works, with `recordsize=128k`, `atime=off` and `compression=off` if objects are compressed or encrypted already. Never set `sync=disabled`: it loses uploads that were confirmed |
| APFS | On a Mac, for development |
| NFS, SMB, FUSE, GlusterFS, CephFS | **No.** noglobe needs locks and flushes that keep their promise |

## Set up a disk

Look at what is there. The next command erases the disk, so be sure of the name:

```sh
lsblk -o NAME,SIZE,TYPE,FSTYPE,MOUNTPOINT,MODEL
```

Make the file system and mount it:

```sh
sudo mkfs.xfs -L noglobe1 /dev/nvme1n1        # or: sudo mkfs.ext4 -m 0 -L noglobe1 /dev/nvme1n1
sudo mkdir -p /srv/disk1
echo 'LABEL=noglobe1 /srv/disk1 xfs noatime,nofail 0 2' | sudo tee -a /etc/fstab
sudo systemctl daemon-reload && sudo mount /srv/disk1
```

Do the same for each disk with its own label and directory. Then give them to noglobe:

```sh
sudo mkdir /srv/disk1/noglobe /srv/disk2/noglobe
sudo chown noglobe: /srv/disk1/noglobe /srv/disk2/noglobe
sudo -u noglobe noglobe setup --disk /srv/disk1/noglobe --disk /srv/disk2/noglobe
```

- **Use a directory on the disk, not the mount point.** If the disk is not mounted one day,
  the directory is missing and the server says so, instead of starting on the wrong disk.
- **`noatime`** saves a write for every read.
- **`nofail`** lets the machine start without the disk, so that you can still sign in.
- **`-m 0`** (ext4) gives you the 5 % that are otherwise kept for root.
- **Never** use `nobarrier` or `barrier=0`: they switch off the flushes, and a power failure then
  loses data that was confirmed.
- **TRIM:** Debian, Ubuntu and Fedora do it weekly (`systemctl status fstrim.timer`). You do not
  need the mount option `discard`.
- **Encryption of the whole disk** with LUKS works below any file system. noglobe can also
  [encrypt objects itself](Buckets-and-objects.md#encryption).

## How many disks

| | Copies of an object | Usable space |
|---|---|---|
| One server, one disk | one | all |
| One server, two or more disks | two, on different disks | half |
| Cluster of three | three, on different servers | a third |
| Cluster of four or five | two data and two parity shards for objects over 1 MiB, otherwise three copies | half |
| Cluster of six or seven | four data and two parity shards for objects over 1 MiB, otherwise three copies | two thirds |

Use disks of the same size. Data is spread evenly over them, so the smallest one is full
first. Further disks can be added later: format, add a `[[disk]]` section, restart, and
[spread the data](Cluster.md#add-a-node).

**Space for metadata** on the first disk, for each object: about 1 KiB, plus the content
if it has up to 16 KiB. 100 million objects of 100 KiB need about 100 GB there. The first disk
also has the logs, which take up to a few GB.

## When a disk is full

A disk that is filled to the last byte cannot record a deletion, so nobody could make
room again. noglobe therefore stops earlier:

1. When less than 2 % of a disk is free (1 to 5 GiB; a tenth on disks under 10 GiB), no new data is put on it. Other
   disks take it, as long as enough of them have space.
2. Otherwise uploads are refused with `507 InsufficientStorage`. The same happens to every upload as soon as
   half of that reserve is used up on the first disk of any node that can be reached.

Reading, listing and deleting go on all the time. The console shows the space of each disk
under **Cluster**, and [`noglobe_disk_free_bytes`](Monitoring.md#metrics) has it for an alert.

To make room: delete objects or old versions, or add disks. Deleted large objects take up space
for 24 more hours; [`keep_deleted_hours`](Configuration.md#storage) shortens that. The
reserve can be set with `keep_free_gib` in the same place.

## Cloud volumes

| | Take | Not |
|---|---|---|
| AWS | EBS `gp3` or `io2` | instance store for a single server: it is empty after a stop |
| Google Cloud | Hyperdisk Balanced, `pd-ssd` | `pd-standard` |
| Azure | Premium SSD v2 | Standard HDD |
| Others | "block storage" on SSD | shared file systems (NFS) |

The provider already keeps copies of such a volume. One volume per server is enough; it
can be enlarged while the server runs (`xfs_growfs /srv/disk1` or `resize2fs /dev/…`).
Local NVMe disks are much faster. They are fine in a cluster, where other nodes have the data
too, if the nodes are not stopped at the same time.

## Docker and virtual machines

- Docker: mount a directory of a real disk (`-v /srv/disk1/noglobe:/data`) or use a volume,
  never the container's own file system.
- Virtual machines: give the machine a raw disk or an LVM volume. The cache mode has to
  pass flushes on: `none` or `writeback` in QEMU and Proxmox, never `unsafe`.
