# ADR-015: Single sign-on with OpenID Connect

- **Status:** Accepted
- **Date:** 2026-12-26
- **Refines:** ADR-013 (console and identity)

## Context

Organizations want people to use their existing accounts. Requirements from
the user: OIDC sign-in, configured in the console by root or by an
administrator holding a dedicated permission; root keeps its local login.

## Decision

1. **OpenID Connect, Authorization Code flow with PKCE (S256), `state` and
   `nonce`.** noglobe is the relying party; no implicit or hybrid flow, no
   SAML, no LDAP.
2. **Configuration is metadata, not a file.** `IdentityProviderRecord` lives in
   the control keyspace (Raft), so every node sees the same providers. The
   client secret is sealed with the master key and bound to provider id *and*
   issuer; it is write-only, and changing the issuer requires entering it
   again, so it can never be sent to another server.
3. **Permission `admin:ConfigureIdentity`.** Saving a provider also requires
   `iam:AddUserToGroup` on every local group it can hand out and
   `iam:CreateUser` if it creates users. Configuring sign-in therefore gives
   nobody more than they could already grant.
4. **Provider groups map to local groups; policies attach to local groups.**
   Memberships are synchronized at each sign-in. Only memberships added by
   sign-in are removed by it; those added by an administrator stay. A group
   that a provider maps to cannot be deleted.
5. **An identity is `issuer` + `sub`, linked to one local user.** Existing
   users are never matched by name or e-mail address: a clash is refused. The
   user name claim is used once, at creation. Root can never sign in this way.
   Deleting a user deletes the link.
6. **Someone without a mapped or default group gets no account.**
7. **The provider replaces the password, not the second factor.** Whoever may
   use `iam:*` or `admin:*` still needs a noglobe MFA device; `amr`/`acr`
   claims are ignored. A provider compromise alone does not give
   administration rights to accounts that already have a device.
8. **The sign-in in progress is stored in the browser**, sealed, in
   `__Host-noglobe_sso` (10 minutes, HttpOnly, `SameSite=Lax`, bound to the
   provider id). Unfinished sign-ins cost the server no storage. The session
   cookie stays `SameSite=Strict`.
9. **The redirect address comes from `auth.public_url`.** Without it, only a
   loopback `Host` is accepted; a foreign `Host` header is never used.

## Token and network rules

- Signatures: EdDSA, ES256/384, PS256/384/512, RS256/384/512. `none` and HMAC
  are refused; RSA keys below 2048 bits are ignored. RS256 is accepted because
  most providers use it by default.
- Checked: `iss` (exact), `aud`, `azp`, `exp`, `iat`, `nbf`, `nonce`, `sub`;
  60 s clock tolerance; RFC 9207 `iss` parameter when announced; `sub` of the
  userinfo answer.
- Discovery and keys are cached for one hour; an unknown key id refetches the
  keys at most every 30 s.
- Outbound requests: HTTPS with the operating system's trust store (an
  internal CA installed there works), plain HTTP only to loopback, no
  redirects, 10 s timeout, 1 MiB limit, 16 at a time. Private addresses are
  allowed, because company providers usually have one; only holders of
  `admin:ConfigureIdentity` choose the address.

## Consequences

- New dependencies: `reqwest` (rustls) and `jsonwebtoken`, both on
  `aws-lc-rs`; building needs a C compiler.
- A person removed at the provider keeps an open session until it ends (idle
  30 min, at most 12 h by default) and keeps their access keys. Disabling the
  user in noglobe ends sessions at once. Provider-initiated logout and SCIM are
  not implemented.
- A user has at most one external identity, and an existing local user cannot
  be linked to one yet.

## Alternatives

| Option | Why not |
|---|---|
| Trust `amr`/`acr` for MFA | Values differ per provider and are easy to misconfigure; may be added later as an explicit per-provider choice |
| Match by verified e-mail address | Whoever controls the address at the provider would take over the local account |
| Attach policies directly from a claim (MinIO style) | Permissions would not be visible or editable in noglobe |
| Keep the pending sign-in in Raft | Anonymous requests would cause metadata writes |
