# ADR-020: Versioning, object lock and lifecycle rules

- **Status:** Accepted
- **Date:** 2026-12-26

## Decision

**Versions**

- The version id is the id of the object's data, which exists already. A delete
  marker gets its id from the time and the position in the log, so every node
  computes the same one. An object written while versioning is off or suspended is
  the version `null`.
- Versions are stored next to each other, newest first. The current one is the
  first, found with one step, whether an object has one version or thousands.
  Listing objects jumps over long histories.
- A bucket that never had versioning keeps no additional index and pays nothing.
- "Restore" writes the old version again as a new one, as S3 users do with a copy.

**Object lock**

- Retention and legal hold are checked where a deletion is applied: inside the
  replicated state machine, not in the request handler. Every node and every way to
  delete, lifecycle rules included, meets the same check.
- Governance retention can be bypassed with `s3:BypassGovernanceRetention` and the
  header. Compliance retention can be extended and never shortened, not by root
  either.
- The time of the check is that of the leader's proposal. A clock that is wrong
  by hours could end a retention early: run a time service.

**Lifecycle**

- The leader looks through buckets with rules once a day after midnight UTC, and
  within a minute after rules changed. Ages count from the next midnight, as in S3.
- The scan only proposes. The commit examines each version again, so an object
  that was replaced in the meantime is not deleted.
- Filters by prefix and size. Rules with tags or transitions to other storage
  classes are refused, because neither exists here.

**Mixed versions.** These settings are refused as long as a node runs an older
version, because it would not follow them.

## Alternatives

- *Versions as separate keys with a suffix*: no change to the metadata, but every
  listing has to filter them out.
- *Checking locks in the S3 layer only*: the console, repair and lifecycle rules
  would each need the check, and one of them would be forgotten.

## Consequences

- Every overwrite in a versioned bucket needs space until a rule or a person
  deletes the old version.
- MFA delete is not implemented.
