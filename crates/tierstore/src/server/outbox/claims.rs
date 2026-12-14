//! The claims of a node that writes behind (`docs/design/write-behind-ownership.md` 4.2 and 4.4;
//! slice C1 of 14.3): which claimable prefixes this node may answer at `page` and `disk`, at which
//! generation, and until when.
//!
//! - **The claim** ([`Claims::claim`]) reads the claim object of the prefix
//!   (`<state_prefix>claims/<sha256 of the prefix>`, [`object`]) and decides: absent, or of a lower
//!   generation, it writes the claim (`If-None-Match: *`, or `If-Match` on the tag it read) and
//!   grants it; of the same generation and this node, it grants it with no write (a process that
//!   started again without a hand-over, or a node that released it); of the same generation and
//!   another node, or of a higher one, it refuses it, naming the stored generation and node, and
//!   changes nothing. A write that finds the object changed since its read (`412`, or `404` for an
//!   `If-Match`) reads again and decides again, at most [`ROUNDS`] times. `"next"` asks for one more
//!   than the stored generation, or 1. The claims of a node are made one at a time.
//! - **The renewal**: a claim of the generation this node holds, while its deadline has not
//!   passed, is answered from memory with no request to the upstream, and moves the deadline to
//!   now and `valid_for` ([`Claims::renew`] does only that). A claim whose deadline passed is no
//!   longer held: claimed again, it is read again, since another node may have taken it.
//! - **The deadline** is on [`boot::BootClock`] (`CLOCK_BOOTTIME`), which counts the time the
//!   machine was suspended: a node that wakes finds its claims lapsed.
//! - **The release** ([`Claims::release`]) ends the claim at once; it makes no request.
//! - **Supersession** (5.3). A node learns that a higher generation took its claim in three ways:
//!   a claim of its own refused with `409` naming a higher stored generation, a record of its own
//!   fenced by a `HEAD` ([`Claims::note_superseded`]), and, at its first copy after its claim
//!   lapsed, one read of the claim object ([`Claims::read_after_lapse`]). From then the claim is
//!   ended at once, a renewal is `NotHeld`, and [`Claims::superseded`] names the higher generation,
//!   until a later claim at a higher generation replaces the entry.
//! - **The bound**: a node holds at most [`MAX_CLAIMS`] claims in memory. A new one past it first
//!   drops the lapsed and the released ones, and is refused if that is not room enough.
//! - **A hand-over** ([`Claims::handed`], [`Claims::adopt`]): the process that takes the cache
//!   lock takes the live claims of the one before, with their deadlines.
//! - **The earlier claimants** (4.4; slice C2). A claim written over another node's claim moves
//!   that node into the object's `earlier` list ([`ClaimObject::next`]), and the claiming node
//!   leaves it. A claim that would make the list longer than `earlier_max` is refused
//!   ([`ClaimError::EarlierFull`]) until older entries leave. A claim this node held and no longer
//!   holds live (released, or lapsed) owes a drain ([`drain`]): once the node's records of the
//!   prefix have all passed, it reads the object and takes itself out of `earlier` with `If-Match`.
//!   A claim refused over an object that lists this node in `earlier` owes one too: the node
//!   learned from the object that its claim has gone.
//! - **The peer** (4.4, 9; slice C4). A claim that is written names this node's peer address
//!   ([`Claims::with_peer`]) as the object's `peer`, and the claimant it moves to `earlier` keeps
//!   the address it had; a reader asks the addresses of [`ClaimObject::claimants`].
//!
//! The lock of the claims is taken after the outbox's state lock and the lanes' sequence lock,
//! never before them.

mod boot;
mod drain;
mod lost;
mod object;
mod prefix;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;

pub(crate) use boot::BootClock;
pub(crate) use lost::LostFrom;
pub(crate) use object::{ClaimObject, Claimant, Unreadable, claim_key};
pub(crate) use prefix::{claimable, is_claimable};

