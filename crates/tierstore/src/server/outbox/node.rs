//! A node's outbox (`docs/design/ack-levels.md`, sections 6 to 8; slice 5 of section 16): the
//! lane files, the index of the records that have not passed, and the copier that sends them
//! upstream, joined for the S3 front.
//!
//! - **Writes.** A put or a delete that writes behind takes a slot ([`Outbox::reserve`]), writes
//!   one record into a lane ([`Outbox::put`], [`Outbox::delete`]) and is answered once the lane
//!   has it (`page`) or a group commit synced it (`disk`). The record enters the index and the
//!   copier as its trailer is written, under the lanes' sequence lock, so both see the records in
//!   sequence order. The directory and its lane files are made by the first record: a node that
//!   writes nothing behind makes nothing.
//! - **Bounds** (7.3, the module [`bounds`]). The records not yet passed and the bytes of the lane
//!   files are accounts of the process's resource manager (`outbox_records` and `outbox_bytes`):
//!   a write behind is charged a record and its framing before it is written, so the records and
//!   the slots of the writes on their way are at most `max_records` together, and the index and
//!   the copier's queue are bounded by it. Past `max_records`, past `high_water` percent of the
//!   `budget` in lane file bytes, or with the oldest record not yet passed older than `max_age`, a
//!   write is not taken: it goes through ([`Reserve::Through`]). A write of a key that has a
//!   record not yet passed may not go around it upstream: it is written behind past the bound
//!   while the budget has room, and refused at the budget ([`Reserve::Refused`]), as any write is
//!   at the budget while the upstream refuses the copies.
//! - **A failed sync** (6.2, the module [`lost`]). A group commit whose sync fails fails its
//!   writers; the records of the lane files whose sync failed are read back and checked, and
//!   those that do not check are lost: named in the log, counted, taken out of the index and
//!   never copied. The outbox takes no write behind after it, until the process restarts.
//! - **Reads.** [`Outbox::lookup`] gives a key's newest record that is not fenced: a put is read
//!   from its lane, whole or by range ([`Outbox::body`]); a delete is a tombstone. A listing merges the records into
//!   the upstream's pages ([`Outbox::listed`], [`Outbox::unrecorded`]).
//! - **Passing.** [`Outbox::run`] runs the copier and, after each step of it, takes the records
//!   that passed out of the index, writes the floor below which every record has passed
//!   ([`super::floor`]), and removes the lane files that lanes moved off and whose records are all
//!   below it, unless a read holds one.
//! - **Start.** [`Outbox::open`] replays the directory, if there is one (6.4): the records at or
//!   above the floor enter the index and the copier, so a restart copies again only what had not
//!   passed. A record of a kind this release cannot read but must keep holds the floor below it,
//!   and while one is live the outbox takes no write.
//! - **Hand-over** (6.5, `hand.rs`). Only the process that holds the cache lock writes behind and
//!   copies. At a hand-over of the lock the outbox takes no write and starts no copy from then on
//!   ([`Outbox::stop`], [`Reserve::NotOwner`]), and [`Outbox::hand_over`] waits for the writes on
//!   their way, syncs every lane file (so a `page` record is durable too), waits for the copies in
//!   flight to answer, and settles what passed, before the lock is passed; the process that takes
//!   it replays the rest. A cache that loses its lock stops the outbox as well, and writes no floor
//!   and removes no lane file from then on ([`Outbox::lose`]).
//! - **Barriers.** A write through, and a flush, wait for the records of their order group
//!   committed before them ([`barrier`]).
//! - **Losses and the view** (9, [`ledger`], [`view`]). Each record the node loses (a failed sync, a
//!   body that does not read back, a record the last report lists that the replay lacks, a kept
//!   record the operator drops, a record fenced by a higher generation) is counted by why and named, up to `report_keys` names. The kept
//!   records, the records not passed and the counts of section 10 are read through [`view`].
//! - **The report.** With a `state_prefix`, [`Outbox::run`] writes the node's report under it as
//!   it changes ([`super::report`]).
//! - **Claims** (`docs/design/write-behind-ownership.md`, slice C1; [`claimed`]). Under an open
//!   prefix with claim segments a write goes behind only while the node holds a live claim on the
//!   key's claimable prefix ([`super::claims`]): the claim is looked at when the write takes its
//!   slot, and again as its trailer is written; a record whose trailer finds it gone ends void, and
//!   its body is read back from its lane once to be written through ([`Wrote::Void`]). Each record
//!   carries the generation of the claim it was taken under (slice C3).
//! - **The fence** (5.2 and 5.3; [`fenced`]). A record the copier passes as fenced, because a
//!   `HEAD` showed an object of a higher generation, does not leave: it stays in the index, as
//!   fenced, and is never copied or served. It is counted and named lost `fenced` once, the
//!   claim it was written under ends, and the operator lists it with the kept records and drops
//!   it. The floor stays below it, so a restart fences it again.

