//! [`Admission`]: `reserve` at job assignment (section 7).
//!
//! The bytes admitted jobs hold are the account of [`Resource::CacheReserved`] on the process's
//! resource manager (`tierstore-limits`): a [`Reservation`] is a reservation of the manager, and a
//! job over 900 thousandths of the budget is refused with the manager's [`Refusal`], which names
//! that budget, what is held and what was needed. That account is never summed with the cache's
//! bytes ([`Resource::CacheDisk`]): the cells and closed entries the cache keeps count only as
//! room the device can give, and a cache above its high mark still admits a job, whose cells the
//! evictor makes room for as they are fetched. A job admitted whole on the manager with other
//! resources takes its bytes' charge from [`Admission::charge`] and gives the manager's
//! reservation to [`Admission::adopt`], which checks the device as [`Admission::reserve`] does.
//! The trees mounted through the FUSE front reserve nothing here: their holds are charged on
//! [`Resource::CacheDisk`] itself, an account of holds, and a refusal of them is counted here
//! ([`Admission::count_refusal`]).

use std::io;
use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use tierstore_fetch_api::entry::EntryStore;
use tierstore_limits::{Charge, Manager, Refusal, Resource, Why};
use tierstore_metrics::Cache;
use tierstore_metrics::labels::AdmissionReason;

use crate::config::{CELL_BYTES, EvictConfig};
use crate::space::CacheDevice;

/// Why [`Admission::reserve`] did not admit a job.
#[derive(Debug, thiserror::Error)]
pub enum ReserveError {
    /// The estimate exceeds the whole budget: the cells the work needs never fit this cache.
    #[error("{estimate} bytes needed exceed the cache budget of {budget} bytes")]
    Oversize {
        /// The bytes asked for.
        estimate: u64,
        /// The cache's budget.
        budget: u64,
    },
    /// The bytes already reserved plus the estimate exceed what jobs may hold: 900 thousandths of
    /// the budget, the admission limit of the manager's account of [`Resource::CacheReserved`].
    /// The refusal is the manager's, with that limit as its budget, the bytes reserved as held
    /// (all in use) and the estimate as needed.
    #[error("{0}")]
    Budget(Refusal),
    /// The cache device cannot hold the reserved bytes and the estimate, even with every cached
    /// byte not reserved evicted and after the room attached with [`Admission::share_room`] was
    /// asked for what it lacked.
    #[error(
        "{held} bytes held and {estimate} bytes needed exceed the {available} bytes the cache device can give"
    )]
    Enospc {
        /// The bytes asked for.
        estimate: u64,
        /// The bytes already reserved.
        held: u64,
        /// The device's free bytes plus the cache's use: the cells of its open entries and the
        /// files of its closed ones, read after the room was asked.
        available: u64,
    },
    /// The free space of the cache device could not be read.
    #[error("reading the free space of the cache device: {source}")]
    Device {
        /// The error.
        #[source]
        source: io::Error,
    },
}

impl ReserveError {
    /// The refusal reason the metrics count, or `None` for an error that is not a refusal.
    #[must_use]
    pub fn reason(&self) -> Option<AdmissionReason> {
        match self {
            Self::Oversize { .. } => Some(AdmissionReason::Oversize),
            Self::Budget(_) => Some(AdmissionReason::Budget),
            Self::Enospc { .. } => Some(AdmissionReason::Enospc),
            Self::Device { .. } => None,
        }
    }
}

/// Room asked of what else holds bytes on the cache device and can let go of them (the object
/// cache beside this one): called with the bytes the device is to have free, it lets go of what
/// nothing uses, the least recently used first, until the device has them free or it has nothing
/// left that it may let go of. What it made is read from the device after it.
pub type Room = Arc<dyn Fn(u64) + Send + Sync>;

