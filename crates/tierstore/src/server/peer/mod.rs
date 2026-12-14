//! The peer channel (`docs/design/write-behind-ownership.md` 9; slice C4): how a node reads a key
//! that another node has written behind and the upstream does not have yet.
//!
//! - **Serving** ([`serve`]). A node with `peer_listen` serves `GET` and `HEAD` of
//!   `/_tierstore/v1/peer/<key>` (the key percent-encoded as SigV4 encodes a path segment, `/`
//!   included) on a socket bound when its outbox opens ([`open`]) and served for as long as the
//!   outbox runs. A request is checked as an S3 request is, against the key file `peer_key_file`: one
//!   with no signature, or another key's, is `403`. The answer comes from the outbox of the
//!   process that holds the cache lock and from nothing else (never the cache, never the upstream,
//!   never another peer): a live record is `200`, `206` or `416` with the headers the front gives
//!   a record and its body streamed from the lane; a delete not yet copied is `404` with
//!   `x-tierstore-peer: tombstone`; no record is `404` with `x-tierstore-peer: none`. A process
//!   that does not own the outbox (it waits read-only, handed the lock over, or lost it) answers
//!   `503` with `retry-after: 1`, and any other path or method is `400`.
//! - **Asking** ([`ask`]). A read that misses asks the claimants of the key's claimable prefix
//!   all at once, each over a connection of its own, signed with the same key, and decides by rank
//!   ([`ask::Verdict`]). The claim objects it reads for that are kept for `claim_cache`
//!   ([`Peers::claim_of`]), at most 65,536 of them.
//! - **The counts** ([`Read`]) of the reads that asked, by outcome, are the series
//!   `tierstore_peer_reads_total`.
//!
//! A [`Peers`] belongs to an outbox. It holds the key and the listener as [`open`] made them, and
//! the node serves nothing and asks no one without the key.

mod ask;
mod claim_cache;
mod listener;
mod serve;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use tokio::net::TcpListener;

pub(crate) use ask::{Question, Record, Shape, Verdict, ask};
use claim_cache::ClaimCache;
pub(in crate::server) use serve::serve;

use super::keys::read_credentials;
use super::outbox::LaneError;
use super::outbox::claims::{ClaimObject, claim_key};
use super::outbox::node::{Outbox, PeerSettings};
use crate::{Error, blocking};

/// Whether the channel answers and a miss asks the claimants: off until the slice turns it on.
pub(crate) const ANSWERING: bool = false;

/// The path the channel is served under: the key follows, percent-encoded.
pub(crate) const PATH: &str = "/_tierstore/v1/peer/";

/// The header of a `404` that says whether the claimant has a delete not yet copied
/// (`tombstone`) or nothing (`none`).
pub(crate) const ANSWER: &str = "x-tierstore-peer";

/// The name the key file of the channel goes by in what the node says of it.
const KEY_FLAG: &str = "local_cache.outbox.peer_key_file";

/// The region of the credential scope the channel is signed for.
pub(crate) const REGION: &str = "us-east-1";

/// The length of the queue of connections the system keeps for the channel's socket.
const BACKLOG: i32 = 128;

/// How a read that asked the claimants came out, in the order of the series
/// `tierstore_peer_reads_total` (`outcome`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Read {
    /// A claimant had a record of the key, which the read answered.
    Record,
    /// A claimant had a delete of the key not yet copied: the read is `404`.
    Tombstone,
    /// Every claimant answered and none had the key, or there was none to ask.
    Nothing,
    /// None had it, and one did not answer in time or failed, or the claim object did not read.
    Unreachable,
}

impl Read {
    /// Every outcome, in the order of `Read as usize`.
    pub(crate) const ALL: [Read; 4] = [
        Read::Record,
        Read::Tombstone,
        Read::Nothing,
        Read::Unreachable,
    ];

    /// The word of the outcome, as the metric's `outcome` label spells it.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Record => "record",
            Self::Tombstone => "tombstone",
            Self::Nothing => "none",
            Self::Unreachable => "unreachable",
        }
    }
}

/// The key and the listener of the channel, as [`open`] made them.
pub(crate) struct Channel {
    /// The id and the secret of the peer key; none: the node asks no one and serves none.
    pub(crate) key: Option<(String, String)>,
    /// The bound socket, if the node serves the channel.
    pub(crate) listener: Option<TcpListener>,
}