use super::lock;
use crate::{Backend, Clock, Error};

/// The most claims a node holds in memory.
pub(crate) const MAX_CLAIMS: usize = 65_536;

/// The most times a claim reads the claim object and decides again after a write that found it
/// changed.
pub(crate) const ROUNDS: usize = 8;

/// The most earlier claimants a claim object lists by default (`outbox.earlier_max`).
pub(crate) const EARLIER_MAX: usize = 8;

/// The generation a claim asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    /// This generation, at least 1.
    At(u64),
    /// One more than the stored generation, or 1 (`"next"`).
    Next,
}

/// Why a call on the claims was refused.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ClaimError {
    /// The call cannot be made as it was asked (`400`).
    #[error("{0}")]
    Invalid(String),
    /// The stored claim is of a higher generation, or of the same one and another node (`409`).
    #[error("the claim of {prefix} is at generation {generation} on node {node}")]
    Conflict {
        /// The claimable prefix.
        prefix: String,
        /// The stored generation.
        generation: u64,
        /// The node that holds it.
        node: String,
    },
    /// This node does not hold the claim of the generation asked for, live (`409`).
    #[error("this node does not hold a live claim of {prefix} at generation {generation}{}", held_text(.held))]
    NotHeld {
        /// The claimable prefix.
        prefix: String,
        /// The generation asked for.
        generation: u64,
        /// The generation this node holds in memory, if it holds one.
        held: Option<u64>,
    },
    /// The claim object is not a claim this release judges (`409`): it is left as it is.
    #[error("the claim object {key} does not read, and is left as it is: {why}")]
    Unreadable {
        /// Its key.
        key: String,
        /// Why.
        why: Unreadable,
    },
    /// The upstream failed a read or a write of the claim object (`503`).
    #[error("the claim object {key}: {error}")]
    Store {
        /// Its key.
        key: String,
        /// What the upstream said.
        error: Error,
    },
    /// The claim object changed under every one of [`ROUNDS`] writes (`503`).
    #[error("the claim object of {0} changed under each of {ROUNDS} writes; retry")]
    Unsettled(String),
    /// The node holds [`MAX_CLAIMS`] claims (`503`).
    #[error("this node holds {MAX_CLAIMS} claims, the most it holds; release one")]
    Full,
    /// The claim would list more earlier claimants than `earlier_max` (`409`): it is refused
    /// until one of them has had its records of the prefix pass, or `tierstore outbox lost` names
    /// it.
    #[error(
        "the claim of {prefix} would list {listed} earlier claimants, more than the {most} kept (earlier_max): retry once one of {nodes} has copied its records of the prefix, or name a node that is gone with tierstore outbox lost"
    )]
    EarlierFull {
        /// The claimable prefix.
        prefix: String,
        /// The earlier claimants the claim would list.
        listed: usize,
        /// `earlier_max`.
        most: usize,
        /// The nodes listed now, joined by `, `.
        nodes: String,
    },
    /// `tierstore outbox lost` named this node itself (`400`).
    #[error("{0} is this node: a node that answers is not lost")]
    LostSelf(String),
}

/// The words of a generation this node holds, for [`ClaimError::NotHeld`].
fn held_text(held: &Option<u64>) -> String {
    held.map(|generation| format!("; it holds generation {generation}"))
        .unwrap_or_default()
}

/// What a node knows of a claimable prefix, as the claims call shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClaimState {
    /// It holds a live claim: it answers at `page` and `disk` under the prefix.
    Held,
    /// It held a claim whose deadline passed.
    Lapsed,
    /// It released its claim.
    Released,
    /// It holds nothing of the prefix.
    None,
}

impl ClaimState {
    /// The word of the state, as the claims call spells it.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Held => "held",
            Self::Lapsed => "lapsed",
            Self::Released => "released",
            Self::None => "none",
        }
    }
}

