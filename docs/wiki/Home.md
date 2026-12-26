# noglobe documentation

noglobe is an open-source, self-hosted object store with an S3-compatible API. One program
contains the storage engine, the replicated metadata store, the S3 API and the
web console. It runs on a single server or on a cluster of three to seven
nodes.

**Start here**

- [Quick start](Quick-start.md): a running server in a few minutes
- [Installation](Installation.md): Linux, Docker, macOS, Windows, Kubernetes, upgrades
- [Disks and file systems](Disks-and-file-systems.md): what to buy, XFS or ext4, how to set it up
- [Configuration](Configuration.md): every setting
- [Cluster](Cluster.md): several nodes with replication and automatic failover

**Use it**

- [Console](Console.md): the web interface
- [Clients and SDKs](Clients.md): AWS CLI, boto3, JavaScript, Go, Rust, Java, rclone
- [Buckets and objects](Buckets-and-objects.md): names, uploads, versions, object lock, lifecycle rules, encryption, tags, web pages (CORS)
- [Notifications and replication](Notifications-and-replication.md): web hooks, copies on another site
- [Users and policies](Users-and-policies.md): who may do what
- [Single sign-on](Single-sign-on.md): OpenID Connect

**Reference**

- [S3 API](S3-API.md): supported operations, headers and errors
- [Console API](Console-API.md): everything the console does, for scripts
- [Command line](Command-line.md): the programs `noglobed` and `noglobe`

**Operate it**

- [Monitoring](Monitoring.md): metrics, alerts, logs
- [Backup and recovery](Backup-and-recovery.md): what to keep, and what to do when a disk or node fails
- [Security](Security.md): what protects what, and a checklist
- [Performance](Performance.md): measurements, also of other systems
- [Limits](Limits.md): what noglobe does not do yet
- [Troubleshooting](Troubleshooting.md)
- [Comparison](Comparison.md) with other object stores
