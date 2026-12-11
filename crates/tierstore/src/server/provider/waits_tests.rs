//! The pieces of the lines of a `Mount` that waits or is refused: the limit of one line for each
//! condition every 30 s, the numbers of the tree lists, and the words of each line.

use std::time::Duration;

use super::*;

/// Asserts that the first line of a condition is due with nothing counted, that the same
/// condition within 30 s is not and is counted, each time, that another condition is due
/// meanwhile, that the condition is due again 30 s after its last line with the count not said,
/// and that a clock behind the last line is not due.
#[test]
fn a_condition_is_said_once_every_30_s_with_the_count_not_said_since() {
    let lines = Lines::default();
    let admit = Condition::NotReady(Doing::Admit);
    assert_eq!(lines.due(admit, 1_000), Some(0));
    assert_eq!(lines.due(admit, 1_000), None);
    assert_eq!(lines.due(admit, 1_000 + LOG_EVERY_MS - 1), None);
    assert_eq!(lines.due(Condition::Held(Doing::Admit), 2_000), Some(0));
    assert_eq!(
        lines.due(Condition::Unavailable("tree_gone"), 2_000),
        Some(0)
    );
    assert_eq!(
        lines.due(Condition::Unavailable("read_failed"), 2_000),
        Some(0)
    );
    assert_eq!(lines.due(admit, 1_000 + LOG_EVERY_MS), Some(2));
    assert_eq!(lines.due(admit, 1_000 + 2 * LOG_EVERY_MS), Some(0));
    assert_eq!(lines.due(admit, 0), None);
    assert_eq!(lines.due(admit, 1_000 + 3 * LOG_EVERY_MS), Some(1));
}

/// A preparation that does `doing` since `since_ms`.
fn doing(doing: Doing, since_ms: u64) -> Progress {
    let progress = Progress::default();
    progress.set(doing, since_ms);
    progress
}

/// A preparation that waits for the admission of `bytes` since `since_ms`, at `place`.
fn queued(place: u64, bytes: u64, since_ms: u64) -> Progress {
    let progress = Progress::default();
    progress.queue(Queued { place, bytes }, since_ms);
    progress
}

/// Asserts the numbers of a node with no preparation: what is held of the tree lists' budget, and
/// none waiting.
#[test]
fn a_node_with_no_preparation_says_none_waits_for_admission() {
    assert_eq!(
        Queue::new(0, 1 << 30).says(5_000),
        "tree lists: 0 of 1073741824 bytes held; 0 waiting for admission"
    );
}

/// Asserts the numbers of a node whose preparations do each thing: the bytes of the tree lists held
/// of the budget, the admitted by what they do, in the order of a preparation's steps, each with its
/// count and the age of its oldest in whole seconds, then those waiting for admission with the age
/// of the oldest of them, then the others, which hold nothing of their list, by what they do.
#[test]
fn the_numbers_say_what_the_admitted_do_and_how_many_wait() {
    let mut queue = Queue::new(700, 1_000);
    for progress in [
        doing(Doing::Open, 95_000),
        queued(3, 500, 40_000),
        doing(Doing::Read, 20_000),
        doing(Doing::Read, 10_500),
        queued(5, 500, 70_000),
        doing(Doing::Make, 99_000),
        queued(9, 500, 120_000),
        doing(Doing::Size, 98_000),
    ] {
        queue.add(&progress);
    }
    assert_eq!(
        queue.says(100_000),
        "tree lists: 700 of 1000 bytes held, 2 reading a list (the oldest for 89 s), 1 making a \
         tree (the oldest for 1 s); 3 waiting for admission (the oldest for 60 s); 1 asking for a \
         list (the oldest for 2 s); 1 opening a session (the oldest for 5 s)"
    );
}

/// Asserts that a preparation's progress is what it was last set to, from a start that asks for
/// its list's size at 0, and that its place in the queue is kept only while it waits there.
#[test]
fn a_preparation_says_what_it_was_last_set_to() {
    let progress = Progress::default();
    assert_eq!(
        (progress.get(), progress.queued()),
        ((Doing::Size, 0), None)
    );
    let place = Queued {
        place: 4,
        bytes: 64,
    };
    progress.queue(place, 3_000);
    assert_eq!(progress.get(), (Doing::Admit, 3_000));
    assert_eq!(progress.queued(), Some(place));
    progress.set(Doing::Make, 7_000);
    assert_eq!(
        (progress.get(), progress.queued()),
        ((Doing::Make, 7_000), None)
    );
}

/// Asserts the whole line of a `Mount` held and answered "not ready" while its preparation does
/// each thing, with the numbers, and the count of lines not said when there is one.
#[test]
fn the_line_of_a_mount_that_waits_says_what_its_preparation_does() {
    let mut queue = Queue::new(64, 64);
    queue.add(&doing(Doing::Read, 0));
    let numbers = "tree lists: 64 of 64 bytes held, 1 reading a list (the oldest for 9 s); 0 waiting \
                   for admission";
    let cases = [
        (
            Doing::Size,
            "asks the store for its tree's list, holding none of it",
        ),
        (Doing::Read, "reads the tree's list from the store"),
        (Doing::Make, "checks and places the tree"),
        (
            Doing::Open,
            "waits for the read path to open the tree's session (its root written, its bytes \
             reserved, its packs opened)",
        ),
    ];
    for (what, says) in cases {
        let held = waiting("p/0", Waited::Held, &doing(what, 4_000), &queue, (9_000, 0));
        assert_eq!(
            held,
            format!(
                "tierstore: mount provider: a Mount of p/0 waits past 5 s: its preparation \
                 {says}, for 5 s; {numbers}"
            )
        );
    }
    let wait = Waited::NotReady(Duration::from_secs(25));
    let open = doing(Doing::Open, 4_000);
    let answered = waiting("p/0", wait, &open, &queue, (9_000, 3));
    assert_eq!(
        answered,
        format!(
            "tierstore: mount provider: a Mount of p/0 is answered not ready after 25 s: its \
             preparation {}, for 5 s; {numbers}; 3 more since the last line",
            Doing::Open.says()
        )
    );
}

/// Asserts the line of a `Mount` whose preparation waits for admission: the bytes it waits for and
/// its place in the queue counted from the head among those that wait now (the places of those
/// gone before it not counted), with the numbers.
#[test]
fn the_line_of_a_mount_that_waits_for_admission_says_its_place() {
    let mut queue = Queue::new(100, 100);
    let (ahead, ours, behind) = (
        queued(7, 60, 1_000),
        queued(9, 80, 2_000),
        queued(12, 5, 3_000),
    );
    for progress in [&behind, &ours, &ahead] {
        queue.add(progress);
    }
    assert_eq!(
        waiting("p/0", Waited::Held, &ours, &queue, (9_000, 0)),
        "tierstore: mount provider: a Mount of p/0 waits past 5 s: its preparation waits for the \
         admission of its tree's list of 80 bytes, 2 of 3 in the queue, for 7 s; tree lists: 100 \
         of 100 bytes held; 3 waiting for admission (the oldest for 8 s)"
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
