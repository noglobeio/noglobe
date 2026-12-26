# Web Console, Authentication and IAM

> Status: **specification**. Nothing here is implemented yet. Implementation:
> IAM, policies, login, admin authentication and the first console pages in
> **M4**; every later milestone adds its own console pages (see roadmap).
> The console is compiled into `noglobed` and served by every node on the S3
> port under `/_noglobe/console/`; the admin API is at `/_noglobe/v1/`. Decision record: ADR-013; security baseline:
> `security.md`.

## 1. Principles

1. **One identity, one policy engine.** S3 clients, the admin API, the CLI
   and the console all authenticate to IAM principals and are authorized by
   the same evaluator.
2. **Least privilege by default.** New users have no permissions. Default
   deny; explicit deny wins.
3. **No default credentials, no silent privilege.** Bootstrap is explicit
   and local; root use is audited and discouraged after setup.
4. **Everything security-relevant is audited**: logins (success and failure),
   MFA changes, key creation and deletion, policy changes, session
   revocation.
5. **The console is a client, not a backdoor.** It only calls `/_noglobe/v1` endpoints,
   which enforce policy per request.

## 2. Identity model

| Entity | Fields (summary) | Notes |
|---|---|---|
| `User` | id, name, status (active/disabled), created, console password hash (optional), MFA devices, groups, attached policies, inline policies, tags | `root` is a user flagged `is_root` |
| `Group` | id, name, attached policies, inline policies | |
| `AccessKey` | access key id (20 chars, `NK...`), encrypted secret, owner (user), status, created, last used, expiry (optional) | max 2 active per user (rotation) |
| `ServiceAccount` | an access key with its own *session policy* that can only narrow the parent's permissions | for apps and CI |
| `Policy` (managed) | id, name, version history (immutable versions), default version, document | built-ins are read-only |
| `MfaDevice` | type (TOTP; later WebAuthn), encrypted secret, created, last used | |
| `Session` | sha256(token), user, created, last seen, expires, IP, user agent, MFA satisfied | |
| `IdentityProvider` | OIDC issuer, client id, sealed client secret, claims, provider group → local groups | ADR-015; needs `admin:ConfigureIdentity` |
| `ExternalIdentity` | issuer + subject → local user, memberships added by sign-in | at most one per user; removed with the user |

Credential storage:
- Console passwords: **Argon2id** (m = 64 MiB, t = 3, p = 1, 16-byte salt),
  parameters stored with the hash so they can be raised later.
- Access key secrets and TOTP secrets: AES-256-GCM under the cluster master
  key (SigV4 and TOTP need the plaintext at verification time).
- Session tokens: only SHA-256 digests are stored.

## 3. Policy language

A documented subset of AWS IAM JSON, so existing knowledge and tools carry
over.

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Sid": "ReadReports",
      "Effect": "Allow",
      "Action": ["s3:GetObject", "s3:ListBucket"],
      "Resource": ["arn:noglobe:s3:::reports", "arn:noglobe:s3:::reports/*"],
      "Condition": { "Bool": { "aws:SecureTransport": "true" } }
    }
  ]
}
```

- Elements: `Version`, `Statement`, `Sid`, `Effect`, `Action`/`NotAction`,
  `Resource`/`NotResource`, `Principal`/`NotPrincipal` (bucket policies
  only), `Condition`.
- Resources: `arn:noglobe:s3:::bucket[/key]`, `arn:noglobe:iam:::user/NAME`,
  `group/NAME`, `policy/NAME`, `arn:noglobe:admin:::*`. `arn:aws:s3:::` is
  accepted as an alias for compatibility with existing bucket policies.
- Actions: `s3:*` (AWS names, e.g. `s3:PutObject`), `iam:*`
  (`iam:CreateUser`, `iam:CreateAccessKey`, `iam:AttachUserPolicy`, ...),
  `admin:*` (`admin:ServerInfo`, `admin:ReadMetrics`, `admin:ReadAudit`,
  `admin:ManageSessions`, `admin:ManageTopology`, `admin:RunJobs`, ...),
  `console:Login`.
- Conditions (v1): `StringEquals/NotEquals/Like/NotLike`, `Bool`,
  `IpAddress/NotIpAddress`, `DateGreaterThan/LessThan`,
  `NumericLessThanEquals`; keys `aws:SecureTransport`, `aws:SourceIp`,
  `aws:CurrentTime`, `aws:MultiFactorAuthPresent`, `aws:username`,
  `s3:prefix`, `s3:delimiter`, `s3:max-keys`, `s3:x-amz-server-side-encryption`.
  Variables: `${aws:username}`.
- **Unknown elements, actions or condition operators are rejected when the
  policy is saved**, with a precise error. They are never silently ignored.
- Evaluation: collect the identity's policies (user, groups, service-account
  session policy) and the bucket policy. Any matching explicit Deny → deny.
  Otherwise any Allow → allow (session policies intersect). Otherwise deny.
- Size limits: 6 KiB per managed policy, 20 KiB per bucket policy (as in AWS).

Built-in managed policies: `ReadOnly`, `ReadWrite`, `WriteOnly`,
`ConsoleAdmin` (everything except root-only actions), `StorageAdmin`,
`IamAdmin`, `SecurityAudit` (reads everything about identities, changes
nothing), `Diagnostics` (info, metrics, audit read).

The session answer lists the `iam:*` and `admin:*` actions that work for the
user on at least one resource (`permissions`). The console builds its menu and
buttons from this list, never from policy or role names. It is a convenience;
`authorize_admin` decides about every call.

**Policy simulator**: `POST /_noglobe/v1/iam/simulate` evaluates
`(principal, action, resource, context)` and returns the decision plus the
matching statements. Exposed in the console and the CLI.

## 4. Login and sessions

```
browser ──POST /_noglobe/v1/auth/login {user, password}────────────────▶ noglobed
        ◀── 200 {mfa_required: true, challenge} or session cookie
        ──POST /_noglobe/v1/auth/mfa {challenge, totp}─────────────────▶
        ◀── Set-Cookie: __Host-noglobe_session=<token>; Secure; HttpOnly; SameSite=Strict; Path=/
            + body {csrf_token}
