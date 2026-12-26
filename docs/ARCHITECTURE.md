# Architecture for contributors

Where a request goes, and which code to open. The reasons and the exact formats are in
[docs/architecture](architecture/overview.md) and the [decision records](adr/README.md).

## One program

`noglobed` is the whole server: S3 API, web console, users and policies, metadata and object
data. `noglobe` is the command line tool. A single server is a cluster of one and uses the
same code and the same formats as three to seven nodes.

```mermaid
flowchart TD
  C["S3 client, browser, library"] --> S["noglobe-server<br>HTTP, authentication, S3 and management API"]
  S --> P["noglobe-s3<br>signatures, S3 documents"]
  S --> I["noglobe-iam<br>users, policies, sign-in"]
  S --> W["noglobe-console<br>web console, embedded"]
  S --> M["noglobe-meta<br>Raft (openraft) and a key-value store (redb)"]
  S --> K["noglobe-chunk<br>object data, checksums"]
  M --> D["noglobe-disk<br>disk layout, safe file operations"]
  K --> D
```

Below all of them is `noglobe-core` with identifiers, names and types; it does no input or
output.

| Crate | Uses | Start reading at |
|---|---|---|
| `noglobe-core` | | `src/lib.rs` |
| `noglobe-disk` | core | `src/lib.rs` |
| `noglobe-chunk` | core, disk | `src/lib.rs`, `tests/chunk.rs` |
| `noglobe-iam` | core | `src/lib.rs` |
| `noglobe-meta` | core, disk, iam | `src/group.rs`, `src/apply.rs` |
| `noglobe-s3` | core | `src/lib.rs` |
| `noglobe-console` | | `web/src` (React, TypeScript) |
| `noglobe-server` | all of these | `src/lib.rs`, `src/s3.rs`, `src/objects.rs` |
| `noglobe-cli` | core, disk, chunk, server | `src/main.rs` |

## What happens to an upload

1. `noglobe-server` checks the signature and the policies.
2. The data is read as a stream, never as a whole into memory. Each part is encrypted, gets a
   checksum, and is written to several disks or nodes, as copies or erasure-coded parts.
   Objects up to 16 KiB travel with the metadata instead.
3. When the data is on stable storage, the metadata is confirmed by a majority of the nodes
   with Raft. Only then does the object exist, and only then does the client get an answer.

So a server that dies in between leaves no half object, only data that nobody refers to. A
background task removes that later.

## Rules the code must keep

- No answer before the data is on stable storage.
- Nothing is deleted without being asked, and no disk is formatted by itself.
- Memory does not grow with the size of an object.
- Data written by an older version stays readable. Formats carry a version number.
- `unsafe` is forbidden in the whole workspace.
- The state machine in `noglobe-meta` gives the same result on every node: no clock, no random
  numbers, no input or output while it applies a command.

More: [data model](architecture/data-model.md) ·
[consistency and durability](architecture/consistency-and-durability.md) ·
[storage format](architecture/storage-format.md) · [recovery](architecture/recovery.md) ·
[security](architecture/security.md) ·
[what does not exist yet](wiki/Limits.md)