mod bodies;
mod bounds;
mod claimed;
mod counted;
mod disk;
mod fenced;
mod ledger;
mod lost;
mod settings;
mod view;

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt as _;
use tierstore_limits::{Charge, Lease, Manager, Resource};
use tierstore_outbox_index::{
    IndexError, Kind as IndexKind, LaneId, Location, Lookup, OutboxIndex, Record as IndexRecord,
    Seq as IndexSeq,
};
use tokio::sync::Notify;

use super::claims::{BootClock, Claims};
use super::files::{LaneFiles, LaneName};
use super::format::{Header, Kind, Level, WriteMode};
use super::lanes::{Ended, LaneConfig, Lanes, Stored};
use super::node_id::NodeId;
use super::replay::Replay;
use super::{LaneError, lock};
use crate::server::peer::Peers;

#[path = "hand.rs"]
mod hand;
use crate::outbox_copier::{
    Action, Copier, CopierConfig, Group, Passed, PutRecord, Record, Seq, WriteMode as CopyMode,
};
use crate::{Backend, Clock, Error, Listed, Meta, PartBody, Sleeper, TreeDigest, blocking};

pub(crate) mod barrier;
#[cfg(test)]
pub(crate) use counted::Histogram;
pub(crate) use counted::{COPY_BOUNDS_MS, OutboxMetrics};
use ledger::Ledger;
pub(crate) use ledger::{LostRecord, LostWhy};
pub(crate) use settings::{Behind, OpenPrefix, Ordered, OutboxSettings, PeerSettings};
use settings::{copy_group, order_group, under};
pub(crate) use view::Replayed;
pub(crate) use view::View;

/// The lanes of an outbox, over its directory.
type OutboxLanes = Lanes<Arc<dyn LaneFiles>>;

/// What [`Outbox::reserve`] decides for a write.
pub(crate) enum Reserve {
    /// The write goes behind, holding this slot until its record is committed or given up.
    Behind(Slot),
    /// The write goes through, as it would without an outbox; its reason is counted
    /// ([`Outbox::written_through`]).
    Through,
    /// The write may go neither way, for the reason given (it names the limit): the key has a
    /// record not yet passed, which a write through would go around upstream, and the outbox
    /// cannot take another; or the outbox is at its budget and the upstream refuses the copies.
    Refused(String),
    /// The write may go neither way: this process handed the cache lock over, or lost it, so the
    /// outbox is another process's to order (6.5).
    NotOwner,
}

pub(crate) use bounds::{Through, held_back};
pub(crate) use claimed::{Gate, VoidRecord, Wrote};

/// The charge of one write on its way, a record and its framing: given back when it is dropped;
/// once its record is committed, the record is counted among those not yet passed and its bytes
/// in its lane file instead.
pub(crate) struct Slot {
    shared: Arc<Shared>,
    used: bool,
    charge: Option<Lease>,
    /// The claim the write was taken under, which its trailer looks at again.
    gate: Gate,
}

impl Drop for Slot {
    fn drop(&mut self) {
        if !self.used {
            self.shared.state().reserved -= 1;
            self.shared.freed.notify_waiters();
        }
    }
}

/// What a write behind was answered with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Written {
    /// The record's sequence number.
    pub(crate) seq: u64,
    /// The body's SHA-256, as lower-case hex: the put's `ETag`.
    pub(crate) sha256: String,
}

/// A key's newest record, as a read finds it.
pub(crate) enum Found {
    /// A put not yet passed: the key is read from its lane.
    Live(Box<LiveRecord>),
    /// A delete not yet passed: the key is absent, whatever the upstream holds.
    Deleted,
}

/// A put record a read serves: its lane file is not removed while this is held.
pub(crate) struct LiveRecord {
    /// The object as the record has it: its size, its SHA-256 as the tag, and when it was
    /// committed (for a record found by the replay, when the outbox was opened).
    pub(crate) meta: Meta,
    /// The level the put asked for.
    pub(crate) level: Level,
    stored: Stored,
    pin: Pin,
}

/// A read of a lane file, which holds the file until it is dropped.
struct Pin {
    shared: Arc<Shared>,
    file: LaneName,
}

impl Drop for Pin {
    fn drop(&mut self) {
        if let Some(file) = self.shared.state().files.get_mut(&self.file) {
            file.readers -= 1;
        }
    }
}

