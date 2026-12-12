//! The set of pins and its place in the index: whose pins count once, what takes them away, and
//! what of them a take of the lock carries into the index it read again. No disk, no cache.

use super::index::Index;
use super::pin_set::{MOST_PIN_EDGES, Owner, PinSet, Pinned};
use super::pins::carry;

fn owner(mount: &str, tree: &str) -> Owner {
    Owner {
        mount: mount.to_owned(),
        tree: tree.to_owned(),
    }
}

/// Asserts that a blob that two trees pin is charged once, stays pinned while either pins it,
/// and that a pin of a blob the cache does not hold is `Absent`, not recorded.
#[test]
fn a_blob_two_trees_pin_is_charged_once_and_is_pinned_while_either_pins_it() {
    let mut pins = PinSet::default();
    let (a, b) = (owner("m", "a"), owner("m", "b"));
    assert_eq!(pins.pin(&a, "x", Some(100), 1000), Pinned::Yes);
    assert_eq!(pins.pin(&b, "x", Some(100), 1000), Pinned::Yes);
    assert_eq!(pins.pin(&b, "x", Some(100), 1000), Pinned::Yes);
    assert_eq!(pins.bytes(), 100);
    assert_eq!(pins.pin(&a, "y", None, 1000), Pinned::Absent);
    assert!(!pins.is_pinned("y"));

    assert_eq!(pins.unpin(&a), 1);
    assert!(pins.is_pinned("x"));
    assert_eq!(pins.bytes(), 100);
    assert_eq!(pins.unpin(&a), 0);
    assert_eq!(pins.unpin(&b), 1);
    assert!(!pins.is_pinned("x"));
    assert_eq!(pins.bytes(), 0);
}

/// Asserts the limit: a pin that would pass it is refused whole, one that fits exactly is taken,
/// and a blob that is pinned already costs nothing when another tree pins it past the limit.
#[test]
fn a_pin_past_the_limit_is_refused_and_one_that_fits_exactly_is_taken() {
    let mut pins = PinSet::default();
    let (a, b) = (owner("m", "a"), owner("m", "b"));
    assert_eq!(pins.pin(&a, "x", Some(60), 100), Pinned::Yes);
    assert_eq!(pins.pin(&a, "y", Some(41), 100), Pinned::Refused);
    assert_eq!(pins.pin(&a, "y", Some(40), 100), Pinned::Yes);
    assert_eq!(pins.bytes(), 100);
    assert_eq!(pins.pin(&b, "x", Some(60), 100), Pinned::Yes);
    assert_eq!(pins.pin(&b, "z", Some(1), 100), Pinned::Refused);
    assert_eq!(pins.pin(&b, "z", Some(u64::MAX), u64::MAX), Pinned::Refused);
    assert_eq!(pins.bytes(), 100);
}

/// Asserts that `retain_live` takes away the pins of every tree of another mount and of every
/// tree of the mount not in the list, and no other.
#[test]
fn retain_live_drops_other_mounts_and_trees_not_listed() {
    let mut pins = PinSet::default();
    for (mount, tree, blob) in [
        ("m", "a", "1"),
        ("m", "b", "2"),
        ("m", "c", "3"),
        ("old", "a", "4"),
    ] {
        assert_eq!(
            pins.pin(&owner(mount, tree), blob, Some(10), 1000),
            Pinned::Yes
        );
    }
    let live = vec!["a".to_owned(), "c".to_owned()];
    assert_eq!(pins.retain_live("m", &live), 2);
    assert!(pins.is_pinned("1") && pins.is_pinned("3"));
    assert!(!pins.is_pinned("2") && !pins.is_pinned("4"));
    assert_eq!(pins.bytes(), 20);
    assert_eq!(pins.retain_live("m", &live), 0);
}

/// Asserts that forgetting an object takes its pins from every tree, drops a tree left with none,
/// and does nothing for one that is not pinned.
#[test]
fn forgetting_an_object_takes_its_pins_from_every_tree() {
    let mut pins = PinSet::default();
    let (a, b) = (owner("m", "a"), owner("m", "b"));
    for (who, blob) in [(&a, "x"), (&b, "x"), (&b, "y")] {
        assert_eq!(pins.pin(who, blob, Some(5), 1000), Pinned::Yes);
    }
    pins.forget("z");
    pins.forget("x");
    assert_eq!(pins.bytes(), 5);
    assert_eq!(pins.edges(), 1);
    assert!(!pins.is_pinned("x"));
    assert_eq!(pins.owners_of("y"), vec![b.clone()]);
    // The owner whose only blob went has no pins left.
    assert_eq!(pins.unpin(&a), 0);
    assert_eq!(pins.unpin(&b), 1);
}

