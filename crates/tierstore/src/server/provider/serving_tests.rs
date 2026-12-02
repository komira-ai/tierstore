//! What a preparation and a `Mount` make of a tree's session that could not be opened
//! (`serving.rs`): a list that is not an image is read again (`read_failed`), any other cause is
//! `Unmade` (`store_failed`), and none leaves the tree to a path with no session.

use tierstore_evict::ReserveError;

use super::{Mounted, mounted, mounted_unopened, unopened};
use crate::TreeDigest;
use crate::server::local_cache::served::ServeError;
use crate::server::local_cache::served::testing::Served;
use crate::server::provider::names::SourceId;
use crate::server::provider::sources::Stage;

/// Every cause an open of a session gives that may pass, with its words.
fn passing() -> Vec<(ServeError, String)> {
    let refused = || ReserveError::Enospc {
        estimate: 2,
        held: 0,
        available: 1,
    };
    #[cfg_attr(
        not(target_os = "linux"),
        expect(unused_mut, reason = "the causes of Linux alone are added below")
    )]
    let mut causes = vec![
        (
            ServeError::Unknown(TreeDigest::from_bytes([0; 32])),
            "the tree 0000000000000000000000000000000000000000000000000000000000000000 has no L2 \
             list here"
                .to_owned(),
        ),
        (
            ServeError::Refused(refused()),
            format!("the cache cannot hold the tree: {}", refused()),
        ),
        (
            ServeError::Open("pack 0: gone".to_owned()),
            "the tree could not be opened: pack 0: gone".to_owned(),
        ),
        (
            ServeError::Handed,
            "the trees are handed over to the instance that took over this one".to_owned(),
        ),
    ];
    #[cfg(target_os = "linux")]
    causes.extend([
        (
            ServeError::Image("tree image: map".to_owned()),
            "the image of the tree: tree image: map".to_owned(),
        ),
        (
            ServeError::Server("no epoch".to_owned()),
            "the mount protocol server: no epoch".to_owned(),
        ),
    ]);
    causes
}

/// Asserts that a session that could not be opened for a cause that may pass leaves the
/// preparation `Unmade` with the cause's words, and a `Mount` `Unmade` with them: the source stays
/// held and is tried again, never served by a path with no session.
#[test]
fn a_cause_that_may_pass_is_unmade_and_tried_again() {
    for (why, words) in passing() {
        assert_eq!(unopened(&why), Stage::Unmade(words.clone()));
        assert_eq!(mounted_unopened(&why), Mounted::Unmade(words));
    }
}

/// Asserts that a list that is not an image of its tree fails the preparation, whose sidecar is
/// read again, and is answered `read_failed` to a `Mount`, which prepares the source again.
#[cfg(target_os = "linux")]
#[test]
fn a_list_that_is_not_an_image_is_read_failed_and_prepared_again() {
    let why = ServeError::List("tree image: bad header".to_owned());
    let words = "the list of the tree is not its image: tree image: bad header";
    assert_eq!(unopened(&why), Stage::Failed(words.to_owned()));
    assert_eq!(
        mounted_unopened(&why),
        Mounted::Again(
            crate::server::local_cache::Unavailable::ReadFailed,
            words.to_owned()
        )
    );
}

/// Asserts that a `Mount` of a source whose list this process never read (another process placed
/// it) is ready at once: it opens no session and finds no failure, so its files are read through
/// none.
#[tokio::test]
async fn a_source_this_process_did_not_place_is_mounted_with_no_session() {
    let served = Served::in_process("provider-serving-foreign", 1 << 30, 1 << 40);
    let id = SourceId {
        agent: "agent".to_owned(),
        run: "js.1".to_owned(),
        index: 0,
        attempt: 0,
    };
    let digest = TreeDigest::from_bytes([1; 32]);
    assert!(!served.trees.holds(&id.path()));
    assert_eq!(mounted(&served.trees, &id, &digest).await, Mounted::Ready);
}
