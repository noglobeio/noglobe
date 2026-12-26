//! Queues of events: what notifications and replication still have to do.
//!
//! A change of an object and its events are one transaction, so a change that
//! was confirmed is never forgotten, whichever node fails. The leader takes
//! events from a queue and removes them once they are delivered; after a
//! failure an event can therefore be delivered twice, but not left out.
//!
//! Every target has a queue of its own: one that is down holds up nothing
//! else. A queue is limited; how many events did not fit is counted.

use std::cell::Cell;
use std::io;

use noglobe_core::id::VersionId;
use noglobe_core::manifest::{ObjectVersion, VersionBody};
use noglobe_core::name::{BucketName, ObjectKey};
use noglobe_core::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::apply::{Kv, del, get, put};
use crate::command::{CommandError, CommandResult, Outcome, Setting};
use crate::keys;

pub type QueueId = [u8; 16];

/// Most events that wait for one target.
pub const MAX_QUEUE: u64 = 1_000_000;

/// Tells the commit that an object is a copy; not stored.
pub const COPIED: &str = "x-noglobe-copied";
/// Marks objects that came from another deployment. They cause no events, so
/// two deployments can replicate to each other.
pub const REPLICA: &str = "x-amz-replication-status";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventKind {
    Put,
    Copy,
    Multipart,
    /// A version, or the object of a bucket without versioning, is gone.
    Deleted,
    MarkerCreated,
    /// The same, by a lifecycle rule.
    Expired,
    ExpiredMarker,
    TagsSet,
    TagsRemoved,
    /// Not a change: the object existed before its bucket was replicated.
    Existing,
}

impl EventKind {
    /// Its bit in [`Route::kinds`].
    #[must_use]
    pub fn bit(self) -> u32 {
        1 << self as u32
    }
}

/// Which events of a bucket go into a queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    /// The setting the route is part of, and is replaced with.
    pub setting: Setting,
    pub queue: QueueId,
    pub kinds: u32,
    pub prefix: String,
    pub suffix: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub kind: EventKind,
    pub bucket: BucketName,
    pub key: ObjectKey,
    pub version: Option<VersionId>,
    /// Position of the version among those of its key.
    pub seq: u64,
    pub at: Timestamp,
    pub size: u64,
    pub etag: String,
}

/// Orders the events of a queue: log index and number within its command.
pub type EventId = (u64, u32);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueState {
    pub waiting: u64,
    /// Events that did not fit since the queue was empty.
    pub lost: u64,
}

/// The log entry that is being applied.
pub(crate) struct Entry {
    pub index: u64,
    /// Cause no events.
    pub quiet: bool,
    next: Cell<u32>,
}

impl Entry {
    pub fn new(index: u64, quiet: bool) -> Self {
        Self {
            index,
            quiet,
            next: Cell::new(0),
        }
    }
}

fn add(kv: &mut Kv<'_>, entry: &Entry, queue: QueueId, e: &Event) -> io::Result<()> {
    let key = keys::queue_state(&queue);
    let mut s = get::<QueueState>(kv, &key)?.unwrap_or_default();
    if s.waiting >= MAX_QUEUE {
        s.lost = s.lost.saturating_add(1);
        return put(kv, &key, &s);
    }
    let n = entry.next.replace(entry.next.get().saturating_add(1));
    put(kv, &keys::queued(&queue, (entry.index, n)), e)?;
    s.waiting += 1;
    put(kv, &key, &s)
}

/// Queue an event for everyone who wants to know.
pub(crate) fn emit(
    kv: &mut Kv<'_>,
    entry: &Entry,
    kind: EventKind,
    v: &ObjectVersion,
    seq: u64,
    at: Timestamp,
) -> io::Result<()> {
    if entry.quiet {
        return Ok(());
    }
    let Some(routes) = get::<Vec<Route>>(kv, &keys::routes(&v.bucket))? else {
        return Ok(());
    };
    let (size, etag) = match &v.body {
        VersionBody::Data(d) => {
            if d.headers.get(REPLICA).is_some_and(|s| s == "REPLICA") {
                return Ok(());
            }
            (d.size(), d.etag.clone())
        }
        VersionBody::DeleteMarker => (0, String::new()),
    };
    let e = Event {
        kind,
        bucket: v.bucket.clone(),
        key: v.key.clone(),
        version: v.version_id,
        seq,
        at,
        size,
        etag,
    };
    for r in routes {
        let k = v.key.as_str();
        if r.kinds & kind.bit() != 0 && k.starts_with(&r.prefix) && k.ends_with(&r.suffix) {
            add(kv, entry, r.queue, &e)?;
        }
    }
    Ok(())
}

pub(crate) fn finish(
    kv: &mut Kv<'_>,
    queue: QueueId,
    done: &[EventId],
) -> io::Result<CommandResult> {
    let key = keys::queue_state(&queue);
    let mut s = get::<QueueState>(kv, &key)?.unwrap_or_default();
    for id in done {
        if del(kv, &keys::queued(&queue, *id))? {
            s.waiting = s.waiting.saturating_sub(1);
        }
    }
    if s.waiting == 0 {
        del(kv, &key)?;
    } else {
        put(kv, &key, &s)?;
    }
    Ok(Ok(Outcome::Done))
}

/// Queue versions that exist already.
pub(crate) fn enqueue(
    kv: &mut Kv<'_>,
    entry: &Entry,
    b: &BucketName,
    queue: QueueId,
    items: &[(ObjectKey, u64)],
    at: Timestamp,
) -> io::Result<CommandResult> {
    let routes = get::<Vec<Route>>(kv, &keys::routes(b))?.unwrap_or_default();
    if !routes.iter().any(|r| r.queue == queue) {
        return Ok(Err(CommandError::InvalidSetting(
            "the target was removed".into(),
        )));
    }
    for (k, seq) in items {
        let Some(v) = get::<ObjectVersion>(kv, &keys::version(b, k, *seq))? else {
            continue;
        };
        let VersionBody::Data(d) = &v.body else {
            continue;
        };
        let e = Event {
            kind: EventKind::Existing,
            bucket: b.clone(),
            key: k.clone(),
            version: v.version_id,
            seq: *seq,
            at,
            size: d.size(),
            etag: d.etag.clone(),
        };
        add(kv, entry, queue, &e)?;
    }
    Ok(Ok(Outcome::Done))
}

/// Replace the routes of one setting.
pub(crate) fn set_routes(
    kv: &mut Kv<'_>,
    b: &BucketName,
    setting: Setting,
    new: &[Route],
) -> io::Result<()> {
    let key = keys::routes(b);
    let mut routes = get::<Vec<Route>>(kv, &key)?.unwrap_or_default();
    routes.retain(|r| r.setting != setting);
    routes.extend(new.iter().filter(|r| r.setting == setting).cloned());
    if routes.is_empty() {
        del(kv, &key)?;
        return Ok(());
    }
    put(kv, &key, &routes)
}
