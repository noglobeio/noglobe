# Implementation Roadmap

Each milestone is a vertical slice that compiles, passes `cargo fmt --check`,
`cargo clippy -D warnings` and all tests, and updates the docs it touches.
Acceptance criteria are verified by tests, not by inspection.

## M1 — Architecture baseline and skeleton ✅ (2026-12-25)

Delivered: architecture docs, ADR-001..012, workspace (`noglobe-core`,
`noglobe-disk`, `noglobe-server`, `noglobe-cli`), disk format, server and CLI.

Acceptance (all met, tests in brackets):
- Workspace builds on stable; fmt/clippy clean. [CI command list below]
- Superblock round-trips; every single-bit flip detected; decoder never
  panics on arbitrary input. [`superblock::tests`]
- `format` refuses non-empty dirs, double format, mismatched confirmation;
  resumes an interrupted format; ignores `lost+found`. [`tests/format_open.rs`]
- `open` never formats or writes (except lock file), detects
  degraded/mismatched/corrupt superblocks and damaged layout, enforces an
  exclusive lock. [`tests/format_open.rs`]
- `noglobed` refuses unformatted, cloned or foreign disks; serves health,
  readiness, info, metrics; S3 returns 501 XML; graceful shutdown releases
  disk locks. [`noglobe-server/tests/server.rs`]
- CLI `version`, `disk format`, `disk inspect`. [`noglobe-cli/tests/cli.rs`]

Follow-ups (M1.1): git repository + CI pipeline (GitHub/GitLab), `cargo deny`
config, Linux CI runner (macOS is dev-only), fixture disk for format v1.

## M2 — Chunk engine (local) ✅ (2026-12-25)

Delivered: crate `noglobe-chunk` (format v1, streaming writer, verified
reader, store with staging recovery, quarantine, listing), server startup
recovers staging on every disk, `noglobe disk verify [--quarantine]`,
criterion benchmark `cargo bench -p noglobe-chunk`.

Acceptance (all met, tests in brackets):
- Round trip for sizes {1, B−1, B, B+1, 3B, 8 MiB, 8 MiB+1} and
  property-tested random sizes, write piece sizes and ranges.
  [`noglobe-chunk/tests/chunk.rs`]
- Any single corrupted byte anywhere in a chunk file is detected by open+read
  and by `verify` (property test); truncation, extension and wrong-name files
  are detected.
- Writer payload memory is bounded by one block regardless of chunk size
  (structural assertion while streaming 32 MiB). An RSS-based measurement is
  still to do and belongs to the M4/M5 streaming path.
- Crash injected at each of 7 points leaves `chunks/` containing only
  complete, verifiable chunks; staging recovery removes the rest and leaves
  unknown files untouched.
- Publication never replaces an existing file (hard-link create-exclusive).
- Startup recovers staging; `--check-config` does not modify disks.
  [`noglobe-server/tests/server.rs`]

Not yet: power-loss testing on `dm-log-writes` (needs Linux CI), fuzz
target for the chunk decoder, benchmark baseline numbers on Linux hardware.

## M3 — Metadata engine (ADR-014 phase P1: single node, Raft from day one) — core ✅

**Status (2026-12-25):** core implemented and tested (`noglobe-meta`):
OpenRaft adoption spike passed (go, see ADR-002); segment-file Raft log with
group commit, vote/purge files, snapshots, redb state machine; command set
CreateBucket, DeleteBucket, BeginIntent, AbortIntent, PublishVersion
(If-Match / If-None-Match, idempotent replay), DeleteObject, ExpireIntents,
with delayed GC queue and disk reverse index; linearizable reads (ReadIndex).
Tests: OpenRaft storage conformance suite (2 configurations), log
crash/corruption (9), group acceptance incl. 3 voters, leader isolation and
1 → 3 growth via snapshot (6), crash replay of non-durable state (2), apply
determinism property test (96 cases).
**Moved out of M3:** multipart commands → M5 (with S3 multipart); GC
completion command → M7 (with the GC worker); `meta.mirror_disks` → M6;
opening the group inside `noglobed` → M4 (IAM is the first consumer);
control-group split → P2 as already amended in ADR-014.

Original plan:

New crate `noglobe-meta`. Standalone runs as a one-node cluster, so the
metadata engine is Raft-based from the start:

- **OpenRaft adoption spike first** (ADR-002 gate): single-voter and
  three-voter groups in one process with an in-memory network; crash and
  restart; membership change 1 → 3. Go/no-go is recorded in ADR-002.
