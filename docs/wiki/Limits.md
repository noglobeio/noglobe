# Limits

noglobe is young. This page lists what is missing, so that nobody finds out
the hard way.

**Not there yet**

- Object tags, and lifecycle rules that use them; transitions to other storage
  classes; CORS; replication between deployments; notifications
- Encryption with keys from a KMS or from the client (SSE-C), and a command to
  change the master key
- MFA delete
- Metadata sharding. All metadata is on every node, so the number of objects is
  limited by one node's disk and write speed
- A background check of all stored data, and online backup of the metadata
- Moving existing objects to new nodes or disks (rebalancing)
- Forcing a cluster to continue after the majority is lost
- A central view of sign-in throttling: failed attempts per address are counted
  on each node, and a single sign-on must finish on the node where it started
  (use sticky sessions for the console)
- Reusing the space of deleted small objects on macOS. On Linux it is free at
  once; elsewhere when everything in the same pack file (256 MiB) is deleted

**Fixed limits**

| | |
|---|---|
| Nodes | 7 |
| Single upload | 5 GiB |
| Multipart upload | 10,000 parts |
| Key length | 1024 bytes |
| Policy document | 64 KiB request size |
| Simultaneous uploads over 1 MiB per node | one for each 16 MiB of memory the process may use (in a cluster 32 MiB), at least 8, at most 256; more wait for their turn, and get `503 SlowDown` after 20 seconds |
| Smaller uploads per node | as many as fit into a quarter of that memory (64 MiB to 4 GiB); more wait in the same way |
| Connections per listener | 16,384 |

**How well tested**

noglobe has no long production history. It is tested automatically, including
killed nodes under load and a disk that loses its power while it is being
written to, but nobody has run it for years. Keep a backup.
