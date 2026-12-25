# ADR-008: Networking and RPC

- **Status:** Accepted
- **Date:** 2026-12-25
- **Changed by:** ADR-016 (node-to-node transport is HTTP/1.1 with mutual TLS, not gRPC)

## Decision

- **S3 API**: HTTP/1.1 and HTTP/2 via Axum on hyper, path-style and
  virtual-hosted-style addressing. Streaming bodies end-to-end with bounded
  buffers; `aws-chunked` payloads decoded incrementally.
- **Admin API and web console**: served on the S3 port under the reserved
  prefix `/_noglobe/` (`/_noglobe/v1/` for the API, `/_noglobe/console/` for the
  UI) once authentication exists (ADR-013). An optional dedicated listener
  allows network separation. Until M4, the API lives only on a loopback
  listener.
- **Internal control RPC** (metadata, Raft, heartbeats, jobs): **gRPC via
  Tonic + Prost**, schemas in `proto/` (added with `noglobe-proto` in M6).
- **Internal data plane** (chunk transfer): gRPC client/server streaming of
  framed chunk blocks (each frame carries block CRC) initially. A dedicated
  framed TCP protocol is a later optimisation, adopted only with benchmark
  evidence.
- **Security**: TLS via rustls for S3/admin; **mutual TLS** for all internal
  traffic with a cluster CA, node certificates bound to `NodeId`.
- Every internal request carries the cluster id and topology epoch; mismatched
  cluster ids are rejected (prevents cross-cluster accidents).

## Consequences

Two protocol stacks (HTTP for clients, gRPC internally) — accepted, since
each is the standard for its audience.