```

- Password and MFA verification run in constant time with respect to user
  existence (a dummy hash is checked for unknown users). Responses use one
  generic error ("invalid credentials").
- Brute-force protection: per-account and per-source-IP exponential backoff;
  temporary lockout after 10 failures in 15 minutes (configurable). Lockouts
  are audited and visible to admins.
- MFA: TOTP (SHA-1, 6 digits, 30 s, ±1 step, replay of a used code
  rejected), 10 single-use recovery codes stored hashed. Required for users
  with `iam:*` or `admin:*` actions unless an admin explicitly disables the
  requirement (audited).
- Sessions: idle 30 min, absolute 12 h (configurable); token rotated after
  login, MFA and password change; all sessions revoked on password change,
  user disable, or admin action. A sessions page lists active sessions with
  a "revoke" action.
- CSRF: SameSite=Strict cookie, plus an `X-CSRF-Token` header that must match
  the session's token on every non-GET request, plus an `Origin` check.
- Password policy (NIST SP 800-63B): minimum 12 characters, maximum 256,
  no composition rules, checked against a bundled list of common passwords.
- Programmatic admin access (CLI, automation) uses SigV4 with access keys,
  not cookies.

Single sign-on (ADR-015):

```
console ──POST /_noglobe/v1/auth/sso/{id}/start──▶ {authorization_url} + sealed Lax cookie
browser ──▶ provider ──▶ GET /_noglobe/v1/auth/sso/{id}/callback?code&state
        ◀── 303 /_noglobe/console/ + session cookie   (or ?sso_error=<code>)
```

After the callback the same rules as after a password apply: `console:Login`
is required, and a second factor (or its enrollment) for administrators.
Users without a password set up MFA voluntarily only within 5 minutes after
signing in, since there is no password to ask for.

## 5. HTTP security for the console

- TLS required unless bound to loopback; HSTS when TLS is on.
- `Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'`
- `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`,
  `Permissions-Policy` locked down, `Cache-Control: no-store` on API
  responses.
- Object downloads and previews use short-lived presigned URLs issued for
  the logged-in user (the console never holds long-lived keys). Previews are
  served with `Content-Disposition: attachment` unless the content type is on
  a safe allowlist, to prevent stored XSS via uploaded HTML or SVG.
- Uploads: browser-side multipart through presigned part URLs, with progress,
  resume and abort.

## 6. Console features

| Area | First release of the page (milestone) | Later |
|---|---|---|
| Auth (M4) | Login, logout, TOTP enrolment, recovery codes, password change, session list | WebAuthn |
| Dashboard (M4) | Health, version, capacity, disks and their state, recent errors | Charts from Prometheus |
| Buckets (M5) | List, create, delete (typed-name confirmation), versioning toggle, bucket policy editor | Lifecycle, CORS, encryption, object lock, quotas |
| Objects (M5) | Browse by prefix, upload (multipart, drag and drop), download, delete, metadata view, versions | Tags, restore version |
| IAM (M4) | Users, groups, access keys (secret shown once), service accounts, managed policies with JSON editor and live validation, **policy simulator** | Policy diff and version history UI |
| Audit (M4) | Searchable audit log (who, what, when, result) | Export, SIEM forwarding |
| Cluster (M6/M7) | Nodes, disks, Raft group health, range map; drain, decommission, heal and rebalance jobs with progress | Capacity forecasting, multi-site view |

UX requirements: destructive actions require typing the resource name;
secrets are shown once with copy-to-clipboard; every error shows the request
id; WCAG 2.1 AA accessibility; i18n from day one (English and Azerbaijani);
dark and light themes.

## 7. Test plan

- Policy engine: table-driven tests against documented AWS evaluation
  semantics; property tests (explicit deny always wins, adding an Allow never
  removes access, a session policy never widens access).
- Auth: unit tests for Argon2id, TOTP (RFC 6238 test vectors), lockout and
  backoff, session expiry and rotation; integration tests for CSRF, cookie
  flags and security headers.
- Console: Playwright end-to-end tests (login with MFA, create a user with a
  policy, verify that user cannot see other buckets, upload and download).
- Security review before the first release that exposes the console beyond loopback: OWASP ASVS L2 checklist and a
  dependency audit (`cargo deny`, `npm audit`).