/// A claim this node holds, as a hand-over passes it on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HandedClaim {
    /// The claimable prefix.
    pub(crate) prefix: String,
    /// The generation.
    pub(crate) generation: u64,
    /// The deadline, in milliseconds of the claims' clock.
    pub(crate) until: u64,
}

/// The outcomes of the claim calls (`tierstore_claim_answers_total`), in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Answered {
    /// A claim granted, with a write or without.
    Granted,
    /// A claim of a generation this node held live, answered from memory.
    Renewed,
    /// A claim refused with `409` (another node's or a higher generation, or an object that does
    /// not read), or a renewal of a claim the node does not hold live.
    Refused,
}

impl Answered {
    /// Every outcome, in the order of `Answered as usize`.
    pub(crate) const ALL: [Answered; 3] = [Answered::Granted, Answered::Renewed, Answered::Refused];

    /// The word of the outcome, as the metric's `outcome` label spells it.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Renewed => "renewed",
            Self::Refused => "refused",
        }
    }
}

/// A claim in memory: its generation, its deadline (none once released or superseded), the higher
/// generation that superseded it if one did, whether the claim object was read since the claim
/// lapsed, and whether it owes a drain of `earlier` once it is no longer live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    generation: u64,
    until: Option<u64>,
    superseded: Option<u64>,
    read: bool,
    owed: Owed,
}

impl Entry {
    /// Whether its deadline has not passed at `now`.
    fn is_live(&self, now: u64) -> bool {
        self.until.is_some_and(|until| now < until)
    }
}

/// What a claim owes of its drain (see [`drain`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owed {
    /// Once it is not live, and its records have passed, the node reads the object at `at` (by
    /// the claims' clock) or after, and takes itself out of `earlier`; `waits` is how many reads
    /// have found the object still naming this node's claim.
    Due { at: u64, waits: u32 },
    /// Nothing: the drain is done.
    Settled,
}

impl Owed {
    /// A drain owed from now.
    const NOW: Owed = Owed::Due { at: 0, waits: 0 };
}

/// What a claim decides of the object it read.
#[derive(Debug, PartialEq, Eq)]
enum Decision {
    /// Write the claim at this generation.
    Write(u64),
    /// Grant this generation with no write: the stored claim is this node's.
    Granted(u64),
    /// Refuse: the stored claim is of this generation, on this node.
    Conflict(u64, String),
}

/// What a claim of `asked` by `node`, which serves its peer channel at `peer`, decides over the
/// stored claim `stored`, if there is one. The stored claim of this node at the generation is
/// granted with no write only if it names `peer`: a node that started again at another address
/// writes its claim again, at the same generation, so that readers ask the address it has now.
fn decide(stored: Option<&ClaimObject>, asked: Asked, node: &str, peer: &str) -> Decision {
    let target = match asked {
        Asked::At(generation) => generation,
        Asked::Next => stored.map_or(0, |s| s.generation).saturating_add(1),
    };
    match stored {
        Some(s) if s.generation > target || (s.generation == target && s.node != node) => {
            Decision::Conflict(s.generation, s.node.clone())
        }
        Some(s) if s.generation == target && s.peer == peer => Decision::Granted(target),
        _ => Decision::Write(target),
    }
}

/// The claims of a node: see the module.
pub(crate) struct Claims {
    /// The node's id in the objects it writes (`<outbox.path>/node`, `super::node_id`).
    node: String,
    /// The most earlier claimants a claim of this node lets an object list (`earlier_max`).
    earlier_max: usize,
    /// The address this node writes as its `peer` in the claim objects it makes: empty for a node
    /// that serves no peer channel.
    peer: String,
    /// Told when a drain may be owed now: a release, or a claim refused over an object that lists
    /// this node.
    wake: tokio::sync::Notify,
    /// The prefix the claim objects are under; none: this node takes no claim.
    state_prefix: Option<String>,
    /// The store the claim objects are read from and written to.
    store: Arc<dyn Backend>,
    /// The clock of the deadlines.
    boot: Arc<dyn Clock>,
    /// The claims in memory, by claimable prefix: at most [`MAX_CLAIMS`].
    held: Mutex<BTreeMap<String, Entry>>,
    /// Held for each claim that reads the claim object: one at a time.
    calls: tokio::sync::Mutex<()>,
    /// The answers, by [`Answered`].
    answers: [AtomicU64; Answered::ALL.len()],
}

