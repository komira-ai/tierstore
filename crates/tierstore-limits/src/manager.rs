//! The manager: one account per resource, shared by every holder through an `Arc`, the
//! reservations a request holds before its items exist, and the registration of the kinds and
//! items the sweep may let go.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use crate::account::{Account, How, WHOLE};
use crate::charge::Charge;
use crate::kind::{Kind, KindId};
use crate::lease::Lease;
use crate::lru::{Cell, Lru, Scan, Taken};
use crate::pool::Owner;
use crate::queue::{Blocking, Inline, Line, QUEUE_LIMIT, Queues};
use crate::refusal::Over;
use crate::resource::Resource;
use crate::shed::Shedder;
use crate::snapshot::{Row, Snapshot};
use crate::sweep::{HIGH_PERMILLE, LOW_PERMILLE};

/// An external gauge of a resource, read when the accounts are exported: what is held of the
/// resource and what of that is in use, as `(held, in_use)`. For a resource whose holders already
/// count themselves (a semaphore), so that its hot path makes no call to the manager.
pub type Source = Arc<dyn Fn() -> (u64, u64) + Send + Sync>;

/// The highest in use of a resource that its holder recorded itself (the peak of a gate whose
/// level moves between two exports), read when the accounts are exported and taken into the
/// resource's `in_use_peak`.
pub type Peak = Arc<dyn Fn() -> u64 + Send + Sync>;

/// What is called when what is held of a resource crosses [`HIGH_PERMILLE`] of its budget: once
/// per crossing, the resource named, on the thread whose charge or budget change crossed it. It
/// runs with no lock of the manager held, but it may run under a caller's lock (a charge may be
/// made under one), so it only signals: it wakes the thread that calls [`Manager::sweep`].
pub type Pressure = Arc<dyn Fn(Resource) + Send + Sync>;

/// The admission limit of a resource unless the builder sets another: whole-tree reservations
/// may fill 900 thousandths of the cache bytes, the rest of the resources their whole budget.
fn default_admit(resource: Resource) -> u32 {
    if resource == Resource::CacheReserved {
        900
    } else {
        WHOLE
    }
}

/// The state every handle of one manager shares.
pub(crate) struct Shared {
    accounts: [Account; Resource::COUNT],
    /// The manager's one lock: the list and the kinds, and what changes rarely and is read when
    /// exporting. Never taken by a charge, a release, a touch or a lease's drop.
    inner: Mutex<Inner>,
    /// The leases of items on the list dropped and not yet taken off it.
    pub(crate) dead: AtomicU64,
    /// The callback of a crossing of the high mark.
    pressure: Pressure,
    /// What the queues of waiting requests show without the lock: how many wait, what they
    /// need, and the need of each queue's head.
    pub(crate) line: Line,
    /// Where `admit` makes room, off the async runtime's threads.
    pub(crate) blocking: Arc<dyn Blocking>,
    /// The most requests one queue holds.
    pub(crate) queue_limit: u64,
    /// The shedder of each resource let go of in bulk ([`Manager::shed_with`]), kept weak: a lock
    /// of its own, so that a sweep or a room looks its resource's up without taking `inner`.
    shedders: Mutex<BTreeMap<Resource, Weak<dyn Shedder>>>,
    /// Whether this process shares the machine with the other process of a hand-over now
    /// ([`Manager::begin_overlap`]).
    pub(crate) overlapping: AtomicBool,
    /// How many times `inner` was taken (the tests that prove a path takes no lock).
    #[cfg(test)]
    pub(crate) inner_locks: AtomicU64,
}

/// What the manager's lock guards.
pub(crate) struct Inner {
    /// Where each resource's budget came from, by [`Resource::index`].
    sources: Vec<String>,
    /// The carve-outs, one per resource and user.
    carves: Vec<(Resource, &'static str, u64)>,
    /// The external gauges.
    watches: Vec<(Resource, Source)>,
    /// The peaks the holders record.
    peaks: Vec<(Resource, Peak)>,
    /// The kinds, by [`KindId`].
    kinds: Vec<Registered>,
    /// The items that can be let go.
    lru: Lru,
    /// The queues of the requests that wait for room, one per resource.
    pub(crate) queues: Queues,
    /// What each owner's pool holds.
    pub(crate) pools: BTreeMap<Owner, Charge>,
}

/// A registered kind, and the most items of it one batch takes (asked once, at registration, so
/// that the kind is never called with the lock held).
struct Registered {
    kind: Arc<dyn Kind>,
    max: usize,
}

impl Shared {
    pub(crate) fn account(&self, resource: Resource) -> &Account {
        &self.accounts[resource.index()]
    }

