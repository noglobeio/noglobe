# Limits

noglobe is young. This page lists what is missing, so that nobody finds out
the hard way.

**Not there yet**

- Transitions to other storage classes
- Encryption with a different key of a KMS for each bucket (SSE-KMS). A KMS can
  protect the master key. Old master keys stay necessary after a change
- MFA delete: use object lock
- A link made by an application cannot be ended alone: delete the file or disable the key
- Replication and preview of objects with a key of the client (SSE-C)
- Metadata sharding. All metadata is on every node, so the number of objects is
  limited by one node's disk and write speed
- A background check of objects up to 16 KiB, which are stored with the
  metadata (they are checked whenever they are read), and online backup of the
  metadata
- Forcing a cluster to continue after the majority is lost
- A central view of sign-in throttling: failed attempts per address are counted
  on each node, and a single sign-on must finish on the node where it started
  (use sticky sessions for the console)
- Reusing the space of deleted small objects on macOS. On Linux it is free at
  once; elsewhere when everything in the same pack file (256 MiB) is deleted
- Clusters on Kubernetes: there is a tested file for [one server](Installation.md#kubernetes),
  but no operator and no Helm chart
- Windows as a server

**Fixed limits**

| | |
|---|---|
| Nodes | 7 |
| Single upload | 5 GiB |
| Multipart upload | 10,000 parts of up to 5 GiB, together 48.8 TiB |
| Key length | 1024 bytes |
| Policy document | 64 KiB request size |
| Simultaneous uploads over 1 MiB per node | one for each 16 MiB of memory the process may use (in a cluster 32 MiB), at least 8, at most 256; more wait for their turn, and get `503 SlowDown` after 20 seconds |
| Smaller uploads per node | as many as fit into a quarter of that memory (64 MiB to 4 GiB); more wait in the same way |
| Connections per listener | 16,384 |

**How well tested**

noglobe has no long production history. It is tested automatically, including
killed nodes under load and a disk that loses its power while it is being
written to, but nobody has run it for years. Keep a backup.
