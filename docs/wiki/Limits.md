# Limits

noglobe is young. This page lists what is missing, so that nobody finds out
the hard way.

**Not there yet**

- Versioning, object lock, lifecycle rules, tagging, CORS, encryption at rest,
  replication between deployments, notifications
- Erasure coding. Copies are full copies: in a cluster three times the space
- Metadata sharding. All metadata is on every node, so the number of objects is
  limited by one node's disk and write speed
- A background check of all stored data, and online backup of the metadata
- Moving existing objects to new nodes or disks (rebalancing)
- Forcing a cluster to continue after the majority is lost
- A central view of sign-in throttling: failed attempts per address are counted
  on each node, and a single sign-on must finish on the node where it started
  (use sticky sessions for the console)

**Fixed limits**

| | |
|---|---|
| Nodes | 7 |
| Single upload | 5 GiB |
| Multipart upload | 10,000 parts |
| Key length | 1024 bytes |
| Policy document | 64 KiB request size |
| Simultaneous uploads per node | 256; more wait for their turn, and get `503 SlowDown` after 20 seconds |
| Connections per listener | 16,384 |

**How well tested**

noglobe has no long production history. It is tested automatically, including
killed nodes under load, but nobody has run it for years. Keep a backup.