/// Asserts what a take of the lock carries into the index it read again (`pins::carry`): the pins
/// of the objects the new index holds, at their size there (a blob written over meanwhile), and not
/// those of an object gone meanwhile, whose owners lose it and whose bytes and edges go; an owner
/// left with no blob is gone too. The bound of the edges and the refusals counted carry with the
/// set.
/// Catches a take that drops the pins it held, or keeps a pin of an object it no longer has.
#[test]
fn a_take_carries_the_pins_of_the_objects_it_still_has_at_their_size() {
    let mut current = Index::default();
    current.pins = PinSet::with_max_edges(3);
    for (hex, size) in [("kept", 10), ("grown", 20), ("gone", 30)] {
        current.insert(hex, (size, "t".to_owned(), 0), None);
    }
    let (a, b) = (owner("m", "a"), owner("m", "b"));
    for (who, hex) in [(&a, "kept"), (&a, "grown"), (&b, "gone")] {
        let size = current.held_size(hex);
        assert_eq!(current.pins.pin(who, hex, size, 1000), Pinned::Yes);
    }
    assert_eq!(
        current.pins.pin(&b, "kept", Some(10), 1000),
        Pinned::Refused
    );
    assert_eq!(current.pins.bytes(), 60);

    let mut read = Index::default();
    read.insert("kept", (10, "t".to_owned(), 0), None);
    read.insert("grown", (25, "u".to_owned(), 0), None);
    read.insert("new", (5, "t".to_owned(), 0), None);
    carry(&mut current, read);
    assert_eq!(current.len(), 3);
    assert_eq!(current.pins.bytes(), 35);
    assert_eq!(current.pins.edges(), 2);
    assert!(current.pins.is_pinned("kept") && current.pins.is_pinned("grown"));
    assert!(!current.pins.is_pinned("gone") && !current.pins.is_pinned("new"));
    assert_eq!(current.pins.unpin(&b), 0);
    assert_eq!(current.pins.max_edges(), 3);
    assert_eq!(current.pins.edges_refused(), 1);
    assert_eq!(current.pins.unpin(&a), 2);
    assert_eq!(current.pins.bytes(), 0);
}

/// Asserts that a set none of whose blobs is held any more is emptied, and one whose blobs are all
/// held keeps them, and that `keep_held` says how many it dropped.
#[test]
fn keep_held_drops_every_blob_that_is_not_held_and_says_how_many() {
    let mut pins = PinSet::default();
    let a = owner("m", "a");
    for hex in ["x", "y"] {
        assert_eq!(pins.pin(&a, hex, Some(4), 100), Pinned::Yes);
    }
    assert_eq!(pins.keep_held(|_| Some(4)), 0);
    assert_eq!(pins.bytes(), 8);
    assert_eq!(pins.keep_held(|_| None), 2);
    assert_eq!((pins.bytes(), pins.edges()), (0, 0));
    assert_eq!(pins.unpin(&a), 0);
    assert_eq!(PinSet::default().keep_held(|_| None), 0);
}

/// Asserts that an object written over (the index inserts one of the name again) keeps its pins
/// and the pinned bytes follow its new size, and that removing it takes the pins away.
#[test]
fn an_object_written_over_keeps_its_pins_and_a_removed_one_loses_them() {
    let mut index = Index::default();
    index.insert("x", (100, "t".to_owned(), 0), None);
    let size = index.get("x").map(|entry| entry.size);
    assert_eq!(
        index.pins.pin(&owner("m", "a"), "x", size, 1000),
        Pinned::Yes
    );
    assert_eq!(index.pins.bytes(), 100);
    index.insert("x", (250, "u".to_owned(), 0), None);
    assert!(index.pins.is_pinned("x"));
    assert_eq!(index.pins.bytes(), 250);
    index.insert("y", (7, "t".to_owned(), 0), None);
    assert_eq!(index.pins.bytes(), 250);
    assert!(index.remove("x").is_some());
    assert!(!index.pins.is_pinned("x"));
    assert_eq!(index.pins.bytes(), 0);
    assert!(index.remove("x").is_none());
}

