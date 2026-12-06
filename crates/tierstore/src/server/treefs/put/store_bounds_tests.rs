//! The bounds of the store's tables: the staged files, the committed names, and a page of a
//! listing. The bounds are lowered through the table, as the constants are too large to reach.

use rustix::io::Errno;

use super::bounds::Gauge;
use super::commit::PutOutcome;
use super::error::PutError;
use super::store::Attr;
use super::testing::{Rig, commit, dir, staged};
use crate::server::treefs::locked;

/// Asserts that a store holds at most its most staged files whichever directories they are in: a
/// create past the bound is `EDQUOT` and writes no file and no journal line, is counted, and is
/// taken again once an unlink or a commit has made room; a name that exists is still `EEXIST`.
#[test]
fn creates_past_the_most_staged_files_are_refused_before_any_file_is_made() {
    let rig = Rig::new("put-most-staged");
    let store = rig.open();
    locked(&store.table).most_staged = 3;
    staged(&store, &dir("cas/b/1/a"), "x.part", b"1");
    staged(&store, &dir("cas/b/1/b"), "x.part", b"2");
    assert_eq!(
        locked(&store.table).staged_gauge(),
        Gauge {
            held: 2,
            limit: 3,
            refused: 0
        }
    );
    staged(&store, &dir("cas/b/1/c"), "x.part", b"3");
    let (files, journal) = (rig.stage_files(), rig.journal());
    for attempt in 1..=2_u64 {
        let refused = store.create(&dir("cas/b/1/d"), "x.part").unwrap_err();
        assert!(matches!(refused, PutError::Quota("staged files in all")));
        assert_eq!(refused.errno(), Errno::DQUOT);
        assert_eq!(
            refused.to_string(),
            "the put directory is at its limit of staged files in all"
        );
        assert_eq!(rig.stage_files(), files);
        assert_eq!(rig.journal(), journal);
        assert_eq!(store.lookup(&dir("cas/b/1/d"), "x.part"), None);
        assert_eq!(
            locked(&store.table).staged_gauge(),
            Gauge {
                held: 3,
                limit: 3,
                refused: attempt
            }
        );
    }
    assert!(matches!(
        store.create(&dir("cas/b/1/a"), "x.part"),
        Err(PutError::Exists)
    ));
    store.unlink(&dir("cas/b/1/a"), "x.part").unwrap();
    let _ = store.create(&dir("cas/b/1/d"), "x.part").unwrap();
    assert!(store.create(&dir("cas/b/1/e"), "x.part").is_err());
    commit(
        &store,
        &dir("cas/b/1/b"),
        "x.part",
        "x",
        PutOutcome::Created,
    )
    .unwrap();
    let _ = store.create(&dir("cas/b/1/e"), "x.part").unwrap();
    assert_eq!(
        locked(&store.table).staged_gauge(),
        Gauge {
            held: 3,
            limit: 3,
            refused: 3
        }
    );
}

/// Asserts that a commit past the most committed names evicts the oldest, so that the newest stay
/// and the commit is never refused; that an evicted name is answered as an expired one is (not
/// there); that the eviction is journaled, so that a start shows the same names; and that the
/// replacement of a committed name by another commit to it evicts nothing.
#[test]
fn commits_past_the_most_committed_names_evict_the_oldest() {
    let rig = Rig::new("put-most-committed");
    let store = rig.open();
    locked(&store.table).most_committed = 3;
    let out = dir("cas/b/1/n");
    for index in 0..5 {
        let (part, name) = (format!("f{index}.part"), format!("f{index}"));
        staged(&store, &out, &part, b"x");
        rig.clock.advance(1);
        commit(&store, &out, &part, &name, PutOutcome::Created).unwrap();
        let held = locked(&store.table).committed_gauge();
        assert_eq!(held.held, (index + 1).min(3));
        assert_eq!(held.limit, 3);
    }
    assert_eq!(
        locked(&store.table).committed_gauge(),
        Gauge {
            held: 3,
            limit: 3,
            refused: 2
        }
    );
    let names: Vec<String> = store.list(&out).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["f2", "f3", "f4"]);
    assert_eq!(store.lookup(&out, "f0"), None);
    assert_eq!(store.lookup(&out, "f1"), None);
    drop(store);
    let store = rig.open();
    let names: Vec<String> = store.list(&out).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["f2", "f3", "f4"]);
    assert_eq!(locked(&store.table).committed_gauge().held, 3);
    locked(&store.table).most_committed = 3;
    staged(&store, &out, "g.part", b"y");
    rig.clock.advance(1);
    commit(&store, &out, "g.part", "f4", PutOutcome::Created).unwrap();
    let names: Vec<String> = store.list(&out).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["f2", "f3", "f4"]);
    rig.clock.advance(601_000);
    let report = store.sweep();
    assert_eq!(report.committed, 3);
    assert_eq!(
        locked(&store.table).committed_gauge(),
        Gauge {
            held: 0,
            limit: 3,
            refused: 0
        }
    );
}

/// Asserts that a name a commit evicts and a name the sweep removes as expired are answered alike:
/// not there, by name and by number.
#[test]
fn an_evicted_committed_name_is_answered_as_an_expired_one() {
    let rig = Rig::new("put-evicted-like-expired");
    let store = rig.open();
    locked(&store.table).most_committed = 1;
    let out = dir("cas/b/1/n");
    staged(&store, &out, "old.part", b"x");
    commit(&store, &out, "old.part", "old", PutOutcome::Created).unwrap();
    let (old_id, _) = store.find(&out, "old").unwrap();
    staged(&store, &out, "new.part", b"y");
    commit(&store, &out, "new.part", "new", PutOutcome::Created).unwrap();
    let evicted = (store.find(&out, "old"), store.by_id(old_id));
    assert_eq!(evicted, (None, None));
    assert!(store.find(&out, "new").is_some());
    rig.clock.advance(601_000);
    let (new_id, _) = store.find(&out, "new").unwrap();
    assert_eq!(store.sweep().committed, 1);
    let expired = (store.find(&out, "new"), store.by_id(new_id));
    assert_eq!(expired, evicted);
}

/// Asserts that a page of a listing is the slice of the whole listing it names: from any start, of
/// any size, none past the end, and never a name of another directory.
#[test]
fn a_page_of_a_listing_is_the_slice_of_the_whole_one() {
    let rig = Rig::new("put-list-page");
    let store = rig.open();
    let out = dir("cas/b/1/n");
    for index in 0..10 {
        staged(&store, &out, &format!("n{index}.part"), b"x");
    }
    staged(&store, &dir("cas/b/1/n2"), "other.part", b"x");
    staged(&store, &dir("cas/b/1/m"), "other.part", b"x");
    let whole = store.list_numbered(&out);
    assert_eq!(whole.len(), 10);
    for (skip, take) in [(0, 4), (4, 4), (8, 4), (3, 1), (9, 1), (0, 10), (0, 99)] {
        let end = (skip + take).min(whole.len());
        assert_eq!(
            store.list_numbered_page(&out, (skip, take)),
            whole[skip..end],
            "skip {skip}, take {take}"
        );
    }
    for (skip, take) in [(10, 4), (12, 4), (0, 0), (usize::MAX, 4)] {
        assert_eq!(store.list_numbered_page(&out, (skip, take)), vec![]);
    }
    let attr: Attr = whole[0].2;
    assert_eq!(attr.size, 1);
}