/// A record that has not passed, as the outbox keeps it beside the index.
#[derive(Clone, Debug)]
struct Held {
    key: String,
    level: Level,
    stored: Stored,
    modified: u64,
    /// The generation of the claim it was written under (0: none).
    generation: u64,
    /// The higher generation a `HEAD` showed under its key, once the copier fenced it.
    fenced: Option<u64>,
}

/// What the outbox knows of a lane file.
#[derive(Debug, Default)]
struct FileState {
    /// The highest sequence number of a record in it; 0 for none.
    max_seq: u64,
    /// Whether the lanes moved off it, or it is from before the start: nothing more is written
    /// to it.
    left: bool,
    /// Whether it holds a record this release must keep and cannot read: never removed.
    kept: bool,
    /// The reads of it that are running.
    readers: usize,
    /// Its bytes, charged to `outbox_bytes` until it is removed: what its records took up to the
    /// last one committed, or its length once the lanes moved off it (a void record's bytes are
    /// charged with the next record of its file, or then).
    bytes: Option<Lease>,
}

impl FileState {
    /// Charges the file's bytes up to `end`, if that is more than they were.
    fn grow(&mut self, manager: &Manager, end: u64) {
        match &mut self.bytes {
            Some(lease) if lease.charge().get(Resource::OutboxBytes) < end => {
                lease.resize(Resource::OutboxBytes, end);
            }
            Some(_) => {}
            None => self.bytes = Some(manager.fixed(Charge::of(Resource::OutboxBytes, end))),
        }
    }
}

/// The outbox's records and files, under one lock. The lock order is the lanes' sequence lock,
/// then this, then the copier's queue.
struct State {
    index: OutboxIndex,
    held: BTreeMap<u64, Held>,
    /// The slots of the writes on their way, which a hand-over waits for (their charges are on
    /// the manager).
    reserved: usize,
    /// The records of `held`, charged to `outbox_records`.
    records: Lease,
    /// The records the copier passed that the index has not taken out yet, because an older record
    /// of the key has not passed: at most one for each record held.
    passed: Vec<u64>,
    files: BTreeMap<LaneName, FileState>,
    /// The sequence numbers of the records kept unread (12.2): the floor stays below them.
    kept: BTreeSet<u64>,
    /// The floor on the disk.
    floor: u64,
    /// Set by [`Outbox::stop`]: no write is taken from then on.
    stopped: bool,
    /// Whether [`Outbox::hand_over`] has handed the outbox over.
    handed: bool,
    /// Set by [`Outbox::lose`], under the disk lock: the cache lost its lock; no floor is written
    /// and no lane file removed from then on.
    lost: bool,
}

/// What the writes, the reads, the copier's bodies and the loop share.
struct Shared {
    files: Arc<dyn LaneFiles>,
    lane_config: LaneConfig,
    /// The process's resource manager: the accounts `outbox_records` and `outbox_bytes`.
    manager: Manager,
    /// `max_age`, in milliseconds of `clock`.
    max_age: u64,
    /// Whether the records of the lane files whose sync failed were read back (once).
    checked: AtomicBool,
    /// The writes that went through, the answers and the barriers, counted.
    counted: counted::Counted,
    /// The records lost, by why, and the first of them named.
    ledger: Ledger,
    clock: Arc<dyn Clock>,
    /// The lanes, once the directory is there.
    lanes: Mutex<Option<Arc<OutboxLanes>>>,
    state: Mutex<State>,
    /// Held for each settling (which makes lane files, writes the floor and removes lane files)
    /// and while the loss of the cache lock is taken (`disk.rs`). Taken before `state`.
    disk: Mutex<()>,
    /// Notified each time a slot is given back or used: a hand-over waits on it for the writes on
    /// their way.
    freed: Notify,
}

impl Shared {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn lanes_now(&self) -> Option<Arc<OutboxLanes>> {
        lock(&self.lanes).clone()
    }

    /// The lanes, made with the directory by the first record.
    fn lanes_or_open(&self) -> Result<Arc<OutboxLanes>, LaneError> {
        let mut lanes = lock(&self.lanes);
        if let Some(lanes) = &*lanes {
            return Ok(Arc::clone(lanes));
        }
        self.files
            .make_dir()
            .map_err(|source| LaneError::Dir { source })?;
        let (opened, _empty) = Lanes::open(Arc::clone(&self.files), self.lane_config)?;
        *lanes = Some(Arc::clone(&opened));
        Ok(opened)
    }

