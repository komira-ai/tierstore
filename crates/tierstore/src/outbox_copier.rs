//! The background copier of a node's outbox (`docs/design/ack-levels.md`, section 7, slice 3 of
//! section 16; the server's outbox runs it from slice 5, `server/outbox/node.rs`): it takes the
//! outbox's records in sequence order and copies each to the node's upstream through its ordinary
//! [`Backend`] calls, a put record as a put of its body and a delete record as a delete.
//!
//! - **Order** (7.1). Up to [`CopierConfig::copy_parallel`] copies are in flight at once, taken in
//!   sequence order. Two records of one key never run at once, and a key's records are applied in
//!   sequence order: a record starts only once every earlier record of its key has passed.
//! - **Watermarks** (5.2). Each record belongs to an order [`Group`]. The watermark of a group is
//!   the highest sequence number up to which every record of the group has passed; copies finish
//!   out of order, and the watermark moves only over a run with no gap.
//! - **Barriers** (5.2, 5.3). A barrier takes the number of the last record committed when it
//!   arrives ([`Copier::last`]) and waits for the records of its [`Scope`] (a group, or every
//!   record) and of its own key numbered up to it: [`Copier::hold`] says whether one of them is
//!   kept or has not passed, looking at no more than the first record of the group and of the key
//!   and at the kept records, and [`Copier::waits`] counts them for the answer of a barrier that
//!   gives up.
//! - **Retries** (7.2). A copy that fails for a reason that can pass (the upstream is unavailable
//!   or busy, a 409, a full store) is tried again after [`CopierConfig::retry_min`], doubling to
//!   [`CopierConfig::retry_max`], with no limit on attempts: the copier never gives up an
//!   acknowledged write by itself. A refusal that will not pass (403, a 412 to a plain put, a 400
//!   or another answer the backend has no name for) keeps the record ([`Kept`]): it holds its key,
//!   and its group's watermark, until the operator drops it; later records of other keys go on.
//! - **What a create-only copy finds** (7.4). A create-only put that the upstream refuses because
//!   the key exists is followed by a `HEAD`: another size is a conflict at once; the same size is
//!   read once and hashed as it streams, and the record's SHA-256 passes it as [`Passed::Same`]
//!   (its own copy, which landed before its passing was written), other bytes are a conflict. A
//!   `404` or a failure of that `HEAD` or read is a failed attempt, retried as any. A conflict is
//!   kept, never retried and never overwritten. A plain put has no "exists" outcome: the upstream
//!   replaces the key, or refuses it.
//! - **Cancellation by a delete** (7.5). A delete record cancels the earlier records of its key
//!   that are waiting, neither in flight nor kept (they pass as [`Passed::Cancelled`] and are never sent), and is sent
//!   after a copy of the key that is in flight. A record whose attempt fails while a delete of its
//!   key waits behind it is cancelled the same way, since the delete is sent next.
//! - **Generations** (`docs/design/write-behind-ownership.md` 5.1, 5.2). A record of a claimed
//!   prefix carries the generation of the claim it was written under ([`Record::generation`]; 0
//!   for none, which is copied as before). A create-only put is copied with the generation as the
//!   object's metadata, whatever the node's claim is now. A plain put and a delete first send
//!   `HEAD` of the key to [`Copier::set_heads`]' store: an object of a higher generation passes
//!   the record as [`Passed::Fenced`], with nothing sent; else the write is sent only in place of
//!   the object the `HEAD` showed, and if the key changed the `HEAD` is sent again, up to eight
//!   rounds, after which the attempt is retried. Before it sends any such record an attempt tells
//!   [`Claimed`] ([`Copier::set_claimed`]).
//! - **The body** is read back from the outbox ([`Bodies`]) for each attempt and checked against
//!   the record's length and SHA-256 as it is sent; a body that is not them ends the upstream put
//!   with an error before it completes, so nothing of it is stored, and the record is kept
//!   ([`Kept::ReadBack`]), as is one whose body cannot be read.
//!
//! - **The upstream's state.** Whether the upstream refuses the copies now
//!   ([`Copier::refusing`]): the last attempt that ended with an answer failed for a reason that
//!   can pass. The outbox refuses a write at its budget then, rather than send it through (7.3).
//! - **A lost record** (6.2). A record the outbox finds it lost (its lane file failed a sync and
//!   it does not read back) is passed as [`Passed::Lost`] and never sent, unless its copy is in
//!   flight ([`Copier::lose`]).
//! - **A dropped record** (5.2). The operator drops a record that is kept ([`Copier::drop_kept`]):
//!   it passes as [`Passed::Dropped`], never sent, and the records behind it go on.
//! - **Failures** (7.2). Each attempt that does not end with the record passed is counted by why
//!   ([`Failure`], [`Counts::failures`]).
//!
//! - **Stopping** (6.5). At a hand-over of the cache lock, or when the cache loses it, the copier
//!   is told to stop ([`Copier::stop`]): it starts no copy from then on, a record waiting for a
//!   retry included, and its loop ends once the copies in flight have answered.
//!   [`Copier::stopped`] returns then, or once the loop was dropped (its copies cut), or at once
//!   for a copier whose loop is not running; the records not passed stay for the process that
//!   replays the outbox next.
//!
//! The records not yet passed are held in memory, at most [`CopierConfig::max_records`] of them:
//! a commit past that is refused ([`CommitError::Full`]), so the copier's maps are bounded by
//! construction. The time of a retry is read from an injected [`Clock`] and waited for through an
//! injected [`Sleeper`], so a test moves time by hand.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::FuturesUnordered;
use futures::{FutureExt as _, StreamExt as _};
use tokio::sync::{Notify, watch};

