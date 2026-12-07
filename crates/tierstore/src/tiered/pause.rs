//! The pause of writes: the proxy keeps what it last read of `_tiering/format` and answers a write
//! with [`Error::Unavailable`] while the format pauses writes, and until it says
//! `{"epoch": 2, "phase": "active"}`, from when a write is made on the entry of its key, or
//! `{"phase": "active-marks", "marks_bucket": ...}`, from when a put is made on the marker of its
//! key (`marked_put.rs`). Reads are never paused; a read that misses the hot tier reads the phase
//! from the same kept answer (`mark_reads.rs`). Which of the two a put takes is decided here, once
//! for the put, from the one kept answer: [`WriteRoute`].
//!
//! Who reads the object: while the heartbeat runs, a task of its own ([`Refresher`]) reads it every
//! half of [`ProxyConfig::format_refresh`](super::ProxyConfig::format_refresh), and a request uses
//! what was kept and never reads the object on its own path (`docs/design/put-without-lock.md`,
//! 5.1 step 1). A request reads it itself only when no task keeps it fresh (the heartbeat was not
//! started or has stopped, or `format_refresh` is zero) and what was kept is `format_refresh` old,
//! and, with the task running, while no read of the object has succeeded yet.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::{Either, select};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::time::Instant;

use super::{Inner, Proxy, locked, refuse_reserved};
use crate::format::{Format, FormatPhase, read_format};
use crate::marks::Markers;
use crate::{Backend, Clock, Error, Sleeper};

/// What the proxy knows of the phase of the format object.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Known {
    /// No read of the object has succeeded yet.
    #[default]
    Unread,
    /// The last read that succeeded found no object.
    Missing,
    /// The last read that succeeded found this phase.
    Phase(FormatPhase),
}

/// What the proxy last read of the format object.
#[derive(Default)]
pub(super) struct Pause {
    /// When the object was last read (or tried), by the monotonic clock of the proxy.
    read: Option<Instant>,
    /// Whether the last object read paused writes. Kept when a read fails.
    paused: bool,
    /// Whether the last object read says that writes are made on entries. Kept when a read fails.
    entries: bool,
    /// The phase the last object read says. Kept when a read fails.
    phase: Known,
    /// The marks bucket the last object read says writes are made in, if it says that they are
    /// made on markers (`active-marks` at epoch 3 or later, with the bucket named). Kept when a
    /// read fails.
    marks: Option<String>,
    /// Whether a [`Refresher`] runs, so that a request uses what was kept whatever its age.
    pub(super) kept_fresh: bool,
}

impl Pause {
    /// The phase the last read says, if a read has found an object: what the registration reports
    /// as the phase the proxy acts on.
    pub(super) fn reported(&self) -> Option<FormatPhase> {
        match self.phase {
            Known::Phase(phase) => Some(phase),
            Known::Unread | Known::Missing => None,
        }
    }

    /// Keeps what `format` (none if there is no object) says.
    fn keep(&mut self, format: Option<&Format>) {
        self.paused = format.is_some_and(Format::pauses_writes);
        self.entries = format.is_some_and(Format::runs_entries);
        self.phase = format.map_or(Known::Missing, |format| Known::Phase(format.phase));
        self.marks = format.and_then(Format::runs_marks).map(str::to_owned);
    }

    fn state(&self) -> FormatState {
        FormatState {
            paused: self.paused,
            entries: self.entries,
            phase: self.phase,
            marks: self.marks.clone(),
        }
    }
}

/// What the kept read of the format object says to a proxy.
#[derive(Clone, Debug)]
pub(super) struct FormatState {
    /// Writes are paused (`drain` or `drained`).
    pub(super) paused: bool,
    /// Writes are made on entries (`active` at epoch 2 or later).
    pub(super) entries: bool,
    /// The phase the object names.
    pub(super) phase: Known,
    /// The format opens writes on markers, in this marks bucket.
    pub(super) marks: Option<String>,
}

impl FormatState {
    /// Whether a read that missed the hot tier reads the marker of its key
    /// (`docs/design/put-without-lock.md`, 5.7). It does in every phase from which a marker can be
    /// in force or can still be being run to completion (`drain`, `drained`, `active-marks`, and a
    /// phase this release does not know), and when no read of the object has succeeded yet, so
    /// that a proxy that cannot see the format does not serve the cold copy of a deleted key. It
    /// does not when the object is missing or says `active`: the entry protocol is in force, no
    /// marker exists, and the marks bucket need not.
    pub(super) fn reads_markers(&self) -> bool {
        !matches!(
            self.phase,
            Known::Missing | Known::Phase(FormatPhase::Active)
        )
    }
}

