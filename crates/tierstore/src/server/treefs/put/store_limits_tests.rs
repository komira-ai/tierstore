//! The staged files and the committed names on the store's manager: what each charges and when it
//! is released, a start that finds more staged files than the budget, a handle a successor adopts,
//! and the committed names at their budget, through the real commit's finish, whose room-making
//! takes the lock `table` it lets go of.

use std::sync::{Arc, Mutex};

use tierstore_limits::{MANAGER_ITEM_BYTES, Manager, Refusal, Resource, Why};

use super::super::bounds::{MOST_COMMITTED, MOST_STAGED};
use super::super::commit::{KEY_RUNNING, PutOutcome};
use super::super::error::PutError;
use super::super::names::PutDir;
use super::super::store::{Kind, StagedStore};
use super::super::sweep::SweepReport;
use super::super::testing::{Rig, commit, dir, sha, staged, warnings, written};
use super::{COMMITTED_NAME_BYTES, for_process};
use crate::server::treefs::locked;

/// The stage TTL of the rig's settings (12 hours), in milliseconds.
const STAGE_TTL_MS: u64 = 43_200_000;

/// The committed TTL of the rig's settings (10 minutes), in milliseconds.
const COMMITTED_TTL_MS: u64 = 600_000;

/// What the store's manager holds of `resource`, and what of that is in use.
fn held(store: &StagedStore, resource: Resource) -> (u64, u64) {
    let row = store.row(resource);
    (row.held, row.in_use)
}

/// The names of `out`, in order.
fn names_of(store: &StagedStore, out: &PutDir) -> Vec<String> {
    store.list(out).into_iter().map(|(name, _)| name).collect()
}

/// The names `<prefix>00` to `<prefix><n - 1>`, two digits each.
fn numbered(prefix: &str, range: std::ops::Range<usize>) -> Vec<String> {
    range.map(|index| format!("{prefix}{index:02}")).collect()
}

/// Stages and commits each of `names` in `out` (from `<name>.part`), the clock a millisecond on
/// before each, so that each is older than the next.
fn commit_all(rig: &Rig, store: &StagedStore, out: &PutDir, names: &[String]) {
    for name in names {
        let part = format!("{name}.part");
        staged(store, out, &part, name.as_bytes());
        rig.clock.advance(1);
        commit(store, out, &part, name, PutOutcome::Created).unwrap();
    }
}

/// Asserts that a staged file holds one staged file of the manager, all of it in use, from its
/// create until its end, whatever ends it: a release of its last handle and a commit whose put
/// failed keep it; an unlink, a commit and the stage TTL's sweep release it.
#[test]
fn a_staged_file_charges_until_commit_or_unlink() {
    let rig = Rig::new("put-staged-charge");
    let store = rig.open();
    let out = dir("cas/b/1/n");
    assert_eq!(held(&store, Resource::StagedFiles), (0, 0));
    let handle = written(&store, &out, "a.part", b"a");
    assert_eq!(held(&store, Resource::StagedFiles), (1, 1));
    store.release(handle);
    assert_eq!(held(&store, Resource::StagedFiles), (1, 1));
    staged(&store, &out, "b.part", b"b");
    assert_eq!(held(&store, Resource::StagedFiles), (2, 2));
    store.unlink(&out, "a.part").unwrap();
    assert_eq!(held(&store, Resource::StagedFiles), (1, 1));
    assert!(matches!(
        commit(&store, &out, "b.part", "b", PutOutcome::ExistsDifferent),
        Err(PutError::ExistsDifferent)
    ));
    assert_eq!(held(&store, Resource::StagedFiles), (1, 1));
    commit(&store, &out, "b.part", "b", PutOutcome::Created).unwrap();
    assert_eq!(held(&store, Resource::StagedFiles), (0, 0));
    staged(&store, &out, "c.part", b"c");
    assert_eq!(held(&store, Resource::StagedFiles), (1, 1));
    rig.clock.advance(STAGE_TTL_MS);
    assert_eq!(store.sweep().parts, 1);
    assert_eq!(held(&store, Resource::StagedFiles), (0, 0));
}

