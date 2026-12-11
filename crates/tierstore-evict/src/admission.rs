//! [`Admission`]: `reserve` at job assignment (section 7).
//!
//! The bytes admitted jobs hold are the account of [`Resource::CacheReserved`] on the process's
//! resource manager (`tierstore-limits`): a [`Reservation`] is a reservation of the manager, and a
//! job over 900 thousandths of the budget is refused with the manager's [`Refusal`], which names
//! that budget, what is held and what was needed. That account is never summed with the cache's
//! bytes ([`Resource::CacheDisk`]): the cells and closed entries the cache keeps count only as
//! room the device can give, and a cache above its high mark still admits a job, whose cells the
//! evictor makes room for as they are fetched.

use std::io;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use tierstore_fetch_api::entry::EntryStore;
use tierstore_limits::{Manager, Refusal, Resource, Why};
use tierstore_metrics::Cache;
use tierstore_metrics::labels::AdmissionReason;

use crate::config::{CELL_BYTES, EvictConfig};
use crate::space::CacheDevice;

/// The most times the room attached with [`Admission::share_room`] is asked for one reservation:
/// after the first, it is asked again only while the last ask made the device give more, so a
/// room whose pass stopped short is asked to go on, and one that can free nothing is asked once.
pub const ROOM_ASKS: usize = 4;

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
    _limits: Manager,
    /// The bytes of every live reservation.
    held: Mutex<u64>,
    /// One look at the account at a time: what is held is read, charged and checked against the
    /// device by one admission before the next reads it.
    turn: Mutex<()>,
    /// The room asked before a refusal for `enospc`, once attached.
    room: OnceLock<Room>,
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
        *self.held.lock().unwrap_or_else(PoisonError::into_inner)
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
        let inner = &self.admission.inner;
        let mut held = inner.held.lock().unwrap_or_else(PoisonError::into_inner);
        *held = held.saturating_sub(self.bytes);
        inner.metrics.held_bytes.set((), *held as f64);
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
        Self {
            inner: Arc::new(Inner {
                config,
                store,
                device,
                metrics,
                _limits: limits,
                held: Mutex::new(0),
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
    /// `enospc`, the room attached with [`share_room`](Self::share_room) is asked, with the
    /// account unlocked, for the device to have free what it has and what it lacks; then the
    /// device and the store are read again. While the device is still short and the last ask made
    /// it give more, the room is asked again, at most [`ROOM_ASKS`] times in all; the job is
    /// refused only if the device is still short then. A refusal is counted by reason, once.
    /// The room may block (it removes files): call this from a blocking thread. Admission does not
    /// evict its own store: the evictor makes the room as the cells of the work are fetched.
    pub fn reserve(&self, estimate: u64) -> Result<Reservation, ReserveError> {
        let r = self.check(estimate);
        if let Err(e) = &r
            && let Some(reason) = e.reason()
        {
            self.inner.metrics.admission_refusals_total.inc(reason);
        }
        r
    }

    fn check(&self, estimate: u64) -> Result<Reservation, ReserveError> {
        let budget = self.inner.config.budget_bytes;
        if estimate > budget {
            return Err(ReserveError::Oversize { estimate, budget });
        }
        let mut refused = match self.admit(estimate) {
            Ok(reservation) => return Ok(reservation),
            Err(refused) => refused,
        };
        let Some(room) = self.inner.room.get() else {
            return Err(refused.error);
        };
        for _ in 0..1 {
            let Some(short) = refused.short else {
                break;
            };
            room(short.free);
            refused = match self.admit(estimate) {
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

    /// One look at the account: `estimate` charged, or why not.
    fn admit(&self, estimate: u64) -> Result<Reservation, Refused> {
        let inner = &self.inner;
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
        let mut held = inner.held.lock().unwrap_or_else(PoisonError::into_inner);
        let wanted = held.saturating_add(estimate);
        let limit =
            u64::try_from(u128::from(inner.config.budget_bytes) * 900 / 1000).unwrap_or(u64::MAX);
        if wanted > limit {
            let over = tierstore_limits::Over {
                resource: Resource::CacheReserved,
                budget: limit,
                held: *held,
                needed: estimate,
                in_use: *held,
            };
            return Err(ReserveError::Budget(over.refusal(Why::Full)).into());
        }
        if wanted > available {
            return Err(Refused {
                error: ReserveError::Enospc {
                    estimate,
                    held: *held,
                    available,
                },
                short: Some(Short {
                    free: free.saturating_add(wanted - available),
                    available,
                }),
            });
        }
        *held = wanted;
        inner.metrics.held_bytes.set((), wanted as f64);
        drop(held);
        drop(turn);
        Ok(Reservation {
            admission: self.clone(),
            bytes: estimate,
        })
    }
}
