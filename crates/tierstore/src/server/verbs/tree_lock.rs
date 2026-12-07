//! The locks of `tierstore tree put` and `tierstore tree gc` (`docs/design/trees-for-users.md`,
//! section 5.4): a collection never deletes while a put runs, so a put never writes a manifest that
//! names an object a collection has deleted.
//!
//! A lock is an empty object `<folder>locks/<kind>-<expiry>-<random>`, written create-only:
//! `<kind>` is `put` or `gc`, `<expiry>` the time [`AHEAD`] after it was written on its holder's
//! clock, in milliseconds since the Unix epoch in 20 digits, and `<random>` 16 lower-case hex
//! digits drawn for each lock. A holder writes its lock and then lists the folder's locks; while a
//! lock of the other kind counts ([`counts`]), it deletes its own, says so (`waiting for a
//! collection` for a put, `waiting for a put` for a collection), waits a random time (30 to 90 s
//! for a put, 2 to 5 min for a collection, so that a put and a collection that keep meeting end
//! with the put first) and starts again. Each writes before it lists, and a listing shows what was
//! written before it began, so of two holders that start together at least one waits.
//!
//! **When a lock counts.** From the reader's clock: until [`COUNTS_PAST`] after its expiry, since
//! two clocks the S3 front signs for may be 30 minutes apart; and not at all when its expiry is
//! more than [`TOO_FAR`] ahead, which no holder writes and which would otherwise stop every
//! collection for as long as its expiry says. The collector deletes the locks that count for
//! nothing. A name under `locks/` that is not a lock is passed over.
//!
//! **While it runs** ([`Holder::hold`]) a holder writes a new lock every [`RENEW`], then deletes
//! its older ones, and deletes the last one when it ends. A holder whose key may not delete (the
//! store answers 403) leaves its locks to lapse; any other failed delete leaves that lock too.
//!
//! **A lock that lapsed.** When the last good write of a lock is more than [`LAPSE`] old by the
//! holder's clock (the wall clock, which runs through a suspend), a collection may have run since:
//! [`Holder::lapsed`] says so, and the holder takes the lock again ([`Holder::acquire`]) and does
//! again what the lock was to cover. A renewal that finds the gap writes no lock, so a renewal
//! after a suspend never hides it.

use std::convert::Infallible;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use objstore_s3::ObjectStoreError;
use ring::rand::{SecureRandom as _, SystemRandom};

use super::tree_put::{PutError, Sender};

/// A minute, in milliseconds.
const MINUTE: u64 = 60_000;

/// How far ahead of its holder's clock a lock's expiry is.
pub(super) const AHEAD: u64 = 30 * MINUTE;

/// How often a holder writes a new lock while it runs.
pub(super) const RENEW: Duration = Duration::from_secs(5 * 60);

/// How old the last good write of a lock may be before the holder takes it as lapsed.
pub(super) const LAPSE: u64 = 15 * MINUTE;

/// How long after its expiry, on the reader's clock, a lock still counts.
pub(super) const COUNTS_PAST: u64 = 30 * MINUTE;

/// How far ahead of the reader's clock an expiry may be for its lock to count.
pub(super) const TOO_FAR: u64 = 60 * MINUTE;

/// What holds a lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// A `tree put`.
    Put,
    /// A `tree gc --apply`.
    Gc,
}

impl Kind {
    /// The word of the lock's name.
    pub(super) const fn word(self) -> &'static str {
        match self {
            Self::Put => "put",
            Self::Gc => "gc",
        }
    }

    /// The kind whose locks make this one wait.
    const fn other(self) -> Self {
        match self {
            Self::Put => Self::Gc,
            Self::Gc => Self::Put,
        }
    }

    /// The shortest and the longest wait, in milliseconds, after a lock of the other kind counted.
    pub(super) const fn waits(self) -> (u64, u64) {
        match self {
            Self::Put => (30_000, 90_000),
            Self::Gc => (2 * MINUTE, 5 * MINUTE),
        }
    }

    /// What the holder says while it waits.
    pub(super) const fn waiting(self) -> &'static str {
        match self {
            Self::Put => "waiting for a collection",
            Self::Gc => "waiting for a put",
        }
    }
}