/// A write the proxy has begun and not ended, counted from the moment it asks the format whether
/// it may go on until it is dropped. The registration reports the count (`writes_in_flight`), and
/// the operator's rollback waits for it to be zero after the proxy has seen a phase other than
/// `active-marks`: a write that began before the proxy saw the new phase is counted, and a write
/// that begins after it is refused, so a registration that reports that phase and a count of zero
/// has no write that goes on under `active-marks`. The heartbeat reads the phase first and the
/// count after it, which is the order that argument needs.
pub(super) struct Writing(Arc<AtomicU64>);

impl Writing {
    /// Counts a write begun.
    pub(super) fn begin(count: &Arc<AtomicU64>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(count))
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The refusal of a write that waits for the format to say `active` at epoch 2.
fn waits_for_entries() -> Error {
    let why = "writes wait until the format object says active at epoch 2 \
               (tierstore format-epoch --activate); reads are served";
    Error::Unavailable(why.to_owned())
}

/// How a write of a key is made, from the format object.
pub(super) enum WriteRoute<'a> {
    /// On the entry of the key (`entry_put.rs`).
    Entries,
    /// On the marker of the key (`marked_put.rs`), by the calls of these markers.
    Marks(&'a Arc<Markers>),
}

/// Reads the format object of `hot` now, within `limit`, and keeps what it says as a read of a write
/// does, so that the proxy sees a change of the format at its next heartbeat even if no write or
/// read comes. The read goes through `gate`, the one that the reads of the writes go through, so
/// that reads are made one at a time and an older read never replaces a newer one. A read that
/// fails or runs out of time (the wait for the gate counts) changes nothing: what was kept stays,
/// and the next write reads the object itself.
pub(super) async fn refresh(
    pause: &Mutex<Pause>,
    gate: &AsyncMutex<()>,
    hot: &dyn Backend,
    limit: Duration,
) {
    // The gate is held until the answer is kept, so no other read can be kept between this read
    // and its publication, and an older read never replaces a newer one.
    let read = async {
        let _gate = gate.lock().await;
        let at = Instant::now();
        let format = read_format(hot).await?;
        let mut seen = locked(pause);
        seen.read = Some(at);
        seen.keep(format.as_ref());
        Ok::<(), Error>(())
    };
    // A read that fails or runs out of time changes nothing.
    let _ = tokio::time::timeout(limit, read).await;
}

/// The task that keeps the format object fresh for the requests from the start of the heartbeat
/// to its stop (`Proxy::start_heartbeat`).
pub(super) struct Refresher {
    /// What the proxy keeps of the format object.
    pub(super) pause: Arc<Mutex<Pause>>,
    /// The gate every read of the format goes through.
    pub(super) gate: Arc<AsyncMutex<()>>,
    /// The hot tier, which holds the object.
    pub(super) hot: Arc<dyn Backend>,
    /// The monotonic clock of the proxy, which says how long a read took.
    pub(super) mono: Arc<dyn Clock>,
    /// What the task waits on.
    pub(super) sleeper: Arc<dyn Sleeper>,
    /// `format_refresh`, which is not zero.
    pub(super) every: Duration,
}

impl Refresher {
    /// Waits half of `every` (less what the last read took), reads the object within that half as
    /// [`refresh`] does, and again, so that a read that succeeds is kept before the answer it
    /// replaces is `every` old; a read that fails keeps what was kept, as every read does. Ends
    /// when `stop` changes or its sender is dropped, and then tells the requests that nothing keeps
    /// the answer fresh any more, so that they read the object again once it is `every` old.
    pub(super) async fn run(self, mut stop: watch::Receiver<bool>) {
        let half = self.every / 2;
        let mut took = Duration::ZERO;
        loop {
            let stopped = Box::pin(stop.changed());
            let waited = Box::pin(self.sleeper.sleep(half.saturating_sub(took)));
            if matches!(select(stopped, waited).await, Either::Left(_)) {
                break;
            }
            let started = self.mono.now();
            refresh(&self.pause, &self.gate, self.hot.as_ref(), half).await;
            took = Duration::from_millis(self.mono.now().saturating_sub(started));
        }
        locked(&self.pause).kept_fresh = false;
    }
}

impl Proxy {
    /// Reads the format object now, within `limit`, and keeps what it says, so that a format
    /// object the start has just written (or lost the race to write) is followed at once and not
    /// at the next beat. A read that fails changes nothing; the next beat reads again.
    #[cfg(feature = "server")]
    pub(crate) async fn read_format_now(&self, limit: Duration) {
        let inner = &self.inner;
        refresh(&inner.pause, &inner.format_gate, inner.hot.as_ref(), limit).await;
    }
}

impl Inner {
    /// Checks that a write of `key` may go on and says how it is made: the key is not reserved,
    /// writes are not paused, and the format says either that writes are made on entries, or
    /// `active-marks` with the marks bucket this proxy has. The write is counted
    /// ([`Writing`]) until the caller drops the second value, so a caller keeps it until the write
    /// has ended.
    pub(super) async fn route_write(&self, key: &str) -> Result<(WriteRoute<'_>, Writing), Error> {
        // Counted before the format is looked at: see `Writing`.
        let writing = Writing::begin(&self.writing);
        let route = self.routed(key).await?;
        Ok((route, writing))
    }

