//! The start's turn: its file, its wait and its end.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use crate::server::lock::try_take;

use super::super::testing::scratch;
use super::{Turn, end, turn_file};

/// What the second taker's thread reports to the test.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// It found the turn held and is about to wait.
    Waiting,
    /// It has the turn.
    Taken,
}

/// Whether the file of the turn for `socket` is locked by someone else.
fn held(socket: &Path) -> bool {
    try_take(&turn_file(socket)).unwrap().is_none()
}

/// Asserts that the turn's file is the control socket's path with `.start` after it, so that
/// every start over one socket names one file.
#[test]
fn the_file_of_a_turn_is_the_control_socket_and_dot_start() {
    let socket = Path::new("/var/lib/tierstore/handoff.sock");
    assert_eq!(
        turn_file(socket),
        Path::new("/var/lib/tierstore/handoff.sock.start")
    );
}

/// Asserts that a first taker holds the turn (the file is locked, mode 0600) until it ends it,
/// and that the second taker, which finds it held, says so through the wait hook and does not
/// have the turn while the first holds it, and has it once the first ends it.
#[test]
fn a_second_taker_waits_while_the_first_holds_the_turn_and_goes_on_when_it_ends() {
    let (_dir, socket) = scratch();
    let first = Turn::take(&socket).unwrap();
    assert!(held(&socket));
    let mode = std::fs::metadata(turn_file(&socket))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    let (tx, rx) = mpsc::channel();
    let taken = Arc::new(AtomicBool::new(false));
    let second = {
        let (socket, taken, tx) = (socket.clone(), Arc::clone(&taken), tx.clone());
        std::thread::spawn(move || {
            let announce = tx.clone();
            let turn = Turn::take_then(&socket, move || announce.send(Step::Waiting).unwrap());
            let turn = turn.unwrap();
            taken.store(true, Ordering::SeqCst);
            tx.send(Step::Taken).unwrap();
            turn
        })
    };
    assert_eq!(rx.recv().unwrap(), Step::Waiting);
    assert!(
        !taken.load(Ordering::SeqCst),
        "the second taker has the turn while the first holds it"
    );
    drop(first);
    assert_eq!(rx.recv().unwrap(), Step::Taken);
    let turn = second.join().unwrap();
    assert!(held(&socket), "the second taker holds the turn now");
    drop(turn);
    assert!(!held(&socket), "dropping the turn ends it");
}

/// Asserts that a taker of a free turn does not wait: the wait hook is not called.
#[test]
fn a_taker_of_a_free_turn_does_not_wait() {
    let (_dir, socket) = scratch();
    let waited = AtomicBool::new(false);
    let turn = Turn::take_then(&socket, || waited.store(true, Ordering::SeqCst)).unwrap();
    assert!(!waited.load(Ordering::SeqCst));
    assert!(held(&socket));
    drop(turn);
}

/// Asserts that ending a turn frees the file for the next start while the guard is still alive,
/// that a second end is a no-op, and that the guard's later drop changes nothing.
#[test]
fn ending_a_turn_frees_the_file_and_ending_it_again_does_nothing() {
    let (_dir, socket) = scratch();
    let turn = Turn::take(&socket).unwrap();
    end(&socket);
    assert!(!held(&socket));
    end(&socket);
    let next = try_take(&turn_file(&socket)).unwrap().unwrap();
    drop(turn);
    assert!(
        try_take(&turn_file(&socket)).unwrap().is_none(),
        "a drop of an ended turn leaves the next holder's lock alone"
    );
    drop(next);
}

/// Asserts that ending a turn that was never taken is a no-op that makes no file, and that it
/// does not end the turn held for another control socket.
#[test]
fn ending_an_untaken_turn_is_a_no_op() {
    let (dir, socket) = scratch();
    end(&socket);
    assert!(!turn_file(&socket).exists());

    let other = dir.path().join("other.sock");
    let turn = Turn::take(&other).unwrap();
    end(&socket);
    assert!(held(&other));
    drop(turn);
}

/// Asserts that a turn whose file cannot be made is an error that names the file and what the
/// system said, with the whole message.
#[test]
fn a_turn_whose_file_cannot_be_made_is_an_error_naming_it() {
    let (dir, _socket) = scratch();
    let socket = dir.path().join("no-such-directory").join("control.sock");
    let refused = Turn::take(&socket).unwrap_err();
    assert_eq!(
        refused.to_string(),
        format!(
            "hand-off: the start lock {}.start: No such file or directory (os error 2)",
            socket.display()
        )
    );
}
