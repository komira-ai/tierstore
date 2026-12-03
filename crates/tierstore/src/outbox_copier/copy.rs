//! One attempt of one record's copy (not written yet: the tests come first).

use super::{Bodies, Kept, Passed, Record};
use crate::{Backend, Error};

/// How an attempt ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Attempt {
    /// The record no longer needs copying.
    Passed(Passed),
    /// It failed for a reason that can pass: the record is tried again.
    Retry(Error),
    /// It is kept for the operator.
    Kept(Kept),
}

pub(super) async fn attempt(
    _upstream: &dyn Backend,
    _bodies: &dyn Bodies,
    _record: &Record,
) -> Attempt {
    todo!("one attempt of a copy")
}
