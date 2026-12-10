//! The pieces of the lines of a `Mount` that waits or is refused: the limit of one line for each
//! condition every 30 s, the numbers of the table of turns, and the words of each line.

use std::time::Duration;

use super::*;

/// Asserts that the first line of a condition is due with nothing counted, that the same
/// condition within 30 s is not and is counted, each time, that another condition is due
/// meanwhile, that the condition is due again 30 s after its last line with the count not said,
/// and that a clock behind the last line is not due.
#[test]
fn a_condition_is_said_once_every_30_s_with_the_count_not_said_since() {
    let lines = Lines::default();
    let turn = Condition::NotReady(Doing::Turn);
    assert_eq!(lines.due(turn, 1_000), Some(0));
    assert_eq!(lines.due(turn, 1_000), None);
    assert_eq!(lines.due(turn, 1_000 + LOG_EVERY_MS - 1), None);
    assert_eq!(lines.due(Condition::Held(Doing::Turn), 2_000), Some(0));
    assert_eq!(
        lines.due(Condition::Unavailable("tree_gone"), 2_000),
        Some(0)
    );
    assert_eq!(
        lines.due(Condition::Unavailable("read_failed"), 2_000),
        Some(0)
    );
    assert_eq!(lines.due(turn, 1_000 + LOG_EVERY_MS), Some(2));
    assert_eq!(lines.due(turn, 1_000 + 2 * LOG_EVERY_MS), Some(0));
    assert_eq!(lines.due(turn, 0), None);
    assert_eq!(lines.due(turn, 1_000 + 3 * LOG_EVERY_MS), Some(1));
}

/// Asserts the numbers of a node with no preparation: no turn held and none waiting.
#[test]
fn a_node_with_no_preparation_says_no_turn_is_held() {
    assert_eq!(Queue::new(8).says(5_000), "turns: 0 of 8 held; 0 waiting");
}

/// Asserts the numbers of a node whose preparations do each thing: the turns held by what they do,
/// in the order of a preparation's steps, each with its count and the age of its oldest in whole
/// seconds, then those waiting with the age of the oldest of them.
#[test]
fn the_numbers_say_what_the_turns_are_held_by_and_how_many_wait() {
    let mut queue = Queue::new(8);
    for progress in [
        (Doing::Open, 95_000),
        (Doing::Turn, 40_000),
        (Doing::Read, 20_000),
        (Doing::Read, 10_500),
        (Doing::Turn, 70_000),
        (Doing::Make, 99_000),
        (Doing::Turn, 120_000),
    ] {
        queue.add(progress);
    }
    assert_eq!(
        queue.says(100_000),
        "turns: 4 of 8 held, 2 reading a list (the oldest for 89 s), 1 making a tree (the oldest \
         for 1 s), 1 opening a session (the oldest for 5 s); 3 waiting (the oldest for 60 s)"
    );
}

/// Asserts that a preparation's progress is what it was last set to, from a start that waits for a
/// turn at 0.
#[test]
fn a_preparation_says_what_it_was_last_set_to() {
    let progress = Progress::default();
    assert_eq!(progress.get(), (Doing::Turn, 0));
    progress.set(Doing::Make, 7_000);
    assert_eq!(progress.get(), (Doing::Make, 7_000));
}

/// Asserts the whole line of a `Mount` held and answered "not ready" while its preparation does
/// each thing, with the numbers, and the count of lines not said when there is one.
#[test]
fn the_line_of_a_mount_that_waits_says_what_its_preparation_does() {
    let mut queue = Queue::new(1);
    queue.add((Doing::Read, 0));
    let numbers = "turns: 1 of 1 held, 1 reading a list (the oldest for 9 s); 0 waiting";
    let cases = [
        (Doing::Turn, "waits for a turn to read and make its tree"),
        (Doing::Read, "reads the tree's list from the store"),
        (Doing::Make, "checks and places the tree"),
        (
            Doing::Open,
            "opens the tree's session (its root written, its bytes reserved, its packs opened)",
        ),
    ];
    for (doing, says) in cases {
        let held = waiting("p/0", Waited::Held, (doing, 4_000), &queue, (9_000, 0));
        assert_eq!(
            held,
            format!(
                "tierstore: mount provider: a Mount of p/0 waits past 5 s: its preparation \
                 {says}, for 5 s; {numbers}"
            )
        );
    }
    let wait = Waited::NotReady(Duration::from_secs(25));
    let answered = waiting("p/0", wait, (Doing::Open, 4_000), &queue, (9_000, 3));
    assert_eq!(
        answered,
        format!(
            "tierstore: mount provider: a Mount of p/0 is answered not ready after 25 s: its \
             preparation {}, for 5 s; {numbers}; 3 more since the last line",
            Doing::Open.says()
        )
    );
}

/// Asserts the whole lines of a refused `Mount` and of a call answered `UNAVAILABLE`, with and
/// without a count of lines not said.
#[test]
fn the_lines_of_a_refusal_say_its_reason() {
    assert_eq!(
        refused("p/0", "the source was released", 0),
        "tierstore: mount provider: a Mount of p/0 is refused: the source was released"
    );
    assert_eq!(
        unavailable("store_failed", "the cache cannot hold the tree: 1 bytes", 2),
        "tierstore: mount provider: a call is answered UNAVAILABLE (store_failed): the cache \
         cannot hold the tree: 1 bytes; 2 more since the last line"
    );
}
