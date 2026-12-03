//! The lock of the local cache in the fake machine: see [`CacheLock`].

use crate::server::update_hook::{Instance, UnitState};

use super::{Unit, World};

/// The lock of the local cache, as the server takes it: one instance holds it until its process
/// ends, and an instance that serves without it is read-only. It is free once the holder's unit
/// runs no more, and the instance that serves then takes it after `promote_secs` seconds of the
/// clock (its next tick and a scan of the cache; at the first second for 0). The clock alone moves it: a pause of a second also
/// counts down the drain of each old instance, as the `state` looks do.
#[derive(Clone, Copy)]
pub(super) struct CacheLock {
    pub(super) holder: Option<Instance>,
    pub(super) promote_secs: u32,
    /// The seconds still to go of the scan of an instance that found the lock free.
    pub(super) promoting: Option<u32>,
}

impl World {
    /// Whether the store that answers says `ready read-only`.
    pub(super) fn store_read_only(&self) -> bool {
        match self.cache_lock {
            Some(lock) => lock.holder.is_none() || lock.holder != self.serving(),
            None => self.read_only,
        }
    }

    /// A second of the clock under the cache lock: the old instances drain on, a holder whose
    /// unit runs no more lets the lock go, and the instance that serves scans its cache and takes
    /// it.
    pub(super) fn tick_second(&mut self) {
        let Some(mut lock) = self.cache_lock else {
            return;
        };
        for unit in self.units.values_mut() {
            if unit.state == UnitState::Deactivating {
                if unit.left == 0 {
                    *unit = Unit::off();
                } else {
                    unit.left -= 1;
                }
            }
        }
        if lock.holder.is_some_and(|h| !self.units[&h].state.running()) {
            lock.holder = None;
        }
        if lock.holder.is_none() {
            let left = lock
                .promoting
                .unwrap_or(lock.promote_secs)
                .saturating_sub(1);
            lock.promoting = None;
            if let Some(taker) = self.serving() {
                if left == 0 {
                    lock.holder = Some(taker);
                } else {
                    lock.promoting = Some(left);
                }
            }
        }
        self.cache_lock = Some(lock);
    }
}
