//! The record of the directories let go of (`let_go.rs`): what it keeps of each, its count of the
//! kernel's FORGET, and the two bounds that keep it small: the age of a directory and the most it
//! holds.

use super::bounds::Gauge;
use super::let_go::{LET_GO_KEPT, LetGo, MOST_LET_GO};

/// What the record gives back of the directory `ino`, taking it out.
fn taken(record: &mut LetGo, ino: u64) -> Option<(String, Option<u64>, bool)> {
    record
        .take(ino)
        .map(|gone| (gone.path.into(), gone.lookups, gone.made))
}

/// Asserts that the record gives back a directory as it was let go of (its path, lookups and
/// whether `mkdir` made it) once, says it was made only for its own path, and counts what it let go
/// of in its gauge.
#[test]
fn the_record_gives_back_a_directory_as_it_was_let_go_of_once() {
    let mut record = LetGo::default();
    assert_eq!(
        record.gauge(),
        Gauge {
            held: 0,
            limit: MOST_LET_GO,
            refused: 0
        }
    );
    record.note(1, ("cas/b/made", Some(2), true), 10);
    record.note(2, ("cas/b/found", None, false), 10);
    assert!(record.made(1, "cas/b/made"));
    assert!(!record.made(1, "cas/b/other"));
    assert!(!record.made(2, "cas/b/found"));
    assert!(!record.made(3, "cas/b/made"));
    assert_eq!(
        record.gauge(),
        Gauge {
            held: 2,
            limit: MOST_LET_GO,
            refused: 2
        }
    );
    assert_eq!(
        taken(&mut record, 1),
        Some(("cas/b/made".to_owned(), Some(2), true))
    );
    assert_eq!(taken(&mut record, 1), None);
    assert_eq!(
        taken(&mut record, 2),
        Some(("cas/b/found".to_owned(), None, false))
    );
    assert_eq!(record.gauge().held, 0);
    assert_eq!(record.gauge().refused, 2);
    assert_eq!(record.forgotten(), 0);
}

/// Asserts that a FORGET counts down the lookups the record keeps and forgets the directory at
/// none, keeps one whose lookups are not known, and passes over one the record does not have.
#[test]
fn a_forget_counts_down_the_lookups_and_forgets_a_directory_the_kernel_no_longer_holds() {
    let mut record = LetGo::new();
    record.note(1, ("cas/b/held", Some(3), false), 0);
    record.note(2, ("cas/b/unknown", None, false), 0);
    record.forget(1, 2);
    record.forget(2, 5);
    record.forget(9, 1);
    assert_eq!(
        taken(&mut record, 1),
        Some(("cas/b/held".to_owned(), Some(1), false))
    );
    record.note(1, ("cas/b/held", Some(1), false), 0);
    record.forget(1, 4);
    assert_eq!(taken(&mut record, 1), None);
    assert_eq!(
        taken(&mut record, 2),
        Some(("cas/b/unknown".to_owned(), None, false))
    );
    // Forgotten by a FORGET is not counted with what the bounds forget.
    assert_eq!(record.forgotten(), 0);
}

/// Asserts that a sweep's expiry forgets the directories let go of [`LET_GO_KEPT`] or more ago, in
/// the order they were let go of, and stops at the first younger one; that it passes over the
/// places of directories taken back, forgotten by a FORGET or let go of again; and that a directory
/// let go of again is kept from when it was last let go of.
#[test]
fn the_record_forgets_a_directory_48_hours_after_it_was_let_go_of() {
    let mut record = LetGo::new();
    assert_eq!(record.expire(LET_GO_KEPT), 0);
    record.note(1, ("cas/b/taken", None, false), 0);
    record.note(2, ("cas/b/again", None, false), 0);
    record.note(3, ("cas/b/old", None, false), 1);
    record.note(4, ("cas/b/forgot", Some(1), false), 1);
    record.note(5, ("cas/b/young", None, false), 2);
    assert!(record.take(1).is_some());
    let again = record.take(2);
    assert!(again.is_some());
    record.note(2, ("cas/b/again", None, false), 3);
    record.forget(4, 1);
    assert_eq!(record.expire(LET_GO_KEPT), 0);
    assert_eq!(record.expire(LET_GO_KEPT + 1), 1);
    assert_eq!(taken(&mut record, 3), None);
    assert_eq!(record.expire(LET_GO_KEPT + 2), 1);
    assert_eq!(record.expire(LET_GO_KEPT + 2), 0);
    assert!(record.take(5).is_none());
    assert!(record.take(2).is_some());
    assert_eq!(record.forgotten(), 2);
}