- Raft log storage on Noglobe's own segment files (storage-format.md §4), vote
  file, snapshots; redb state machine.
- Key layout of data-model.md §6 (object prefixes, split rule, range-local
  indexes) and the command set: CreateBucket, DeleteBucket, BeginIntent,
  PublishVersion, AbortIntent, multipart commands, GC.
- Control group + one metadata range, both single-voter; optional
  `meta.mirror_disks`.
- redb benchmark gate (ADR-002).

Acceptance:
- Property test: random command sequences, crash and replay at random log
  positions, produce identical state-machine contents.
- Torn-tail truncation; mid-log corruption stops the replica.
- Single-voter commit ≥ 5k commits/s with group commit on NVMe (or ADR-002
  revisited). *Measured on macOS/APFS with `F_FULLFSYNC`: 6.3k/s at 64
  concurrent writers, 35k/s at 1024; one writer is bound by one flush
  (~4 ms). Linux NVMe not yet measured.*
- Membership 1 → 3 voters in-process preserves all committed data
  (prerequisite for growing standalone into a cluster).

## M4 — Identity and security foundation

**Progress (2026-12-25):** M4a done — `noglobe-iam` library: policy
language (strict parser with JSON-path errors, evaluator, simulator data,
built-in policies), Argon2id passwords + NIST policy, TOTP (RFC 4226/6238
vectors pass), AES-256-GCM sealed secrets with key rotation, tokens and
recovery codes; crypto policy in security.md §10. M4b done — IAM commands in the
metadata engine (users, groups, managed/inline policies with versions,
access keys incl. service accounts, MFA devices with replay-protected TOTP
steps and single-use recovery codes, login-failure lockout, sessions with
revocation and expiry), `noglobed` opens the standalone metadata group,
master key file (0600, refused if exposed or from another cluster), and
`noglobe admin bootstrap` (server must be stopped; no default credentials).
M4c done — console auth API under `/_noglobe/v1/` on the S3 port:
`auth/login`, `auth/mfa`, `auth/mfa/enroll/{start,finish}`, `auth/session`,
`auth/logout`, `auth/password`, `iam/simulate`. `__Host-` session cookie
(HttpOnly, SameSite=Strict), rotation after login/MFA/password change,
idle 30 min / absolute 12 h, HMAC CSRF token + same-origin check, generic
errors with dummy Argon2 for unknown users, account lockout and per-IP
backoff, bounded concurrent Argon2, MFA mandatory for root and for anyone
holding `iam:*`/`admin:*` rights, security headers (CSP, frame denial,
no-store). Served only on a loopback listener until TLS (M4e).
M4d (first slice) done — `crates/noglobe-console`: React 19 + TypeScript
(strict) + Vite app in `web/`, embedded into `noglobed` at build time by
`build.rs` and served at `/_noglobe/console/` (same port and origin as the
API; SPA fallback; hashed assets immutable; CSP-clean, no inline scripts).
Own design system ("Midnight" dark + light theme, tokens → components →
layout CSS layers, one React component per control in `src/ui.tsx`;
`scripts/check-ui.mjs` fails the build on raw `<button>/<input>`, direct
control classes or inline styles). Pages: sign-in, MFA challenge (TOTP or
recovery code), forced MFA enrollment (QR + manual key, one-time recovery
codes), overview (version, mode, disk health, cluster), policy simulator,
account (profile, password change). Verified end to end in Chrome
(Playwright): login, enrollment, re-login with recovery code, reuse refused,
light/dark, mobile; no console errors or CSP violations.
M4d (IAM administration) done — `noglobe-server/src/iam_api.rs`:
`/_noglobe/v1/iam/{users,groups,policies,keys,sessions,policy-check}` (list, create,
delete, enable/disable, admin password reset, MFA reset, attach/detach,
group membership, policy versions, live policy validation, access keys and
service accounts with the secret returned once and sealed under the master
key, session listing/revocation). Every call needs a full session, CSRF on
mutations and the matching `iam:*` permission on the target ARN;
authentication happens before any body parsing or lookup. Extra guards:
only root manages root; no self-delete, self-disable or self-MFA-reset;
deleting a user cascades its access keys; every change is audited
(`iam.change`, `iam.denied`). Console pages: Users (list, create with
generated password, detail with security, policies, groups, access keys,
sessions), Groups, Policies (editor with templates, debounced server-side
validation, read-only built-ins with copy-to-new, version history), My access
keys, sessions on My account. Destructive actions use a typed-name
confirmation dialog. Shared components added to `ui.tsx`: Select, TextArea
(code mode), SearchField, Link, Breadcrumbs, EntityHeader, Toolbar, Chip,
Modal (native `<dialog>`), ConfirmDialog, SecretReveal, Loader. Tests: 5
API integration tests (permissions, root takeover attempts, key sealing and
limits, groups/policies/simulation, sessions; root guard mutation-checked)
and a 13-step Playwright run against the real binary (secret shown once and
gone after closing, typed confirmation, invalid policy blocks save, a
non-admin is refused, revoked session signs the user out, mobile).
M4d (design v3, policy editor, self-service MFA) done. Palette (chosen
by the user): cool neutrals, one steel-blue accent (`--accent`) and a
separate button fill (`--cta`), muted status colours, no gradients or glows; v3 icon,
illustration and logo set. Policies: JSON and Visual views of one document
(statements, Action/NotAction, Resource/NotResource, every condition
operator and key; fed by `/iam/policy-catalogue`), any stored version can be
loaded back into the editor. My account: voluntary TOTP enrollment. Fixed:
a session without a second factor was evaluated as
`aws:MultiFactorAuthPresent=true`, and a user promoted while signed in
without MFA could administer; see security.md §4.
Not yet: inline policies in the API/console, replacing an authenticator.
M4d (OIDC single sign-on) done — ADR-015. `oidc.rs` (discovery, JWKS,
exchange, ID-token checks), `sso.rs` (sign-in, provider administration),
console page "Single sign-on" and sign-in buttons. Tests: 12 integration tests
against a mock provider (forged tokens, account takeover, escalation, key
rotation, throttling; seven protections mutation-checked) and a Chrome run
with the provider on another site. Not tested with a real provider's sign-in
yet. Not implemented: linking an existing user, provider-initiated logout.
M4e done: SigV4 (header, presigned, streaming with trailers), TLS on the S3
listener with certificate reload (`net.rs`).

