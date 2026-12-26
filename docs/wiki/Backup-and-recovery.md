# Backup and recovery

Copies on several disks or nodes protect against failing hardware. They do not
protect against deleting the wrong thing;
[versioning](Buckets-and-objects.md#versioning) does, as long as the cluster exists. Keep a real backup of what matters.

## What to back up

1. **The master key file.** Without it, access keys, two-factor secrets **and all
   encrypted objects** are lost for good. Store it apart from the data. It is the same on all nodes.
2. **Objects.** Copy them to another place with an S3 tool, for example
   `rclone sync noglobe:photos backup:photos`.
3. **A standalone server's first disk.** It holds the metadata: without it, the
   chunks on the other disks cannot be put together into objects again. Stop the
   server, copy all disk directories, start it again. There is no online backup
   of the metadata yet.

In a cluster every node holds the full metadata.

## After a crash or power failure

Start the server. It replays its log, removes half-written files that were
never confirmed, and is ready. No repair command is needed.

## A damaged chunk

Every read is checked. If one copy is damaged, another is used. In addition, each
node reads all its data again [every 30 days](Configuration.md#storage), moves damaged
copies to `quarantine/corrupt/` and has them replaced from good ones. The cluster page
of the console shows the last check and can start one. If it names an object as lost,
there is no good copy: restore it from your backup.

`noglobe disk verify PATH` does the same check for a disk whose server is stopped.

## A failed disk

- **Cluster:** see [Replace a failed node](Cluster.md#replace-a-failed-node).
- **Standalone, not the first disk:** objects stay readable from the other
  disk. Take the failed one out of the configuration, restart, and declare it
  lost on the **Cluster** page. Add a new, formatted disk to get second copies
  again.
- **Standalone, the first disk:** restore from the backup.

## Forgotten root password

There is no back door. Another administrator can reset passwords and two-factor
of normal users. Keep the root password and the recovery codes in a password
manager, and create a second administrator.