    /// Takes the record `stored` of `header` into the index and the copier, as its trailer is
    /// written: called under the lanes' sequence lock, so in sequence order.
    fn committed(
        &self,
        copier: &Copier,
        slot: &mut Slot,
        header: &Header,
        group: Group,
        stored: &Stored,
    ) {
        let modified = self.clock.now();
        let mut state = self.state();
        slot.used = true;
        state.reserved -= 1;
        self.freed.notify_waiters();
        let file = state.files.entry(stored.at.file).or_default();
        file.max_seq = file.max_seq.max(stored.seq);
        file.grow(&self.manager, stored.at.end());
        // The slots keep the index below its bound, so this logs only a fault of the outbox.
        let _ = state
            .index
            .insert(index_record(header, stored))
            .inspect_err(|error| {
                tracing::error!(
                    "tierstore: outbox: record {} not indexed: {error}",
                    stored.seq
                );
            });
        state
            .held
            .insert(stored.seq, held(header, stored, modified));
        count_records(&mut state);
        // The record holds its place now: the slot's charge goes.
        drop(slot.charge.take());
        // The copier takes every record the slots allowed, in sequence order.
        let _ = copier
            .commit(copy_record(header, group, stored))
            .inspect_err(|error| {
                tracing::error!(
                    "tierstore: outbox: record {} not queued: {error}",
                    stored.seq
                );
            });
    }

    /// Takes the records `passed` out of the index, notes the files `left`, writes the floor
    /// when it moved, and removes the files whose records are all below it: under the disk lock,
    /// and nothing once the outbox took the loss of the cache lock (`disk.rs`).
    fn settle(&self, passed: Vec<(Seq, Passed)>, left: Vec<(LaneName, u64)>) -> io::Result<()> {
        let Some(lanes) = self.lanes_now() else {
            return Ok(());
        };
        let _disk = lock(&self.disk);
        if self.state().lost {
            return Ok(());
        }
        if !left.is_empty()
            && let Err(error) = lanes.prepare()
        {
            tracing::warn!("tierstore: outbox: making the next lane files: {error}");
        }
        {
            let mut state = self.state();
            for (name, len) in left {
                let file = state.files.entry(name).or_default();
                file.left = true;
                file.grow(&self.manager, len);
            }
            let now = self.clock.now();
            for (seq, how) in &passed {
                let copied = matches!(how, Passed::Created | Passed::Same | Passed::Deleted);
                if let Some(held) = state.held.get(&seq.0).filter(|_| copied) {
                    self.counted.copied(now.saturating_sub(held.modified));
                }
            }
            state
                .passed
                .extend(passed.into_iter().map(|(seq, _)| seq.0));
            let had = state.held.len();
            take_out(&mut state);
            if had > 0 && state.held.is_empty() {
                tracing::info!("tierstore: outbox: every record has passed");
            }
        }
        let floor = lanes.with_next_seq(|next| {
            let state = self.state();
            let held = state.held.keys().next().copied();
            let kept = state.kept.first().copied();
            [held, kept].into_iter().flatten().min().unwrap_or(next)
        });
        self.write_down(floor)
    }
}

/// Takes the passed records out of the index, oldest first, so a record passes after the older
/// records of its key that passed with it; one whose key has an older record not yet passed waits
/// for it, to the next settling.
fn take_out(state: &mut State) {
    let mut passed = std::mem::take(&mut state.passed);
    passed.sort_unstable();
    for seq in passed {
        match state.index.pass(IndexSeq(seq)) {
            Ok(_) | Err(IndexError::UnknownSeq { .. }) => {
                state.held.remove(&seq);
            }
            Err(_) => state.passed.push(seq),
        }
    }
    count_records(state);
}

/// Charges `outbox_records` with the records not yet passed.
fn count_records(state: &mut State) {
    let held = u64::try_from(state.held.len()).unwrap_or(u64::MAX);
    state.records.resize(Resource::OutboxRecords, held);
}

fn index_record(header: &Header, stored: &Stored) -> IndexRecord {
    IndexRecord {
        key: header.key.clone(),
        seq: IndexSeq(stored.seq),
        kind: match header.kind {
            Kind::Put => IndexKind::Put,
            Kind::Delete => IndexKind::Delete,
        },
        location: Location {
            lane: LaneId(stored.at.file.0),
            offset: stored.at.offset,
            len: stored.at.len,
        },
        generation: header.generation,
    }
}

fn held(header: &Header, stored: &Stored, modified: u64) -> Held {
    Held {
        key: header.key.clone(),
        level: header.level,
        stored: *stored,
        modified,
        generation: header.generation,
        fenced: None,
    }
}