Moved ahead of the S3 data path: no S3 data operation ever ships without
authentication. New crate `noglobe-iam`. Specification:
`docs/architecture/console-and-iam.md`, ADR-009, ADR-013.

Scope: IAM entities (users, groups, access keys, service accounts, managed
policies) in the control group; policy parser, validator, evaluator and simulator;
SigV4 (header, presigned, streaming); admin API authentication (SigV4 and
session cookies); login with Argon2id and TOTP MFA, sessions, CSRF, lockout;
`noglobe admin bootstrap`; TLS (rustls); audit log sink; security headers.
Admin API moves to `/_noglobe/v1/` on the main port.

**Web console, first pages** (integrated in `noglobed`, served at
`/_noglobe/console/`, ADR-013): login with MFA, password change, sessions,
users, groups, access keys, policies with editor and simulator, audit log,
health dashboard. Console build (`web/console/`) is part of the `noglobed`
build; Playwright E2E and axe accessibility checks join CI.

Acceptance: AWS SigV4 test-suite vectors pass; console E2E: login + MFA,
create a restricted user, that user cannot see or act outside its policy; RFC 6238 vectors pass; policy
property tests (explicit deny wins, session policies only narrow); lockout,
session rotation and expiry tests; CSRF and cookie-flag integration tests;
no endpoint except health is reachable unauthenticated (tested by
enumerating the router).

## M5 — S3 core (+ console buckets and objects)

**Status: done**, except virtual-hosted-style addresses, browser form uploads and
reading a single part. Small objects: ADR-017. Tests: `tests/s3.rs`,
`tests/buckets_api.rs`, AWS CLI and boto3 runs. Not done: Ceph s3-tests, crash
injection for PUT.

New crate `noglobe-s3`. Bucket CRUD, Put/Get/Head/Delete/Copy, ListObjectsV2,
multipart, Range, conditional requests, checksums, bucket policies, inline
small objects, publication protocol end to end. All requests are
authenticated (M4). Console: buckets, object browser, multipart upload,
bucket policy editor.

Acceptance: aws-cli/boto3/rclone smoke suite; selected Ceph s3-tests pass;
crash-injection suite for PUT and multipart (recovery.md §7); RSS stays
bounded while uploading a 10 GiB object; console E2E upload/download.

## M6 — Cluster (ADR-014 phase P2)