    pub(crate) fn inner(&self) -> MutexGuard<'_, Inner> {
        #[cfg(test)]
        let _counted = self
            .inner_locks
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Calls the pressure callback if `resource` crossed the high mark; otherwise arms it again
    /// if `resource` is at or below the mark (a budget raised brings it there with no release).
    fn check_pressure(&self, resource: Resource) {
        let account = self.account(resource);
        if account.cross(HIGH_PERMILLE) {
            (self.pressure)(resource);
        } else {
            account.rearm(HIGH_PERMILLE);
        }
    }

    /// Charges `n` of `resource` whatever its budget, held `how`.
    pub(crate) fn charge(&self, resource: Resource, n: u64, how: How) {
        self.account(resource).charge(n, how);
        self.check_pressure(resource);
    }

    /// Releases `n` of `resource` charged the same way: ends the sweep's back-off, arms the
    /// pressure callback again once below the high mark, and grants the room to the head of a
    /// queue it lets fit (taking the manager's lock only then).
    pub(crate) fn release(&self, resource: Resource, n: u64, how: How) {
        let account = self.account(resource);
        account.release(n, how);
        account.unstick();
        account.rearm(HIGH_PERMILLE);
        account.undrain(LOW_PERMILLE);
        self.wake();
    }

    /// Counts `charge`, which a reservation holds in use exactly, as the charge of an item on the
    /// list instead: still held, no longer in use exactly; and, as a new item does, ends the
    /// back-off of the sweep of each of its resources.
    pub(crate) fn list_reserved(&self, charge: &Charge) {
        for (r, n) in charge.parts() {
            let account = self.account(r);
            account.set_exact(n, false);
            account.unstick();
        }
    }

    /// Charges every part of `charge` whatever the budgets, held `how`.
    pub(crate) fn charge_all(&self, charge: &Charge, how: How) {
        for (r, n) in charge.parts() {
            self.charge(r, n, how);
        }
    }

    /// Releases every part of `charge`, held `how`.
    pub(crate) fn release_all(&self, charge: &Charge, how: How) {
        for (r, n) in charge.parts() {
            self.release(r, n, how);
        }
    }

    /// Notes that an item turned unused ([`Manager::note_unused`]).
    pub(crate) fn note_unused(&self) {
        for resource in Resource::ALL {
            self.account(resource).unstick();
        }
        self.kick();
    }

    /// The registered kinds, copied out so that none is called with the lock held.
    pub(crate) fn kinds(&self) -> Vec<Arc<dyn Kind>> {
        self.inner()
            .kinds
            .iter()
            .map(|registered| Arc::clone(&registered.kind))
            .collect()
    }

    /// Makes `shedder` the one that lets go of `resource` ([`Manager::shed_with`]).
    pub(crate) fn set_shedder(&self, resource: Resource, shedder: Weak<dyn Shedder>) {
        let mut shedders = self.shedders.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = shedders.insert(resource, shedder);
    }

    /// The shedder of `resource`, while it is alive, copied out so that it is not called with the
    /// lock held.
    pub(crate) fn shedder(&self, resource: Resource) -> Option<Arc<dyn Shedder>> {
        let shedders = self.shedders.lock().unwrap_or_else(PoisonError::into_inner);
        shedders.get(&resource).and_then(Weak::upgrade)
    }

    /// Takes dead slots off the list when they are many.
    pub(crate) fn reap(&self) {
        self.inner().lru.reap_if_many(&self.dead);
    }

    /// A pass of the sweep of `resource` from its cursor, examining at most `cap` items.
    pub(crate) fn scan(&self, resource: Resource, cap: usize) -> Scan {
        self.inner().lru.scan(resource, cap)
    }

