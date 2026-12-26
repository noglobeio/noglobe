# ADR-025: Public objects and links

- **Status:** Accepted
- **Date:** 2026-12-26

## Context

Every request had to be signed. People want to send somebody a file, or show images on a
web page. S3 has three ways for that: access control lists, a bucket policy with
`"Principal": "*"`, and presigned addresses. Lists and policies are the best known cause
of data that became public by accident. Presigned addresses last seven days at most, need
a tool, and cannot be taken back one by one.

## Decision

1. **Public is a state of its own, not a policy.** An object, a folder or a bucket is made
   public explicitly, in the console or through its API. `"Principal": "*"` keeps meaning
   every signed-in user, so no policy that exists makes anything public. ACLs stay
   unsupported.
2. **Visitors read, nothing else.** `GET` and `HEAD` of the current version of an object.
   No listings, old versions, tags or uploads. Parameters that change the answer
   (`response-content-type`) are ignored, so nobody can send others an address of our
   server that shows a file as something else.
3. **A `Deny` always wins**, also over public. Conditions work as for everybody else.
4. **Links** open one object until they end, at most 366 days. They have 192 random bits.
   The server stores them encrypted with the master key, so their creator can copy them
   again. A link is worth what its creator may read at the moment it is used: it stops when
   the user is disabled, deleted or loses the permission.
5. **Permissions.** A link needs `s3:GetObject`. Making one object public also needs
   `s3:PutObjectAcl`; a folder or a bucket also needs `s3:PutBucketPolicy`.
6. **One record for each entry** in the metadata, so two people who change something at the
   same time do not overwrite each other. Deleting a bucket deletes them all.
7. `sharing = false` in the configuration switches everything off, also what exists.

## Consequences

- An object is public by its name. If it is replaced, the new one is public too.
- Whether something is public costs one lookup for each folder above it, and only for
  requests without a signature. Signed requests cost what they did.
- S3 tools cannot make anything public: `put-object-acl` answers `501 NotImplemented`.
- Links reach the server's log of a proxy like any other address. They should end.
