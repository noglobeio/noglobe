# ADR-021: Events, notifications and replication

- **Status:** Accepted
- **Date:** 2026-12-26

## Decision

**An event is part of the change it describes.** The state machine writes it in the
same transaction, into a queue for each rule. A change without its event, or an
event without its change, cannot exist, whatever fails. A bucket without rules
writes nothing.

**The leader delivers.** Events of one key are sent in order, of different keys at
the same time. An event leaves its queue when the receiver has confirmed it, so it
arrives at least once. While a receiver does not answer, it is tried again after
1 second, later every minute, for up to 7 days. What the receiver refuses for good
is logged as an error and dropped.

**A queue has at most a million events.** Replication that loses events for this
reason sends all objects of the bucket again. A web hook cannot do that; the
number of lost events is shown.

**Only administrators define receivers.** Whoever may change a bucket names one of
them. Otherwise everybody with a bucket could make the server send requests into
the internal network. Credentials are sealed with the master key and bound to the
address, so that changing the address does not send them somewhere else.

**Replication sends the newest state of a version**, with the sizes of its parts, so
that the ETag stays the same. Deleting a version for good is not repeated: the
other site keeps what was deleted by mistake. Copies cause no events, so two sites
can replicate to each other. If both change the same key at the same time, the
copy that arrives last wins on each side, and they can differ until the next write.

## Consequences

- Replication is asynchronous: a site that burns down takes the last seconds along.
- Objects with a key of the client (SSE-C) cannot be read by the server and are
  not replicated.
