# Changes

Versions follow [semantic versioning](https://semver.org). While they start with 0, a
minor version may change behaviour; this file says so. Disks written by an older version
can always be read by a newer one, not the other way round.

## 0.4.0, December 2026

The first public release.

**New**

- Tags for buckets and objects, which lifecycle rules can select by
- CORS for web pages that talk to buckets directly
- Notifications: signed web hooks when objects are created or deleted
- Replication of buckets to a second site, with any S3-compatible server as the target
- Encryption with a key of the client (SSE-C), and a KMS for the master key
- Regular checks of all stored data, and spreading data evenly over new nodes and disks
- Packages for Debian, Ubuntu, RHEL, Fedora and SUSE, a Docker image, an install script,
  and `noglobe setup`, which sets up a server in one step

**Faster**

- Payloads up to 16 KiB are written once instead of twice: 1.5 to 1.7 times the uploads
  per second for 4 KiB objects, and a quarter of the data written to disk
- Large downloads read ahead: 2.7 times the speed for a single stream of 256 MiB

**To know before upgrading from 0.3**

- There is no way back: 0.3 cannot open data that 0.4 has written. Upgrade the nodes of a
  cluster one after the other.