/// Asserts that a start charges every staged file it opens again, though they are more than the
/// budget, refuses none of them, and says so once in a warning that names the files, the budget
/// and its source; that a create is then refused for the budget until enough of them ended; and
/// that a start within the budget says nothing.
#[test]
fn replay_charges_each_reopened_file_and_never_refuses() {
    let mut rig = Rig::new("put-replay-charge");
    let out = dir("cas/b/1/n");
    let store = rig.open();
    for name in ["a.part", "b.part", "c.part"] {
        staged(&store, &out, name, b"x");
    }
    drop(store);
    rig.budgets.0 = 2;
    let (guard, said) = warnings();
    let (store, replayed) = rig.open_replayed();
    drop(guard);
    assert_eq!(replayed.staged, 3);
    assert_eq!(names_of(&store, &out), ["a.part", "b.part", "c.part"]);
    assert_eq!(held(&store, Resource::StagedFiles), (3, 3));
    assert_eq!(
        said.text(),
        "tierstore fs: the put directory opened 3 staged files again, over its budget of 2 \
         (test): each is kept, and a create is refused until they are fewer\n"
    );
    let refused = store.create(&out, "d.part").unwrap_err();
    assert!(matches!(
        refused,
        PutError::Budget(Refusal {
            resource: Resource::StagedFiles,
            budget: 2,
            held: 3,
            needed: 1,
            in_use: 3,
            why: Why::Full,
        })
    ));
    store.unlink(&out, "a.part").unwrap();
    assert!(store.create(&out, "d.part").is_err());
    store.unlink(&out, "b.part").unwrap();
    let _ = store.create(&out, "d.part").unwrap();
    assert_eq!(held(&store, Resource::StagedFiles), (2, 2));
    drop(store);
    let (guard, said) = warnings();
    let store = rig.open();
    drop(guard);
    assert_eq!(held(&store, Resource::StagedFiles), (2, 2));
    assert_eq!(said.text(), "");
}

/// Asserts that a handle of a staged file adopted after a hand-over (the successor's start opened
/// the file again and charged it once) charges nothing more: writes through it, and its release
/// and the predecessor's, leave the one charge, which its unlink releases.
#[test]
fn handed_over_open_handle_is_not_a_second_charge() {
    let rig = Rig::new("put-adopt-charge");
    let out = dir("cas/b/1/n");
    let store = rig.open();
    let handle = written(&store, &out, "a.part", b"a");
    let (id, _) = store.find(&out, "a.part").unwrap();
    let again = store.adopt(id).unwrap();
    assert_eq!(held(&store, Resource::StagedFiles), (1, 1));
    store.release(handle);
    store.release(again);
    drop(store);
    let store = rig.open();
    assert_eq!(held(&store, Resource::StagedFiles), (1, 1));
    let adopted = store.adopt(id).unwrap();
    assert_eq!(store.write(adopted, 1, b"b").unwrap(), 1);
    assert_eq!(held(&store, Resource::StagedFiles), (1, 1));
    store.release(adopted);
    assert_eq!(held(&store, Resource::StagedFiles), (1, 1));
    store.unlink(&out, "a.part").unwrap();
    assert_eq!(held(&store, Resource::StagedFiles), (0, 0));
}

/// Asserts that a commit's finish at the budget of committed names lets go of the table's lock
/// while room is made (the manager's kind of the names takes it itself, so a finish that kept it
/// would never return), and that the room made is the oldest names that take the table over the
/// budget and a batch more, never below the low mark (here 4 of 20, down to 16); that each is
/// journaled, so that a start shows the same names; and that the manager counts the one charge
/// that did not fit at first.
#[test]
fn finish_at_the_names_budget_evicts_the_oldest_through_the_real_finish_path_and_does_not_deadlock()
{
    let mut rig = Rig::new("put-names-budget");
    rig.budgets.1 = 20;
    let out = dir("cas/b/1/n");
    let store = rig.open();
    commit_all(&rig, &store, &out, &numbered("n", 0..20));
    assert_eq!(held(&store, Resource::CommittedNames), (20, 0));
    let free: Arc<Mutex<Vec<bool>>> = Arc::default();
    let (table, seen) = (Arc::clone(&store.table), Arc::clone(&free));
    *locked(&store.while_making_room) = Some(Arc::new(move || {
        locked(&seen).push(table.try_lock().is_ok());
    }));
    commit_all(&rig, &store, &out, &numbered("n", 20..21));
    assert_eq!(*locked(&free), [true]);
    assert_eq!(names_of(&store, &out), numbered("n", 4..21));
    assert_eq!(held(&store, Resource::CommittedNames), (17, 0));
    assert_eq!(store.row(Resource::CommittedNames).refusals, 1);
    assert_eq!(locked(&store.table).committed_gauge().refused, 4);
    drop(store);
    let store = rig.open();
    assert_eq!(names_of(&store, &out), numbered("n", 4..21));
    assert_eq!(held(&store, Resource::CommittedNames), (17, 0));
}