use crate::{Backend, Clock, Error, PartBody, Sleeper, TreeDigest};

mod copy;
#[cfg(test)]
mod copy_tests;
mod failure;
#[cfg(test)]
mod failure_tests;
#[cfg(test)]
mod fence_tests;
mod queue;
#[cfg(test)]
mod queue_tests;

use copy::lock;
pub(crate) use failure::Failure;
use queue::Queue;

/// The sequence number of an outbox record: the order records were committed in. Numbers start at
/// 1; [`Seq::ZERO`] is the watermark of a copier that has passed nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Seq(pub(crate) u64);

impl Seq {
    /// Before every record.
    pub(crate) const ZERO: Seq = Seq(0);
}

/// The name of an order group (`docs/design/ack-levels.md` 5.2): a policy's own, or the one its
/// `order` key names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Group(pub(crate) String);

/// How a put record is written upstream: as the client wrote it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WriteMode {
    /// A create-only put (`If-None-Match: *`).
    Create,
    /// A plain put, which replaces the key.
    Replace,
}

/// What a put record's body is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PutRecord {
    /// Create-only or plain.
    pub(crate) mode: WriteMode,
    /// The body's length in bytes.
    pub(crate) len: u64,
    /// The body's SHA-256.
    pub(crate) sha256: TreeDigest,
}

/// What a record does upstream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    /// A put of the record's body.
    Put(PutRecord),
    /// A delete of the key.
    Delete,
}

/// An outbox record, as the copier is given it when it is committed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Record {
    /// Its sequence number.
    pub(crate) seq: Seq,
    /// The key it writes or deletes.
    pub(crate) key: String,
    /// Its order group.
    pub(crate) group: Group,
    /// What it does.
    pub(crate) action: Action,
    /// The generation of the claim it was written under (0: none).
    pub(crate) generation: u64,
}

/// Where the copier reads a put record's body back from for each attempt: the outbox's lane
/// files, or a test's bodies.
#[async_trait]
pub(crate) trait Bodies: Send + Sync {
    /// The body of the put record `record`, as the chunks it is read in.
    ///
    /// # Errors
    /// The read's own error; the record is then kept as [`Kept::ReadBack`].
    async fn open(&self, record: &Record) -> Result<PartBody<'static>, Error>;
}

