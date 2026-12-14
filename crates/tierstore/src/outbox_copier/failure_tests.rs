//! The reasons an attempt to copy a record failed, and the words that name them.

use super::{Failure, Kept};
use crate::Error;

/// Asserts the label of each reason, in the order of `Failure as usize`: the words of the metric's
/// `reason` label, each once.
#[test]
fn the_reasons_are_named_in_their_order() {
    let labels: Vec<&str> = Failure::ALL.iter().map(|why| why.label()).collect();
    let expected = [
        "unavailable",
        "slow_down",
        "upstream_conflict",
        "full",
        "not_found",
        "refused",
        "read_back",
        "exists",
    ];
    assert_eq!(labels, expected);
    for (at, why) in Failure::ALL.iter().enumerate() {
        assert_eq!(*why as usize, at);
    }
}

/// Asserts the reason of an attempt that is tried again: the answers that have a reason of their
/// own, and every other failure (of a `HEAD` or a read of an existing key) as unavailable.
#[test]
fn a_retried_attempt_is_counted_by_its_answer() {
    let named = |text: &str| text.to_owned();
    let cases = [
        (Error::Unavailable(named("a")), Failure::Unavailable),
        (Error::SlowDown(named("a")), Failure::SlowDown),
        (Error::Conflict(named("a")), Failure::UpstreamConflict),
        (Error::Full(named("a")), Failure::Full),
        (Error::NotFound(named("a")), Failure::NotFound),
        (Error::Other(named("a")), Failure::Unavailable),
    ];
    for (error, why) in cases {
        assert_eq!(Failure::of_retry(&error), why, "{error}");
    }
}

/// Asserts the reason of an attempt that kept its record: a conflict is `exists`, a refusal
/// `refused`, a body that does not read back `read_back`, and a record the node lists as fenced
/// `refused` too.
#[test]
fn a_kept_attempt_is_counted_by_why_it_is_kept() {
    let error = || Error::Denied("a".to_owned());
    assert_eq!(Failure::of_kept(&Kept::Conflict), Failure::Exists);
    assert_eq!(Failure::of_kept(&Kept::Refused(error())), Failure::Refused);
    assert_eq!(
        Failure::of_kept(&Kept::ReadBack(error())),
        Failure::ReadBack
    );
    let fenced = Kept::Fenced {
        generation: 3,
        higher: 4,
    };
    assert_eq!(Failure::of_kept(&fenced), Failure::Refused);
}