/// Asserts that a commit is never refused at the budget of committed names, even when no older
/// name can go (a budget of none): each commit is shown, the one before is let go of, and the
/// name is kept over the budget with a warning that names the numbers.
#[test]
fn commit_never_refused_at_the_bound() {
    let mut rig = Rig::new("put-names-never-refused");
    rig.budgets.1 = 0;
    let out = dir("cas/b/1/n");
    let store = rig.open();
    let (guard, said) = warnings();
    commit_all(&rig, &store, &out, &["a".to_owned()]);
    drop(guard);
    assert_eq!(
        said.text(),
        "tierstore fs: a committed name is kept over the budget, as no older name could go \
         (committed_names: budget 0, held 0 (0 in use), needed 1)\n"
    );
    assert_eq!(names_of(&store, &out), ["a"]);
    assert_eq!(held(&store, Resource::CommittedNames), (1, 0));
    commit_all(&rig, &store, &out, &["b".to_owned()]);
    assert_eq!(names_of(&store, &out), ["b"]);
    assert!(matches!(
        store.lookup(&out, "b").unwrap().kind,
        Kind::Committed(digest) if digest == sha(b"b")
    ));
    assert_eq!(held(&store, Resource::CommittedNames), (1, 0));
    assert_eq!(locked(&store.table).committed_gauge().refused, 1);
}

/// Asserts that the sweep lets go of nothing while the committed names are at 90% of their budget
/// or below, and, once above it, of the oldest down to 80% (2 of 10), journaled; and that a sweep
/// at 80% lets go of nothing more.
#[test]
fn committed_names_trim_from_90_to_80_in_the_sweep() {
    let mut rig = Rig::new("put-names-trim");
    rig.budgets.1 = 10;
    let out = dir("cas/b/1/n");
    let store = rig.open();
    commit_all(&rig, &store, &out, &numbered("m", 0..9));
    assert_eq!(store.sweep(), SweepReport::default());
    assert_eq!(names_of(&store, &out), numbered("m", 0..9));
    commit_all(&rig, &store, &out, &numbered("m", 9..10));
    assert_eq!(
        store.sweep(),
        SweepReport {
            trimmed: 2,
            ..SweepReport::default()
        }
    );
    assert_eq!(names_of(&store, &out), numbered("m", 2..10));
    assert_eq!(held(&store, Resource::CommittedNames), (8, 0));
    assert_eq!(locked(&store.table).committed_gauge().refused, 2);
    assert_eq!(store.sweep(), SweepReport::default());
    drop(store);
    let store = rig.open();
    assert_eq!(names_of(&store, &out), numbered("m", 2..10));
}

/// Asserts that a committed name is charged one committed name and its estimate of memory, and
/// that the sweep's removal of the names past the committed TTL releases that same charge, down
/// to the manager's own bytes for the one item of the names.
#[test]
fn committed_ttl_releases_the_same_charge() {
    let rig = Rig::new("put-names-ttl");
    let out = dir("cas/b/1/n");
    let store = rig.open();
    commit_all(&rig, &store, &out, &["a".to_owned(), "b".to_owned()]);
    assert_eq!(held(&store, Resource::CommittedNames), (2, 0));
    assert_eq!(
        store.row(Resource::Memory).held,
        2 * COMMITTED_NAME_BYTES + MANAGER_ITEM_BYTES
    );
    rig.clock.advance(COMMITTED_TTL_MS);
    assert_eq!(store.sweep().committed, 2);
    assert_eq!(held(&store, Resource::CommittedNames), (0, 0));
    assert_eq!(store.row(Resource::Memory).held, MANAGER_ITEM_BYTES);
}