struct Inner {
    config: EvictConfig,
    store: Arc<dyn EntryStore>,
    device: Arc<dyn CacheDevice>,
    metrics: Arc<Cache>,
    /// The manager whose account of [`Resource::CacheReserved`] holds every live [`Reservation`].
    limits: Manager,
    /// One look at the account at a time: what is held is read, charged and checked against the
    /// device by one admission before the next reads it.
    turn: Mutex<()>,
    /// The room asked before a refusal for `enospc`, once attached.
    room: OnceLock<Room>,
}

/// The bytes one look at the account checks: an estimate it charges itself
/// ([`Admission::reserve`]), or a reservation of the manager that holds them already
/// ([`Admission::adopt`]).
enum Bytes {
    Estimate(u64),
    Reserved(tierstore_limits::Reservation),
}

impl Bytes {
    /// The bytes.
    fn estimate(&self) -> u64 {
        match self {
            Self::Estimate(estimate) => *estimate,
            Self::Reserved(reserved) => reserved.charge().get(Resource::CacheReserved),
        }
    }
}

/// Why one look at the account did not admit a job, and, for `enospc`, what the device would need
/// to have free for it to and what it could give.
struct Refused {
    error: ReserveError,
    short: Option<Short>,
}

/// What a look refused for `enospc` saw.
#[derive(Clone, Copy)]
struct Short {
    /// The free bytes the device would need to have.
    free: u64,
    /// The bytes it could give the cache.
    available: u64,
}

impl From<ReserveError> for Refused {
    fn from(error: ReserveError) -> Self {
        Self { error, short: None }
    }
}

impl Inner {
    fn turn(&self) -> MutexGuard<'_, ()> {
        self.turn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The bytes every live reservation holds: the manager's account.
    fn held(&self) -> u64 {
        self.limits.held(Resource::CacheReserved)
    }
}

/// The admission side of the node cache (section 7): what admitted jobs hold, and `reserve`.
/// Clones share one account.
#[derive(Clone)]
pub struct Admission {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Admission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Admission")
            .field("config", &self.inner.config)
            .field("held", &self.held_bytes())
            .finish_non_exhaustive()
    }
}

/// The bytes one admitted job holds, charged until the value is dropped (when the job ends): a
/// reservation of the manager's account of [`Resource::CacheReserved`].
#[derive(Debug)]
#[must_use = "a reservation is released when dropped"]
pub struct Reservation {
    admission: Admission,
    reserved: tierstore_limits::Reservation,
    bytes: u64,
}

impl Reservation {
    /// The bytes reserved.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        // Under the turn, as an admission sets the gauge: the last to set it read the account last.
        let inner = &self.admission.inner;
        let _turn = inner.turn();
        self.reserved.refund(&self.reserved.charge());
        inner.metrics.held_bytes.set((), inner.held() as f64);
    }
}

impl Admission {
    /// The admission of the cache `store` on `device`, with `config`'s budget, holding what it
    /// admits on the account of [`Resource::CacheReserved`] of `limits`: that account's budget is
    /// set to the cache's budget, and it is adopted, so that the manager's export shows it.
    #[must_use]
    pub fn new(
        store: Arc<dyn EntryStore>,
        device: Arc<dyn CacheDevice>,
        config: EvictConfig,
        metrics: Arc<Cache>,
        limits: Manager,
    ) -> Self {
        limits.set_budget(Resource::CacheReserved, config.budget_bytes);
        limits.adopt(Resource::CacheReserved);
        Self {
            inner: Arc::new(Inner {
                config,
                store,
                device,
                metrics,
                limits,
                turn: Mutex::new(()),
                room: OnceLock::new(),
            }),
        }
    }

    /// Asks `room` for the free bytes the device lacks before a refusal for `enospc` (the object
    /// cache beside this one on the same device, which lets go of what nothing uses). Once only:
    /// whether this call attached it.
    pub fn share_room(&self, room: Room) -> bool {
        self.inner.room.set(room).is_ok()
    }

    /// The bytes every live reservation holds: what the manager's account of
    /// [`Resource::CacheReserved`] holds.
    #[must_use]
    pub fn held_bytes(&self) -> u64 {
        self.inner.held()
    }

