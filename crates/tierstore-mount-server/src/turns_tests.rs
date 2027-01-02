//! The order of the turns of the pack opens ([`Turns`]): the limit at once, one call of each
//! holder in turn.

use std::num::NonZeroUsize;

use super::Turns;

/// Turns of calls named by strings, keyed by the letter of their holder, `limit` at once.
fn turns(limit: usize) -> Turns<char, &'static str> {
    Turns::new(NonZeroUsize::new(limit).unwrap())
}

/// The calls each `done` starts, until no call runs or waits, one `done` for each call started:
/// the order the calls ran in, after those already running.
fn drain(turns: &mut Turns<char, &'static str>, running: usize) -> Vec<&'static str> {
    let mut ran = Vec::new();
    let mut running = running;
    while running > 0 {
        let started = turns.done();
        running += started.len();
        running -= 1;
        ran.extend(started);
    }
    ran
}

/// Asserts that calls start at once while fewer than the limit run, the next waits, and each end
/// starts one that waits. Catches a limit not held, and a call left waiting with room free.
#[test]
fn calls_start_at_once_up_to_the_limit_and_the_rest_wait() {
    let mut turns = turns(2);
    assert_eq!(turns.push('a', "a1"), ["a1"]);
    assert_eq!(turns.push('a', "a2"), ["a2"]);
    assert!(turns.push('a', "a3").is_empty(), "the limit runs already");
    assert_eq!(turns.waiting(), 1);
    assert_eq!(turns.done(), ["a3"]);
    assert_eq!(turns.waiting(), 0);
    assert!(turns.done().is_empty());
    assert!(turns.done().is_empty());
}

/// Asserts that with one call at once, holders of one call each wait behind one more call of the
/// holder that asked first, not behind its whole queue. Catches calls taken in the order they came
/// (b1 and c1 after a5).
#[test]
fn a_holder_with_one_pack_waits_behind_one_open_of_each_other_holder_not_their_whole_list() {
    // One call at once: holder a's first runs, then a asks for four more, then b and c for one
    // each. Each of b and c runs after one more call of a, not after all of a's.
    let mut turns = turns(1);
    assert_eq!(turns.push('a', "a1"), ["a1"]);
    for call in ["a2", "a3", "a4", "a5"] {
        assert!(turns.push('a', call).is_empty());
    }
    assert!(turns.push('b', "b1").is_empty());
    assert!(turns.push('c', "c1").is_empty());
    assert_eq!(turns.waiting(), 6);
    assert_eq!(
        drain(&mut turns, 1),
        ["a2", "b1", "c1", "a3", "a4", "a5"],
        "one call of each holder in turn"
    );
    assert_eq!(turns.waiting(), 0);
}

/// Asserts that with two at once, the holders take the turns that come free one call each, in the
/// order they asked. Catches a holder of many calls that takes every slot as it frees.
#[test]
fn with_room_for_several_the_holders_share_the_limit_in_turn() {
    // Two at once, holder a's list of six asked first, b's two and c's one after.
    let mut turns = turns(2);
    let mut first = Vec::new();
    for call in ["a1", "a2", "a3", "a4", "a5", "a6"] {
        first.extend(turns.push('a', call));
    }
    assert_eq!(first, ["a1", "a2"]);
    assert!(turns.push('b', "b1").is_empty());
    assert!(turns.push('b', "b2").is_empty());
    assert!(turns.push('c', "c1").is_empty());
    assert_eq!(
        drain(&mut turns, 2),
        ["a3", "b1", "c1", "a4", "b2", "a5", "a6"]
    );
}

/// Asserts that a holder none of whose calls wait joins at the back when it asks again, behind a
/// holder that asked before it. Catches a holder kept at its old place in the order.
#[test]
fn a_holder_whose_calls_all_ran_joins_at_the_back_when_it_asks_again() {
    let mut turns = turns(1);
    assert_eq!(turns.push('a', "a1"), ["a1"]);
    assert!(turns.push('b', "b1").is_empty());
    assert_eq!(turns.done(), ["b1"]);
    // a has nothing waiting: its next call waits behind c's, which came first.
    assert!(turns.push('c', "c1").is_empty());
    assert!(turns.push('a', "a2").is_empty());
    assert_eq!(drain(&mut turns, 1), ["c1", "a2"]);
}

/// Asserts that an end with nothing running starts nothing and takes no room from the limit.
#[test]
fn an_end_with_nothing_running_starts_nothing() {
    let mut turns = turns(1);
    assert!(turns.done().is_empty());
    // The end that was not of a running call took no room: the limit still holds one.
    assert_eq!(turns.push('a', "a1"), ["a1"]);
    assert!(turns.push('a', "a2").is_empty());
}