    /// The next batch of the pass, that frees `need` of its resource with at most `most` items,
    /// and the kinds to ask.
    pub(crate) fn take_batch(
        &self,
        scan: &mut Scan,
        want: (u64, usize),
    ) -> (Vec<Taken>, Vec<Arc<dyn Kind>>) {
        let mut guard = self.inner();
        let inner = &mut *guard;
        let kinds = &inner.kinds;
        let limit = |kind: KindId| {
            kinds
                .get(kind.index())
                .map_or(1, |registered| registered.max)
        };
        let batch = inner.lru.take_batch(scan, want, limit, &self.dead);
        let kinds = kinds
            .iter()
            .map(|registered| Arc::clone(&registered.kind))
            .collect();
        (batch, kinds)
    }

    /// Settles a batch the kinds have answered.
    pub(crate) fn settle(&self, batch: Vec<Taken>) {
        self.inner().lru.settle(batch, &self.dead);
    }

    /// Charges every part of `charge` within its admission limit, or none of them. Counts no
    /// refusal, raises no peak and calls no callback, so it may run under the manager's lock;
    /// [`Shared::charged`] does the rest once the lock is dropped. When a part does not fit, the
    /// parts charged before it are released again and returned with the numbers of the part.
    pub(crate) fn charge_within(&self, charge: &Charge) -> Result<(), (Over, Charge)> {
        let mut done = Charge::EMPTY;
        for (r, n) in charge.parts() {
            if let Err(over) = self.account(r).try_charge(r, n) {
                for (back, m) in done.parts() {
                    self.account(back).release(m, How::Reserved);
                }
                return Err((over, done));
            }
            done = done.and(r, n);
        }
        Ok(())
    }

    /// Raises the peaks of the resources of `charge`, charged whole, and calls the pressure
    /// callback for each it took across the high mark.
    pub(crate) fn charged(&self, charge: &Charge) {
        for (r, _) in charge.parts() {
            self.account(r).note_peak();
            self.check_pressure(r);
        }
    }
}

/// The settings of a manager before it is built: each resource's budget and where it was read,
/// and its admission limit.
pub struct Builder {
    budgets: [u64; Resource::COUNT],
    process_limits: [u64; Resource::COUNT],
    sources: Vec<String>,
    admit: [u32; Resource::COUNT],
    pressure: Pressure,
    blocking: Arc<dyn Blocking>,
    queue_limit: usize,
}

impl Builder {
    /// Sets the budget of `resource` to `n`, read from `source` (what the export and the start
    /// line name it by, for example `soft RLIMIT_NOFILE`).
    #[must_use]
    pub fn budget(mut self, resource: Resource, n: u64, source: impl Into<String>) -> Builder {
        self.budgets[resource.index()] = n;
        self.sources[resource.index()] = source.into();
        self
    }

    /// Sets a limit of `resource` that is this process's own, beside its budget, which is then the
    /// machine's part: the budget used is the lower of the two (less the carve-outs), and the
    /// share of a hand-over ([`Manager::begin_overlap`]) splits the machine's part alone. For the
    /// descriptors, whose own limit is the process's `RLIMIT_NOFILE` and whose machine's part is
    /// the process's part of the machine's table of open files. Unless set there is none, and the
    /// share splits the whole budget.
    #[must_use]
    pub fn process_limit(mut self, resource: Resource, n: u64) -> Builder {
        self.process_limits[resource.index()] = n;
        self
    }

    /// Sets the thousandths of the budget of `resource` that reservations may fill (at most
    /// 1000). A fixed lease is charged whatever this limit.
    #[must_use]
    pub fn admit_permille(mut self, resource: Resource, permille: u32) -> Builder {
        self.admit[resource.index()] = permille;
        self
    }

    /// Calls `pressure` at each crossing of the high mark (see [`Pressure`]).
    #[must_use]
    pub fn on_pressure(mut self, pressure: Pressure) -> Builder {
        self.pressure = pressure;
        self
    }