    /// Admits a job whose needed cells, minus those already `present`, are `estimate` bytes
    /// (a scheduler's estimate of what the work will hold). Refused, in this order, when the
    /// estimate exceeds the budget ([`ReserveError::Oversize`]), when the bytes already reserved
    /// plus the estimate exceed 900 thousandths of the budget, the manager's account of
    /// [`Resource::CacheReserved`] ([`ReserveError::Budget`], counted a refusal of that account
    /// too), or when the cache device's free bytes plus the cache's use (with its closed entries,
    /// [`EntryStore::closed_bytes`]) are less than that sum ([`ReserveError::Enospc`]). What the
    /// cache's bytes hold of their own budget does not refuse a job. Before the refusal for
    /// `enospc`, the room attached with [`share_room`](Self::share_room) is asked once, with the
    /// account unlocked, for the device to have free what it has and all it lacks; its pass lets
    /// go until it has freed that, by its own count of the bytes it removed, or has nothing left
    /// it may let go of. Then the device and the store are read again, and the job is refused if
    /// the device is still short. The device can show less than the pass let go of: xfs gives an
    /// unlinked file's blocks back a while after the unlink (C-5 of
    /// `docs/measurements/2026-11-t0.md`), and a file another process has open keeps its blocks
    /// until it is closed. So, while the device is still short and the last ask made it give
    /// more, the room is asked again for what it lacks now. There is no count: each further ask
    /// follows one that made the device give more, which it cannot do past its size, and an ask
    /// that makes it give nothing more (a room with nothing left to let go of) is the last. A
    /// refusal is counted by reason, once.
    /// The room may block (it removes files): call this from a blocking thread. Admission does not
    /// evict its own store: the evictor makes the room as the cells of the work are fetched.
    pub fn reserve(&self, estimate: u64) -> Result<Reservation, ReserveError> {
        let r = self
            .fits_budget(estimate)
            .and_then(|()| self.check(Bytes::Estimate(estimate)));
        self.counted(r)
    }

    /// The charge of a job of `estimate` bytes on the manager's account of
    /// [`Resource::CacheReserved`], for a caller that admits the job's bytes together with what
    /// else it needs ([`Manager::admit`], a mount: its bytes, descriptors and memory in one
    /// request) and then gives the reservation to [`Admission::adopt`]. Refused, and counted, as
    /// [`ReserveError::Oversize`] when the estimate exceeds the budget: such a job never fits, so
    /// it is refused before it would wait.
    pub fn charge(&self, estimate: u64) -> Result<Charge, ReserveError> {
        let r = self
            .fits_budget(estimate)
            .map(|()| Charge::of(Resource::CacheReserved, estimate));
        self.counted(r)
    }

    /// Admits the job whose bytes `reserved` holds of [`Resource::CacheReserved`], a reservation
    /// of this admission's manager that charged them already ([`Admission::charge`]): the device
    /// is checked as [`Admission::reserve`] checks it, the room attached with
    /// [`share_room`](Self::share_room) asked as it asks it, and the job refused, and counted, with
    /// [`ReserveError::Enospc`] when the device cannot hold the reserved bytes, `reserved` then
    /// released; [`ReserveError::Device`] when the device cannot be read. The reservation it gives
    /// releases what `reserved` holds when dropped. It may block, as [`Admission::reserve`] may.
    pub fn adopt(
        &self,
        reserved: tierstore_limits::Reservation,
    ) -> Result<Reservation, ReserveError> {
        let r = self.check(Bytes::Reserved(reserved));
        self.counted(r)
    }

