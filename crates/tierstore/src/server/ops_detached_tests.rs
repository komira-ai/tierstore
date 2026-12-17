//! A backend call run detached, through `detached::detached`, and the slots that bound the calls
//! that run so.

use hyper::StatusCode;
use tokio::sync::oneshot;

use super::detached::{DetachedSlots, MAX_DETACHED, detached};
use super::testing::{BUCKET, Rig};
use crate::{Backend as _, Error};

fn goes_wrong() -> Result<(), Error> {
    panic!("the call went wrong");
}

/// A slot of a set of one, which the set has not another of.
fn only_slot(slots: &DetachedSlots) -> tokio::sync::OwnedSemaphorePermit {
    slots.take().expect("the slot is free")
}

/// Asserts that a call run detached gives back what the call returned, a value or its own error,
/// and that a call whose task panics comes back as a backend error that says the call did not
/// finish, rather than the panic carrying on into the request.
#[tokio::test]
async fn a_detached_call_gives_its_result_and_a_panic_is_a_backend_error() {
    let slots = DetachedSlots::with_limit(1);
    let ok = detached(only_slot(&slots), async { Ok::<u8, Error>(7) }).await;
    assert_eq!(ok, Ok(7));
    let refused = Error::NotFound("k".to_owned());
    let failing = refused.clone();
    let err = detached(only_slot(&slots), async move { Err::<u8, Error>(failing) }).await;
    assert_eq!(err, Err(refused));
    let Err(Error::Other(text)) = detached(only_slot(&slots), async { goes_wrong() }).await else {
        panic!("a panicking call is a backend error");
    };
    assert!(
        text.starts_with("a call to the backend did not finish: task "),
        "{text}"
    );
    assert!(text.contains("panicked"), "{text}");
    assert_eq!(slots.in_flight(), 0, "a panicked task gives its slot back");
}

/// Asserts the slots of a set: a slot over the limit is not given, whether or not a resource
/// manager is told of it yet, the count of slots taken never passes the limit, a slot dropped is
/// free again, and a manager given later counts the refusals from then on, not those before it.
#[test]
fn the_slots_are_at_most_the_limit_and_a_refusal_is_counted() {
    let slots = DetachedSlots::with_limit(2);
    let first = slots.take().expect("a free slot");
    let second = slots.take().expect("a free slot");
    assert_eq!(slots.in_flight(), 2);
    assert!(slots.take().is_none());
    assert_eq!(slots.in_flight(), 2);
    let manager = tierstore_limits::Manager::unlimited();
    slots.report_to(&manager);
    let refusals = || {
        manager
            .row(tierstore_limits::Resource::DetachedSlots)
            .refusals
    };
    assert_eq!(refusals(), 0);
    assert!(slots.take().is_none());
    assert!(slots.take().is_none());
    assert_eq!((slots.in_flight(), refusals()), (2, 2));
    drop(first);
    assert_eq!(slots.in_flight(), 1);
    let third = slots.take().expect("the slot dropped is free");
    assert_eq!((slots.in_flight(), refusals()), (2, 2));
    drop((second, third));
    assert_eq!(slots.in_flight(), 0);
}

/// Asserts that the task of a detached call holds its slot until the call ends, though the request
/// that made it was dropped: the slot is taken while the call waits, still taken after the
/// request's future is dropped, and free once the call has ended.
#[tokio::test]
async fn a_detached_task_holds_its_slot_until_its_call_ends_though_its_request_is_gone() {
    let slots = DetachedSlots::with_limit(1);
    let (release, gate) = oneshot::channel::<()>();
    let (begun, started) = oneshot::channel::<()>();
    let request = detached(only_slot(&slots), async move {
        let _ = begun.send(());
        let _ = gate.await;
        Ok::<(), Error>(())
    });
    let request = tokio::spawn(request);
    started.await.expect("the call began");
    assert_eq!(slots.in_flight(), 1);
    request.abort();
    assert!(request.await.is_err(), "the request was dropped");
    assert_eq!(slots.in_flight(), 1, "the call runs on without its request");
    assert!(slots.take().is_none());
    release.send(()).expect("the call waits");
    while slots.in_flight() != 0 {
        tokio::task::yield_now().await;
    }
    assert!(slots.take().is_some());
}

/// Takes every slot of the server's detached calls, so that the next request finds none.
fn take_every_slot(rig: &Rig) -> Vec<tokio::sync::OwnedSemaphorePermit> {
    (0..MAX_DETACHED)
        .map(|_| rig.server.detached.take().expect("a free slot"))
        .collect()
}

/// Asserts that a DeleteObject and a CompleteMultipartUpload that find every slot taken are
/// answered 503 `SlowDown` with `Retry-After`, call neither tier, and are counted; that the slots
/// taken stay at the limit; that the object is still there; and that once a slot is free the delete
/// is answered 204 and gives the slot back. The slots held and the refusals are read from the
/// process's resource manager.
#[tokio::test]
async fn a_delete_and_a_completion_over_the_detached_slots_are_refused_before_a_call() {
    let manager = tierstore_limits::Manager::unlimited();
    let limits = manager.clone();
    let rig = Rig::with(1 << 20, move |config| config.limits = Some(limits)).await;
    let row = || manager.row(tierstore_limits::Resource::DetachedSlots);
    assert_eq!(rig.put("obj", b"abcd").await.status, StatusCode::OK);
    let mut slots = take_every_slot(&rig);
    assert_eq!((row().held, row().refusals), (MAX_DETACHED as u64, 0));

    let calls = rig.hot.call_log().len() + rig.cold.call_log().len();
    let uri = format!("/{BUCKET}/obj");
    let over = rig.send("DELETE", &uri, &[], b"").await;
    assert_eq!(over.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(over.code(), "SlowDown");
    assert_eq!(over.header("retry-after"), "1");
    let part = "<Part><PartNumber>1</PartNumber><ETag>\"a\"</ETag></Part>";
    let body = format!("<CompleteMultipartUpload>{part}</CompleteMultipartUpload>");
    let completing = format!("{uri}?uploadId=u");
    let over = rig.send("POST", &completing, &[], body.as_bytes()).await;
    assert_eq!(over.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(over.code(), "SlowDown");
    assert_eq!(over.header("retry-after"), "1");
    assert_eq!(rig.hot.call_log().len() + rig.cold.call_log().len(), calls);
    assert_eq!((row().held, row().refusals), (MAX_DETACHED as u64, 2));
    assert_eq!(rig.get("obj", None).await.body, "abcd");

    slots.pop();
    let deleted = rig.send("DELETE", &uri, &[], b"").await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    assert!(rig.hot_mem.get("obj", None).await.is_err());
    assert_eq!((row().held, row().refusals), (MAX_DETACHED as u64 - 1, 2));
}