/// The name of a lock of `kind` whose expiry is `expiry` and whose random part is `random`.
pub(super) fn lock_name(kind: Kind, expiry: u64, random: u64) -> String {
    format!("{}-{expiry:020}-{random:016x}", kind.word())
}

/// The kind and the expiry a lock's name says; `None` for a name that is not a lock's.
pub(super) fn parse_lock(name: &str) -> Option<(Kind, u64)> {
    let (word, rest) = name.split_once('-')?;
    let kind = match word {
        "put" => Kind::Put,
        "gc" => Kind::Gc,
        _ => return None,
    };
    let (expiry, random) = rest.split_once('-')?;
    let digits = expiry.len() == 20 && expiry.bytes().all(|b| b.is_ascii_digit());
    let hex = random.len() == 16
        && random
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !digits || !hex {
        return None;
    }
    Some((kind, expiry.parse().ok()?))
}

/// Whether a lock whose expiry is `expiry` counts at `now` on the reader's clock.
pub(super) const fn counts(expiry: u64, now: u64) -> bool {
    expiry <= now.saturating_add(TOO_FAR) && now <= expiry.saturating_add(COUNTS_PAST)
}

/// Where a holder's random numbers come from: the system's, or a test's.
pub(super) trait Dice: Send + Sync {
    /// A random number; `None` if the source failed.
    fn draw(&self) -> Option<u64>;
}

/// The system's random numbers.
pub(super) struct SystemDice;

impl Dice for SystemDice {
    fn draw(&self) -> Option<u64> {
        let mut bytes = [0u8; 8];
        SystemRandom::new().fill(&mut bytes).ok()?;
        Some(u64::from_le_bytes(bytes))
    }
}

/// What a holder holds.
#[derive(Debug, Default)]
struct Held {
    /// Its locks not yet deleted, oldest first.
    keys: Vec<String>,
    /// Whether it holds the lock: between an [`Holder::acquire`] that returned and the next wait
    /// or the end.
    holding: bool,
    /// The holder's time of its last good write of a lock.
    last: u64,
    /// Whether a renewal found the lock lapsed.
    lapsed: bool,
    /// Whether the store refused a delete of a lock with 403: no lock of it is deleted again.
    may_not_delete: bool,
}

/// The holder of the lock of one put or one collection.
pub(super) struct Holder<'a> {
    requests: Sender<'a>,
    dice: &'a dyn Dice,
    kind: Kind,
    notice: &'a dyn Fn(&str),
    held: Mutex<Held>,
}