/// Tells the node that a record of a claimed prefix is about to be sent, so that it can find out
/// whether its claim was superseded (`docs/design/write-behind-ownership.md` 5.3).
#[async_trait]
pub(crate) trait Claimed: Send + Sync {
    /// Called by each attempt, before it sends a record of the key `key` whose generation is
    /// `generation`, which is above 0.
    async fn before_copy(&self, key: &str, generation: u64);
}

/// How a record passed: it no longer needs copying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Passed {
    /// Its put was made upstream.
    Created,
    /// Its create-only put found the key upstream holding its own bytes.
    Same,
    /// A later delete of its key cancelled it before it was sent, or after an attempt that failed.
    Cancelled,
    /// Its delete was acknowledged upstream.
    Deleted,
    /// It was lost on the node before it was sent: its bytes do not read back (6.2).
    Lost,
    /// It was kept, and the operator dropped it: it was never sent (5.2).
    Dropped,
    /// Its overwrite or delete was not sent: a `HEAD` showed an object of this higher generation.
    Fenced(u64),
}

/// Why a record is kept for the operator: it holds its key and its group until it is dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kept {
    /// A create-only put found other bytes under its key upstream.
    Conflict,
    /// The upstream refused the copy with an answer that will not change.
    Refused(Error),
    /// The body read back from the outbox could not be read, or is not the record's length and
    /// SHA-256.
    ReadBack(Error),
    /// A `HEAD` showed an object of a higher generation than the record's. The copier does not
    /// keep a record for this: it passes it as [`Passed::Fenced`], and the outbox lists the record
    /// with the kept ones.
    Fenced {
        /// The generation of the record.
        generation: u64,
        /// The higher generation the `HEAD` showed.
        higher: u64,
    },
}

/// The records a barrier waits for, besides those of its own key: those of one order group (a
/// put or a delete at `hot` or `cold`, or a flush of a group), or every record (a flush of `{}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// The records of this group.
    Group(Group),
    /// Every record.
    All,
}

impl Scope {
    /// Whether a barrier of this scope and of the key `key` waits for a record of `group` and of
    /// the key `record_key`.
    fn holds(&self, group: &Group, key: Option<&str>, record_key: &str) -> bool {
        match self {
            Self::All => true,
            Self::Group(ours) => ours == group || key == Some(record_key),
        }
    }
}

/// What holds a barrier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Hold {
    /// A record it waits for is kept for the operator: it will not pass until it is dropped.
    Kept,
    /// A record it waits for has not passed yet.
    Waiting,
}

/// The records a barrier still waits for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Waits {
    /// How many have not passed, the kept ones included.
    pub(crate) unpassed: usize,
    /// The kept ones, in sequence order.
    pub(crate) kept: Vec<KeptRecord>,
}

/// A record kept for the operator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct KeptRecord {
    /// Its sequence number.
    pub(crate) seq: Seq,
    /// Its key.
    pub(crate) key: String,
    /// Why it is kept.
    pub(crate) why: Kept,
}

/// What the copier has done since it was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    /// Records passed as [`Passed::Created`].
    pub(crate) created: u64,
    /// Records passed as [`Passed::Same`].
    pub(crate) same: u64,
    /// Records passed as [`Passed::Cancelled`].
    pub(crate) cancelled: u64,
    /// Records passed as [`Passed::Deleted`].
    pub(crate) deleted: u64,
    /// Records passed as [`Passed::Lost`].
    pub(crate) lost: u64,
    /// Records passed as [`Passed::Dropped`].
    pub(crate) dropped: u64,
    /// Records passed as [`Passed::Fenced`].
    pub(crate) fenced: u64,
    /// Attempts that failed and are tried again.
    pub(crate) failed_attempts: u64,
    /// Every attempt that failed, those kept for the operator included, by why: the place of a
    /// [`Failure`] is `Failure as usize`.
    pub(crate) failures: [u64; Failure::ALL.len()],
}

