//! The judge against calls and windows made by hand: what passes, and the exact words of each
//! fault it finds.

use std::time::Duration;

use super::*;
use crate::provider::Refusal;

const BOUND: Duration = Duration::from_secs(5);

/// The rules of a load whose upstream served the stalled tree again at 30 s, with the node's
/// parked-read bound of the rig's `fs.fetch_timeout` of 20 s.
fn rules() -> Rules {
    Rules {
        bound: BOUND,
        served: Some(secs(30)),
        parked_bound: parked_read_bound(secs(20)),
    }
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn call(op: Op, start: Duration, done: Option<(Duration, Answer)>) -> Call {
    Call {
        lane: 3,
        op,
        what: "t/0".to_owned(),
        start,
        done,
    }
}

fn answered(op: Op, start: Duration, took: Duration, answer: Answer) -> Call {
    call(op, start, Some((start + took, answer)))
}

fn refused(code: Code) -> Answer {
    Answer::Refused(Refusal {
        code,
        message: "no".to_owned(),
    })
}

/// A hand-over from 10 s to 20 s with its ack at 12 s and its bye at 18 s.
fn handover() -> Window {
    let marks = [
        Mark {
            at: secs(12),
            unit: 'b',
            marker: Marker::Ack,
        },
        Mark {
            at: secs(18),
            unit: 'a',
            marker: Marker::Bye,
        },
    ];
    Window::new(
        "hand-over 1".to_owned(),
        Switch::HandOver,
        secs(10),
        secs(20),
    )
    .marked(&marks)
}

fn force() -> Window {
    Window::new("force".to_owned(), Switch::Force, secs(30), secs(32))
}

/// A load answered in time across a hand-over, a lookup of a missing path answered ENOENT and a
/// stalled read answered with its bytes within the bound of the upstream serving again, passes,
/// with a note of the window and of the load.
#[test]
fn a_load_answered_in_time_passes_with_its_notes() {
    let calls = [
        answered(Op::Root, secs(1), ms(2), Answer::Done),
        answered(Op::Read, secs(13), ms(4_000), Answer::Done),
        answered(Op::Missing, secs(14), ms(3), Answer::Errno(ENOENT)),
        answered(Op::Cold, secs(15), secs(19), Answer::Done),
        answered(Op::Prepare, secs(16), ms(5), Answer::Done),
        answered(Op::Mount, secs(16), ms(5), refused(Code::Unavailable)),
    ];
    let verdict = judge(&calls, &[handover()], &rules());
    assert_eq!(verdict.failures, Vec::<String>::new());
    assert_eq!(
        verdict.notes,
        vec![
            "hand-over 1: ack to bye 6s, 3 call(s) made in it, the longest answered in 19s, 0 not answered".to_owned(),
            "6 call(s) of the load (1 stat of the root, 1 read, 1 lookup of a missing path, 1 read of the stalled tree, 1 Prepare, 1 Mount); 0 answered with an error a switch allows; the longest on the mount answered in 19s".to_owned(),
        ]
    );
}

/// A call answered past the bound fails, even when it succeeded (a read of the stalled tree, past
/// the bound of the upstream serving again); the faults of one op and kind are counted together
/// and the first is described, with the switch it was made in.
#[test]
fn a_late_answer_fails_however_it_was_answered() {
    let calls = [
        answered(Op::Lookup, secs(13), ms(5_001), Answer::Done),
        answered(Op::Lookup, secs(14), secs(9), Answer::Done),
        answered(Op::Lookup, secs(15), BOUND, Answer::Done),
        answered(Op::Cold, secs(16), ms(19_001), Answer::Done),
    ];
    let verdict = judge(&calls, &[handover()], &rules());
    assert_eq!(
        verdict.failures,
        vec![
            "2 lookup call(s) were answered past the bound of 5s; the first: lane 3, t/0, made at 13s during hand-over 1: success after 5.001s".to_owned(),
            "1 read of the stalled tree call(s) were answered past the bound of 5s after the upstream served; the first: lane 3, t/0, made at 16s during hand-over 1: success after 19.001s".to_owned(),
        ]
    );
}

/// Asserts how a read of the stalled tree is judged against the node's parked-read bound (620 s
/// with the rig's `fs.fetch_timeout` of 20 s) once the upstream served again at 40 s: EIO after
/// 25.3 s, while its bytes were still to come, fails (a hand-over that ends a parked read at
/// `fs.fetch_timeout`); its bytes are on time up to the bound after the upstream served, or after
/// its own arrival if later, and late past it. With an upstream that never served, EIO is allowed
/// from the parked-read bound on and not 1 ms before it, and an answer past that bound and the
/// bound is late; EIO at the parked-read bound is allowed too while the upstream served only
/// later. Catches a judge that lets a read fail before the node's own bound, or that counts the
/// bound of a stalled read from its arrival.
#[test]
fn a_stalled_read_is_held_to_the_parked_read_bound_and_to_the_bound_after_the_upstream_served() {
    let served_at = |served| Rules { served, ..rules() };
    let calls = [
        answered(Op::Cold, secs(15), ms(25_300), Answer::Errno(EIO)),
        answered(Op::Cold, secs(15), ms(29_999), Answer::Done),
        answered(Op::Cold, secs(50), BOUND, Answer::Done),
        answered(Op::Cold, secs(50), ms(5_001), Answer::Done),
    ];
    let verdict = judge(&calls, &[], &served_at(Some(secs(40))));
    assert_eq!(
        verdict.failures,
        vec![
            "1 read of the stalled tree call(s) failed with Input/output error (os error 5); the first: lane 3, t/0, made at 15s: Input/output error (os error 5) after 25.3s".to_owned(),
            "1 read of the stalled tree call(s) were answered past the bound of 5s after the upstream served; the first: lane 3, t/0, made at 50s: success after 5.001s".to_owned(),
        ]
    );

    let calls = [
        answered(Op::Cold, secs(0), secs(620), Answer::Errno(EIO)),
        answered(Op::Cold, secs(1), ms(619_999), Answer::Errno(EIO)),
        answered(Op::Cold, secs(2), ms(625_001), Answer::Done),
        answered(Op::Cold, secs(3), secs(625), Answer::Done),
    ];
    let verdict = judge(&calls, &[], &served_at(None));
    assert_eq!(
        verdict.failures,
        vec![
            "1 read of the stalled tree call(s) failed with Input/output error (os error 5); the first: lane 3, t/0, made at 1s: Input/output error (os error 5) after 619.999s".to_owned(),
            "1 read of the stalled tree call(s) were answered past the parked-read bound of 620s and the bound; the first: lane 3, t/0, made at 2s: success after 625.001s".to_owned(),
        ]
    );
    assert!(verdict.notes[0].contains("; 1 answered with an error a switch allows;"));

    let late = [answered(Op::Cold, secs(0), secs(620), Answer::Errno(EIO))];
    let verdict = judge(&late, &[], &served_at(Some(secs(700))));
    assert_eq!(verdict.failures, Vec::<String>::new());
}

/// A call never answered fails; a call with a wrong answer, an error no switch allows, a found
/// missing path and a refusal on the mount each fail with words of their own.
#[test]
fn unanswered_wrong_and_failed_calls_fail() {
    let calls = [
        call(Op::Held, secs(13), None),
        answered(
            Op::Held,
            secs(1),
            ms(1),
            Answer::Wrong("other bytes".to_owned()),
        ),
        answered(Op::Root, secs(2), ms(1), Answer::Errno(107)),
        answered(Op::Cold, secs(2), ms(1), Answer::Errno(ENOENT)),
        answered(Op::Missing, secs(3), ms(1), Answer::Done),
        answered(Op::Missing, secs(3), ms(1), Answer::Errno(EIO)),
        answered(Op::Placed, secs(4), ms(1), refused(Code::Unavailable)),
    ];
    let verdict = judge(&calls, &[], &rules());
    assert_eq!(
        verdict.failures,
        vec![
            "1 stat of the root call(s) failed with Transport endpoint is not connected (os error 107); the first: lane 3, t/0, made at 2s: Transport endpoint is not connected (os error 107) after 1ms".to_owned(),
            "1 lookup of a placed path call(s) were refused (Unavailable); the first: lane 3, t/0, made at 4s: Unavailable: no after 1ms".to_owned(),
            "1 lookup of a missing path call(s) failed with Input/output error (os error 5); the first: lane 3, t/0, made at 3s: Input/output error (os error 5) after 1ms".to_owned(),
            "1 lookup of a missing path call(s) found a path the tree does not have; the first: lane 3, t/0, made at 3s: success after 1ms".to_owned(),
            "1 read of a held handle call(s) were answered with what the tree does not have; the first: lane 3, t/0, made at 1s: other bytes after 1ms".to_owned(),
            "1 read of a held handle call(s) were not answered; the first: lane 3, t/0, made at 13s: no answer".to_owned(),
            "1 read of the stalled tree call(s) failed with No such file or directory (os error 2); the first: lane 3, t/0, made at 2s: No such file or directory (os error 2) after 1ms".to_owned(),
        ]
    );
}

/// A force allows an error on a call it overlaps, and on a read of a held handle made after it
/// began; not on another call made after it, nor on any call made before it that ended before it.
#[test]
fn a_force_allows_errors_on_what_it_cuts_only() {
    let calls = [
        answered(Op::Read, secs(29), ms(1_500), Answer::Errno(107)),
        answered(Op::Held, secs(40), ms(1), Answer::Errno(EIO)),
        answered(Op::Read, secs(40), ms(1), Answer::Errno(107)),
        answered(Op::Read, secs(20), ms(1), Answer::Errno(107)),
    ];
    let verdict = judge(&calls, &[force()], &rules());
    assert_eq!(
        verdict.failures,
        vec![
            "2 read call(s) failed with Transport endpoint is not connected (os error 107); the first: lane 3, t/0, made at 40s: Transport endpoint is not connected (os error 107) after 1ms".to_owned(),
        ]
    );
    assert_eq!(
        verdict.notes,
        vec![
            "force: 1 call(s) on the mount overlapped it, over 2s".to_owned(),
            "4 call(s) of the load (3 read, 1 read of a held handle); 2 answered with an error a switch allows; the longest on the mount answered in 1.5s".to_owned(),
        ]
    );
}

/// No answer of the provider's socket is allowed only in a switch that stops the instance that
/// serves it (a restart, a kill), never in a hand-over or outside a switch; a refusal that fails
/// the job's start never is.
#[test]
fn the_provider_may_go_unanswered_only_where_its_instance_stops() {
    let restart = Window::new("restart".to_owned(), Switch::Restart, secs(40), secs(42));
    let ack = Mark {
        at: secs(52),
        unit: 'b',
        marker: Marker::Ack,
    };
    let mut killed = Window::new(
        "hand-over 2".to_owned(),
        Switch::HandOver,
        secs(50),
        secs(60),
    )
    .marked(&[ack]);
    killed.killed = true;
    let calls = [
        answered(Op::Mount, secs(41), ms(1), refused(Code::NoAnswer)),
        answered(Op::Mount, secs(55), ms(1), refused(Code::NoAnswer)),
        answered(Op::Prepare, secs(13), ms(1), refused(Code::NoAnswer)),
        answered(Op::Prepare, secs(1), ms(1), refused(Code::NoAnswer)),
        answered(
            Op::Prepare,
            secs(2),
            ms(1),
            refused(Code::FailedPrecondition),
        ),
        answered(Op::Mount, secs(41), ms(1), refused(Code::InvalidArgument)),
        answered(Op::Mount, secs(3), ms(1), refused(Code::Other(13))),
        call(Op::Prepare, secs(41), None),
    ];
    let verdict = judge(&calls, &[handover(), restart, killed], &rules());
    assert_eq!(
        verdict.failures,
        vec![
            "2 Prepare call(s) had no answer of the provider's socket; the first: lane 3, t/0, made at 13s during hand-over 1: NoAnswer: no after 1ms".to_owned(),
            "1 Prepare call(s) were not answered; the first: lane 3, t/0, made at 41s during restart: no answer".to_owned(),
            "1 Prepare call(s) were refused as a failed start (FailedPrecondition); the first: lane 3, t/0, made at 2s: FailedPrecondition: no after 1ms".to_owned(),
            "1 Mount call(s) were refused as a failed start (InvalidArgument); the first: lane 3, t/0, made at 41s during restart: InvalidArgument: no after 1ms".to_owned(),
            "hand-over 1: no call of the load was made in the 6s from ack to bye, so the load did not reach the window".to_owned(),
            "hand-over 2: no call of the load was made in the 8s from ack to the end, so the load did not reach the window".to_owned(),
        ]
    );
}

/// A hand-over whose marks are not in the logs within it fails, as one that cannot be judged; a
/// killed one needs no bye. A killed window with a call in its span notes it to the end, and
/// counts the calls not answered.
#[test]
fn a_hand_over_without_its_marks_cannot_be_judged() {
    let late = Mark {
        at: secs(21),
        unit: 'b',
        marker: Marker::Ack,
    };
    let bare = Window::new(
        "hand-over 1".to_owned(),
        Switch::HandOver,
        secs(10),
        secs(20),
    )
    .marked(&[late]);
    assert_eq!((bare.ack, bare.bye), (None, None));
    let mut killed = bare.clone();
    killed.label = "hand-over 2".to_owned();
    killed.killed = true;
    let verdict = judge(&[], &[bare, killed], &rules());
    assert_eq!(
        verdict.failures,
        vec![
            "hand-over 1: the new instance's log has no ack within it, so its window cannot be judged".to_owned(),
            "hand-over 1: the old instance's log has no bye within it, so its window cannot be judged".to_owned(),
            "hand-over 2: the new instance's log has no ack within it, so its window cannot be judged".to_owned(),
        ]
    );
    assert_eq!(
        verdict.notes,
        vec!["0 call(s) of the load (); 0 answered with an error a switch allows; the longest on the mount answered in 0ns".to_owned()]
    );

    let mut cut = handover();
    cut.killed = true;
    cut.bye = None;
    let calls = [
        call(Op::Cold, secs(13), None),
        answered(Op::Root, secs(19), ms(2), Answer::Done),
    ];
    let verdict = judge(&calls, &[cut], &rules());
    assert_eq!(
        verdict.notes[0],
        "hand-over 1: ack to the end 8s, 2 call(s) made in it, the longest answered in 2ms, 1 not answered"
    );
}
