//! The bound of the fake sleeper of the verbs' tests ([`Steps`]): a mount its test never ends
//! fails the test once the path was looked at, or the service asked again, more than
//! [`WAITS_MOST`] times, rather than waiting at once forever; a test that waits up to the bound
//! is not failed by it.

use super::*;

/// Asserts that the sleeper takes [`WAITS_MOST`] looks at the path and as many waits before the
/// service is asked again, each kind counted on its own, without failing.
#[tokio::test]
async fn the_sleeper_takes_its_most_waits_of_each_kind() {
    let steps = Steps::default();
    for _ in 0..WAITS_MOST {
        steps.sleep(WATCH).await;
        steps.sleep(AGAIN).await;
    }
    assert_eq!((steps.looks(), steps.agains()), (WAITS_MOST, WAITS_MOST));
}

/// Asserts that the wait before the service is asked again past [`WAITS_MOST`] fails the test,
/// saying why.
#[tokio::test]
#[should_panic(expected = "the service was asked again more than 10000 times")]
async fn the_sleeper_fails_a_test_that_asks_the_service_again_past_its_most() {
    let steps = Steps::default();
    for _ in 0..=WAITS_MOST {
        steps.sleep(AGAIN).await;
    }
}

/// Asserts that a mount whose test never ends it (its stop is never told, and nothing refuses it)
/// fails the test at the look past [`WAITS_MOST`], saying why, instead of looking at the path
/// forever. Catches the hang of a test whose mount was not refused as it expected.
#[tokio::test]
#[should_panic(expected = "the path was looked at more than 10000 times")]
async fn a_mount_its_test_never_ends_fails_at_the_sleepers_most_looks() {
    let served = Served::start("mount-unended").await;
    let (at, id) = (served.at(), served.id());
    let (fake, steps) = (Fake::default(), Steps::default());
    let node = served.node(Duration::from_secs(3600));
    mounting(&node, id, &at, &fake, &steps, Arc::default()).await;
}