    /// Counts `refusal`, the manager's refusal of a request whose charge held a job's bytes (its
    /// holds on [`Resource::CacheDisk`], or a reservation of [`Resource::CacheReserved`],
    /// [`Admission::charge`]), as a refusal of the admission for `budget` when it was for want of
    /// either, as [`Admission::reserve`] counts one; the manager counts it on the account of its
    /// resource already.
    pub fn count_refusal(&self, refusal: &Refusal) {
        if matches!(
            refusal.resource,
            Resource::CacheDisk | Resource::CacheReserved
        ) {
            self.inner
                .metrics
                .admission_refusals_total
                .inc(AdmissionReason::Budget);
        }
    }

    /// `r`, its refusal counted by reason.
    fn counted<T>(&self, r: Result<T, ReserveError>) -> Result<T, ReserveError> {
        if let Err(e) = &r
            && let Some(reason) = e.reason()
        {
            self.inner.metrics.admission_refusals_total.inc(reason);
        }
        r
    }

    /// [`ReserveError::Oversize`] when `estimate` exceeds the budget.
    fn fits_budget(&self, estimate: u64) -> Result<(), ReserveError> {
        let budget = self.inner.config.budget_bytes;
        if estimate > budget {
            return Err(ReserveError::Oversize { estimate, budget });
        }
        Ok(())
    }

    /// `bytes` admitted, after the room was asked for what the device lacks, or why not.
    fn check(&self, mut bytes: Bytes) -> Result<Reservation, ReserveError> {
        let mut refused = match self.admit(&mut bytes) {
            Ok(reservation) => return Ok(reservation),
            Err(refused) => refused,
        };
        let Some(room) = self.inner.room.get() else {
            return Err(refused.error);
        };
        // Asked again only after an ask that made the device give more (see `reserve`).
        while let Some(short) = refused.short {
            room(short.free);
            refused = match self.admit(&mut bytes) {
                Ok(reservation) => return Ok(reservation),
                Err(refused) => refused,
            };
            if refused
                .short
                .is_none_or(|now| now.available <= short.available)
            {
                break;
            }
        }
        Err(refused.error)
    }

    /// One look at the account: `bytes` charged (or, reserved already, kept), or why not. On a
    /// refusal, `bytes` is what to look with again: a reservation given is put back, an
    /// estimate's charge is released.
    fn admit(&self, bytes: &mut Bytes) -> Result<Reservation, Refused> {
        let inner = &self.inner;
        let estimate = bytes.estimate();
        // The device and the store are read before the account is taken: neither is
        // serialised with other admissions, only the account is.
        let free = inner
            .device
            .free_bytes()
            .map_err(|source| ReserveError::Device { source })?;
        let used: u64 = inner
            .store
            .entries()
            .iter()
            .map(|i| i.counts.used() * CELL_BYTES)
            .sum();
        // The store's closed entries take the device too, and the evictor removes them first.
        let available = free
            .saturating_add(used)
            .saturating_add(inner.store.closed_bytes());

        let turn = inner.turn();
        // Taken out of `bytes`, which holds the estimate meanwhile.
        let (reserved, given) = match mem::replace(bytes, Bytes::Estimate(estimate)) {
            Bytes::Reserved(reserved) => (reserved, true),
            Bytes::Estimate(_) => {
                let charge = Charge::of(Resource::CacheReserved, estimate);
                let reserved = inner
                    .limits
                    .try_reserve(&charge)
                    .map_err(|over| ReserveError::Budget(over.refusal(Why::Full)))?;
                (reserved, false)
            }
        };
        let wanted = inner.held();
        if wanted > available {
            let refused = Refused {
                error: ReserveError::Enospc {
                    estimate,
                    held: wanted.saturating_sub(estimate),
                    available,
                },
                short: Some(Short {
                    // What the device lacks, on top of what it has free.
                    free: free.saturating_add(wanted - available),
                    available,
                }),
            };
            // A reservation given is kept for the next look; an estimate's charge is released.
            if given {
                *bytes = Bytes::Reserved(reserved);
            }
            return Err(refused);
        }
        inner.metrics.held_bytes.set((), wanted as f64);
        drop(turn);
        Ok(Reservation {
            admission: self.clone(),
            reserved,
            bytes: estimate,
        })
    }
}
