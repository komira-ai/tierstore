//! `release publish` when GitHub's release list has not caught up with the draft it just made.

use super::*;
use crate::release::publish::READBACK_READS;

/// The verb of every `gh` run: `create`, `delete`, `edit`.
fn verbs(gh: &FakeGh) -> Vec<String> {
    gh.ran.borrow().iter().map(|a| a[1].clone()).collect()
}

#[test]
fn a_draft_the_list_shows_only_from_the_second_read_is_published_not_deleted() {
    // Catches: the read-back after the create taking one stale list (no draft of the tag yet)
    // for a draft that holds the wrong files, and deleting the draft it has just made.
    let dir = scratch("publish-readback-lag");
    assets(&dir);
    let gh = FakeGh {
        lags: 1,
        ..FakeGh::default()
    };
    let printed = publish_in(&gh, &dir, "v0.3.0").expect("publish");
    assert_eq!(verbs(&gh), ["create", "edit"]);
    assert_eq!(
        printed.last().map(String::as_str),
        Some(format!("published v0.3.0 at {COMMIT} with 35 files").as_str())
    );
    let releases = gh.releases.borrow();
    assert_eq!(releases.len(), 1, "{releases:?}");
    assert_eq!(releases[0]["draft"], false);
}

#[test]
fn the_read_back_pauses_10_s_before_each_read_after_the_first_and_says_which_read_found_it() {
    // Catches: reads with no pause between them (twelve reads in a moment, which a lagging list
    // does not catch up within), and a pause of another length than the one the code states.
    let dir = scratch("publish-readback-pauses");
    assets(&dir);
    let gh = FakeGh {
        lags: 1,
        ..FakeGh::default()
    };
    let printed = publish_in(&gh, &dir, "v0.3.0").expect("publish");
    assert_eq!(*gh.paused.borrow(), [Duration::from_secs(10)]);
    assert_eq!(
        printed[printed.len() - 2],
        "the release list showed the draft v0.3.0 at read 2 of 12"
    );
}

#[test]
fn a_draft_the_list_shows_at_the_last_read_is_published() {
    // Catches: a read-back that gives up one read early, the boundary of the bounded wait.
    let dir = scratch("publish-readback-last");
    assets(&dir);
    let gh = FakeGh {
        lags: READBACK_READS - 1,
        ..FakeGh::default()
    };
    let printed = publish_in(&gh, &dir, "v0.3.0").expect("publish");
    assert_eq!(verbs(&gh), ["create", "edit"]);
    assert_eq!(gh.paused.borrow().len(), 11);
    assert_eq!(
        printed[printed.len() - 2],
        "the release list showed the draft v0.3.0 at read 12 of 12"
    );
    assert_eq!(gh.releases.borrow()[0]["draft"], false);
}

#[test]
fn a_draft_the_list_never_shows_is_deleted_after_the_last_read_and_nothing_is_published() {
    // Catches: a read-back that waits without end, and one that publishes a draft it never saw.
    let dir = scratch("publish-readback-never");
    assets(&dir);
    let gh = FakeGh {
        lags: READBACK_READS,
        ..FakeGh::default()
    };
    let e = publish_in(&gh, &dir, "v0.3.0").expect_err("never listed");
    assert_eq!(
        e.to_string(),
        "the release list showed no draft v0.3.0 in 12 reads, 10 s apart, after the create: \
         it was deleted"
    );
    assert_eq!(verbs(&gh), ["create", "delete"]);
    // Eleven pauses of 10 s between the twelve reads: under two minutes in all.
    let waited: Duration = gh.paused.borrow().iter().sum();
    assert_eq!(waited, Duration::from_secs(110));
    assert!(gh.releases.borrow().is_empty());
}

#[test]
fn a_late_draft_that_lacks_a_file_is_deleted_and_nothing_is_published() {
    // Catches: the wait judging a draft it has found late more kindly than one found at once:
    // a draft shown with the wrong files is deleted and the step fails, as without the lag.
    let dir = scratch("publish-readback-short");
    assets(&dir);
    let gh = FakeGh {
        lags: 1,
        drops: Some(SUMS.to_owned()),
        ..FakeGh::default()
    };
    let e = publish_in(&gh, &dir, "v0.3.0").expect_err("short draft");
    let mut held = all_files(&dir);
    let files = held.clone();
    held.retain(|n| n != SUMS);
    assert_eq!(
        e.to_string(),
        format!("the draft v0.3.0 holds {held:?}, not exactly {files:?}: it was deleted")
    );
    assert_eq!(verbs(&gh), ["create", "delete"]);
    assert_eq!(gh.paused.borrow().len(), 1);
    assert!(gh.releases.borrow().is_empty());
}

#[test]
fn two_drafts_of_the_tag_after_the_create_are_both_deleted_and_nothing_is_published() {
    // Catches: a draft an earlier run left, which a stale list hid from the check before the
    // create, taken for the new one: `gh` finds a draft by its tag, so it could publish either.
    let dir = scratch("publish-readback-two");
    assets(&dir);
    let gh = FakeGh::default();
    gh.unseen
        .borrow_mut()
        .push(json!({ "tag_name": "v0.3.0", "draft": true, "assets": [{ "name": "stale" }] }));
    let e = publish_in(&gh, &dir, "v0.3.0").expect_err("two drafts");
    assert_eq!(
        e.to_string(),
        "the release list shows 2 drafts v0.3.0: each was deleted, and nothing is published"
    );
    assert_eq!(verbs(&gh), ["create", "delete", "delete"]);
    assert!(gh.releases.borrow().is_empty());
}

/// The names of the files in `dir`, sorted: what the draft must hold.
fn all_files(dir: &Path) -> Vec<String> {
    crate::sums::files_in(dir).expect("list")
}
