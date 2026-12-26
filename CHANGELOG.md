# Changes

Versions follow [semantic versioning](https://semver.org). While they start with 0, a
minor version may change behaviour; this file says so. Disks written by an older version
can always be read by a newer one, not the other way round.

## 0.4.0, December 2026

The first public release.

**New**

- Tags for buckets and objects, which lifecycle rules can select by
- Sharing: links that end by themselves, and public files, folders or buckets. Everything
  stays private until somebody shares it, and one setting switches it off
- CORS for web pages that talk to buckets directly
- Notifications: signed web hooks when objects are created or deleted
- Replication of buckets to a second site, another noglobe or a different S3 server
- Encryption with a key of the client (SSE-C), and a KMS for the master key
- Regular checks of all stored data, and spreading data evenly over new nodes and disks
- Objects of up to 48.8 TiB. The console sends large files in parts, several at a time, and
  repeats a part when the connection breaks
- The free space of each disk in the console and the metrics
- Packages for Debian, Ubuntu, RHEL, Fedora and SUSE, a Docker image, an install script,
  and `noglobe setup`, which sets up a server in one step
- Libraries for the management API in nine languages: JavaScript, Python, Go, Rust, Java,
  C#, PHP, Ruby and Swift
- Roles in the console: pages and buttons appear only for those whose policies allow them,
  with the new built-in policies `StorageAdmin` and `SecurityAudit`

**Safer**

- After a change of the master key, new access keys and two-factor secrets are sealed with
  the new key. Until now they were still sealed with the oldest one
- A full disk no longer stops the server: uploads are refused with `507 InsufficientStorage`
  while there is still room to delete
- Nobody can hand out or take over administrative rights that they lack. Before, an
  `IamAdmin` could make themselves a full administrator
- Two-factor authentication is demanded at the first sign-in for everyone with any
  administrative right, also if it covers only their own user

**Faster**

- Payloads up to 16 KiB are written once instead of twice: 1.5 to 1.7 times the uploads
  per second for 4 KiB objects, and a quarter of the data written to disk
- A download of a very large object no longer needs memory for each MiB of it, and the
  description of an object that came in parts is up to 8 times smaller
- Large downloads read ahead: 2.7 times the speed for a single stream of 256 MiB

**To know before upgrading from 0.3**

- There is no way back: 0.3 cannot open data that 0.4 has written. Upgrade the nodes of a
  cluster one after the other.
