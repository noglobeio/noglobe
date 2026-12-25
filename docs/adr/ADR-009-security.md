# ADR-009: Security model

- **Status:** Accepted
- **Date:** 2026-12-25

## Decision

- **Authentication**: AWS Signature V4 (header, presigned URL, streaming
  `STREAMING-AWS4-HMAC-SHA256-PAYLOAD` and unsigned-payload variants);
  SigV2 is not supported. Clock skew limit 15 minutes.
- **Identity**: users, service accounts, access keys; groups; policies in a
  documented subset of the AWS IAM policy language (Allow/Deny, Action,
  Resource, Condition subset). Bucket policies use the same evaluator.
  Explicit deny wins; default deny.
- **Secret storage**: SigV4 needs the plaintext secret at verification time,
  so secret keys are stored **encrypted** (AES-256-GCM) under a cluster master
  key, never in plaintext and never logged.
- **Encryption in transit**: TLS (rustls) for clients, mTLS internally.
- **Encryption at rest**: envelope encryption per object version: a random
  data key encrypts chunks with AES-256-GCM (per-block nonce derived from
  chunk id + block index); the data key is wrapped by a KEK from the keyring
  (local file keyring in MVP; KMIP/Vault later). SSE-S3 and SSE-C semantics;
  SSE-KMS later.
- **Audit**: every authenticated mutating request and every admin/destructive
  operation emits a structured audit event (who, what, when, outcome).
- **Destructive operations** (disk format, force-remove node, delete bucket
  with objects, unsafe quorum recovery) require explicit confirmation
  arguments, are audited, and are never triggered automatically.
- Crypto from RustCrypto / aws-lc-rs via rustls; no custom primitives.

## Consequences

Details: `docs/architecture/security.md` and
`docs/architecture/console-and-iam.md` (ADR-013). Until M4 there is **no**
authentication; therefore no data operations are exposed and the admin API
binds to loopback.
