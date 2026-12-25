# ADR-013: Web console, login and identity

- **Status:** Accepted (frontend framework: Proposed default, may be overridden)
- **Date:** 2026-12-25

## Context

The product needs a first-class web console with proper security: login,
MFA, sessions, users/groups, access keys and policies. A console is the
largest attack surface an operator exposes. It must never become a way
around IAM, and it must not ship before authentication exists.

## Decision

1. **One identity system for S3 and console.** Console users are IAM users.
   Every console action is authorized by the same policy engine as S3
   requests, as the logged-in user. The console has no privileged back
   door: it cannot do anything the user could not do with their own keys.
2. **The console is part of the server, not a separate product.** It is
   compiled into `noglobed` (assets embedded at build time: one artifact, no
   CDN, works air-gapped) and served by **every node on the same port** as
   S3, under the reserved prefix `/_noglobe/console/`. It talks only to the
   versioned admin API at `/_noglobe/v1/...` on the same origin. S3 bucket
   names cannot contain `_`, so the prefix never collides with path-style
   S3 requests; virtual-hosted requests are dispatched by `Host` first.
   There is no console process or service to deploy. In a cluster, any node
   serves the full cluster view, because the admin API routes to the control
   group and range leaders (ADR-014). Operators who want network separation
   can additionally bind the admin API and console to a dedicated listener
   (`[admin] listen`); that is optional, not the default.
3. **Frontend stack (proposed default): TypeScript + React + Vite**, in
   `web/console/`, with a strict CSP and no third-party runtime origins.
4. **Login**: username + password (Argon2id) + **TOTP MFA** (RFC 6238);
   MFA can be required by cluster setting and is required by default for
   users holding admin actions. WebAuthn/passkeys and OIDC SSO
   (Keycloak, Entra ID, Google; auth code + PKCE) follow.
5. **Sessions**: server-side, opaque 256-bit tokens, stored hashed; cookie
   `__Host-noglobe_session` (`Secure; HttpOnly; SameSite=Strict; Path=/`);
   idle timeout 30 min, absolute 12 h; rotated on login and privilege change;
   revocable per session and per user. **No JWTs in browser storage.**
6. **No default credentials, ever.** Bootstrap is an explicit local command
   (`noglobe admin bootstrap`), which prints a one-time root password and
   forces a change plus MFA enrolment at first login.
7. The console requires TLS unless the listener serving it is bound to loopback.
8. **Built with the features, not after them.** The first console pages
   (login, MFA, users, groups, keys, policies, sessions, audit, health) ship
   in M4 together with IAM. From then on **every milestone ships its console
   pages alongside its API** (buckets and objects in M5, cluster nodes and
   disks in M6, healing and drain jobs in M7, and so on). Until
   authentication exists, nothing except health is mounted on the public port.

## Alternatives (frontend)

| Option | Pros | Cons |
|---|---|---|
| **React + TypeScript** (default) | Mature ecosystem: accessible component libraries, code editor for policy JSON, upload tooling, testing (Playwright); easy to hire for | Second language and toolchain (Node) in the build |
| Leptos / Yew (Rust → WASM) | Single language; types shared with the server | Smaller ecosystem, fewer accessible component libraries, larger WASM bundles, framework churn |
| Server-rendered (askama + htmx) | All Rust; minimal JS; very small attack surface | Weaker for rich interactions (object browser, multipart upload progress, policy editor) |

If an all-Rust build is preferred, Leptos is the fallback. The admin API
contract (OpenAPI, generated from Rust types) keeps the frontend replaceable.

## Consequences

- An OpenAPI spec for `/_noglobe/v1` is generated from the server and the console's
  TypeScript client is generated from it, so the console cannot drift from
  the API.
- CI adds a Node build step and Playwright end-to-end tests for the console.
- Details: `docs/architecture/console-and-iam.md`.