/// Asserts that while a commit's finish has let go of the table's lock to make room for its name,
/// a commit of another file to the same name cannot begin (`EBUSY`, its key's commit runs), so
/// that the finish leaves one name; and that the same commit afterwards replaces that name,
/// evicting nothing.
#[test]
fn same_name_commit_during_the_unlocked_window_keeps_one_name() {
    let mut rig = Rig::new("put-names-window");
    rig.budgets.1 = 1;
    let out = dir("cas/b/1/n");
    let store = Arc::new(rig.open());
    commit_all(&rig, &store, &out, &["o".to_owned()]);
    staged(&store, &out, "x.part", b"1");
    staged(&store, &out, "y.part", b"2");
    let refused: Arc<Mutex<Vec<String>>> = Arc::default();
    let (weak, seen, window) = (Arc::downgrade(&store), Arc::clone(&refused), out.clone());
    *locked(&store.while_making_room) = Some(Arc::new(move || {
        let store = weak.upgrade().unwrap();
        let begun = store.rename(&window, "y.part", "x").map(|_| ());
        locked(&seen).push(format!("{begun:?}"));
    }));
    commit(&store, &out, "x.part", "x", PutOutcome::Created).unwrap();
    *locked(&store.while_making_room) = None;
    assert_eq!(
        *locked(&refused),
        [format!("{:?}", Err::<(), _>(PutError::Busy(KEY_RUNNING)))]
    );
    assert_eq!(names_of(&store, &out), ["x", "y.part"]);
    assert_eq!(
        store.lookup(&out, "x").unwrap().kind,
        Kind::Committed(sha(b"1"))
    );
    commit(&store, &out, "y.part", "x", PutOutcome::Created).unwrap();
    assert_eq!(names_of(&store, &out), ["x"]);
    assert_eq!(
        store.lookup(&out, "x").unwrap().kind,
        Kind::Committed(sha(b"2"))
    );
    assert_eq!(held(&store, Resource::CommittedNames), (1, 0));
    assert_eq!(locked(&store.table).committed_gauge().refused, 1);
}

/// Asserts that the budget of staged files of a process's store is the descriptors the process
/// carved out for them, named so, or [`MOST_STAGED`] when it carved none.
#[test]
fn the_budget_of_staged_files_is_what_the_process_carved_out_for_them() {
    let process = Manager::builder()
        .budget(Resource::Descriptors, 1_000, "test")
        .build();
    process.carve(Resource::Descriptors, "s3", 10);
    process.carve(Resource::Descriptors, "staged_files", 125);
    let carved = for_process(&process);
    let row = carved.row(Resource::StagedFiles);
    assert_eq!(
        (row.budget, row.source.as_str()),
        (125, "the descriptors carved out for staged files")
    );
    let none = for_process(&Manager::unlimited());
    let row = none.row(Resource::StagedFiles);
    assert_eq!(
        (row.budget, row.source.as_str()),
        (MOST_STAGED as u64, "MOST_STAGED")
    );
}

/// Asserts that the budgets of committed names and of the put directory's directories of a
/// process's store are the bounds the process derived at start (stand-ins of 1,234 from the
/// memory and 567 from the descriptors), each with its source, and not the constants of the
/// release; and that a commit past the derived bound evicts the oldest name, as at any bound.
/// Catches a store whose tables are bounded by constants whatever the process's budgets.
#[test]
fn the_committed_names_and_the_directories_take_the_bounds_the_process_derived() {
    let process = Manager::builder()
        .budget(Resource::CommittedNames, 1_234, "memory")
        .budget(Resource::PutDirs, 567, "descriptors")
        .build();
    let limits = for_process(&process);
    for (resource, bound) in [
        (Resource::CommittedNames, (1_234, "memory")),
        (Resource::PutDirs, (567, "descriptors")),
    ] {
        let row = limits.row(resource);
        assert_eq!((row.budget, row.source.as_str()), bound, "{resource}");
    }
    assert_ne!(MOST_COMMITTED as u64, 1_234);
    let small = Manager::builder()
        .budget(Resource::CommittedNames, 1, "memory")
        .build();
    let mut rig = Rig::new("put-store-derived-committed");
    rig.process = Some(small);
    let store = rig.open();
    let out = dir("cas/b/1/n");
    for name in ["a", "b"] {
        let part = format!("{name}.part");
        staged(&store, &out, &part, name.as_bytes());
        commit(&store, &out, &part, name, PutOutcome::Created).unwrap();
    }
    assert_eq!(names_of(&store, &out), ["b"]);
    assert_eq!(held(&store, Resource::CommittedNames), (1, 0));
}