/// The copier's record of `header`, stored as `stored`.
fn copy_record(header: &Header, group: Group, stored: &Stored) -> Record {
    let action = match header.kind {
        Kind::Delete => Action::Delete,
        Kind::Put => Action::Put(PutRecord {
            mode: match header.mode {
                WriteMode::Plain => CopyMode::Replace,
                WriteMode::CreateOnly => CopyMode::Create,
            },
            len: stored.body_len,
            sha256: TreeDigest::from_bytes(stored.sha256),
        }),
    };
    Record {
        seq: Seq(stored.seq),
        key: header.key.clone(),
        group,
        action,
        generation: header.generation,
    }
}

/// The outbox of a node: see the module.
pub(crate) struct Outbox {
    shared: Arc<Shared>,
    copier: Arc<Copier>,
    /// The store the copier writes to, and the report is written to.
    upstream: Arc<dyn Backend>,
    open: Vec<OpenPrefix>,
    ordered: Vec<Ordered>,
    barrier_wait: Duration,
    sleeper: Arc<dyn Sleeper>,
    /// The barriers waiting now.
    barriers: AtomicUsize,
    /// The settings of the report (`state_prefix`, `report_interval`, `report_keys`).
    state_prefix: Option<String>,
    report_interval: Duration,
    report_keys: usize,
    /// The copier's waits between the attempts of a failed copy: the first and the most.
    retry: (Duration, Duration),
    /// What the replay found, until the start check takes it.
    replayed: Mutex<Option<Replayed>>,
    /// The writer of the report, once the loop has read the last report.
    writer: tokio::sync::Mutex<Option<super::report::Writer>>,
    /// The node's claims (`docs/design/write-behind-ownership.md` 4.2).
    claims: Arc<Claims>,
    /// The peer channel's key, listener, claim cache and counts (4.4, 9; slice C4).
    peers: Arc<Peers>,
}