/// The settings of a copier (`docs/design/ack-levels.md` section 14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CopierConfig {
    /// How many copies may be in flight at once.
    pub(crate) copy_parallel: NonZeroUsize,
    /// The wait before the first retry of a failed copy.
    pub(crate) retry_min: Duration,
    /// The longest wait between two attempts of one copy.
    pub(crate) retry_max: Duration,
    /// How many records that have not passed the copier holds.
    pub(crate) max_records: NonZeroUsize,
}

impl Default for CopierConfig {
    /// The defaults of the design: 16 copies, 1 s doubling to 60 s, 1,000,000 records.
    fn default() -> Self {
        Self {
            copy_parallel: NonZeroUsize::MIN.saturating_add(15),
            retry_min: Duration::from_secs(1),
            retry_max: Duration::from_secs(60),
            max_records: NonZeroUsize::MIN.saturating_add(999_999),
        }
    }
}

/// Why a record was not dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum DropError {
    /// The copier holds no record of this number that has not passed.
    #[error("no record of that number that has not passed")]
    NotHeld,
    /// The record has not passed, and is not kept.
    #[error("the record is not kept: only a kept record is dropped")]
    NotKept,
}

/// Why a record was not taken.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum CommitError {
    /// Its number is not after the last record committed.
    #[error("record {seq:?} of {key} is not after the last record committed, {last:?}")]
    OutOfOrder {
        /// The record's number.
        seq: Seq,
        /// The record's key.
        key: String,
        /// The last number committed.
        last: Seq,
    },
    /// The copier holds as many records as it may.
    #[error(
        "the copier holds {max} records that have not passed; record {seq:?} of {key} is refused"
    )]
    Full {
        /// The record's number.
        seq: Seq,
        /// The record's key.
        key: String,
        /// [`CopierConfig::max_records`].
        max: usize,
    },
}

/// The copier: the records not yet passed, and the loop that copies them ([`Copier::run`]).
pub(crate) struct Copier {
    upstream: Arc<dyn Backend>,
    /// The store the `HEAD` of a record with a generation goes to: the upstream until
    /// [`Copier::set_heads`].
    heads: Mutex<Arc<dyn Backend>>,
    /// What an attempt tells before it sends a record with a generation, once it is set.
    claimed: Mutex<Option<Arc<dyn Claimed>>>,
    bodies: Arc<dyn Bodies>,
    clock: Arc<dyn Clock>,
    sleeper: Arc<dyn Sleeper>,
    config: CopierConfig,
    queue: Mutex<Queue>,
    /// Wakes [`Copier::run`] when a record is committed.
    wake: Notify,
    /// Moved on each time a record is committed or an attempt ends, for a caller to wait on.
    progress: watch::Sender<u64>,
    /// Set by [`Copier::stop`]: no copy starts from then on.
    stopping: AtomicBool,
    /// Whether [`Copier::run`] is being polled.
    running: AtomicBool,
}

/// Says that [`Copier::run`] runs, until it is dropped: when the loop ends, or when its future is
/// dropped with copies in flight.
struct Running<'a>(&'a Copier);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::SeqCst);
        self.0.moved();
    }
}

impl Copier {
    /// A copier with no record, copying to `upstream` the bodies `bodies` reads back, timing its
    /// retries by `clock` and waiting for them through `sleeper`.
    pub(crate) fn new(
        upstream: Arc<dyn Backend>,
        bodies: Arc<dyn Bodies>,
        clock: Arc<dyn Clock>,
        sleeper: Arc<dyn Sleeper>,
        config: CopierConfig,
    ) -> Self {
        Self {
            heads: Mutex::new(Arc::clone(&upstream)),
            claimed: Mutex::new(None),
            upstream,
            bodies,
            clock,
            sleeper,
            config,
            queue: Mutex::new(Queue::new(config.max_records)),
            wake: Notify::new(),
            progress: watch::Sender::new(0),
            stopping: AtomicBool::new(false),
            running: AtomicBool::new(false),
        }
    }

