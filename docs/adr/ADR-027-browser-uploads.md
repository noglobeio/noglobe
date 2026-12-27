# ADR-027: Browser uploads and streaming ingest

- **Status:** Accepted
- **Date:** 2026-12-27

## Context

An application can already send someone a file (a download link, ADR-026). The other
direction — letting a visitor's browser upload a file **directly** to noglobe, without the
file passing through the application server and without the application's secret key — is the
S3 **POST upload** (a signed "POST policy" in an HTML form). It is the natural counterpart to
download links.

The blocker is in the storage engine. `objects::put` takes a `Source` whose length is known
before the first byte is written. That length chooses inline vs. chunked storage, the chunk
size, the durability policy, the memory reservation, and — for an encrypted bucket — the
number of frames the sealer will produce. A browser multipart form does **not** declare the
length of its file field; it is known only when the stream ends. Buffering the whole file to
learn its length would break bounded memory for large uploads.

Every existing upload path (PutObject, UploadPart, even `aws-chunked`) declares its length up
front, so the engine has never had to ingest a stream of unknown length.

## Decision

**Peek the first buffer, then decide.**

1. Read the incoming stream into one buffer of at most `PEEK` bytes (one chunk, 8 MiB).
2. If the stream **ends within `PEEK`**, its exact length is now known. Hand it to the
   existing `objects::put` unchanged, as a normal in-memory `Source`. Inline storage, the
   small-object pack, encryption and the durability policy all work exactly as today. This is
   the common case for browser uploads (avatars, documents, photos are almost always small).
3. If the stream **exceeds `PEEK`**, store it as a chunked object of unknown length:
   - the already-streaming writer (`store` → `Sink`) consumes the buffered bytes and then the
     rest of the stream, flushing one chunk at a time and counting the size as it goes;
   - the chunk size is the default (`MIN_CHUNK`), and the durability policy is chosen from a
     size *hint* — the `content-length-range` maximum the POST policy declared — not the exact
     length;
   - memory stays bounded: at most one `PEEK` buffer plus one chunk in flight.

Encryption of a **large** unknown-length upload is out of scope for the first version: a
bucket with default encryption accepts browser uploads only up to `PEEK` (where the length is
known). Larger encrypted uploads keep using PutObject or multipart. Small uploads to an
encrypted bucket are unaffected.

**POST uploads** are then built on this:

- `("POST", Target::Bucket(_))` parses `multipart/form-data` (streaming), reads the fields
  before the file, verifies the Base64 **POST policy** signature with the normal signing key,
  enforces its `expiration` and conditions (`eq`, `starts-with`, `content-length-range`), and
  streams the file field into the ingest above. `content-length-range` is enforced while
  streaming and aborts a file that grows past its maximum.
- The response honours `success_action_status` and `success_action_redirect`, else `204`.

## Consequences

- Large uploads of unknown length become possible; this also lays the groundwork for a future
  chunked-`PUT` without a declared length.
- The common browser upload (a small file) takes the existing, well-tested path untouched.
- The engine's most critical path changes, so the streaming ingest ships as its own PR with
  heavy testing (0 B, just under and over `PEEK`, multi-chunk, a stream that fails mid-way
  publishes nothing, memory stays bounded) before the POST endpoint is built on it.
- **First version:** a POST upload is buffered in memory and stored through the existing
  known-length path, so it is capped at 64 MiB (larger files use PutObject or multipart); the
  peek-then-stream ingest above raises that cap and is the next step. No per-part checksums for
  a POST upload beyond the whole-object ETag.
