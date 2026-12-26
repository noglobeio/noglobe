# ADR-019: Encryption at rest

- **Status:** Accepted
- **Date:** 2026-12-26
- Replaces the sketch in ADR-009 and the unused encryption flag of the chunk
  header (ADR-001).

## Context

A stolen or returned disk must not reveal objects. Disk encryption solves that
for the whole machine, but not everybody controls the operating system, and some
rules ask for encryption by the storage system.

## Decision

- **SSE-S3**: the server holds the keys. An object is encrypted if the client asks
  (`x-amz-server-side-encryption: AES256`), if its bucket says so, or if the
  server is configured with `[storage] encrypt = true`.
- **One random 256-bit key per object**, sealed with the master key and bound to
  the object id, stored in the metadata of the object. It is never returned.
- **A key per part**, derived with HKDF-SHA384 from the object key and the random
  id of the first chunk of the part. Uploading a part again never uses a key and a
  nonce twice.
- **AES-256-GCM in frames of 64 KiB**, each with its 16-byte tag. The nonce is the
  number of the frame and marks the last one, so frames cannot be exchanged,
  repeated or cut off unnoticed. A range is read by decrypting the frames it
  touches.
- **Encrypted before anything else.** Digests, copies, shards and the transfer
  between nodes see only ciphertext. Repair and verification need no key.
- Small objects inside the metadata are encrypted in the same way.
- `aws:kms` and keys supplied by the client (SSE-C) are answered with
  `NotImplemented`.

## Alternatives

- *One key for all objects*: simpler, but a limit on the data per key, and no way
  to destroy one object by destroying its key.
- *Encrypting the blocks of a chunk file*: then every node needs the key to
  repair, and data travels in the clear to it.

## Consequences

- **Without the master key encrypted objects are lost.** Nobody can restore them.
- Keys, sizes, dates, types and user metadata of objects are not encrypted.
- 16 bytes more per 64 KiB, and processor time for AES, which modern processors
  have instructions for.
- Changing the master key would mean sealing the object keys again, not the data.
  There is no command for it yet.