    /// Sends the `HEAD` of a record with a generation to `heads` from now on. The outbox gives the
    /// raw upstream: a cache in front of it could answer from its own copy, which has no
    /// generation.
    pub(crate) fn set_heads(&self, heads: Arc<dyn Backend>) {
        *lock(&self.heads) = heads;
    }

    /// Has each attempt tell `claimed` before it sends a record with a generation.
    pub(crate) fn set_claimed(&self, claimed: Arc<dyn Claimed>) {
        *lock(&self.claimed) = Some(claimed);
    }

    /// Takes a record that was committed to the outbox, after every record committed before it. A
    /// delete cancels the earlier records of its key that are waiting, neither in flight nor kept.
    ///
    /// # Errors
    /// [`CommitError::OutOfOrder`] if `record` is not after the last record taken;
    /// [`CommitError::Full`] if the copier holds [`CopierConfig::max_records`] records. Nothing is
    /// taken.
    pub(crate) fn commit(&self, record: Record) -> Result<(), CommitError> {
        self.queue().commit(record)?;
        self.wake.notify_one();
        self.moved();
        Ok(())
    }

    /// The number of the last record committed ([`Seq::ZERO`] before the first): a barrier that
    /// arrives now waits for the records numbered up to it, and for none committed after.
    pub(crate) fn last(&self) -> Seq {
        self.queue().last()
    }

    /// What holds a barrier that waits for the records of `scope`, and of `key` if it names one,
    /// numbered up to `upto`: one of them kept for the operator, or else one not passed yet;
    /// `None` once each has passed.
    pub(crate) fn hold(&self, scope: &Scope, key: Option<&str>, upto: Seq) -> Option<Hold> {
        self.queue().hold(scope, key, upto)
    }

    /// The records a barrier holds for, as [`Copier::hold`] judges them, counted, with the kept
    /// ones among them.
    pub(crate) fn waits(&self, scope: &Scope, key: Option<&str>, upto: Seq) -> Waits {
        self.queue().waits(scope, key, upto)
    }

