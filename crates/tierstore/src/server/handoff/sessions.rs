//! The conversations the control socket has open at once, how long each step of one may be
//! silent, and the gauges of both on `/metricz`.
//!
//! A conversation (`Offer::session`) holds a descriptor, a receive buffer of up to 32,512 bytes
//! (`wire::recv`) and its future for as long as the peer keeps it open, and the one taker of an
//! update is refused while another conversation is at the sockets. Two bounds keep a silent or
//! slow peer from holding more than a few of them, or any of them for long:
//!
//! - **A deadline on each wait for the peer.** The first request must arrive within
//!   [`FIRST_FRAME_WAIT`], and the answer to the offer (`ack` or `nak`) within [`ACK_WAIT`]. A
//!   conversation whose peer is silent that long ends, its descriptor is closed, and it is counted
//!   in `tierstore_handoff_sessions_expired_total`. Nothing was changed before either wait (the
//!   mount's claim is let go as for any ended conversation), so the instance serves on as it was.
//!   The waits after `ack` are the taker's own (`done`, `ready`) and unchanged.
//! - **At most [`MOST_SESSIONS`] conversations at once.** The accept loop takes no connection while
//!   that many are open: the peer waits in the control socket's listen queue, as for a process that
//!   is slow to accept, and is served when one ends. Nothing is refused (a refused taker would fail
//!   its update, or ask again), and the wire is unchanged.
//!
//! [`MOST_SESSIONS`] is 16: one taker per update, a few probes of the update hook and of an
//! operator, and the connections of a taker that asked again after a `refused`. Each holds at most
//! about 33 KiB of buffer and one descriptor, so the sessions hold at most about 520 KiB and 16
//! descriptors. The deadlines make the cap safe: a session ends by its own deadline at the latest,
//! so a peer that never speaks holds a place for [`FIRST_FRAME_WAIT`], not for ever.

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

/// The most conversations of the control socket open at once (module docs).
pub(crate) const MOST_SESSIONS: usize = 16;

/// How long a connection may be silent before its first request: a taker sends its request as
/// soon as it has connected, so thirty seconds is some thousand times what it needs.
pub(super) const FIRST_FRAME_WAIT: Duration = Duration::from_secs(30);

/// How long a taker may take between reading the offer and answering it. It checks the offer and,
/// where the mount was offered, prepares the mount's device and the cache before it answers (the
/// start's own steps, some seconds to a minute on a build node), so this is five minutes; a taker
/// that is silent for it is dead or hung.
pub(super) const ACK_WAIT: Duration = Duration::from_secs(300);

/// The gauge of the conversations open.
const OPEN: &str = "tierstore_handoff_sessions_open";
/// The gauge of the most conversations that may be open.
const LIMIT: &str = "tierstore_handoff_sessions_limit";
/// The counter of the times the accept loop stopped taking connections because the limit was
/// reached (a connection that comes meanwhile waits in the listen queue).
const FULL: &str = "tierstore_handoff_sessions_full_total";
/// The counter of the conversations ended for a silent peer.
const EXPIRED: &str = "tierstore_handoff_sessions_expired_total";

/// The conversations of a control socket, the most that may be open, and what the bounds did.
#[derive(Debug)]
pub struct Sessions {
    most: usize,
    open: AtomicUsize,
    full: AtomicU64,
    expired: AtomicU64,
    /// Whether an offer reports here: only then does `/metricz` show the families.
    shown: AtomicBool,
}

impl Sessions {
    /// A count with room for `most` conversations.
    pub(crate) fn new(most: usize) -> Self {
        Self {
            most,
            open: AtomicUsize::new(0),
            full: AtomicU64::new(0),
            expired: AtomicU64::new(0),
            shown: AtomicBool::new(false),
        }
    }

    /// The most conversations that may be open.
    pub(super) fn most(&self) -> usize {
        self.most
    }

    /// Notes that `open` conversations are open now.
    pub(super) fn opened(&self, open: usize) {
        self.open.store(open, Ordering::Relaxed);
    }

    /// Notes that the accept loop stopped taking connections, the limit being reached.
    pub(super) fn note_full(&self) {
        self.full.fetch_add(1, Ordering::Relaxed);
    }

    /// Makes `/metricz` show the families: an offer reports here.
    pub(crate) fn show(&self) {
        self.shown.store(true, Ordering::Relaxed);
    }

    /// The conversations open now.
    #[cfg(test)]
    pub(crate) fn open(&self) -> usize {
        self.open.load(Ordering::Relaxed)
    }

    /// How many times the accept loop stopped for the limit.
    #[cfg(test)]
    pub(crate) fn full(&self) -> u64 {
        self.full.load(Ordering::Relaxed)
    }

    /// How many conversations ended for a silent peer.
    #[cfg(test)]
    pub(crate) fn expired(&self) -> u64 {
        self.expired.load(Ordering::Relaxed)
    }

    /// Runs `step`, a wait for the peer, for at most `wait`: an error of the kind `TimedOut`, and
    /// the conversation counted as expired, when the peer said nothing in time.
    pub(super) async fn within<T>(
        &self,
        wait: Duration,
        what: &'static str,
        step: impl Future<Output = std::io::Result<T>>,
    ) -> std::io::Result<T> {
        match tokio::time::timeout(wait, step).await {
            Ok(done) => done,
            Err(_) => {
                self.expired.fetch_add(1, Ordering::Relaxed);
                Err(std::io::Error::new(std::io::ErrorKind::TimedOut, what))
            }
        }
    }

    /// The families on `/metricz`: nothing for a process whose control socket does not report
    /// here (it has no hand-off).
    pub(crate) fn render(&self) -> String {
        if !self.shown.load(Ordering::Relaxed) {
            return String::new();
        }
        let open = self.open.load(Ordering::Relaxed);
        let most = self.most;
        let full = self.full.load(Ordering::Relaxed);
        let expired = self.expired.load(Ordering::Relaxed);
        format!(
            "# TYPE {OPEN} gauge\n{OPEN} {open}\n\
             # TYPE {LIMIT} gauge\n{LIMIT} {most}\n\
             # TYPE {FULL} counter\n{FULL} {full}\n\
             # TYPE {EXPIRED} counter\n{EXPIRED} {expired}\n"
        )
    }
}

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod tests;
