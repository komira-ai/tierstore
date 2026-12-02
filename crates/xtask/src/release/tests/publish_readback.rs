//! `release publish` when GitHub's release list has not caught up with the draft it just made.

use super::*;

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