impl Claims {
    /// The claims of the node `node`, whose objects are under `state_prefix` in `store`, with
    /// their deadlines on `boot`.
    pub(crate) fn new(
        node: String,
        state_prefix: Option<String>,
        store: Arc<dyn Backend>,
        boot: Arc<dyn Clock>,
    ) -> Self {
        Self {
            node,
            earlier_max: EARLIER_MAX,
            peer: String::new(),
            wake: tokio::sync::Notify::new(),
            state_prefix,
            store,
            boot,
            held: Mutex::new(BTreeMap::new()),
            calls: tokio::sync::Mutex::new(()),
            answers: Default::default(),
        }
    }

    /// The same claims, whose objects list at most `earlier_max` earlier claimants.
    #[must_use]
    pub(crate) fn with_earlier_max(self, earlier_max: usize) -> Self {
        Self {
            earlier_max,
            ..self
        }
    }

    /// The same claims, whose objects name `peer` as the address of this node's peer channel.
    #[must_use]
    pub(crate) fn with_peer(self, peer: String) -> Self {
        Self { peer, ..self }
    }

    /// The address this node writes as its `peer` in the claim objects it makes.
    pub(crate) fn peer(&self) -> &str {
        &self.peer
    }

    /// The node's id in the objects it writes.
    pub(crate) fn node(&self) -> &str {
        &self.node
    }

    /// The most earlier claimants a claim of this node lets an object list.
    pub(crate) fn earlier_max(&self) -> usize {
        self.earlier_max
    }

    /// Waits until a drain may be owed now (see [`Claims::wake`]).
    pub(crate) async fn woken(&self) {
        self.wake.notified().await;
    }

    fn count(&self, answered: Answered) {
        self.answers[answered as usize].fetch_add(1, Ordering::Relaxed);
    }

    /// The answers, by [`Answered`].
    pub(crate) fn answers(&self) -> [u64; Answered::ALL.len()] {
        Answered::ALL.map(|answered| self.answers[answered as usize].load(Ordering::Relaxed))
    }

    /// The generation of the live claim this node holds on `prefix`, if it holds one.
    pub(crate) fn live(&self, prefix: &str) -> Option<u64> {
        let now = self.boot.now();
        let held = lock(&self.held);
        held.get(prefix)
            .filter(|entry| entry.until.is_some_and(|until| now < until))
            .map(|entry| entry.generation)
    }

    /// Whether this node holds a live claim on `prefix` at `generation`.
    pub(crate) fn live_at(&self, prefix: &str, generation: u64) -> bool {
        self.live(prefix) == Some(generation)
    }

    /// Moves the deadline of the live claim of `prefix` at `generation` to now and
    /// `valid_for_ms`, if this node holds it: whether it did.
    fn renewed(&self, prefix: &str, generation: u64, valid_for_ms: u64) -> bool {
        let now = self.boot.now();
        let mut held = lock(&self.held);
        let live = held.get_mut(prefix).filter(|entry| {
            entry.generation == generation && entry.until.is_some_and(|until| now < until)
        });
        live.map(|entry| entry.until = Some(now.saturating_add(valid_for_ms)))
            .is_some()
    }