    /// Runs the room-making of [`Manager::admit`] on `blocking` (see [`Blocking`]). Unless set,
    /// it runs on the thread that polls `admit`, which suits only a manager whose kinds never
    /// block.
    #[must_use]
    pub fn blocking(mut self, blocking: Arc<dyn Blocking>) -> Builder {
        self.blocking = blocking;
        self
    }

    /// Sets the most requests that wait in one queue of [`Manager::admit`] (1024 unless set); a
    /// request that finds its queue this long is refused ([`Why::QueueFull`](crate::Why)). 0
    /// refuses every request that would wait.
    #[must_use]
    pub fn queue_limit(mut self, n: usize) -> Builder {
        self.queue_limit = n;
        self
    }

    /// The manager.
    pub fn build(self) -> Manager {
        let accounts = std::array::from_fn(|i| {
            let account = Account::new(self.budgets[i], self.admit[i]);
            account.set_process_limit(self.process_limits[i]);
            account
        });
        Manager {
            shared: Arc::new(Shared {
                accounts,
                inner: Mutex::new(Inner {
                    sources: self.sources,
                    carves: Vec::new(),
                    watches: Vec::new(),
                    peaks: Vec::new(),
                    kinds: Vec::new(),
                    lru: Lru::new(),
                    queues: Queues::new(),
                    pools: BTreeMap::new(),
                }),
                dead: AtomicU64::new(0),
                pressure: self.pressure,
                line: Line::new(),
                blocking: self.blocking,
                queue_limit: self.queue_limit as u64,
                shedders: Mutex::new(BTreeMap::new()),
                overlapping: AtomicBool::new(false),
                #[cfg(test)]
                inner_locks: AtomicU64::new(0),
            }),
        }
    }
}

/// The process's one resource manager: a cheap handle (`Clone` shares it).
#[derive(Clone)]
pub struct Manager {
    pub(crate) shared: Arc<Shared>,
}

impl Manager {
    /// A builder whose every budget is unlimited (`u64::MAX`, source `unlimited`).
    pub fn builder() -> Builder {
        Builder {
            budgets: [u64::MAX; Resource::COUNT],
            process_limits: [u64::MAX; Resource::COUNT],
            sources: vec![String::from("unlimited"); Resource::COUNT],
            admit: Resource::ALL.map(default_admit),
            pressure: Arc::new(|_: Resource| {}),
            blocking: Arc::new(Inline),
            queue_limit: QUEUE_LIMIT,
        }
    }

    /// A manager with every budget unlimited, for a caller that bounds nothing.
    pub fn unlimited() -> Manager {
        Manager::builder().build()
    }

    /// Sets the budget of `resource` (before its share and its carve-outs). The room a budget
    /// change frees is granted to the waiting requests it lets fit, and every queue's head tries
    /// again to make room.
    pub fn set_budget(&self, resource: Resource, n: u64) {
        self.shared.account(resource).set_budget(n);
        self.shared.check_pressure(resource);
        self.shared.kick();
    }

    /// Sets the budget of `resource` to `n`, read from `source`, and the thousandths of it that
    /// reservations may fill (`admit_permille`, at most 1000), as [`Builder::budget`] and
    /// [`Builder::admit_permille`] do: for a holder whose bounds are read after the manager is
    /// made (the outbox of a cache, opened once the cache holds its lock). Wakes the waiting
    /// requests as [`Manager::set_budget`] does.
    pub fn set_bound(
        &self,
        resource: Resource,
        n: u64,
        admit_permille: u32,
        source: impl Into<String>,
    ) {
        // One source for each resource, as the builder made them.
        self.shared.inner().sources[resource.index()] = source.into();
        let account = self.shared.account(resource);
        account.set_admit(admit_permille);
        account.set_budget(n);
        account.mark();
        self.shared.check_pressure(resource);
        self.shared.kick();
    }

    /// Sets the thousandths of the budget of `resource` this process uses (at most 1000). Wakes
    /// the waiting requests as [`Manager::set_budget`] does.
    pub fn set_share(&self, resource: Resource, permille: u32) {
        self.shared.account(resource).set_share(permille);
        self.shared.check_pressure(resource);
        self.shared.kick();
    }

