//! A node's cache that does not answer: the opens that wait on the read of a tree are parked on the
//! fetches' threads (`fetches.rs`), never on the readers of the mount, so the mount still answers
//! the opens of files of a tree in memory and the requests of the namespace, however many opens
//! wait.

use super::*;
use crate::server::treefs::fills::Report;

/// A request as a reader hands it to the frontend: how the frontend took it, with the reply not
/// waited for.
fn hand(wire: &Wire, opcode: u32, nodeid: u64, body: &[u8], device: &Arc<Recorder>) -> Handled {
    let unique = wire.next.get() + 1;
    wire.next.set(unique);
    let bytes = request(opcode, unique, nodeid, body);
    let req = Request::parse(&bytes).unwrap();
    let device: Arc<dyn ReplyDevice> = device.clone();
    wire.fs.handle(req, wire.tokens.register(unique, device))
}

/// Asserts that with the read of the tree held unanswered at the upstream and more opens waiting
/// on it than the fetches have threads (and than the mount has readers), each of those opens is
/// parked at once and none is answered; that meanwhile the requests of the namespace are each
/// answered at once, on the reader that asked them; and that the waiting opens are answered once
/// the tree is read.
#[test]
fn opens_that_wait_on_the_read_of_a_tree_never_hold_a_reader_and_the_namespace_is_still_served() {
    let wire = Wire::new("nodefs-stall");
    wire.rig.core.detach_tree(1);
    assert_eq!(wire.rig.core.trees_in_memory(), 0);
    wire.rig.upstream.gate_manifests();
    let waiting = FETCHERS.get() + 4;
    let stalled = Arc::new(Recorder::default());
    for _ in 0..waiting {
        // An empty file of the tree, which is not in memory: its open waits for the tree.
        let handled = hand(&wire, op::OPEN, ino::of(1, EMPTY), &open_in(0), &stalled);
        assert_eq!(handled, Handled::Parked);
    }
    // Every thread of the fetches waits on the one read of the tree, which the others join; the
    // opens after them wait in the queue.
    wire.rig.upstream.wait_for_manifest_fills(1);
    assert_eq!(wire.fs.parked(), waiting);
    // Meanwhile, on the reader that asks: the attributes of the mount's root and the lookup of
    // `trees` in it.
    let answered = Arc::new(Recorder::default());
    let handled = hand(&wire, op::GETATTR, ino::ROOT, &[0; 16], &answered);
    assert_eq!(handled, Handled::Done);
    let handled = hand(&wire, op::LOOKUP, ino::ROOT, &cstr(b"trees"), &answered);
    assert_eq!(handled, Handled::Done);
    let replies = std::mem::take(&mut *answered.0.lock().unwrap());
    let errors: Vec<i32> = replies.iter().map(|reply| reply.error).collect();
    assert_eq!(errors, [0, 0]);
    // None of the waiting opens was answered.
    assert!(stalled.0.lock().unwrap().is_empty());
    // The tree is read: every waiting open is answered, a handle each.
    wire.rig.upstream.permit_manifests(1_000);
    until(|| wire.fs.parked() == 0);
    let replies = std::mem::take(&mut *stalled.0.lock().unwrap());
    assert_eq!(replies.len(), waiting);
    assert!(replies.iter().all(|reply| reply.error == 0), "{replies:?}");
}

/// Asserts that an open of a file of a tree in memory is answered at once on the reader with no
/// request of the cache, and one of a file of a tree that is not in memory is parked. A report to
/// the cache between the two counts as the report of the attach of [`Wire::new`] does: it is not a
/// request of the open, and the cache fills nothing for it.
#[test]
fn an_open_of_a_file_of_a_tree_in_memory_is_answered_at_once_and_asks_the_cache_nothing() {
    let wire = Wire::new("nodefs-now");
    let empty = ino::of(1, EMPTY);
    let first = open_out(&wire.ask(op::OPEN, empty, &open_in(0))).fh;
    let before = wire.rig.upstream.asked("fill");
    let device = Arc::new(Recorder::default());
    let handled = hand(&wire, op::OPEN, empty, &open_in(0), &device);
    assert_eq!(handled, Handled::Done);
    let reply = device.0.lock().unwrap().remove(0);
    assert_eq!(reply.error, 0);
    assert_ne!(open_out(&reply).fh, first);
    wire.rig.asks().report(Report::Started("late".to_owned()));
    assert_eq!(wire.rig.upstream.asked("fill"), before);
    wire.rig.core.detach_tree(1);
    let handled = hand(&wire, op::OPEN, empty, &open_in(0), &device);
    assert_eq!(handled, Handled::Parked);
    until(|| wire.fs.parked() == 0);
    assert_eq!(device.0.lock().unwrap().remove(0).error, 0);
}