    async fn routed(&self, key: &str) -> Result<WriteRoute<'_>, Error> {
        refuse_reserved(key)?;
        let state = self.format_state().await;
        if state.paused {
            let why = "writes are paused while the store changes format; retry later";
            return Err(Error::Unavailable(why.to_owned()));
        }
        if let Some(recorded) = state.marks {
            return self.marks_route(&recorded);
        }
        if !state.entries {
            return Err(waits_for_entries());
        }
        Ok(WriteRoute::Entries)
    }

    /// The route of a write under `active-marks`, for a format that records the marks bucket
    /// `recorded`: marks if this proxy has the markers of that bucket, and else a refusal, so
    /// that two names are never in use at once.
    fn marks_route(&self, recorded: &str) -> Result<WriteRoute<'_>, Error> {
        let mine = self.config.marks_name.as_deref();
        match (&self.markers, mine) {
            (Some(markers), Some(mine)) if mine == recorded => Ok(WriteRoute::Marks(markers)),
            // A proxy with no marks bucket does not act on the phase: its refusal is the one it
            // always gave.
            (None, _) => Err(waits_for_entries()),
            _ => {
                let why = format!(
                    "the format record puts the markers in the bucket {recorded:?}, which is not \
                     this proxy's marks bucket ({mine:?}); writes are refused until \
                     hot_store.marks_bucket is the recorded one"
                );
                #[cfg(feature = "server")]
                tracing::warn!("tierstore: {why}");
                Err(Error::Unavailable(why))
            }
        }
    }

    /// Whether the format says `active`, so that a read of a cold object asks for a copy-back on
    /// an entry. Reads are never paused.
    pub(super) async fn entries_active(&self) -> bool {
        self.format_state().await.entries
    }

    /// Whether the kept read of the format object says writes are made on entries, without a read
    /// of it: false while no read has succeeded.
    pub(super) fn kept_entries(&self) -> bool {
        locked(&self.pause).entries
    }

    /// What the format object says: what was kept, while a [`Refresher`] keeps it fresh and a read
    /// has succeeded; else as of a read of it that is at most `format_refresh` old, made now if the
    /// kept one is older.
    pub(super) async fn format_state(&self) -> FormatState {
        if let Some(state) = self.fresh_format_state() {
            return state;
        }
        // One caller reads at a time, and the freshness is checked again once the gate is held, so
        // a caller that waited uses the read of the caller before it.
        let _gate = self.format_gate.lock().await;
        if let Some(state) = self.fresh_format_state() {
            return state;
        }
        let now = Instant::now();
        let found = read_format(self.hot.as_ref()).await;
        let mut seen = locked(&self.pause);
        seen.read = Some(now);
        if let Ok(format) = found {
            seen.keep(format.as_ref());
        }
        seen.state()
    }

    /// What was kept of the format object, if a [`Refresher`] keeps it and a read of it has
    /// succeeded, or if the last read is at most `format_refresh` old.
    fn fresh_format_state(&self) -> Option<FormatState> {
        let seen = locked(&self.pause);
        let kept = seen.kept_fresh && seen.phase != Known::Unread;
        let young = seen
            .read
            .is_some_and(|at| Instant::now().duration_since(at) < self.config.format_refresh);
        (kept || young).then(|| seen.state())
    }
}
