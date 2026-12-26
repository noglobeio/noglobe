# ADR-006: Erasure coding

- **Status:** Accepted
- **Date:** 2026-12-25, accepted with changes 2026-12-26

## Context

Three full copies cost three times the space and, more noticeable, three times
the disk and network traffic for every large upload. For small objects that is
the right trade: one flush each, reads from any copy. For large ones it made
noglobe slower than systems with erasure coding.

## Decision

- **Systematic Reed–Solomon**, computed with `reed-solomon-simd` (MIT, SIMD on
  x86_64 and aarch64). Property tests restore every combination of lost shards.
- **By size and by the nodes that can be reached.** Objects over 1 MiB in a
  cluster are stored as

  | Nodes reachable | Shards | May be lost | Space |
  |---|---|---|---|
  | up to 3 | three copies as before | 2 | 3.0 |
  | 4 or 5 | 2 data + 2 parity | 2 | 2.0 |
  | 6 and more | 4 data + 2 parity | 2 | 1.5 |

  Smaller objects stay copies: shards of them would mean many tiny writes.
  `[storage] erasure_coding = false` keeps copies for everything.
- **Stripes.** A chunk is cut into stripes of 1 MiB, each stripe into `data`
  units. Shard *i* is unit *i* of every stripe. A stripe is coded and sent as
  soon as it has arrived, so memory does not grow with the object, and a small
  range is read from one or two shards.
- A shard is an ordinary chunk file, with its own block checksums and digest.
- **Confirmed when `data + 1` shards are durable.** The rest is written by the
  repair queue. A confirmed object therefore survives one more failure from the
  first moment.
- The digest of the chunk is BLAKE3 over the number and digest of every shard
  that was durable at publication. The bytes are covered by the shard digests and
  are not hashed a second time.
- **Reading** takes the data shards. If one is missing, damaged or on a node that
  cannot be reached, a parity shard takes its place for that stripe, and the damaged shard is
  reported for repair.
- **Repair** computes a lost shard from any `data` others and stores it on a node
  that has none of the chunk.
- The layout is recorded with each object. Changing the setting or the number of
  nodes affects new objects only.
- Nodes of an older version cannot read shards. As long as one is in the
  cluster, copies are written.

## Alternatives

- *Erasure coding for everything* (MinIO, RustFS): small objects then need a file
  and a flush on every node.
- *Local reconstruction codes*: cheaper repair for wide stripes; pointless with
  six shards.
- *Converting objects in the background*: writes everything twice. The size is
  known early enough: what fits into 1 MiB is already in memory when it is placed.

## Consequences

- On four nodes 16 MiB uploads became about a third faster, and take two thirds
  of the space and of the disk writes.
- With exactly four nodes a lost shard can only be rebuilt when the node returns
  or is replaced, because the other three already have one. The object stays
  readable, and may lose one more node.
- Rebuilding a shard reads `data` others, not one copy.