/// Asserts that the edges (the pairs of an owner and a blob it pins) follow every change and are
/// never refused: two owners pin the same two blobs (4 edges), a third owner pins a blob already
/// pinned and a new one (6 edges, both pinned), an owner that pins again what it pins costs nothing,
/// and unpinning an owner and forgetting a blob take their edges away. It
/// would catch a count that drifts, or a pin refused for the number of edges.
#[test]
fn the_edges_follow_every_way_they_change_and_never_refuse_a_pin() {
    let mut pins = PinSet::default();
    let (a, b, c) = (owner("m", "a"), owner("m", "b"), owner("m", "c"));
    for blob in ["w", "x"] {
        assert_eq!(pins.pin(&a, blob, Some(1), 1000), Pinned::Yes);
        assert_eq!(pins.pin(&b, blob, Some(1), 1000), Pinned::Yes);
    }
    assert_eq!(pins.edges(), 4);
    assert_eq!(pins.pin(&c, "w", Some(1), 1000), Pinned::Yes);
    assert_eq!(pins.pin(&c, "y", Some(1), 1000), Pinned::Yes);
    assert!(pins.is_pinned("y"));
    assert_eq!(pins.edges(), 6);
    assert_eq!(pins.pin(&a, "w", Some(1), 1000), Pinned::Yes);
    assert_eq!(pins.edges(), 6);
    assert_eq!(pins.bytes(), 3);

    assert_eq!(pins.unpin(&c), 2);
    assert_eq!(pins.edges(), 4);
    pins.forget("w");
    assert_eq!(pins.edges(), 2);
    assert_eq!(pins.unpin(&a), 1);
    assert_eq!(pins.edges(), 1);
    assert_eq!(pins.unpin(&b), 1);
    assert_eq!(pins.edges(), 0);
    assert_eq!(pins.pin(&c, "y", Some(1), 1000), Pinned::Yes);
    assert_eq!(pins.edges(), 1);
}

/// Asserts the bound of the edges, which is 3 here: three edges are taken, whether of new blobs or
/// of a blob another owner pins; a fourth new edge is refused as a pin past the byte limit is,
/// whether its blob is new or pinned already, counted, and records nothing (no bytes, no blob, no
/// edge); an edge held already is accepted again at the bound and counts no refusal; when an owner
/// unpins, the room it held is taken again by a new edge.
#[test]
fn a_new_edge_past_the_bound_is_refused_like_a_pin_past_the_byte_limit_and_is_counted() {
    let mut pins = PinSet::with_max_edges(3);
    let (a, b, c) = (owner("m", "a"), owner("m", "b"), owner("m", "c"));
    assert_eq!(pins.pin(&a, "x", Some(100), 1000), Pinned::Yes);
    assert_eq!(pins.pin(&a, "y", Some(50), 1000), Pinned::Yes);
    assert_eq!(pins.pin(&b, "x", Some(100), 1000), Pinned::Yes);
    assert_eq!((pins.edges(), pins.edges_refused()), (3, 0));

    assert_eq!(pins.pin(&c, "z", Some(1), 1000), Pinned::Refused);
    assert_eq!(pins.pin(&c, "x", Some(100), 1000), Pinned::Refused);
    assert_eq!((pins.edges(), pins.edges_refused()), (3, 2));
    assert_eq!(pins.bytes(), 150);
    assert!(!pins.is_pinned("z"));
    assert_eq!(pins.owners_of("x"), [a.clone(), b.clone()]);

    assert_eq!(pins.pin(&a, "x", Some(100), 1000), Pinned::Yes);
    assert_eq!(pins.pin(&b, "x", Some(100), 1000), Pinned::Yes);
    assert_eq!((pins.edges(), pins.edges_refused()), (3, 2));

    assert_eq!(pins.unpin(&b), 1);
    assert_eq!(pins.edges(), 2);
    assert_eq!(pins.pin(&c, "z", Some(1), 1000), Pinned::Yes);
    assert_eq!((pins.edges(), pins.edges_refused()), (3, 2));
    assert_eq!(pins.pin(&c, "w", Some(1), 1000), Pinned::Refused);
    pins.forget("z");
    assert_eq!(pins.edges(), 2);
    assert_eq!(pins.pin(&c, "w", Some(1), 1000), Pinned::Yes);
    assert_eq!(pins.max_edges(), 3);
}

/// Asserts that the set a cache starts with holds [`MOST_PIN_EDGES`] edges at most, and that a
/// blob the cache does not hold is `Absent` at the bound, not refused.
#[test]
fn the_default_set_holds_the_most_edges_and_an_absent_blob_is_absent_at_the_bound() {
    assert_eq!(PinSet::default().max_edges(), MOST_PIN_EDGES);
    assert_eq!(MOST_PIN_EDGES, 4_194_304);
    let mut pins = PinSet::with_max_edges(0);
    assert_eq!(pins.pin(&owner("m", "a"), "x", None, 1000), Pinned::Absent);
    assert_eq!(pins.edges_refused(), 0);
}