    /// Takes `n` of the budget of `resource` out for `user`, a user whose use is bounded by a
    /// constant and so is not charged item by item. A second carve-out for the same user replaces
    /// the first. Exported as `tierstore_resource_carved{resource, user}`. Wakes the waiting
    /// requests as [`Manager::set_budget`] does.
    pub fn carve(&self, resource: Resource, user: &'static str, n: u64) {
        self.carve_locked(resource, user, n);
        self.shared.check_pressure(resource);
        self.shared.kick();
    }

    fn carve_locked(&self, resource: Resource, user: &'static str, n: u64) {
        let mut inner = self.shared.inner();
        match inner
            .carves
            .iter_mut()
            .find(|(r, u, _)| *r == resource && *u == user)
        {
            Some(carve) => carve.2 = n,
            None => inner.carves.push((resource, user, n)),
        }
        let total = inner
            .carves
            .iter()
            .filter(|(r, _, _)| *r == resource)
            .fold(0u64, |sum, (_, _, n)| sum.saturating_add(*n));
        self.shared.account(resource).set_carved(total);
    }

    /// Exports `resource` from now on, before anything is charged against it.
    pub fn adopt(&self, resource: Resource) {
        self.shared.account(resource).adopt();
    }

    /// Whether an adopter charges `resource` ([`Manager::adopt`]). A resource only a carve-out or
    /// a watch exports is not adopted: its account holds nothing of an item.
    pub fn is_adopted(&self, resource: Resource) -> bool {
        self.shared.account(resource).adopted()
    }

    /// What the account of `resource` holds now: its reservations, leases and items, not what the
    /// external gauges of [`Manager::watch`] add when exported. Takes no lock, so a holder may
    /// read it under its own locks and on each release.
    pub fn held(&self, resource: Resource) -> u64 {
        self.shared.account(resource).held()
    }

    /// Sets the part of what is in use of `resource` that a census measured (items held only
    /// through a reference count); the exact part, from reservations and fixed leases, is not
    /// changed.
    pub fn set_in_use(&self, resource: Resource, n: u64) {
        self.shared.account(resource).set_sampled(n);
    }

    /// Adds `source` to what is exported of `resource`; it is called at each export, with no lock
    /// of the manager held, and its `(held, in_use)` added to what the account holds. A source is
    /// kept for the manager's life: a holder registers its own once.
    pub fn watch(&self, resource: Resource, source: Source) {
        self.shared.account(resource).mark();
        self.shared.inner().watches.push((resource, source));
    }

    /// Adds `peak` to what is exported of `resource`: it is called at each export, with no lock of
    /// the manager held, and the resource's `in_use_peak` raised to what it returns. For a holder
    /// that records its own peak between two exports, which a [`Source`] read at each export would
    /// miss. Kept for the manager's life, as a source is.
    pub fn watch_peak(&self, resource: Resource, peak: Peak) {
        self.shared.account(resource).mark();
        self.shared.inner().peaks.push((resource, peak));
    }

    /// Charges the whole of `charge` within each resource's admission limit, or nothing: on the
    /// first resource over, what was charged of the others is released, one refusal of that
    /// resource is counted and its numbers are returned. Takes no lock (unless a release of the
    /// parts charged before the one over lets a waiting request fit), so a caller may hold its
    /// own. It lets nothing go and does not look at the queues of [`Manager::admit`]: a caller
    /// that may wait or make room calls [`Manager::reserve`] or [`Manager::admit`] instead, which
    /// leave the room waiting requests need to them.
    pub fn try_reserve(&self, charge: &Charge) -> Result<Reservation, Over> {
        self.try_reserve_uncounted(charge)
            .inspect_err(|over| self.shared.account(over.resource).refuse())
    }

    /// [`Manager::try_reserve`], counting no refusal when the charge does not fit: for a caller
    /// that, told [`Over`], makes room ([`Manager::reserve_uncounted`]) or waits for its own items
    /// to close, and tries again, and that counts the one refusal it gives in the end
    /// ([`Manager::note_refusal`]), so that a request let in after it made room is never counted
    /// refused. Takes no lock, as [`Manager::try_reserve`].
    pub fn try_reserve_uncounted(&self, charge: &Charge) -> Result<Reservation, Over> {
        match self.shared.charge_within(charge) {
            Ok(()) => {
                self.shared.charged(charge);
                Ok(self.reservation(*charge))
            }
            Err((over, _)) => {
                self.shared.wake();
                Err(over)
            }
        }
    }

