//! When the read path says the holds rebuilt (`rebuild.rs`): only once no pass of `resume` is to
//! come or under way, and never once the trees are handed over. Each pass is a [`Rebuilding`]
//! the test holds and drops itself, so the order of the events is the test's, with no timer.
//!
//! [`Rebuilding`]: super::Rebuilding

use std::sync::Arc;

use tierstore_fetch_api::clock::{Clock, ManualClock};
use tierstore_fetch_api::entry::EntrySpec;
use tierstore_fetch_api::ids::{PackId, PackKey, PackRoot};

use super::testing::Served;
use crate::server::local_cache::testing::until;

/// A read path whose store has one closed entry, of a pack no tree names.
fn with_a_closed_entry(name: &str) -> Served {
    let served = Served::new(name, 1 << 30, 1 << 40);
    served.filled(&EntrySpec {
        pack: PackId {
            key: PackKey("cas/unnamed".to_owned()),
            root: PackRoot::Digest([5; 32]),
        },
        size: 1 << 20,
    });
    served.store.drop_unused();
    served
}

fn clock() -> Arc<dyn Clock> {
    Arc::new(ManualClock::new())
}

/// Asserts that a read path told a first pass of `resume` is to come keeps every closed entry
/// until that pass and every other pass under way have ended, though its tree store has read its
/// placements: not after the tree store's read, not after the first of two passes, but after the
/// second. Catches holds said rebuilt while a pass still holds the trees placed before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_holds_are_rebuilt_once_every_pass_of_resume_has_ended() {
    let served = with_a_closed_entry("rebuild-passes");
    served.trees.rebuild_ahead();
    served.trees.know_holds(clock());
    assert!(!served.trees.holds_rebuilt(), "a first pass is to come");
    assert_eq!(served.store.remove_closed(u64::MAX).entries, 0);

    let first = served.trees.rebuilding(clock());
    let second = served.trees.rebuilding(clock());
    drop(first);
    assert!(!served.trees.holds_rebuilt(), "a pass is under way");
    assert_eq!(served.store.remove_closed(u64::MAX).entries, 0);

    drop(second);
    assert!(served.trees.holds_rebuilt());
    assert_eq!(served.store.remove_closed(u64::MAX).entries, 1);
}

/// Asserts that a pass of `resume` that ends after the hand-over does not say the holds rebuilt:
/// the instance taken over from removes no closed entry until it exits. Catches the end of a pass
/// that lifts the gate the hand-over set.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pass_that_ends_after_the_hand_over_says_nothing_rebuilt() {
    let served = with_a_closed_entry("rebuild-handed");
    served.trees.know_holds(clock());
    let pass = served.trees.rebuilding(clock());
    served.trees.hand_over();
    until("the trees are let go", || !served.trees.letting_go()).await;
    drop(pass);
    assert!(!served.trees.holds_rebuilt());
    assert_eq!(served.store.remove_closed(u64::MAX).entries, 0);
    served.trees.know_holds(clock());
    assert_eq!(served.store.remove_closed(u64::MAX).entries, 0);
}
