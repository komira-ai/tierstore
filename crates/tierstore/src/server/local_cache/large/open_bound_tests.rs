//! The open entries of a started read path ([`stack::start`]) under the load of mounts, on every
//! system, with no bound of their count but the budgets': two mounts of trees of 1,000 distinct
//! packs each, held at once, are both admitted, and once they end their entries stay open while
//! the budgets are below their high marks (the manager's sweep and the background fold of idle
//! entries are `idle_tests.rs`'s). The evictor's clock is injected and its passes are run by hand.

use std::sync::Arc;

use tierstore_entry::inproc::{OpenCounts, entries_limit};
use tierstore_fetch_api::entry::{Entry, EntryError, EntrySpec, EntryStore as _};
use tierstore_testkit::dir::TestDir;

use super::stack::{self, Stack};
use super::stack_tests::{holding, parts};
use super::testing::{MIB, generation, pack_id};

/// The packs of the tree of each mount.
const PACKS: usize = 1_000;

/// The opens of the entries of a tree of [`PACKS`] distinct packs named under `tree`, in the store
/// of `stack`, each held: as a mount opens every pack of its tree at once and holds each entry
/// for its life (`Tree::open`). Each open's result is kept, so that a refusal is shown by name.
fn mount(stack: &Stack, tree: &str) -> Vec<Result<Arc<dyn Entry>, EntryError>> {
    (0..PACKS)
        .map(|n| {
            stack.store().open(&EntrySpec {
                pack: pack_id(&format!("{tree}/p{n:05}"), generation(1)),
                size: MIB,
            })
        })
        .collect()
}

/// Asserts that the store of a started stack admits two mounts of trees of 1,000 distinct packs
/// each, held at once: all 2,000 opens succeed, none is refused, the limit shown is the budget of
/// descriptors' (no bound of the count), and a pass
/// lets go of none while they are held. On macOS, 0.3.253 bounded the open entries at 1,536 and
/// refused every open past it (a count bound), which the mount server answered as an unknown
/// pack, so the second of two such mounts failed, and with it the job that asked for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_mounts_of_trees_of_a_thousand_packs_each_are_both_admitted() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-two-mounts");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let upstream = holding(&[]);
    let stack = stack::start(parts(&root, 8 * MIB, &legacy, &upstream)).unwrap();
    stack.first_take().await;
    let first = mount(&stack, "first");
    let second = mount(&stack, "second");
    let refused: Vec<String> = first
        .iter()
        .chain(&second)
        .filter_map(|opened| opened.as_ref().err().map(ToString::to_string))
        .collect();
    assert_eq!(refused, Vec::<String>::new(), "every open of both mounts");
    assert_eq!(
        stack.store().open_counts(),
        OpenCounts {
            open: 2 * PACKS,
            limit: entries_limit(stack.store().limits()),
            refused: 0,
        }
    );
    assert!(stack.pass().is_some());
    assert_eq!(
        stack.store().packs().len(),
        2 * PACKS,
        "none let go while held"
    );
}

/// Asserts that once two mounts of trees of 1,000 packs each end, a pass lets go of none of their
/// entries while the budgets are below their high marks: an entry nothing uses stays open (its
/// next use opens nothing), where a count kept open when unused closed all but 1,024 of them, 64 a
/// pass, and the next use of each opened it again and replayed its journal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_entries_of_two_ended_mounts_stay_open_below_the_high_mark() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-two-mounts-end");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let upstream = holding(&[]);
    let stack = stack::start(parts(&root, 8 * MIB, &legacy, &upstream)).unwrap();
    stack.first_take().await;
    let mut held = mount(&stack, "first");
    held.extend(mount(&stack, "second"));
    let mut packs = Vec::with_capacity(held.len());
    for (n, opened) in held.iter().enumerate() {
        let entry = opened.as_ref().unwrap();
        entry.touch(1_000 + u64::try_from(n).unwrap(), 0);
        packs.push(entry.pack().clone());
    }
    drop(held);
    for _ in 0..2 {
        assert!(stack.pass().is_some());
    }
    let mut kept = stack.store().packs();
    kept.sort();
    packs.sort();
    assert_eq!(kept, packs, "every entry kept open");
    assert_eq!(stack.store().open_counts().open, 2 * PACKS);
}