    /// Renews the live claim of `prefix` at `generation` for `valid_for_ms`, from memory.
    ///
    /// # Errors
    /// [`ClaimError::NotHeld`] when this node does not hold it live.
    pub(crate) fn renew(
        &self,
        prefix: &str,
        generation: u64,
        valid_for_ms: u64,
    ) -> Result<(), ClaimError> {
        if self.renewed(prefix, generation, valid_for_ms) {
            self.count(Answered::Renewed);
            return Ok(());
        }
        self.count(Answered::Refused);
        let held = lock(&self.held)
            .get(prefix)
            .filter(|entry| entry.until.is_some())
            .map(|entry| entry.generation);
        Err(ClaimError::NotHeld {
            prefix: prefix.to_owned(),
            generation,
            held,
        })
    }

    /// Claims `prefix` at the generation `asked` for `valid_for_ms` (see the module): the
    /// generation granted.
    ///
    /// # Errors
    /// [`ClaimError::Invalid`] on a node with no `state_prefix`; [`ClaimError::Conflict`];
    /// [`ClaimError::Unreadable`]; [`ClaimError::Store`]; [`ClaimError::Unsettled`];
    /// [`ClaimError::Full`].
    pub(crate) async fn claim(
        &self,
        prefix: &str,
        asked: Asked,
        valid_for_ms: u64,
    ) -> Result<u64, ClaimError> {
        let claimed = self.claim_once(prefix, asked, valid_for_ms).await;
        if let Err(
            ClaimError::Conflict { .. }
            | ClaimError::Unreadable { .. }
            | ClaimError::EarlierFull { .. },
        ) = &claimed
        {
            self.count(Answered::Refused);
        }
        if let Err(ClaimError::Conflict { generation, .. }) = &claimed {
            // A refusal that names a higher generation than the node's own claim is the first way
            // to learn that the claim was superseded (5.3).
            let held = lock(&self.held).get(prefix).map(|entry| entry.generation);
            if let Some(held) = held {
                self.note_superseded(prefix, held, *generation);
            }
        }
        claimed
    }

    /// [`Claims::claim`], but for the count of its refusals.
    async fn claim_once(
        &self,
        prefix: &str,
        asked: Asked,
        valid_for_ms: u64,
    ) -> Result<u64, ClaimError> {
        // The deadline counts from the call, not from the store's answer: an application counts
        // `valid_for_ms` from when it sent the claim (4.3), and the reads and the write may take
        // a while.
        let now = self.boot.now();
        if let Asked::At(generation) = asked
            && self.renewed(prefix, generation, valid_for_ms)
        {
            self.count(Answered::Renewed);
            return Ok(generation);
        }
        let Some(state_prefix) = &self.state_prefix else {
            let why = "this node has no outbox.state_prefix to keep its claims under";
            return Err(ClaimError::Invalid(why.to_owned()));
        };
        let key = claim_key(state_prefix, prefix);
        let _one = self.calls.lock().await;
        if !self.room_for(prefix) {
            return Err(ClaimError::Full);
        }
        for _ in 0..ROUNDS {
            let stored = self.read(&key, prefix).await?;
            let (object, tag) = stored.map_or((None, None), |(o, t)| (Some(o), Some(t)));
            match decide(object.as_ref(), asked, &self.node, &self.peer) {
                Decision::Conflict(generation, node) => {
                    self.learned(prefix, object.as_ref());
                    return Err(ClaimError::Conflict {
                        prefix: prefix.to_owned(),
                        generation,
                        node,
                    });
                }
                Decision::Granted(generation) => {
                    return Ok(self.grant(prefix, generation, now, valid_for_ms));
                }
                Decision::Write(generation) => {
                    let listed = object.as_ref().map_or(0, |object| object.earlier.len());
                    let next =
                        ClaimObject::next(object, prefix, generation, &self.node, &self.peer);
                    // Only a claim that makes the list longer is refused at the bound: one over a
                    // list a node with a higher bound left long, that adds no entry, is not.
                    if next.earlier.len() > self.earlier_max && next.earlier.len() > listed {
                        return Err(self.earlier_full(prefix, &next));
                    }
                    let bytes = Bytes::from(next.bytes());
                    let written = match &tag {
                        None => self.store.put_tagged(&key, bytes).await,
                        Some(tag) => self.store.put_if_match(&key, bytes, tag).await,
                    };
                    // Another write came first: the object was created, changed, or (under
                    // `If-Match`) deleted since the read. Read again and decide again.
                    match written {
                        Ok(_) => return Ok(self.grant(prefix, generation, now, valid_for_ms)),
                        Err(Error::AlreadyExists(_) | Error::PreconditionFailed(_)) => {}
                        Err(Error::NotFound(_)) if tag.is_some() => {}
                        Err(error) => return Err(ClaimError::Store { key, error }),
                    }
                }
            }
        }
        Err(ClaimError::Unsettled(prefix.to_owned()))
    }

