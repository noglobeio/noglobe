# ADR-023: Master keys, key management service, keys of the client

- **Status:** Accepted
- **Date:** 2026-12-26

## Decision

**The key file can have several master keys**, one of which is active and seals
everything new. Changing the key takes two steps, adding and activating, with the
file copied to all nodes after each: a node never meets a key that it does not have.
Old keys stay, because what was sealed with them is not sealed again.

**A key management service can wrap the keys in the file** (the transit engine of
Vault or OpenBao). The file alone is then worth nothing. The service is asked when a
node starts and not for every object: it does not slow down requests and may be away
while the nodes run. The price is that a node that runs has the key in its memory.

**Keys of the client (SSE-C)** seal the random key of the object in place of the
master key. They are used for one request, never stored and only accepted over HTTPS.
The master key does not open such an object. Its ETag is not the MD5 of the content,
which would confirm a guess.