**Status: done with one metadata group**, see ADR-016 (HTTP/1.1 and mutual TLS in
`noglobe-server`, no separate crates, configured peers instead of join tokens).
Also done from M7: remote chunks, placement on different nodes, write quorum,
repair queue, lost disks and nodes. Not done: Jepsen-style partition and clock
tests, turning a standalone server into a cluster, scrubbing, draining.

`noglobe-proto`, `noglobe-cluster`: node join with mTLS and join tokens,
membership in the control group, multi-voter Raft for the control group and
the metadata range, Raft transport multiplexed per node pair, range
directory and gateway routing (`NotLeader`/`RangeMoved` retries), leader
leases. Growing a standalone node into a 3-node cluster online. Console:
nodes, disks, Raft group health.

Acceptance: Jepsen-style linearizability tests under partition, node kill
and clock skew; leader failover under load without acknowledged-write loss;
standalone → 3-node growth keeps all data readable.

## M7 — Distributed data path and healing (phase P3)

Remote chunk transport, placement (HRW + failure domains), replication with
write quorum, repair queue, read-repair, scrubbing, disk/node failure
handling, drain, superblock repair command. Console: jobs with progress
(heal, drain, decommission).

## M7.5 — Performance and hardening pass ✅ (2026-12-26)

- [x] Packs, prepared log space, direct writes, shared hashing (ADR-018)
- [x] Memory budgets for uploads; no node is killed with 1 GiB under pressure
- [x] Power failure test (`tests/chaos/power-loss.sh`), node kill test, pressure test
- [x] Attack scripts for the S3 API and the console (`tests/security`)
- [x] Benchmarks against RustFS, MinIO, Garage and SeaweedFS (`bench/`)
- [x] Client libraries for the console API (`clients/`)
- [x] 0.5: libraries with access keys instead of a sign-in, for files, links and administration;
  files that end by themselves (ADR-026)

## M8 — Erasure coding *(done)*

- [x] 2+2 and 4+2 by the number of nodes, write, read, range, degraded read, repair
  (ADR-006; `noglobe-server/tests/cluster.rs`)

## M8.5 — Multi-Raft scale-out (phase P4)

Range split/merge (split rule from data-model §6.2), range-local index
partitioning on split, replica placement and load-based range rebalancing by
the scheduler, batched heartbeats, quiescent idle ranges. Console: range map
and hot-range view.

Acceptance: splits under concurrent writes and LIST lose and duplicate
nothing (linearizability checker); 1000+ ranges per node with bounded idle
CPU and network.

## M9 — S3 completeness

- [x] Versioning, ListObjectVersions, object lock, lifecycle expiration (ADR-020;
  `noglobe-meta/tests/versions.rs`, `noglobe-server/tests/versions.rs`)
- [x] Tags, CORS, notifications, replication between sites (ADR-021;
  `noglobe-server/tests/tags.rs`, `tests/delivery.rs`)
- [ ] Transitions, `partNumber` reads, running the Ceph `s3-tests` suite

## M10 — Encryption at rest

- [x] SSE-S3 per request, bucket or server (ADR-019; `noglobe-server/tests/encryption.rs`)
- [x] SSE-C, several master keys, KMS for the master key (ADR-023; `tests/kms.rs`)
- [ ] SSE-KMS for each bucket

## M11 — Operations

- [x] Background check of all data, rebalancing (ADR-022; `tests/upkeep.rs`)

Open: draining a node, online backup of the metadata, OpenTelemetry tracing export,
SCIM and WebAuthn,
`noglobe` remote admin commands, upgrade fixtures, packaging (deb/rpm, OCI,
systemd).

## M12 — Hardening

Fuzzing (cargo-fuzz targets: superblock, chunk decoder, S3 XML, SigV4
parser, log records), chaos tests, long-running soak, performance tuning
with published methodology.

## Standard verification commands

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Test strategy summary

| Kind | Tooling | From |
|---|---|---|
| Unit | `cargo test` | M1 |
| Property | `proptest` | M1 |
| Integration (in-process, real fs, real sockets) | `tests/` per crate | M1 |
| Crash/failpoint | feature-gated failpoints + harness | M2 |
| Fuzz | `cargo-fuzz` | M2 (decoders), M12 (broad) |
| Compatibility | Ceph s3-tests, SDK smoke tests | M5 |
| Console E2E / accessibility | Playwright, axe | M4 |
| Distributed/linearizability | Jepsen-style harness | M6 (in-process from M3) |
| Chaos | fault-injecting network/disk wrappers | M7 |
| Benchmarks | criterion + macro benchmarks | M2 |
