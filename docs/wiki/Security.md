# Security

## What protects what

| | |
|---|---|
| Passwords | Argon2id (64 MiB), at least 12 characters, checked against a list of common ones |
| Second factor | TOTP, required for administrators; each code works once |
| Sessions | random 256-bit tokens in a `Secure`, `HttpOnly`, `SameSite=Strict` cookie; only a hash is stored |
| Changes from a browser | CSRF token and `Origin` check |
| Access keys, TOTP and OIDC secrets | AES-256-GCM, sealed with keys derived from the master key |
| S3 requests | Signature version 4, compared in constant time |
| S3 connections | TLS 1.2 or 1.3 with post-quantum hybrid key exchange, if you configure a certificate |
| Between nodes | mutual TLS 1.3 with the cluster's own authority; a node without its certificate is refused |
| Objects on disk, if turned on | AES-256-GCM with a random key per object, sealed with the master key ([details](../adr/ADR-019-encryption-at-rest.md)) |
| Objects against deletion | [object lock](Buckets-and-objects.md#object-lock), checked by every node |
| Stored data | CRC32C for each block and BLAKE3 for each chunk, checked on reading and again every [30 days](Configuration.md#storage) |
| Files of the server | readable only for the account it runs as |
| Uploaded files in the browser | served in a sandbox, so scripts in them do not run |

**Objects are encrypted on disk only if you turn it on**, for a bucket or for the
[whole server](Configuration.md#storage). Names, sizes and metadata of objects are
never encrypted, so use disk encryption (LUKS) as well if a stolen disk is a
concern.

## Changing the master key

New secrets and object keys are sealed with the active key. Old ones stay in the file,
because what they have sealed can only be opened with them: **never remove a key**.

1. `noglobe admin master-key add --config FILE`
2. Copy the file to every node and restart the nodes one after the other.
3. `noglobe admin master-key activate 2 --config FILE`
4. Copy and restart again, and back up the file.

In a standalone server one restart at the end is enough.

## Checklist before going live

- [ ] TLS configured, or the port reachable only through a TLS proxy
- [ ] `[admin]` listener reachable only for monitoring
- [ ] Cluster port reachable only between the nodes
- [ ] Master key backed up, mode 0600, not on a data disk
- [ ] `ca.key` stored offline
- [ ] Root has no access keys; a second administrator exists
- [ ] Every application has its own service account with the least rights
- [ ] Links in mails live as short as the case allows, and the files behind them end too
- [ ] Logs collected; events with target `audit` kept
- [ ] The server runs as its own user, not as root
- [ ] The **Security center** shows nothing under "Fix now"

## Reporting a problem

Please do not open a public issue for a security problem. Use "Report a
vulnerability" on the repository's **Security** page.
