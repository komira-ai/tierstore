//! The barriers of an outbox (`docs/design/ack-levels.md` 5.2 and 5.3; slice 9 of section 16).
//!
//! Each `[[policy]]` belongs to one order group: its own, or the one its `order` names. A put or a
//! delete at `hot` or `cold` (or at no level) of a key under the policy is a **barrier**: on
//! arrival it takes the number of the last record committed ([`Outbox::arrived`]), and it is sent
//! upstream only once every record of its group, and of its own key, numbered up to it has passed
//! ([`Outbox::barrier`]). A record committed after its arrival does not hold it. A flush waits the
//! same way, for one group or for every record, with no write of its own.
//!
//! A barrier waits at most its deadline (`barrier_wait`, or a flush's `deadline_ms`), and gives up
//! at once when a record it waits for is kept for the operator: it is then answered `503`, naming
//! how many of its records have not passed and the keys of the kept ones ([`GaveUp`]); nothing of
//! it is stored. The time is read from the outbox's clock and waited for through its sleeper.
//!
//! Order holds within one claimable prefix of a group (write-behind-ownership.md 4.1). This
//! release has no claims yet, so a barrier waits for every record of its group on the node: a
//! superset of those of its claimable prefix, which never lets it pass sooner.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::counted::Waited;
use super::{Ordered, Outbox, order_group};
use crate::outbox_copier::{Group, Hold, Scope, Seq, Waits};

/// The most keys of kept records a refusal names; it counts the rest.
pub(crate) const KEPT_NAMED: usize = 100;

/// Why a barrier gave up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// A record it waits for is kept for the operator.
    Kept,
    /// Its deadline passed first.
    Deadline,
}

/// A barrier that gave up: what it waited for, and why it stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GaveUp {
    /// The number it waited for the records up to.
    pub(crate) through: Seq,
    /// Its records that had not passed.
    pub(crate) waits: Waits,
    /// Why it gave up.
    pub(crate) why: Why,
}

impl GaveUp {
    /// The text of the refusal of `what` (a write of a key, or a flush), which waited at most
    /// `wait`: how many of its records have not passed, and the keys of the first
    /// [`KEPT_NAMED`] kept ones, with how many more there are.
    pub(crate) fn text(&self, what: &str, wait: Duration) -> String {
        let unpassed = self.waits.unpassed;
        match self.why {
            Why::Kept => {
                let kept = &self.waits.kept;
                let named = kept.iter().take(KEPT_NAMED).map(|k| k.key.as_str());
                let mut keys = named.collect::<Vec<_>>().join(", ");
                let more = kept.len().saturating_sub(KEPT_NAMED);
                if more > 0 {
                    keys.push_str(&format!(" and {more} more"));
                }
                format!(
                    "{what} waits for {unpassed} earlier writes that have not reached the upstream, and {} of them will not until the operator drops them: kept {keys}",
                    kept.len()
                )
            }
            Why::Deadline => format!(
                "{what} waited {} ms for {unpassed} earlier writes that have not reached the upstream yet; retry",
                wait.as_millis()
            ),
        }
    }
}

/// Counts a barrier among those waiting while it is held.
struct Waiting<'a>(&'a AtomicUsize);

impl<'a> Waiting<'a> {
    fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Outbox {
    /// The policy whose prefix is the longest that holds `key`, if one does.
    fn policy_of(&self, key: &str) -> Option<&Ordered> {
        let holding = self.ordered.iter();
        let holding = holding.filter(|policy| key.starts_with(policy.prefix.as_str()));
        holding.max_by_key(|policy| policy.prefix.len())
    }

    /// The order group of `key`: that of the policy whose prefix is the longest that holds it, and
    /// for a key that no policy holds, the group its records are copied in.
    pub(crate) fn group_of(&self, key: &str) -> Group {
        let policy = self.policy_of(key);
        let prefix = policy.map_or("", |policy| policy.prefix.as_str());
        order_group(prefix, policy.and_then(|policy| policy.order.as_deref()))
    }

    /// The order group of the policy that holds the keys under `prefix`, if one does.
    pub(crate) fn group_under(&self, prefix: &str) -> Option<Group> {
        let policy = self.policy_of(prefix)?;
        Some(order_group(&policy.prefix, policy.order.as_deref()))
    }

    /// The order group a policy names `name` with its `order`, if one does.
    pub(crate) fn named_group(&self, name: &str) -> Option<Group> {
        let named = self
            .ordered
            .iter()
            .any(|policy| policy.order.as_deref() == Some(name));
        named.then(|| order_group("", Some(name)))
    }

    /// The most a barrier waits (`barrier_wait`).
    pub(crate) fn barrier_wait(&self) -> Duration {
        self.barrier_wait
    }

    /// The number a barrier arriving now takes: that of the last record committed.
    pub(crate) fn arrived(&self) -> Seq {
        self.copier.last()
    }

    /// Waits until every record of `scope`, and of `key` if it names one, numbered up to `upto`
    /// has passed, and gives `upto`.
    ///
    /// # Errors
    /// [`GaveUp`] at once when one of those records is kept for the operator, or when `wait` has
    /// passed first.
    pub(crate) async fn barrier(
        &self,
        scope: &Scope,
        key: Option<&str>,
        upto: Seq,
        wait: Duration,
    ) -> Result<Seq, GaveUp> {
        let mut moved = self.copier.subscribe();
        let deadline = millis(wait).saturating_add(self.shared.clock.now());
        let _waiting = Waiting::new(&self.barriers);
        loop {
            moved.borrow_and_update();
            let why = match self.copier.hold(scope, key, upto) {
                None => {
                    self.shared.counted.waited(Waited::Passed);
                    return Ok(upto);
                }
                Some(Hold::Kept) => Why::Kept,
                Some(Hold::Waiting) => {
                    let now = self.shared.clock.now();
                    if now < deadline {
                        let left = Duration::from_millis(deadline - now);
                        tokio::select! {
                            _ = moved.changed() => {}
                            () = self.sleeper.sleep(left) => {}
                        }
                        continue;
                    }
                    Why::Deadline
                }
            };
            let waits = self.copier.waits(scope, key, upto);
            self.shared.counted.waited(match why {
                Why::Kept => Waited::Kept,
                Why::Deadline => Waited::Deadline,
            });
            return Err(GaveUp {
                through: upto,
                waits,
                why,
            });
        }
    }

    /// How many barriers wait now.
    #[cfg(test)]
    pub(crate) fn barriers(&self) -> usize {
        self.barriers.load(Ordering::SeqCst)
    }
}

/// `wait` in whole milliseconds, at most `u64::MAX`.
fn millis(wait: Duration) -> u64 {
    u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)
}