    /// A reservation of `charge`, which is already charged.
    pub(crate) fn reservation(&self, charge: Charge) -> Reservation {
        Reservation::new(Arc::clone(&self.shared), charge)
    }

    /// Charges `charge` whatever the budgets, as a fixed lease: what a process must keep, such as
    /// an item it finds at start. Takes no lock.
    pub fn fixed(&self, charge: Charge) -> Lease {
        self.shared.charge_all(&charge, How::Fixed);
        Lease::new(Arc::clone(&self.shared), charge)
    }

    /// Registers a kind of item the sweep may let go; its [`Kind::max_per_pass`] is read now.
    pub fn register_kind(&self, kind: Arc<dyn Kind>) -> KindId {
        let max = kind.max_per_pass().max(1);
        let mut inner = self.shared.inner();
        inner.kinds.push(Registered { kind, max });
        KindId::new(inner.kinds.len() - 1)
    }

    /// Puts an item of `kind` on the list, last used at `now` (the clock of
    /// [`Lease::touch`]), and charges it `charge` whatever the budgets (the item exists), plus
    /// [`MANAGER_ITEM_BYTES`](crate::MANAGER_ITEM_BYTES) of memory for its place on the list.
    /// The sweep hands the kind `handle` to find the item; the list keeps it weak, so it never
    /// keeps the item alive. A new item ends the back-off of the sweep of each resource it is
    /// charged. Takes the manager's lock briefly; a kind may call it under its own lock (the
    /// manager's lock is always the last one taken, and no callback runs with it held).
    ///
    /// # Panics
    ///
    /// When `charge` names four resources and none is memory (a charge names at most
    /// [`MAX_PARTS`](crate::MAX_PARTS)).
    pub fn register(
        &self,
        kind: KindId,
        handle: Weak<dyn Any + Send + Sync>,
        charge: Charge,
        now: u64,
    ) -> Lease {
        list(
            &self.shared,
            (kind, handle),
            charge,
            now,
            |shared, charge| {
                shared.charge_all(charge, How::Listed);
            },
        )
    }

    /// Notes that an item turned unused (its last holder let go of it), so that room may be made
    /// again: ends the back-off of the sweep of every resource, and asks the head of each queue of
    /// waiting requests to try again to make room for itself. Takes no lock while no request
    /// waits; otherwise takes the manager's lock briefly, so a kind may call it under its own lock.
    pub fn note_unused(&self) {
        self.shared.note_unused();
    }

    /// Counts one request that waited for `resource` in a queue of its holder's own (a semaphore,
    /// a listening socket's backlog) rather than in [`Manager::admit`]'s: a holder that bounds its
    /// users itself and reports to the manager only what it saw. Takes no lock, so it may be
    /// called under any of the caller's locks.
    pub fn note_wait(&self, resource: Resource) {
        self.shared.account(resource).wait();
    }

    /// Counts one request its holder refused for want of `resource`, outside the manager (as
    /// [`Manager::note_wait`]). Takes no lock.
    pub fn note_refusal(&self, resource: Resource) {
        self.shared.account(resource).refuse();
    }

    /// Runs `f` with the manager's lock held, for a test that proves a path of another crate
    /// takes no lock of the manager: `f` lets that path run on another thread while it holds
    /// the lock. Never called outside tests (feature `testkit`).
    #[cfg(any(test, feature = "testkit"))]
    pub fn hold_lock_while<R>(&self, f: impl FnOnce() -> R) -> R {
        let _held = self.shared.inner();
        f()
    }

    /// The numbers of `resource` now, its external gauges read.
    pub fn row(&self, resource: Resource) -> Row {
        self.row_of(resource, &self.exported())
    }

    /// The numbers of every exported resource now, and the carve-outs.
    pub fn snapshot(&self) -> Snapshot {
        let exported = self.exported();
        let rows = Resource::ALL
            .into_iter()
            .filter(|&r| self.shared.account(r).numbers().charged)
            .map(|r| self.row_of(r, &exported))
            .collect();
        let mut carves = self.shared.inner().carves.clone();
        carves.sort_unstable();
        Snapshot { rows, carves }
    }

