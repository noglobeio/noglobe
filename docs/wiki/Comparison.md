# Comparison

How noglobe relates to other self-hosted object stores, as of December 2026. It
is written by the authors of noglobe, so check the linked sources, and tell us
what is wrong. Speed is on its own page: [Performance](Performance.md).

## Which one to use

| You need | Look at |
|---|---|
| Storage classes with transitions, a KMS key for each bucket, inventory | RustFS, SeaweedFS, Ceph |
| Petabytes, block and file storage as well, a team to run it | Ceph |
| Nodes in several places with slow links between them, little memory | Garage |
| Billions of small files, a file system as well | SeaweedFS |
| Every confirmed write flushed to disk, strict consistency, a console with MFA and single sign-on, one program to run | noglobe |
| Something that has proven itself for years | not noglobe yet |

## Features

| | noglobe | RustFS | MinIO | Garage | SeaweedFS | Ceph RGW |
|---|---|---|---|---|---|---|
| Written in | Rust | Rust | Go | Rust | Go | C++ |
| Licence | AGPLv3, or commercial | Apache 2.0 | AGPLv3 | AGPLv3 | Apache 2.0 | LGPL |
| Maintained | yes, young | yes | **no**, archived April 2026 | yes | yes | yes |
| Copies | 3 copies; erasure coding over 1 MiB from 4 nodes | erasure coding | erasure coding | full copies | copies; erasure coding for warm data | both |
| Versioning | yes | yes | yes | no | yes | yes |
| Object lock | yes | yes | yes | no | yes | yes |
| Lifecycle rules | expiration only | yes | yes | expiration only | yes | yes |
| Encryption at rest | yes, also with the client's key; KMS for the master key | yes | yes | with the client's key | yes | yes |
| Replication between sites, notifications | yes, web hooks only | yes | yes | no | yes | yes |
| Policies in JSON | yes | yes | yes | no, permissions per key | yes | yes |
| Single sign-on (OIDC) | yes | yes | yes | no | yes | yes |
| Web console | yes, with MFA | yes | object browser only | no | yes | yes, dashboard |
| Metadata | Raft, flushed | with the data | with the data | CRDTs, quorum | filer database | RADOS |

Most of the features of noglobe are new, and nobody has run them for years. Read
the [list of what is missing](Limits.md) before you decide.

## Is a confirmed write on the disk?

A write can be confirmed when the data is in the memory of the operating system,
or when it is on stable storage. The first is faster, and a power failure loses
the last seconds.

- **noglobe** always flushes data and metadata first. There is no setting for it.
- **Garage** does not by default: `metadata_fsync` and `data_fsync` are off. Its
  answer is several nodes that do not lose power together.
- **SeaweedFS** does not by default; it can be switched on for a path.
- Compare the "flushes per request" in our
  [measurements](Performance.md) for the others.

## Consistency

noglobe orders all changes through one Raft group. After a write is confirmed,
every node returns it, listings included. If a majority of the nodes is gone, it
stops accepting requests instead of giving old answers (CP in terms of the CAP
theorem). Garage goes the other way: it has no leader, tolerates slow links, and
resolves concurrent writes by timestamp.

The price of our choice: all metadata is on every node, and one leader orders all
writes. That suits a few nodes in one place, not a planet.

## Sources

- RustFS: [repository and feature table](https://github.com/rustfs/rustfs)
- MinIO: [repository, archived on 25 April 2026](https://github.com/minio/minio),
  [removal of the management console](https://blocksandfiles.com/2025/06/19/minio-removes-management-features-from-basic-community-edition-object-storage-code/)
- Garage: [S3 compatibility](https://garagehq.deuxfleurs.fr/documentation/reference-manual/s3-compatibility/),
  [goals and non-goals](https://garagehq.deuxfleurs.fr/documentation/design/goals/),
  [configuration](https://garagehq.deuxfleurs.fr/documentation/reference-manual/configuration/)
- SeaweedFS: [repository](https://github.com/seaweedfs/seaweedfs),
  [S3 API](https://github.com/seaweedfs/seaweedfs/wiki/Amazon-S3-API)
- Ceph: [S3 API of the Object Gateway](https://docs.ceph.com/en/latest/radosgw/s3)
