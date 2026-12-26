# ADR-016: Cluster transport, membership and repair

- **Status:** Accepted
- **Date:** 2026-12-26
- **Refines:** ADR-002, ADR-005, ADR-014 (phase P2/P3); replaces the gRPC choice in ADR-008

## Context

Three or more nodes have to act as one store: agree on metadata, copy chunks,
serve every request from every node, and recover from a failed machine without
an operator, but never decide on their own that data is lost.

## Decision

1. **HTTP/1.1 over mutual TLS 1.3 with postcard bodies**, on a listener of its
   own. Not gRPC: with HTTP/1.1 each request has its own connection, so a Raft
   heartbeat never waits behind chunk data, and no code generator is needed.
   Authentication is the certificate: node N must present
   `node-N.noglobe.internal`, issued by the cluster's own authority
   (`noglobe cluster certs`). A header with the cluster ID catches two clusters
   that share an authority.
2. **A node never initializes itself.** Only `noglobe admin bootstrap` creates a
   group. The leader adds configured, reachable nodes that have no group state
   yet: first as a learner, then as a voter.
3. **Members are added automatically and removed only by a person.** The console
   and the API remove a stopped node. The same holds for disks: a missing disk
   stays "missing" until someone declares it lost.
4. **Every node serves every request.** Writes are handed to the leader. Reads
   use ReadIndex: a barrier from the leader, then a local read once that point
   is applied. Barriers are shared by all reads waiting at the time, and one
   request needs only one: everything finished before the request arrived is
   what its client can expect to see.
5. **Unknown outcomes are not retried blindly.** If the connection to the leader
   breaks after a command was sent, only commands whose repetition is harmless
   (`Command::is_replayable`) are sent again.
6. **Replication policy in a cluster: three copies on different nodes, two needed
   to confirm.** Chunks that got fewer copies enter a repair queue in the same
   commit that publishes them. The leader works through the queue and copies
   chunks from any verified replica.

7. **Failure detection** (added 2026-12-26). Nodes probe each other five times a
   second. A node that leaves a probe unanswered for 0.3 seconds *and* accepts no new
   connection either is not waited for: transfers to it are given up, reads take
   another copy, and the missing copy goes to the repair queue. An overloaded node
   still accepts connections, because its kernel does that. If no other node answers,
   the fault is probably on the own side, and nobody is suspected. A request handed
   to a leader is given up as soon as this node learns of another one.
8. **Elections** start after 0.6 to 0.8 seconds without a sign of the leader, with
   Pre-Vote: a node first asks whether the others miss the leader too, so one bad
   connection does not unseat a leader that works. Four overloaded nodes with one
   CPU and 8,000 connections started none.

## Consequences

- A failed node costs up to about a second of waiting (see below); it was two to
  three before version 0.3.
- With the majority gone, nothing is served, reads included. There is no command
  to override that yet.
- A machine that lost its disk must not come back under its old number before it
  was removed: a voter that forgot its votes and log breaks Raft's guarantee.
- All metadata is on every node and passes through one leader; splitting it is
  ADR-014 phase P4.

## Verification

`crates/noglobe-server/tests/cluster.rs` runs three nodes with real TLS and
disks; `tests/chaos/failover.py` kills nodes of the Docker cluster under load and
checks every acknowledged write afterwards.