    /// The text of the families of [`Snapshot::render`] for this manager now.
    pub fn render(&self) -> String {
        self.snapshot().render()
    }

    /// The sources of the budgets, the external gauges and the peaks, copied out so that no gauge
    /// is called with the lock held.
    fn exported(&self) -> Exported {
        let inner = self.shared.inner();
        Exported {
            sources: inner.sources.clone(),
            watches: inner.watches.clone(),
            peaks: inner.peaks.clone(),
        }
    }

    fn row_of(&self, resource: Resource, exported: &Exported) -> Row {
        let account = self.shared.account(resource);
        let (watched_held, watched_in_use) = exported
            .watches
            .iter()
            .filter(|(r, _)| *r == resource)
            .map(|(_, source)| source())
            .fold((0u64, 0u64), |(h, u), (held, in_use)| {
                (h.saturating_add(held), u.saturating_add(in_use))
            });
        let recorded = exported
            .peaks
            .iter()
            .filter(|(r, _)| *r == resource)
            .map(|(_, peak)| peak())
            .fold(0u64, u64::max);
        let numbers = account.numbers();
        let held = numbers.held.saturating_add(watched_held);
        let in_use = numbers.in_use.saturating_add(watched_in_use);
        account.peak(in_use.max(recorded));
        Row {
            resource,
            budget: numbers.budget,
            source: exported
                .sources
                .get(resource.index())
                .cloned()
                .unwrap_or_default(),
            held,
            in_use,
            unused: held.saturating_sub(in_use),
            in_use_peak: numbers.in_use_peak.max(in_use).max(recorded),
            waits: numbers.waits,
            refusals: numbers.refusals,
            carved: numbers.carved,
            sweep_stuck: numbers.stuck,
        }
    }

    #[cfg(test)]
    pub(crate) fn inner_locks(&self) -> u64 {
        self.shared
            .inner_locks
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether the manager's lock is held now (by this thread or another).
    #[cfg(test)]
    pub(crate) fn inner_held(&self) -> bool {
        self.shared.inner.try_lock().is_err()
    }

    /// The keys of the list, least recently used first.
    #[cfg(test)]
    pub(crate) fn keys(&self) -> Vec<(u64, crate::ItemId)> {
        self.shared.inner().lru.keys()
    }

    /// How many requests wait in the queues, and what they need of `resource` together.
    #[cfg(test)]
    pub(crate) fn waiting(&self, resource: Resource) -> (u64, u64) {
        self.shared.line.waiting(resource)
    }
}

/// The manager's numbers are its export ([`Manager::snapshot`]); a holder that keeps a manager may
/// derive `Debug` all the same.
impl fmt::Debug for Manager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Manager").finish_non_exhaustive()
    }
}

/// What an export reads of the manager under its lock: the sources of the budgets, the external
/// gauges and the peaks.
struct Exported {
    sources: Vec<String>,
    watches: Vec<(Resource, Source)>,
    peaks: Vec<(Resource, Peak)>,
}

/// Puts an item of the kind and handle `item` on the list, last used at `now`, its `charge`
/// counted on the accounts by `count` (charged anew, or moved from a reservation that holds it),
/// and charges [`MANAGER_ITEM_BYTES`](crate::MANAGER_ITEM_BYTES) of memory for its place on the
/// list whatever the budget; the item's lease.
///
/// # Panics
///
/// When `charge` names four resources and none is memory, as [`Manager::register`].
fn list(
    shared: &Arc<Shared>,
    (kind, handle): (KindId, Weak<dyn Any + Send + Sync>),
    charge: Charge,
    now: u64,
    count: impl FnOnce(&Shared, &Charge),
) -> Lease {
    let _fits = charge.and(Resource::Memory, crate::MANAGER_ITEM_BYTES);
    let cell = Arc::new(Cell::new(now, &charge));
    let id = {
        let mut inner = shared.inner();
        inner.lru.reap_if_many(&shared.dead);
        inner.lru.insert(kind, handle, Arc::clone(&cell), now)
    };
    count(shared, &charge);
    shared.charge(Resource::Memory, crate::MANAGER_ITEM_BYTES, How::Listed);
    Lease::listed(Arc::clone(shared), charge, id, cell)
}

