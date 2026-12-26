# ADR-026: Files that end, long links, and keys for administration

- **Status:** Accepted
- **Date:** 2026-12-26

## Context

A typical application makes a file for one person and sends them a link: a bank statement, an
invoice, an export. It needs three things that were missing or awkward.

- **The file must not stay for ever.** Lifecycle rules delete by age, for a whole prefix, once
  a day. An application that knows how long this file is needed cannot say so.
- **The link must work without an account, longer than a week.** Presigned addresses end after
  seven days at most. Share links last longer, but each one is a record in the metadata, there
  are at most 1000 in a bucket, and only the console made them.
- **The libraries signed in like a person:** name, password, second factor, then a session to
  close. A job has no second factor and nothing to log out from.

## Decision

1. **`x-noglobe-expires-in: <seconds>`** on `PUT`, on `CreateMultipartUpload` and on a copy, from
   60 seconds to 3650 days. The server stores the moment, not the duration, and returns it as
   `x-noglobe-expires-at`, and as `x-amz-expiration` for S3 tools.
2. **From that moment nobody can read the object**: every read compares the time. The leader
   deletes such objects every ten seconds, found through an index ordered by time, so the work
   depends on what ends and not on what is stored. If the cluster is behind, objects are gone for
   readers anyway.
3. **It ends like a deletion by a lifecycle rule**, through the same replicated command: the
   leader names the exact version, and a newer one is never touched. In a versioned bucket only
   this version goes; an older one does not come back as the current one, because that would
   show a file that somebody had replaced. **A lock is stronger:** a locked version is hidden
   but stays until its lock ends.
4. **The end belongs to a version.** A new upload under the same name has its own, or none. A
   copy or a restored version stays, unless told otherwise. A replica gets what is left.
5. **Presigned `GET` and `HEAD` last up to 366 days**; everything that writes keeps the limit of
   seven. They are computed by the application, cost the server nothing, and there may be any
   number of them. They end early when the file is deleted, or the key or its owner is disabled.
   People who open an ended one in a browser see a page and not XML.
6. **The management API accepts access keys**, signed as for S3, with the digest of the body.
   A signature cannot be sent by a page of another site, so these requests need no CSRF token.
7. **Keys do not become more powerful by this.** What an S3 key exists for, it can do here too:
   buckets and what is in them. People and the deployment (`iam:`, `admin:`) need a key with a
   **policy of its own** that names the actions; `*` alone is not enough, because many keys for
   files have it. Nobody can make a key with rights that they lack themselves.
   Such a key cannot manage its own user, cannot hand out or take over rights that it lacks
   itself, and nothing that belongs to a session works with a key: passwords, second factors,
   sign-out.
8. **The libraries have two classes and no login**: one for files and links, one for
   administration. They sign each request. [One contract](../../clients/DESIGN.md) for all nine.

## Alternatives

- **A shorter interval for lifecycle rules.** They look at every object of a bucket; an index by
  time looks only at those that end.
- **Tags with a rule for each period.** Works today, but needs a rule for each period, counts in
  days, and leaves objects readable until the rule runs.
- **A stored link for each file.** Can be ended one by one, but a million statements a month are
  a million records that serve nobody after the first download.
- **Tokens for administration.** A second kind of secret with its own storage, rotation and
  revocation, for what access keys do already.

## Consequences

- A link is a bearer secret: whoever has it can open the file. It should live as short as the
  case allows and go only to the person it is for. Where that is not enough, the application
  has to check who asks and make a link for a few minutes.
- A presigned link cannot be ended alone: delete the file, or disable the key, which ends all
  links of this key. Each application should have a key of its own.
- An older server does not know the header and would keep such a file for ever. In a cluster it is
  refused until every node has the new version.
- The clocks of the nodes matter: a leader whose clock is ahead deletes early. Nodes must
  synchronise their time, as SigV4 requires already.
