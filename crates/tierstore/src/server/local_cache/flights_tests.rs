//! One table of running fills: a name has one fill whoever asks, a read that finds one joins it
//! and takes no permit, the place of a keep is no fill to wait for, and the fill's end is read by
//! the S3 front in its own way. The upstream is held at a gate, so each request is made while the
//! fill is in the middle.

use futures::poll;

use super::fill::{Ended, Filled, Stop, s3_answer};
use super::testing::{Rig, digest, pattern, until};
use crate::{Backend as _, Error, Op};

/// The permits of the S3 front's pool free now.
fn free(rig: &Rig) -> usize {
    rig.cache.inner.permits.available_permits()
}

/// Asserts that a read of the S3 front that arrives while the fill of the same object runs joins
/// it: it takes no permit (the one permit the fill holds is the only one taken), the upstream is
/// read once, both reads are given the bytes once the fill ends, the permit is back, and the join
/// is counted.
#[tokio::test]
async fn a_read_during_a_fill_of_the_same_object_joins_it() {
    let rig = Rig::new("tflights-s3-joins");
    let body = pattern(2000);
    let sha = digest(&body);
    let key = format!("cas/l/{sha}");
    rig.put(&key, &body).await;
    let all = free(&rig);
    let gate = rig.tamper.hold();
    let (cache, name) = (rig.cache.clone(), key.clone());
    let first = tokio::spawn(async move { cache.get(&name, None).await });
    until("the fill is at the upstream", || rig.calls(Op::Get) == 1).await;
    assert_eq!(free(&rig), all - 1);

    let mut second = Box::pin(rig.get(&key));
    assert!(poll!(second.as_mut()).is_pending());
    assert_eq!(free(&rig), all - 1);

    gate.add_permits(64);
    assert_eq!(second.await.unwrap(), body);
    assert_eq!(first.await.unwrap().unwrap(), body);
    assert_eq!(rig.calls_on(Op::Get, &key), 1);
    assert_eq!(rig.cache.held(), (2000, 1));
    assert_eq!(free(&rig), all);
    assert_eq!(rig.cache.counters().joins(), 1);
}

/// Asserts that a read of the S3 front that finds the place of a keep (a put through the cache) in
/// the table of the fills is answered from the upstream at once: the keep is no fill to wait for,
/// the read starts none, and the cache keeps nothing from it.
#[tokio::test]
async fn a_read_that_finds_a_keep_is_answered_from_the_upstream_and_starts_no_fill() {
    let rig = Rig::new("tflights-place");
    let body = pattern(300);
    let sha = digest(&body);
    let key = format!("cas/l/{sha}");
    rig.put(&key, &body).await;
    let hex = super::layout::name_of(&key).hex;
    let (place, gate) = super::fill::Pending::keeping();
    drop(super::locked(&rig.cache.inner.flights).insert(hex.clone(), place.clone()));
    assert_eq!(place.clone().await, Ok(Filled::Skipped));

    assert_eq!(rig.get(&key).await.unwrap(), body);
    assert_eq!(rig.calls_on(Op::Get, &key), 1);
    assert_eq!(rig.cache.held(), (0, 0));
    assert_eq!(rig.cache.counters().joins(), 0);

    drop(super::locked(&rig.cache.inner.flights).remove(&hex));
    drop(gate);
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