/// A request's charge, held against the budgets before its items exist. Dropping it releases
/// what it still holds.
pub struct Reservation {
    shared: Arc<Shared>,
    charge: Charge,
}

impl Reservation {
    pub(crate) fn new(shared: Arc<Shared>, charge: Charge) -> Reservation {
        Reservation { shared, charge }
    }

    /// What the reservation holds, kept charged and no longer the reservation's to release.
    pub(crate) fn into_charge(mut self) -> Charge {
        mem::take(&mut self.charge)
    }

    /// What the reservation holds.
    pub fn charge(&self) -> Charge {
        self.charge
    }

    /// The reservation as a fixed lease of the same charge (nothing is charged again; on an
    /// account of holds, [`Manager::count_holds`], it is no longer a hold).
    pub fn into_fixed(mut self) -> Lease {
        let charge = mem::take(&mut self.charge);
        for (r, n) in charge.parts() {
            self.shared.account(r).fix_reserved(n);
        }
        Lease::new(Arc::clone(&self.shared), charge)
    }

    /// Moves what `other`, a reservation of the same manager, holds into this one: nothing is
    /// charged again or released. `Err(other)`, with nothing moved, for a reservation of another
    /// manager.
    ///
    /// # Errors
    ///
    /// As above.
    pub fn absorb(&mut self, mut other: Reservation) -> Result<(), Reservation> {
        if !Arc::ptr_eq(&self.shared, &other.shared) {
            return Err(other);
        }
        self.charge = self.charge.saturating_add(&mem::take(&mut other.charge));
        Ok(())
    }

    /// The reservation as the lease of one item on the list, as [`Manager::register`] makes it:
    /// of the kind and handle `item`, last used at `now`, charged what the reservation holds,
    /// which moves to the item rather than being charged again, so that an item admitted within
    /// the budgets ([`Manager::try_reserve`]) is never charged twice nor uncharged on the way to
    /// the list. What it holds stops counting in use exactly, as an item's charge on the list
    /// does ([`Lease::set_in_use`] marks it in use again), and the manager's own bytes for the
    /// item's place on the list are charged beside it whatever the budget, as
    /// [`Manager::register`] charges them. Takes the manager's lock briefly, as
    /// [`Manager::register`] does, so the kind may call it under its own lock.
    ///
    /// # Panics
    ///
    /// When the reservation holds four resources and none is memory, as [`Manager::register`].
    pub fn into_lease(mut self, item: (KindId, Weak<dyn Any + Send + Sync>), now: u64) -> Lease {
        let charge = mem::take(&mut self.charge);
        list(&self.shared, item, charge, now, Shared::list_reserved)
    }

    /// Moves `part` of this reservation into a reservation of its own, or `None`, with nothing
    /// moved, when this one holds less than `part` of some resource.
    pub fn split(&mut self, part: &Charge) -> Option<Reservation> {
        if !self.charge.covers(part) {
            return None;
        }
        self.charge = self.charge.saturating_sub(part);
        Some(Reservation::new(Arc::clone(&self.shared), *part))
    }

    /// Moves all this reservation holds of `resource` into a reservation of its own (an empty one
    /// when it holds none of it): nothing is charged again or released.
    pub fn take(&mut self, resource: Resource) -> Reservation {
        let part = Charge::of(resource, self.charge.get(resource));
        self.charge = self.charge.saturating_sub(&part);
        Reservation::new(Arc::clone(&self.shared), part)
    }

    /// Releases `part` of the reservation now (no more of a resource than it holds).
    pub fn refund(&mut self, part: &Charge) {
        let back = self.charge.min(part);
        self.shared.release_all(&back, How::Reserved);
        self.charge = self.charge.saturating_sub(&back);
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.shared.release_all(&self.charge, How::Reserved);
    }
}

impl fmt::Debug for Reservation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reservation")
            .field("charge", &self.charge)
            .finish()
    }
}
