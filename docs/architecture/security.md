# Security

## 1. Current state (milestone 2) — read this first

- **No authentication exists yet.** The S3 listener therefore implements no
  operations (every request → `501`), and exposes no data.
- The admin API is unauthenticated and **read-only**; it binds to
  `127.0.0.1:9001` by default. Do not expose it.
- No TLS yet; run behind a TLS-terminating proxy only for experimentation.
- Disk formatting is local-CLI-only, requires path confirmation, and is
  audited via the `audit` tracing target (`disk.format`). Chunk quarantine is
  audited too (`chunk.quarantine`).
- IAM, login, MFA, sessions, policies and the web console are specified in
  [console-and-iam.md](console-and-iam.md) and scheduled for M4 (with the first console pages),
  **before** any S3 data operation is exposed.

## 2. Threat model

| Adversary | In scope | Mitigation |
|---|---|---|
| Unauthenticated network client | Yes | SigV4 on every S3 request; admin auth; TLS |
| Authenticated client exceeding rights | Yes | IAM + bucket policy evaluation, default deny |
| Network eavesdropper / MITM | Yes | TLS for clients, mTLS internally |
| Rogue host joining cluster | Yes | mTLS with cluster CA; join tokens; cluster id checks |
| Stolen disk | Yes | Encryption at rest (keys not on data disks) |
| Compromised node with root | Partially | Can read data it stores and keys in its memory; limited by per-object data keys and KEK not stored on disks |
| Operator mistake | Yes | Guarded destructive ops, quarantine, delayed GC, audit |
| Denial of service | Partially | Admission control, request size limits, per-key rate limits (planned) |

## 3. Authentication

- AWS SigV4: `Authorization` header, query-string presign (max 7 days),
  `STREAMING-AWS4-HMAC-SHA256-PAYLOAD` (per-chunk signature verified before
  the chunk is committed), `UNSIGNED-PAYLOAD` (allowed only over TLS by
  default), trailing-checksum variants.
- Signature comparison in constant time. Clock skew ≤ 15 min.
- Region from `s3.region` config.
- Admin API: SigV4 with admin-scoped credentials (same machinery), or mTLS
  client certs.

## 4. Authorization

Full specification (entities, policy grammar, evaluation, simulator, login,
sessions, MFA, console HTTP hardening): [console-and-iam.md](console-and-iam.md).

Policy language: subset of AWS IAM JSON (`Version`, `Statement[]` with
`Effect`, `Action`, `NotAction`, `Resource`, `NotResource`, `Principal` (bucket
policies), `Condition` with `StringEquals/Like`, `IpAddress`,
`aws:SecureTransport`, `s3:prefix`, `s3:x-amz-*`). Unsupported elements cause
**policy rejection at write time**, never silent ignoring. Evaluation: explicit
deny > allow > default deny. Root credentials exist for bootstrap and should
be rotated to IAM users.

