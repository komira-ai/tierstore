//! [`Admission`]: `reserve` at job assignment (section 7).

use std::io;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use tierstore_fetch_api::entry::EntryStore;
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
    /// The bytes already reserved plus the estimate exceed `0.9 x budget`.
    #[error(
        "{held} bytes held and {estimate} bytes needed exceed {limit} bytes, 0.9 of the budget"
    )]
    Budget {
        /// The bytes asked for.
        estimate: u64,
        /// The bytes already reserved.
        held: u64,
        /// The bytes jobs may hold ([`EvictConfig::admit_limit`]).
        limit: u64,
    },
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
            Self::Budget { .. } => Some(AdmissionReason::Budget),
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
    /// The bytes of every live [`Reservation`].
    held: Mutex<u64>,
    /// The room asked before a refusal for `enospc`, once attached.
    room: OnceLock<Room>,
}

/// Why one look at the account did not admit a job, and, for `enospc`, the free bytes the device
/// would need to have for it to.
struct Refused {
    error: ReserveError,
    free: Option<u64>,
}

impl From<ReserveError> for Refused {
    fn from(error: ReserveError) -> Self {
        Self { error, free: None }
    }
}

impl Inner {
    fn held(&self) -> MutexGuard<'_, u64> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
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

/// The bytes one admitted job holds, charged until the value is dropped (when the job ends).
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
        let mut held = inner.held();
        *held = held.saturating_sub(self.bytes);
        inner.metrics.held_bytes.set((), *held as f64);
    }
}

impl Admission {
    /// The admission of the cache `store` on `device`, with `config`'s budget.
    #[must_use]
    pub fn new(
        store: Arc<dyn EntryStore>,
        device: Arc<dyn CacheDevice>,
        config: EvictConfig,
        metrics: Arc<Cache>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                store,
                device,
                metrics,
                held: Mutex::new(0),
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

    /// The bytes every live reservation holds.
    #[must_use]
    pub fn held_bytes(&self) -> u64 {
        *self.inner.held()
    }

    /// Admits a job whose needed cells, minus those already `present`, are `estimate` bytes
    /// (a scheduler's estimate of what the work will hold). Refused, in this order, when the
    /// estimate exceeds the budget ([`ReserveError::Oversize`]), when the bytes already reserved
    /// plus the estimate exceed `0.9 x budget` ([`ReserveError::Budget`]), or when the cache
    /// device's free bytes plus the cache's use (with its closed entries,
    /// [`EntryStore::closed_bytes`]) are less than that sum
    /// ([`ReserveError::Enospc`]). Before that refusal, the room attached with
    /// [`share_room`](Self::share_room) is asked once, with the account unlocked, for the device to
    /// have free what it has and what it lacks; then the device and the store are read again and
    /// the job is refused only if the device is still short. A refusal is counted by reason, once.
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
        let refused = match self.admit(estimate) {
            Ok(reservation) => return Ok(reservation),
            Err(refused) => refused,
        };
        let (Some(room), Some(free)) = (self.inner.room.get(), refused.free) else {
            return Err(refused.error);
        };
        room(free);
        self.admit(estimate).map_err(|refused| refused.error)
    }

    /// One look at the account: `estimate` charged, or why not.
    fn admit(&self, estimate: u64) -> Result<Reservation, Refused> {
        let inner = &self.inner;
        // The device and the store are read before the account is locked: neither is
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

        let mut held = inner.held();
        let wanted = held.saturating_add(estimate);
        let limit = inner.config.admit_limit();
        if wanted > limit {
            return Err(ReserveError::Budget {
                estimate,
                held: *held,
                limit,
            }
            .into());
        }
        if wanted > available {
            return Err(Refused {
                error: ReserveError::Enospc {
                    estimate,
                    held: *held,
                    available,
                },
                // What the device lacks, on top of what it has free.
                free: Some(free.saturating_add(wanted - available)),
            });
        }
        *held = wanted;
        inner.metrics.held_bytes.set((), wanted as f64);
        drop(held);
        Ok(Reservation {
            admission: self.clone(),
            bytes: estimate,
        })
    }
}