    /// The claim object of `prefix` at `key` and its tag, or none.
    async fn read(
        &self,
        key: &str,
        prefix: &str,
    ) -> Result<Option<(ClaimObject, String)>, ClaimError> {
        let (bytes, tag) = match self.store.get_tagged(key, None).await {
            Ok(read) => read,
            Err(Error::NotFound(_)) => return Ok(None),
            Err(error) => {
                let key = key.to_owned();
                return Err(ClaimError::Store { key, error });
            }
        };
        let object = ClaimObject::read(&bytes, prefix).map_err(|why| ClaimError::Unreadable {
            key: key.to_owned(),
            why,
        })?;
        Ok(Some((object, tag)))
    }

    /// Whether a claim of `prefix` has room in memory: it is there already, or there is room
    /// once the lapsed and the released claims are dropped.
    fn room_for(&self, prefix: &str) -> bool {
        let now = self.boot.now();
        let mut held = lock(&self.held);
        if held.contains_key(prefix) || held.len() < MAX_CLAIMS {
            return true;
        }
        held.retain(|_, entry| entry.until.is_some_and(|until| now < until));
        held.len() < MAX_CLAIMS
    }

    /// The refusal of the claim of `prefix` that would make `next` list more earlier claimants
    /// than `earlier_max`.
    fn earlier_full(&self, prefix: &str, next: &ClaimObject) -> ClaimError {
        let named = next.earlier.iter().map(|entry| match entry.get("node") {
            Some(serde_json::Value::String(node)) => node.clone(),
            _ => entry.to_string(),
        });
        ClaimError::EarlierFull {
            prefix: prefix.to_owned(),
            listed: next.earlier.len(),
            most: self.earlier_max,
            nodes: named.collect::<Vec<_>>().join(", "),
        }
    }

    /// Notes what a claim of `prefix` refused over `object` (if there is one) tells: if the object
    /// lists this node in `earlier`, this node's claim has gone, and it owes a drain (4.4) from
    /// now, of the claim it holds in memory if it no longer holds it live, or else of the
    /// generation `earlier` names, as a lapsed claim (a node started again holds none in memory),
    /// if there is room.
    fn learned(&self, prefix: &str, object: Option<&ClaimObject>) {
        let Some(object) = object.filter(|object| object.lists(&self.node)) else {
            return;
        };
        let now = self.boot.now();
        let mut held = lock(&self.held);
        let room = held.len() < MAX_CLAIMS;
        match held.get_mut(prefix) {
            Some(entry) if entry.is_live(now) => return,
            Some(entry) => entry.owed = Owed::NOW,
            // A claim made room for itself before it read the object (`room_for`), under the lock
            // of the calls: the check only keeps the bound if an adoption filled the table since.
            None => {
                let generation = object.earlier_generation(&self.node).unwrap_or(0);
                let entry = Entry {
                    generation,
                    until: Some(0),
                    superseded: None,
                    read: false,
                    owed: Owed::NOW,
                };
                room.then(|| held.insert(prefix.to_owned(), entry));
            }
        }
        drop(held);
        self.wake.notify_one();
    }