impl Outbox {
    /// Opens the outbox of `files`: replays it if its directory is there (6.4), and makes nothing
    /// if it is not. The keys under the open prefixes of `settings` may be written behind; the
    /// copier copies to `upstream`, timing its retries, and the barriers their deadlines, by
    /// `clock` and waiting through `sleeper`. Its bounds are set on `manager` (`outbox_records`
    /// and `outbox_bytes`), and what the replay found is charged to them whatever they are.
    ///
    /// # Errors
    /// The directory cannot be listed or replayed, or its floor file does not read.
    pub(crate) fn open(
        files: Arc<dyn LaneFiles>,
        settings: &OutboxSettings,
        upstream: Arc<dyn Backend>,
        clock: Arc<dyn Clock>,
        sleeper: Arc<dyn Sleeper>,
        manager: Manager,
    ) -> Result<Self, LaneError> {
        let there = match files.list() {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(source) => return Err(LaneError::Dir { source }),
        };
        // Only a node with a `state_prefix` names itself upstream (its claims and its report), so
        // only one has an id: an outbox without one still makes nothing until a write behind.
        let node = match &settings.state_prefix {
            Some(_) => NodeId::kept_in(files.as_ref())?.as_str().to_owned(),
            None => String::new(),
        };
        let (lanes, replay) = if there {
            let (lanes, replay) = Lanes::open(Arc::clone(&files), settings.lanes)?;
            (Some(lanes), replay)
        } else {
            (None, Replay::default())
        };
        let max_records = settings.copier.max_records.get();
        bounds::set(&manager, settings);
        let now = clock.now();
        let mut state = State {
            // What the replay found was acknowledged: the index takes all of it, as the copier
            // does below, even past a bound lowered since the records were written.
            index: OutboxIndex::new(max_records.max(replay.records.len())),
            held: BTreeMap::new(),
            reserved: 0,
            records: manager.fixed(Charge::EMPTY),
            passed: Vec::new(),
            files: BTreeMap::new(),
            kept: replay.kept.iter().map(|kept| kept.seq).collect(),
            floor: replay.floor,
            stopped: false,
            handed: false,
            lost: false,
        };
        for name in &replay.files {
            let len = files.len(*name).map_err(|source| LaneError::File {
                op: "read",
                file: *name,
                source,
            })?;
            let file = state.files.entry(*name).or_default();
            file.left = true;
            file.grow(&manager, len);
        }
        for kept in &replay.kept {
            state.files.entry(kept.at.file).or_default().kept = true;
        }
        let open = settings.open.clone();
        let mut records = Vec::with_capacity(replay.records.len());
        for found in &replay.records {
            let (header, stored) = (&found.header, &found.stored);
            let file = state.files.entry(stored.at.file).or_default();
            file.max_seq = file.max_seq.max(stored.seq);
            if let Err(error) = state.index.restore(index_record(header, stored)) {
                tracing::error!(
                    "tierstore: outbox: record {} not indexed: {error}",
                    stored.seq
                );
                continue;
            }
            state.held.insert(stored.seq, held(header, stored, now));
            let open_of = under(&open, &header.key);
            records.push(copy_record(
                header,
                copy_group(open_of, &header.group),
                stored,
            ));
        }
        count_records(&mut state);
        // The copier takes all of it too, and the slots take no new record until the records are
        // below the bound again.
        let copier_config = CopierConfig {
            max_records: settings
                .copier
                .max_records
                .max(NonZeroUsize::new(records.len()).unwrap_or(NonZeroUsize::MIN)),
            ..settings.copier
        };
        let shared = Arc::new(Shared {
            files,
            lane_config: settings.lanes,
            manager,
            max_age: u64::try_from(settings.max_age.as_millis()).unwrap_or(u64::MAX),
            checked: AtomicBool::new(false),
            counted: counted::Counted::default(),
            ledger: Ledger::new(settings.report_keys),
            clock: Arc::clone(&clock),
            lanes: Mutex::new(lanes),
            state: Mutex::new(state),
            disk: Mutex::new(()),
            freed: Notify::new(),
        });
        shared.counted.torn.store(
            u64::try_from(replay.cuts.len()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        let bodies = Arc::new(bodies::LaneBodies(Arc::clone(&shared)));
        let copier = Copier::new(
            Arc::clone(&upstream),
            bodies,
            clock,
            Arc::clone(&sleeper),
            copier_config,
        );
        for record in records {
            // The copier's bound counts every replayed record, so this logs only a fault.
            let _ = copier.commit(record).inspect_err(|error| {
                tracing::error!("tierstore: outbox: a replayed record not queued: {error}");
            });
        }
        if !replay.records.is_empty() || !replay.kept.is_empty() {
            tracing::info!(
                "tierstore: outbox: replayed {} records to copy, {} kept unread, {} below the floor",
                replay.records.len(),
                replay.kept.len(),
                replay.below_floor
            );
        }
        let claims = Arc::new(
            Claims::new(
                node,
                settings.state_prefix.clone(),
                Arc::clone(&upstream),
                Arc::new(BootClock),
            )
            .with_earlier_max(settings.earlier_max)
            .with_peer(settings.peer.advertise.clone().unwrap_or_default()),
        );
        copier.set_claimed(fenced::Fencing::of(&claims, &open));
        let replayed = settings.state_prefix.as_ref().map(|_| Replayed {
            floor: replay.floor,
            seqs: replay
                .records
                .iter()
                .map(|found| found.stored.seq)
                .chain(replay.kept.iter().map(|kept| kept.seq))
                .collect(),
        });
        Ok(Self {
            shared,
            copier: Arc::new(copier),
            upstream,
            open,
            ordered: settings.ordered.clone(),
            barrier_wait: settings.barrier_wait,
            sleeper,
            barriers: AtomicUsize::new(0),
            state_prefix: settings.state_prefix.clone(),
            report_interval: settings.report_interval,
            report_keys: settings.report_keys,
            retry: (settings.copier.retry_min, settings.copier.retry_max),
            replayed: Mutex::new(replayed),
            writer: tokio::sync::Mutex::new(None),
            claims,
            peers: Arc::new(Peers::new(&settings.peer)),
        })
    }

    /// The open prefix `key` is under, if one is: the longest that holds it.
    pub(crate) fn open_for(&self, key: &str) -> Option<&OpenPrefix> {
        under(&self.open, key)
    }

    /// Whether `key` has a record that has not passed and is not fenced: a write of it through
    /// the upstream would go around that record.
    pub(crate) fn has_record(&self, key: &str) -> bool {
        self.shared.state().index.lookup(key).is_some()
    }

    /// Writes a put of `key` behind, of the body `body` of `len` bytes if the request declared
    /// it, as `behind` says; create-only for `create_only`. Answered once the record is in its
    /// lane (`page`) or synced (`disk`); or void, when its trailer finds the claim it was taken
    /// under gone, with its body in its lane to be written through ([`Wrote::Void`]).
    ///
    /// # Errors
    /// [`Error::AlreadyExists`] for a create-only put of a key with a live record, the body's own
    /// error (the record is then void), or a failure of the lanes.
    pub(crate) async fn put_or_void(
        &self,
        slot: Slot,
        behind: &Behind,
        key: &str,
        create_only: bool,
        len: Option<u64>,
        mut body: PartBody<'_>,
    ) -> Result<Wrote, Error> {
        if create_only && matches!(self.lookup_raw(key), Some(Lookup::Live { .. })) {
            return Err(Error::AlreadyExists(key.to_owned()));
        }
        let header = Header {
            kind: Kind::Put,
            level: behind.level,
            mode: if create_only {
                WriteMode::CreateOnly
            } else {
                WriteMode::Plain
            },
            key: key.to_owned(),
            group: behind.header_group(),
            declared_len: len,
            generation: slot.gate.generation(),
        };
        let lanes = self.lanes().await?;
        let begun = Arc::clone(&lanes);
        let begin = header.clone();
        let mut writer = joined(blocking::wait(move || begun.begin(&begin)).await)?;
        while let Some(chunk) = body.next().await {
            let bytes = match chunk {
                Ok(bytes) => bytes,
                Err(error) => {
                    let gave_up = blocking::work(move || writer.abort()).await;
                    if let Ok(Err(why)) = gave_up {
                        tracing::warn!("tierstore: outbox: a failed body's record: {why}");
                    }
                    return Err(error);
                }
            };
            writer = joined(blocking::work(move || writer.write(&bytes).map(|()| writer)).await)?;
        }
        self.commit(writer, slot, header, behind).await
    }

    /// Writes a delete of `key` behind, as `behind` says: the key reads as absent from now on,
    /// and the copier deletes it upstream after its earlier records; or void, as a put is.
    ///
    /// # Errors
    /// A failure of the lanes.
    pub(crate) async fn delete_or_void(
        &self,
        slot: Slot,
        behind: &Behind,
        key: &str,
    ) -> Result<Wrote, Error> {
        let header = Header {
            kind: Kind::Delete,
            level: behind.level,
            mode: WriteMode::Plain,
            key: key.to_owned(),
            group: behind.header_group(),
            declared_len: None,
            generation: slot.gate.generation(),
        };
        let lanes = self.lanes().await?;
        let begin = header.clone();
        let writer = joined(blocking::wait(move || lanes.begin(&begin)).await)?;
        self.commit(writer, slot, header, behind).await
    }

    async fn lanes(&self) -> Result<Arc<OutboxLanes>, Error> {
        let shared = Arc::clone(&self.shared);
        joined(blocking::work(move || shared.lanes_or_open()).await)
    }

    /// Commits the record `writer` wrote: into the index and the copier as its trailer is
    /// written, then, for `disk`, through the group commit; or void, if the claim its slot was
    /// taken under is not live as its trailer is written, with its lane file held for the read of
    /// its body.
    async fn commit(
        &self,
        writer: super::lanes::RecordWriter<Arc<dyn LaneFiles>>,
        mut slot: Slot,
        header: Header,
        behind: &Behind,
    ) -> Result<Wrote, Error> {
        let (shared, copier) = (Arc::clone(&self.shared), Arc::clone(&self.copier));
        let claims = Arc::clone(&self.claims);
        let group = copy_group(Some(&behind.open), &header.group);
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let gate = std::mem::replace(&mut slot.gate, Gate::Free);
        let committed = blocking::wait(move || {
            let done = writer.commit_gated(
                || claimed::is_live(&claims, &gate),
                |stored, live| {
                    if live {
                        shared.committed(&copier, &mut slot, &header, group, stored);
                    } else {
                        shared.hold_file(stored.at.file);
                    }
                },
            );
            // The first writer told of a failed sync reads back what it may have cost (6.2), on
            // this thread, which finishes it even if the writer goes away; it logs where the
            // writer would.
            if let Err(LaneError::SyncFailed { .. }) = &done {
                tracing::dispatcher::with_default(&dispatch, || shared.lose_unread(&copier));
            }
            // A void record's hold on its lane file becomes its pin here, on this thread, so the
            // hold is let go with the answer even when the request has gone away meanwhile.
            done.map(|ended| match ended {
                Ended::Live(stored) => Wrote::Behind(Written {
                    seq: stored.seq,
                    sha256: hex::encode(stored.sha256),
                }),
                Ended::Void(stored) => Wrote::Void(VoidRecord::of(&shared, stored)),
            })
        })
        .await;
        joined(committed)
    }

    fn lookup_raw(&self, key: &str) -> Option<Lookup> {
        self.shared.state().index.lookup(key)
    }

    /// The newest record of `key` not yet passed and not fenced, if it has one: a live put holds
    /// its lane file until it is dropped.
    pub(crate) fn lookup(&self, key: &str) -> Option<Found> {
        let mut state = self.shared.state();
        let seq = match state.index.lookup(key)? {
            Lookup::Tombstone { .. } => return Some(Found::Deleted),
            Lookup::Live { seq, .. } => seq.0,
        };
        let record = state.held.get(&seq)?.clone();
        state
            .files
            .entry(record.stored.at.file)
            .or_default()
            .readers += 1;
        drop(state);
        Some(Found::Live(Box::new(LiveRecord {
            meta: meta_of(&record),
            level: record.level,
            stored: record.stored,
            pin: Pin {
                shared: Arc::clone(&self.shared),
                file: record.stored.at.file,
            },
        })))
    }

    /// The body of `record`, or, with `window`, its `len` bytes from byte `first`, read from its
    /// lane a chunk at a time and checked as it is read (the whole body against its SHA-256, a
    /// window against the CRC32C of each chunk it reads).
    pub(crate) fn body(
        &self,
        record: Box<LiveRecord>,
        window: Option<(u64, u64)>,
    ) -> PartBody<'static> {
        let LiveRecord { stored, pin, .. } = *record;
        bodies::read_body(&self.shared, stored, window, Some(pin))
    }

    /// Takes out of `page` the keys this outbox has a record of, live or deleted: a listing adds
    /// the live ones from [`Outbox::listed`].
    pub(crate) fn unrecorded(&self, page: &mut Vec<Listed>) {
        let state = self.shared.state();
        page.retain(|listed| state.index.lookup(&listed.key).is_none());
    }

    /// The keys under `prefix` with a live record, in key order, after `after` and up to `upto`
    /// when given, at most `limit` of them.
    pub(crate) fn listed(
        &self,
        prefix: &str,
        after: Option<&str>,
        upto: Option<&str>,
        limit: usize,
    ) -> Vec<Listed> {
        let state = self.shared.state();
        state
            .index
            .range(prefix, after)
            .take_while(|(key, _)| upto.is_none_or(|upto| *key <= upto))
            .filter_map(|(_, lookup)| match lookup {
                Lookup::Live { seq, .. } => state.held.get(&seq.0),
                Lookup::Tombstone { .. } => None,
            })
            .take(limit)
            .map(|record| {
                let meta = meta_of(record);
                Listed {
                    key: record.key.clone(),
                    size: meta.size,
                    modified: meta.modified,
                    tag: meta.tag,
                }
            })
            .collect()
    }

    /// Copies the records, settles what passed after each step of the copier, writes the report
    /// if the outbox has a `state_prefix` ([`super::report`]), and drains the earlier claimants of
    /// the claims it no longer holds ([`Outbox::draining`]), until `halt` is notified.
    /// The copies in flight are then cut: their records stay, and are copied again after the next
    /// start.
    pub(crate) async fn run(&self, halt: &Notify) {
        let mut moved = self.copier.subscribe();
        let settling = async {
            loop {
                self.settle().await;
                if moved.changed().await.is_err() {
                    return;
                }
            }
        };
        tokio::select! {
            () = halt.notified() => {}
            () = self.copier.run() => {}
            () = settling => {}
            () = super::report::report(self) => {}
            () = self.draining() => {}
        }
    }

    /// One settling of what passed (see [`Shared::settle`]), after the records the copier keeps
    /// because their bodies do not read back are lost (7.2).
    pub(crate) async fn settle(&self) {
        self.lose_read_back();
        let passed = self.fence(self.copier.take_passed());
        let left = self
            .shared
            .lanes_now()
            .map(|lanes| lanes.take_left())
            .unwrap_or_default();
        let shared = Arc::clone(&self.shared);
        match blocking::work(move || shared.settle(passed, left)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!("tierstore: outbox: settling what passed: {error}"),
            Err(error) => tracing::warn!("tierstore: outbox: settling what passed: {error}"),
        }
    }

    /// The records not yet passed, kept ones included.
    #[cfg(test)]
    pub(crate) fn unpassed(&self) -> usize {
        self.shared.state().held.len()
    }

    /// The floor on the disk: every record below it has passed.
    #[cfg(test)]
    pub(crate) fn floor(&self) -> u64 {
        self.shared.state().floor
    }

    /// The copier, for the tests' counts.
    #[cfg(test)]
    pub(crate) fn copier(&self) -> &Copier {
        &self.copier
    }
}

fn meta_of(record: &Held) -> Meta {
    Meta {
        size: record.stored.body_len,
        tag: hex::encode(record.stored.sha256),
        modified: record.modified,
        write_token: None,
        stub: None,
        generation: None,
    }
}

/// The answer of a call on the blocking lanes, or why it gave none.
fn joined<T, E: std::fmt::Display>(
    done: Result<Result<T, E>, impl std::fmt::Display>,
) -> Result<T, Error> {
    match done {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(Error::Other(error.to_string())),
        Err(error) => Err(Error::Other(format!("outbox: {error}"))),
    }
}