IAM administration API (`/_noglobe/v1/iam/...`, implemented): authenticate
first (full session, CSRF on mutations), then evaluate `iam:<Action>` on the
target ARN (`arn:noglobe:iam:::user/<name>`, `group/<name>`,
`policy/<name>`). On top of policy evaluation: only the root user may act on
the root user (prevents an `IamAdmin` from resetting root's password or MFA);
nobody can delete, disable or reset the MFA of their own account through the
API; an administrator's password reset revokes all of the target's sessions.
Every `iam:*` and `admin:*` permission additionally requires a session with a
real second factor (`MfaEnrollmentRequired` otherwise), checked on each
request, not only at sign-in. `aws:MultiFactorAuthPresent` is true only if the
user has a device at least as old as the session. Enrolling a device revokes
all earlier sessions; enrolling from an open session requires the current
password, and wrong attempts count towards the account lockout.
Access-key secrets are generated server-side (OS CSPRNG), returned exactly
once and stored sealed with AES-256-GCM under the master key (purpose
`access-key`, bound to the key id). Responses never contain password hashes,
TOTP secrets or sealed secrets.

Single sign-on (ADR-015): identities are linked by issuer + subject and never
matched to existing users by name or e-mail address; configuring a provider
requires `admin:ConfigureIdentity` plus the right to hand out every group it
maps to; the provider does not replace the second factor for administrators.
ID tokens must carry an asymmetric signature (RSA ≥ 2048 bits; RS256 accepted
because most providers default to it, ECDSA/EdDSA recommended).

## 5. Secrets

- Secret access keys stored AES-256-GCM-encrypted under the cluster master
  key; master key from a file (0600, outside data disks) or external KMS.
- Secrets never appear in logs, metrics, errors, or the admin API.
- Config files contain references to secret files, not secrets.

## 6. Encryption at rest

Envelope encryption (ADR-009): per object version data key (DEK, 256-bit,
random) → AES-256-GCM per block, nonce = `chunk_id[0..8] ‖ block_index(u32)`
(unique per DEK since chunk ids are unique and blocks are never rewritten).
DEK wrapped by KEK (keyring id + version) and stored in `ObjectData`. KEK
rotation re-wraps DEKs (metadata-only). SSE-C: DEK derived from the client
key is never stored; only a salted HMAC of the key is stored for validation.

## 7. Transport

rustls, **TLS 1.3 only by default** (TLS 1.2 with ECDHE + AEAD suites only
as an explicit opt-in for legacy S3 clients), hybrid post-quantum key
exchange **X25519MLKEM768** preferred, certificate hot-reload (§10). Internal mTLS
certificates carry the `NodeId` in a SAN URI (`noglobe://node/{id}`); peers
verify it matches the topology.

## 8. Audit

Structured events (JSON lines, separate sink): timestamp, principal, source
IP, request id, action, resource, outcome, error code. Covered: all
mutating S3 calls, all admin calls, auth failures, and destructive local CLI
operations (currently: `disk.format`, `chunk.quarantine`).

## 9. Supply chain

`cargo deny` (licenses, advisories, duplicate versions) and `cargo audit` in
CI (planned M1.1); dependencies added only with a rationale in the PR;
`Cargo.lock` committed; release builds reproducible from tagged source.

## 10. Cryptography policy

Decided 2026-12-25 at the user's request: use the strongest *standard,
well-analysed* algorithms, and prepare for quantum computers.

**Threat note.** Classical and AI-assisted cryptanalysis do not break
RSA-2048 or the algorithms below; no practical attack is known. The real
long-term risk is a future large quantum computer: Shor's algorithm would
break RSA and elliptic-curve **key exchange and signatures**, and an
attacker can record traffic now and decrypt it later ("harvest now, decrypt
later"). Grover's algorithm only halves the strength of symmetric keys and
hashes, so 256-bit symmetric keys keep a 128-bit post-quantum margin.

| Purpose | Algorithm | Post-quantum status |
|---|---|---|
| Console passwords | Argon2id (m = 64 MiB, t = 3, p = 1, 16-byte salt), parameters stored per hash | Not affected (memory-hard hash) |
| Secrets at rest (access-key secrets, TOTP secrets), object data | AES-256-GCM, 96-bit random nonce, AAD binds purpose + owner; keys identified for rotation | 128-bit margin under Grover |
| Session tokens, recovery codes | 256-bit CSPRNG tokens; only SHA-256 digests stored | Not affected |
| Integrity of on-disk formats | CRC32C (accidental corruption) + BLAKE3 (chunk content digest) | Not affected |
| TLS key exchange | **X25519MLKEM768** (hybrid: classical X25519 + NIST ML-KEM, FIPS 203) preferred; X25519 fallback | Hybrid is quantum-resistant against harvest-now-decrypt-later |
| TLS certificates / signatures | ECDSA P-256 or Ed25519 (RSA-3072+ only if an operator's PKI requires it); ML-DSA (FIPS 204) once the WebPKI and clients support it | Pending ecosystem; signatures cannot be harvested retroactively, so this is lower urgency |
| Internal mTLS (node ↔ node) | Same as TLS; cluster CA uses Ed25519 | As above |
| S3 request signing | AWS SigV4 = HMAC-SHA256 (fixed by the S3 protocol) | HMAC-SHA256 is not broken by Shor; 128-bit margin |
| TOTP MFA | RFC 6238 HMAC-SHA1, 6 digits, 30 s | HMAC-SHA1 is still secure (SHA-1 collision attacks do not apply to HMAC); kept for authenticator-app compatibility. WebAuthn/passkeys planned as the stronger factor |

Rules:
- No RSA or finite-field Diffie-Hellman key exchange, no CBC/RC4/3DES, no
  MD5/SHA-1 except where a wire protocol fixes it (S3 ETag = MD5 as a
  checksum only, never for security; HMAC-SHA1 in TOTP).
- Only audited RustCrypto / rustls / aws-lc-rs implementations; no custom
  primitives. Constant-time comparison for every secret check.
- Secrets in memory are zeroized on drop where the type allows it.
- Algorithm choices are versioned in every stored format (password hash
  string, sealed-secret version byte), so they can be upgraded without
  breaking existing data.