/// Asserts that past the most it holds, the record forgets the directory let go of first, passing
/// over places that are no longer a directory's own, so it holds the most at most.
#[test]
fn past_the_most_it_holds_the_record_forgets_the_first_let_go_of() {
    let mut record = LetGo::new();
    record.most = 2;
    record.note(1, ("cas/b/one", None, false), 0);
    record.note(2, ("cas/b/two", None, false), 0);
    record.note(3, ("cas/b/three", None, false), 0);
    assert_eq!(record.gauge().held, 2);
    assert!(record.take(1).is_none());
    assert!(record.take(2).is_some());
    // The place of `two` is no longer its own: past the bound it is passed over.
    record.note(4, ("cas/b/four", None, false), 0);
    assert_eq!(record.forgotten(), 1);
    assert_eq!(
        record.gauge(),
        Gauge {
            held: 2,
            limit: 2,
            refused: 4
        }
    );
    record.note(5, ("cas/b/five", None, false), 0);
    assert!(record.take(3).is_none());
    assert!(record.take(4).is_some());
    assert!(record.take(5).is_some());
    assert_eq!(record.forgotten(), 2);
}

/// Asserts that the record's account is its bound and the directories in it, all in use, read at
/// each export after every change: one noted, one whose last lookup was forgotten, one taken back,
/// those past the bound and those past their age forgotten; that `/metricz` renders them under the
/// label `let_go_record`; and that a record dropped reads as empty. Catches a count not kept after
/// one of the five changes, an account left off the page, and a manager that keeps the record
/// alive.
#[test]
fn let_go_record_rows_report_budget_held_in_use() {
    let limits = tierstore_limits::Manager::unlimited();
    let mut record = LetGo::default();
    record.report_to(&limits);
    let numbers = || {
        let row = limits.row(tierstore_limits::Resource::LetGoRecord);
        (row.budget, row.held, row.in_use)
    };
    let most = MOST_LET_GO as u64;
    assert_eq!(numbers(), (most, 0, 0));
    for ino in 1..=4 {
        record.note(ino, ("cas/b", Some(1), false), 10);
    }
    assert_eq!(numbers(), (most, 4, 4));
    let page = crate::server::runtime::limits::render(&limits);
    for line in [
        format!("tierstore_resource_budget{{resource=\"let_go_record\"}} {most}"),
        "tierstore_resource_held{resource=\"let_go_record\"} 4".to_owned(),
        "tierstore_resource_in_use{resource=\"let_go_record\"} 4".to_owned(),
    ] {
        assert!(page.lines().any(|l| l == line), "{line}\n{page}");
    }
    record.forget(1, 1);
    assert_eq!(numbers(), (most, 3, 3));
    assert!(taken(&mut record, 2).is_some());
    assert_eq!(numbers(), (most, 2, 2));
    record.most = 2;
    record.note(5, ("cas/c", None, false), LET_GO_KEPT);
    assert_eq!(numbers(), (most, 2, 2));
    assert_eq!(record.expire(LET_GO_KEPT + 10), 1);
    assert_eq!(numbers(), (most, 1, 1));
    drop(record);
    assert_eq!(numbers(), (most, 0, 0));
}