    /// Holds the claim of `prefix` at `generation` until `valid_for_ms` after `now`, the time of
    /// the call: the generation.
    fn grant(&self, prefix: &str, generation: u64, now: u64, valid_for_ms: u64) -> u64 {
        let until = Some(now.saturating_add(valid_for_ms));
        let entry = Entry {
            generation,
            until,
            superseded: None,
            read: false,
            owed: Owed::NOW,
        };
        lock(&self.held).insert(prefix.to_owned(), entry);
        self.count(Answered::Granted);
        // The drain loop sets its timer only while a claim may owe a drain: this one will once it
        // ends.
        self.wake.notify_one();
        generation
    }

    /// Ends the claim of `prefix` at `generation` at once, if this node holds it, live or lapsed;
    /// a release of a claim it does not hold, or released, is answered as done.
    ///
    /// # Errors
    /// [`ClaimError::NotHeld`] when this node holds the prefix at another generation.
    pub(crate) fn release(&self, prefix: &str, generation: u64) -> Result<(), ClaimError> {
        let mut held = lock(&self.held);
        match held.get_mut(prefix) {
            Some(entry) if entry.until.is_some() && entry.generation != generation => {
                Err(ClaimError::NotHeld {
                    prefix: prefix.to_owned(),
                    generation,
                    held: Some(entry.generation),
                })
            }
            Some(entry) => {
                entry.until = None;
                self.wake.notify_one();
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Notes that an object of the generation `higher` was found under `prefix`, above the
    /// generation `generation` of a record of this node (a `HEAD` that fenced it, a claim refused,
    /// or a read of the claim object): if `higher` is above `generation` and this node's claim of
    /// `prefix` is at `generation` or lower, or it has none in memory, the claim ends at once and
    /// names `higher` ([`Claims::superseded`]). A claim of a higher generation of this node's own
    /// is left as it is. A node with no room for the entry (at [`MAX_CLAIMS`]) notes nothing.
    pub(crate) fn note_superseded(&self, prefix: &str, generation: u64, higher: u64) {
        if higher <= generation {
            return;
        }
        let mut held = lock(&self.held);
        let room = held.len() < MAX_CLAIMS;
        match held.get_mut(prefix) {
            Some(entry) if entry.generation <= generation => {
                entry.until = None;
                entry.superseded = entry.superseded.max(Some(higher));
                entry.read = true;
            }
            Some(_) => {}
            None if room => {
                // A node started again holds nothing in memory: the claim it held at `generation`
                // has gone, and its drain is owed as a lapsed claim's (a read that finds this node
                // not listed settles it).
                let entry = Entry {
                    generation,
                    until: None,
                    superseded: Some(higher),
                    read: true,
                    owed: Owed::NOW,
                };
                held.insert(prefix.to_owned(), entry);
            }
            None => {}
        }
        drop(held);
        // A claim that ended may owe its drain now, as after a release.
        self.wake.notify_one();
    }

    /// At the first copy of a record of `generation` under `prefix` after the claim lapsed (5.3):
    /// when this node holds no live claim on `prefix` and has not read the claim object since its
    /// claim lapsed (or holds no entry), reads it once; a stored generation above `generation`
    /// supersedes the claim ([`Claims::note_superseded`]). A read that fails is logged and not
    /// repeated for that lapse. It never takes the lock of the claim calls.
    pub(crate) async fn read_after_lapse(&self, prefix: &str, generation: u64) {
        let Some(state_prefix) = &self.state_prefix else {
            return;
        };
        if !self.first_after_lapse(prefix, generation) {
            return;
        }
        let key = claim_key(state_prefix, prefix);
        match self.read(&key, prefix).await {
            Ok(Some((object, _))) => {
                // What a refused claim learns of an object that lists this node (4.4), the read
                // learns too: the claim has gone, and its drain is owed.
                self.learned(prefix, Some(&object));
                self.note_superseded(prefix, generation, object.generation);
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    "tierstore: outbox: reading the claim of {prefix} after it lapsed: {error}"
                );
            }
        }
    }

    /// Whether this is the first look since the claim of `prefix` lapsed, which then counts as
    /// read: false for a live claim and for one read already. A prefix with no entry gets one, for
    /// `generation`, with no deadline, if there is room.
    fn first_after_lapse(&self, prefix: &str, generation: u64) -> bool {
        let now = self.boot.now();
        let mut held = lock(&self.held);
        let room = held.len() < MAX_CLAIMS;
        match held.get_mut(prefix) {
            Some(entry) if entry.read || entry.until.is_some_and(|until| now < until) => false,
            Some(entry) => {
                entry.read = true;
                true
            }
            None => {
                let entry = Entry {
                    generation,
                    until: None,
                    superseded: None,
                    read: true,
                    owed: Owed::Settled,
                };
                if room {
                    held.insert(prefix.to_owned(), entry);
                }
                true
            }
        }
    }

    /// The generation that superseded this node's claim of `prefix`, if it was superseded.
    pub(crate) fn superseded(&self, prefix: &str) -> Option<u64> {
        lock(&self.held)
            .get(prefix)
            .and_then(|entry| entry.superseded)
    }

    /// The store the claim objects are in: the raw upstream.
    pub(crate) fn store(&self) -> &Arc<dyn Backend> {
        &self.store
    }

    /// What this node knows of `prefix`: its state, and the generation it holds or held.
    pub(crate) fn state(&self, prefix: &str) -> (ClaimState, Option<u64>) {
        let now = self.boot.now();
        let held = lock(&self.held);
        match held.get(prefix) {
            None => (ClaimState::None, None),
            Some(entry) => {
                let state = match entry.until {
                    None => ClaimState::Released,
                    Some(until) if now < until => ClaimState::Held,
                    Some(_) => ClaimState::Lapsed,
                };
                (state, Some(entry.generation))
            }
        }
    }

    /// The claims in memory, each prefix with its state.
    pub(crate) fn states(&self) -> Vec<(String, ClaimState)> {
        let now = self.boot.now();
        let held = lock(&self.held);
        let state = |entry: &Entry| match entry.until {
            None => ClaimState::Released,
            Some(until) if now < until => ClaimState::Held,
            Some(_) => ClaimState::Lapsed,
        };
        held.iter()
            .map(|(prefix, entry)| (prefix.clone(), state(entry)))
            .collect()
    }

    /// The live claims, with their deadlines: what a hand-over passes on.
    pub(crate) fn handed(&self) -> Vec<HandedClaim> {
        let now = self.boot.now();
        let held = lock(&self.held);
        held.iter()
            .filter_map(|(prefix, entry)| {
                let until = entry.until.filter(|until| now < *until)?;
                Some(HandedClaim {
                    prefix: prefix.clone(),
                    generation: entry.generation,
                    until,
                })
            })
            .collect()
    }

    /// Takes the claims `handed` a hand-over passed on, with their deadlines: those whose deadline
    /// has not passed, up to [`MAX_CLAIMS`].
    pub(crate) fn adopt(&self, handed: Vec<HandedClaim>) {
        let now = self.boot.now();
        let mut held = lock(&self.held);
        for claim in handed {
            let room = held.contains_key(&claim.prefix) || held.len() < MAX_CLAIMS;
            if claim.until <= now || !room {
                continue;
            }
            let entry = Entry {
                generation: claim.generation,
                until: Some(claim.until),
                superseded: None,
                read: false,
                owed: Owed::NOW,
            };
            held.insert(claim.prefix, entry);
        }
        drop(held);
        self.wake.notify_one();
    }
}

#[cfg(test)]
#[path = "earlier_tests.rs"]
mod earlier_tests;

#[cfg(test)]
#[path = "claims_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "fence_tests.rs"]
mod fence_tests;
