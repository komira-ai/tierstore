//! The settle of a hand-over and the errors left to the successor (`core/handing.rs`): the end of
//! the settle on the core's clock, the waits cut to it, and the count of the errors left.

use std::time::Duration;

use bytes::Bytes;

use crate::TreeDigest;
use crate::server::local_cache::trees::ImageRequest;
use crate::server::local_cache::trees::testing::{fs_at, open_image};
use crate::server::treefs::testing::{Rig, image_named, sample};

/// `fs.fetch_timeout` of the rig, in milliseconds of the core's clock.
fn wait(rig: &Rig) -> u64 {
    u64::try_from(rig.core.fills.answer_timeout().as_millis()).unwrap()
}

/// Asserts that with no settle a wait keeps its own end, whenever it began.
#[test]
fn without_a_settle_a_wait_keeps_its_end() {
    let rig = Rig::new("tfs-handing-none", sample());
    let now = rig.core.now();
    assert_eq!(rig.core.anchored(now, now + 7), now + 7);
    assert_eq!(rig.core.anchored(now, u64::MAX), u64::MAX);
}

/// Asserts the settle's end: `fs.fetch_timeout` from its first start, kept by a second start
/// later; a wait that began before that end is cut to it (one that ends sooner is not), and one
/// that began after it keeps its own; once the errors are written again the settle is over, and
/// the next begins from then.
#[test]
fn a_settle_cuts_the_waits_begun_before_its_end() {
    let rig = Rig::new("tfs-handing-end", sample());
    let wait = wait(&rig);
    let start = rig.core.now();
    let end = rig.core.settle_begins();
    assert_eq!(end, start + wait);
    rig.clock.advance(Duration::from_millis(5));
    assert_eq!(
        rig.core.settle_begins(),
        end,
        "a second start keeps the first"
    );

    let begun = rig.core.now();
    assert_eq!(rig.core.anchored(begun, begun + wait), end);
    assert_eq!(rig.core.anchored(begun, begun + 1), begun + 1);
    assert_eq!(
        rig.core.anchored(end, end + 3),
        end,
        "the end itself is cut"
    );
    assert_eq!(rig.core.anchored(end + 1, end + 9), end + 9);

    rig.core.leave_errors(false);
    assert_eq!(rig.core.anchored(begun, begun + wait), begun + wait);
    let again = rig.core.now();
    assert_eq!(rig.core.settle_begins(), again + wait);
}

/// Asserts that a settle cuts the end of an open begun before its end, the end every try of the
/// open is answered by (`Core::open_until`), and leaves an open with no settle its own end.
#[test]
fn a_settle_cuts_the_end_of_an_open() {
    let rig = Rig::new("tfs-handing-cut", sample());
    let wait = wait(&rig);
    let begun = rig.core.now();
    assert_eq!(rig.core.open_until(begun).end_ms, begun + wait);
    rig.clock.advance(Duration::from_millis(5));
    let end = rig.core.settle_begins();
    assert_eq!(end, begun + 5 + wait);
    rig.clock.advance(Duration::from_millis(5));
    let open = rig.core.now();
    assert_eq!(rig.core.open_until(open).end_ms, end);
    assert_eq!(rig.core.open_until(begun).end_ms, begun + wait);
}

/// Asserts that errors are written until they are left, each left one counted, and written
/// again, the count kept, once they are no longer left; that leaving them keeps the settle, whose
/// end still cuts the waits; and that the count starts again at the next hand-over's leave.
#[test]
fn errors_left_to_the_successor_are_counted() {
    let rig = Rig::new("tfs-handing-left", sample());
    assert!(!rig.core.leaves());
    assert_eq!(rig.core.left(), 0);
    let end = rig.core.settle_begins();
    rig.core.leave_errors(true);
    assert!(rig.core.leaves());
    assert!(rig.core.leaves());
    assert_eq!(rig.core.left(), 2);
    let now = rig.core.now();
    assert_eq!(rig.core.anchored(now, u64::MAX), end);
    rig.core.leave_errors(false);
    assert!(!rig.core.leaves());
    assert_eq!(rig.core.left(), 2);
    rig.core.leave_errors(true);
    assert_eq!(rig.core.left(), 0);
}

/// Asserts that the end of holds a hand-over's settle cuts short is owed to the next announcement
/// once the process serves on, and only then: the end of the tree a run's detach during the settle
/// frees is cut short; a request during the settle sends nothing (a hold of the mount on a placement that
/// nothing attaches stays, for the successor's announcement to end); once errors are written
/// again, the next request sends the announcement, which ends that hold. A settle that cut
/// nothing owes nothing: the same hold made again then stays.
#[test]
fn the_holds_a_settle_cuts_short_are_ended_by_the_announcement_owed_after_it() {
    let rig = Rig::new("tfs-handing-owed", sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let mount = rig.core.settings().mount_id.clone();
    let bytes = Bytes::from(image_named("d0"));
    let id = {
        let handle = rig.work.handle();
        let _entered = handle.enter();
        let request = ImageRequest {
            digest: TreeDigest::of(&bytes),
            image: open_image(bytes),
            at: vec![fs_at("a")],
            ttl: None,
            ready: false,
            staged: None,
        };
        rig.trees.create_image(request).unwrap().placement
    };
    let holds = || {
        rig.trees
            .placement(&id)
            .map_or(0, |placement| placement.attachments)
    };
    let _ = rig.core.attach(&root, "run-1").unwrap();
    rig.trees.attach(&id, &mount).unwrap();
    assert_eq!(holds(), 1);

    let _ = rig.core.settle_begins();
    assert!(rig.core.detach("run-1").is_some());
    assert_eq!(rig.core.settled(), Ok(()));
    assert_eq!(holds(), 1, "an announcement sent during the settle");
    rig.core.leave_errors(false);
    assert_eq!(rig.core.settled(), Ok(()));
    assert_eq!(holds(), 0, "the announcement owed after the settle");

    rig.trees.attach(&id, &mount).unwrap();
    let _ = rig.core.settle_begins();
    rig.core.leave_errors(false);
    assert_eq!(rig.core.settled(), Ok(()));
    assert_eq!(
        holds(),
        1,
        "an announcement owed by a settle that cut nothing"
    );
}