    /// The highest number up to which every record of `group` has passed.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "only the tests read a watermark: a barrier asks `hold`, which looks at the first record of its group instead"
        )
    )]
    pub(crate) fn watermark(&self, group: &Group) -> Seq {
        self.queue().watermark(group)
    }

    /// The records kept for the operator, in sequence order.
    pub(crate) fn kept(&self) -> Vec<KeptRecord> {
        self.queue().kept()
    }

    /// The records that have not passed, the kept ones included.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the outbox counts the records it holds itself; only the tests read the copier's count"
        )
    )]
    pub(crate) fn unpassed(&self) -> usize {
        self.queue().unpassed()
    }

    /// What the copier has done.
    pub(crate) fn counts(&self) -> Counts {
        self.queue().counts()
    }

    /// Whether the upstream refuses the copies now: the last attempt that ended with the
    /// upstream's answer (a put or a delete made, found the same, kept for an answer that will
    /// not change, or failed for one that can pass) failed for a reason that can pass.
    pub(crate) fn refusing(&self) -> bool {
        self.queue().refusing()
    }

    /// Passes the record `seq` as [`Passed::Lost`], never sent, unless its copy is in flight or it
    /// is not held: whether it did.
    pub(crate) fn lose(&self, seq: Seq) -> bool {
        let lost = self.queue().lose(seq);
        if lost {
            self.moved();
        }
        lost
    }

    /// Drops the record `seq`, which is kept for the operator: it passes as [`Passed::Dropped`],
    /// never sent, and the records of its key and its group behind it go on. The record, as it
    /// was kept.
    ///
    /// # Errors
    /// [`DropError::NotHeld`] when no record `seq` has not passed; [`DropError::NotKept`] when it
    /// has, and it is waiting or in flight.
    pub(crate) fn drop_kept(&self, seq: Seq) -> Result<KeptRecord, DropError> {
        let dropped = self.queue().drop_kept(seq)?;
        self.wake.notify_one();
        self.moved();
        Ok(dropped)
    }

    /// The records that passed since the last call, in the order they passed, each with how: the
    /// outbox that committed them writes their passing ([`Copier::subscribe`] sees a change after
    /// each). The outbox takes them after each change and commits no record past its own bound
    /// on the records it has not seen pass, so what waits here is bounded by that.
    pub(crate) fn take_passed(&self) -> Vec<(Seq, Passed)> {
        self.queue().take_passed()
    }

    /// A receiver that sees a change each time a record is committed or an attempt ends.
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.progress.subscribe()
    }

    /// Tells the copier to stop: from now on it starts no copy, and [`Copier::run`] returns once
    /// the copies in flight have answered. The records not passed stay unpassed here.
    pub(crate) fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.wake.notify_one();
        self.moved();
    }

    /// Returns once [`Copier::run`] is not running: after [`Copier::stop`], once the copies in
    /// flight have answered, or once the loop's future was dropped and its copies cut; at once
    /// when no loop runs. Call it after [`Copier::stop`]: a copier not told to stop runs on.
    pub(crate) async fn stopped(&self) {
        let mut progress = self.subscribe();
        while self.running.load(Ordering::SeqCst) {
            // The sender is this copier's own, so the wait ends only with a change.
            let _ = progress.changed().await;
        }
    }

    /// Copies the records, for as long as the future is polled, until [`Copier::stop`] is called
    /// and the copies in flight have answered. A copier is run once: dropping the future stops the
    /// loop and cuts the copies in flight, whose records stay unpassed here and are copied again
    /// by the process that replays the outbox next.
    pub(crate) async fn run(&self) {
        self.running.store(true, Ordering::SeqCst);
        let _running = Running(self);
        let mut copies = FuturesUnordered::new();
        loop {
            let stopping = self.stopping.load(Ordering::SeqCst);
            if stopping && copies.is_empty() {
                return;
            }
            let now = self.clock.now();
            let (jobs, due) = if stopping {
                (Vec::new(), None)
            } else {
                let mut queue = self.queue();
                (
                    queue.start(now, self.config.copy_parallel.get()),
                    queue.next_due(),
                )
            };
            for record in jobs {
                let upstream = &*self.upstream;
                let heads = lock(&self.heads).clone();
                let claimed = lock(&self.claimed).clone();
                let bodies = &*self.bodies;
                copies.push(async move {
                    let claimed = claimed.as_deref();
                    let attempt = copy::attempt(upstream, &*heads, claimed, bodies, &record).await;
                    (record.seq, attempt)
                });
            }
            let ended = {
                let next = async {
                    if copies.is_empty() {
                        futures::future::pending().await
                    } else {
                        copies.next().await
                    }
                };
                let timer = async {
                    match due {
                        Some(due) => {
                            let wait = Duration::from_millis(due.saturating_sub(now));
                            self.sleeper.sleep(wait).await;
                        }
                        None => futures::future::pending().await,
                    }
                };
                futures::select_biased! {
                    ended = next.fuse() => ended,
                    () = self.wake.notified().fuse() => None,
                    () = timer.fuse() => None,
                }
            };
            if let Some((seq, attempt)) = ended {
                let now = self.clock.now();
                let (min, max) = (self.config.retry_min, self.config.retry_max);
                self.queue().finish(seq, attempt, now, min, max);
                self.moved();
            }
        }
    }

    fn moved(&self) {
        self.progress.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        // No method panics while holding the lock, so a poisoned queue is still whole.
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
