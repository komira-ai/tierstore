//! The table of running fills: a reader that finds the place of a keep is answered from the
//! upstream, and the fill's end is read by the S3 front in its own way.

use super::fill::{Ended, Filled, Stop, s3_answer};
use super::testing::{Rig, digest, pattern};
use crate::{Error, Op};

/// The permits of the fill socket's pool and of the S3 front's, free now.
fn free(rig: &Rig) -> (usize, usize) {
    let inner = &rig.cache.inner;
    (
        inner.source_permits.available_permits(),
        inner.permits.available_permits(),
    )
}

/// Asserts that an S3 reader that finds the place of a keep (a put through the cache) in the table
/// is answered from the upstream at once: it does not wait for the keep to leave the table, it
/// takes no permit, and the object is not filled while the keep holds the place.
#[tokio::test]
async fn a_reader_that_finds_a_keep_is_answered_from_the_upstream_at_once() {
    let rig = Rig::new("tflights-place");
    let body = pattern(300);
    let sha = digest(&body);
    let key = format!("cas/l/{sha}");
    rig.put(&key, &body).await;
    let hex = super::layout::name_of(&key).hex;
    let (place, gate) = super::fill::Pending::keeping();
    drop(super::locked(&rig.cache.inner.flights).insert(hex.clone(), place.clone()));
    assert_eq!(place.clone().await, Ok(Filled::Skipped));
    let all = free(&rig);

    assert_eq!(rig.get(&key).await.unwrap(), body);
    assert_eq!(rig.calls_on(Op::Get, &key), 1);
    assert_eq!(rig.cache.held(), (0, 0));
    assert_eq!(free(&rig), all);

    drop(super::locked(&rig.cache.inner.flights).remove(&hex));
    drop(gate);
    assert_eq!(rig.get(&key).await.unwrap(), body);
    assert_eq!(rig.cache.held(), (300, 1));
}

/// Asserts what an S3 reader is told by each way a fill can end: the exact answer of
/// [`s3_answer`] for every [`Stop`] (the readers of a fill that did not keep the object go to the
/// upstream; bytes known to be wrong and a fill that did not finish are errors).
#[test]
fn the_s3_front_reads_each_end_of_a_fill_its_own_way() {
    let gone = Error::NotFound("k".to_owned());
    let answer = |ended: Ended| s3_answer(ended);
    assert_eq!(answer(Ok(Filled::Kept)), Ok(Filled::Kept));
    assert_eq!(answer(Err(Stop::Upstream(gone.clone()))), Err(gone));
    for stop in [Stop::Short, Stop::Local, Stop::Invalidated, Stop::Lost] {
        assert_eq!(answer(Err(stop)), Ok(Filled::Skipped));
    }
    assert_eq!(answer(Err(Stop::Changed)), Ok(Filled::Changed));
    let text = |text: &str| Err(Error::Unavailable(text.to_owned()));
    assert_eq!(
        answer(Err(Stop::Mismatch)),
        text("the upstream's bytes do not hash to the name of the object")
    );
    assert_eq!(
        answer(Err(Stop::Aborted)),
        text("the fill of the object did not finish")
    );
}