impl<'a> Holder<'a> {
    /// The holder of a lock of `kind`, making its requests with `requests` (whose own lock is not
    /// read), drawing its random numbers from `dice`, and telling `notice` when it waits.
    pub(super) fn new(
        requests: Sender<'a>,
        dice: &'a dyn Dice,
        kind: Kind,
        notice: &'a dyn Fn(&str),
    ) -> Self {
        Self {
            requests,
            dice,
            kind,
            notice,
            held: Mutex::default(),
        }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The folder of the locks.
    pub(super) fn prefix(&self) -> String {
        format!("{}locks/", self.requests.folder.prefix())
    }

    /// The keys of the holder's locks not yet deleted, oldest first.
    #[cfg(test)]
    pub(super) fn keys(&self) -> Vec<String> {
        self.held().keys.clone()
    }

    /// A random number.
    fn draw(&self) -> Result<u64, PutError> {
        self.dice.draw().ok_or(PutError::Random)
    }

    /// Takes the lock: writes a lock, lists the locks, and while one of the other kind counts,
    /// lets its own go, says so, waits and starts again. The keys of the folder's locks of the
    /// listing that found none.
    ///
    /// # Errors
    /// A lock that could not be written, a listing that could not be read whole, or no random
    /// number.
    pub(super) async fn acquire(&self) -> Result<Vec<String>, PutError> {
        let prefix = self.prefix();
        let other = self.kind.other();
        loop {
            self.stop_holding().await;
            self.write(self.requests.clock.now()).await?;
            let keys = self.requests.names(&prefix).await?;
            let now = self.requests.clock.now();
            let busy = keys
                .iter()
                .filter_map(|key| parse_lock(key.strip_prefix(&prefix)?))
                .any(|(kind, expiry)| kind == other && counts(expiry, now));
            if !busy {
                self.held().holding = true;
                return Ok(keys);
            }
            self.stop_holding().await;
            (self.notice)(self.kind.waiting());
            let (shortest, longest) = self.kind.waits();
            let wait = shortest + self.draw()? % (longest - shortest + 1);
            self.requests
                .sleeper
                .sleep(Duration::from_millis(wait))
                .await;
        }
    }

    /// Writes a new lock at `now` on the holder's clock, and takes it as its last good write.
    async fn write(&self, now: u64) -> Result<(), PutError> {
        let name = lock_name(self.kind, now.saturating_add(AHEAD), self.draw()?);
        let key = format!("{}{name}", self.prefix());
        self.requests.create_empty(&key).await?;
        let mut held = self.held();
        held.keys.push(key);
        held.last = now;
        held.lapsed = false;
        Ok(())
    }

    /// Deletes the holder's locks but the newest `keep`: a delete refused with 403 leaves it and
    /// every later one to lapse, any other failure leaves that one.
    async fn let_go(&self, keep: usize) {
        let old: Vec<String> = {
            let mut held = self.held();
            let old = held.keys.len().saturating_sub(keep);
            held.keys.drain(..old).collect()
        };
        for key in old {
            if self.held().may_not_delete {
                return;
            }
            if let Err(why) = self.requests.remove(&key).await {
                if matches!(
                    why,
                    PutError::Store {
                        source: ObjectStoreError::Service { status: 403, .. },
                        ..
                    }
                ) {
                    self.held().may_not_delete = true;
                }
                tracing::warn!("tierstore tree: the lock {key} is left to lapse: {why}");
            }
        }
    }

    /// No longer holds the lock, and deletes its locks.
    async fn stop_holding(&self) {
        self.held().holding = false;
        self.let_go(0).await;
    }

    /// A renewal: a new lock and the older ones deleted, unless the holder holds none or its lock
    /// has lapsed (then it is marked lapsed and nothing is written). A lock that cannot be
    /// written is logged, and the last good write stays the one before.
    async fn renew(&self) {
        let now = self.requests.clock.now();
        {
            let mut held = self.held();
            if !held.holding || held.lapsed {
                return;
            }
            if now.saturating_sub(held.last) > LAPSE {
                held.lapsed = true;
                return;
            }
        }
        match self.write(now).await {
            Ok(()) => self.let_go(1).await,
            Err(why) => tracing::warn!("tierstore tree: a renewal of the lock: {why}"),
        }
    }

    /// Whether the lock has lapsed: a renewal found it so, or its last good write is more than
    /// [`LAPSE`] old now.
    pub(super) fn lapsed(&self) -> bool {
        let now = self.requests.clock.now();
        let mut held = self.held();
        if now.saturating_sub(held.last) > LAPSE {
            held.lapsed = true;
        }
        held.lapsed
    }

    /// Renews the lock every [`RENEW`], for ever.
    async fn keep_alive(&self) -> Infallible {
        loop {
            self.requests.sleeper.sleep(RENEW).await;
            self.renew().await;
        }
    }

    /// Runs `work` (which takes the lock with [`Holder::acquire`]) while the lock is renewed, then
    /// deletes the holder's locks: what `work` gave.
    pub(super) async fn hold<T>(&self, work: impl Future<Output = T>) -> T {
        let done = tokio::select! {
            biased;
            done = work => done,
            never = self.keep_alive() => match never {},
        };
        self.stop_holding().await;
        done
    }
}

#[cfg(test)]
#[path = "tree_lock_tests.rs"]
mod tests;