/// Reads the key file and binds the socket that `settings` name, and, for a node that serves the
/// channel and gave no `advertise`, sets `advertise` to the address the socket is bound to (so
/// that port 0 gives the real port). The socket is bound with `SO_REUSEADDR` and `SO_REUSEPORT`,
/// so that the process that takes the cache lock at a hand-over can bind it while the one before
/// still holds it.
///
/// # Errors
/// [`LaneError::Peer`] when the key file cannot be read (it names the file and why) or the
/// address cannot be bound.
pub(crate) async fn open(settings: &mut PeerSettings) -> Result<Channel, LaneError> {
    let key = match settings.key_file.clone() {
        Some(path) => {
            let read = blocking::work(move || read_credentials(KEY_FLAG, &path));
            let read = read.await.map_err(|why| LaneError::Peer(why.to_string()))?;
            Some(read.map_err(LaneError::Peer)?)
        }
        None => None,
    };
    let listener = match settings.listen {
        Some(addr) => {
            let bound = listener::bind_shared(addr, BACKLOG);
            let bound = bound.map_err(|why| LaneError::Peer(format!("binding {addr}: {why}")))?;
            let at = bound.local_addr();
            let at = at.map_err(|why| LaneError::Peer(format!("the address of {addr}: {why}")))?;
            settings.advertise.get_or_insert_with(|| at.to_string());
            Some(bound)
        }
        None => None,
    };
    Ok(Channel { key, listener })
}

/// What an outbox keeps of its peer channel: the key, the socket until it is served, the claim
/// objects read for the reads that missed, and the counts of those reads.
pub(crate) struct Peers {
    /// The most a read waits for the claimants.
    read_wait: Duration,
    /// The id and the secret of the peer key, set once.
    key: OnceLock<(String, String)>,
    /// The bound socket, until [`serve`] takes it.
    listener: Mutex<Option<TcpListener>>,
    /// The claim objects read lately.
    cache: ClaimCache,
    /// The reads that asked, by [`Read`].
    reads: [AtomicU64; Read::ALL.len()],
}

impl Peers {
    /// The channel of an outbox with `settings`, with no key and no socket yet.
    pub(crate) fn new(settings: &PeerSettings) -> Self {
        Self {
            read_wait: settings.read_wait,
            key: OnceLock::new(),
            listener: Mutex::new(None),
            cache: ClaimCache::new(settings.claim_cache),
            reads: Default::default(),
        }
    }

    /// Takes the key and the socket [`open`] made. A key already set stays.
    pub(crate) fn install(&self, channel: Channel) {
        if let Some(key) = channel.key {
            // A second install keeps the first key: the key of a node does not change while it runs.
            let _ = self.key.set(key);
        }
        *lock(&self.listener) = channel.listener;
    }

    /// The id and the secret of the peer key, if the node has one.
    pub(crate) fn key(&self) -> Option<&(String, String)> {
        self.key.get()
    }

    /// Takes the socket, once: [`serve`] serves it for as long as the outbox runs.
    pub(crate) fn take_listener(&self) -> Option<TcpListener> {
        lock(&self.listener).take()
    }

    /// The most a read waits for the claimants.
    pub(crate) fn read_wait(&self) -> Duration {
        self.read_wait
    }

    /// Counts a read that asked.
    pub(crate) fn count(&self, read: Read) {
        self.reads[read as usize].fetch_add(1, Ordering::Relaxed);
    }

    /// The reads that asked, by [`Read`].
    pub(crate) fn reads(&self) -> [u64; Read::ALL.len()] {
        Read::ALL.map(|read| self.reads[read as usize].load(Ordering::Relaxed))
    }

    /// The claim object of `prefix` (kept under `state_prefix` of the upstream), read from the raw
    /// upstream and kept for `claim_cache`: none if it is not there, which is kept as well. A
    /// read that fails is not kept.
    ///
    /// # Errors
    /// The words of why the object could not be read: the upstream failed, or the bytes are not a
    /// claim object of this prefix.
    pub(crate) async fn claim_of(
        &self,
        outbox: &Outbox,
        state_prefix: &str,
        prefix: &str,
    ) -> Result<Option<Arc<ClaimObject>>, String> {
        let now = outbox.clock().now();
        if let Some(kept) = self.cache.fresh(prefix, now) {
            return Ok(kept);
        }
        let key = claim_key(state_prefix, prefix);
        let object = match outbox.claims().store().get_tagged(&key, None).await {
            Ok((bytes, _)) => {
                let read = ClaimObject::read(&bytes, prefix);
                Some(Arc::new(read.map_err(|why| {
                    format!("the claim object {key} does not read: {why}")
                })?))
            }
            Err(Error::NotFound(_)) => None,
            Err(error) => return Err(format!("reading the claim object {key}: {error}")),
        };
        self.cache.keep(prefix, object.clone(), now);
        Ok(object)
    }
}

/// Locks a mutex; a holder that panicked has failed its own caller, and what it guards is whole
/// between calls.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod open_tests;
