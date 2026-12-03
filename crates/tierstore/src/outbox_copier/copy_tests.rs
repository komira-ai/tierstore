//! One attempt of a copy against a memory bucket under a counter that fails the calls a test
//! names: which answers are retried and which keep the record (`docs/design/ack-levels.md` 7.2),
//! and the failures of the read-back of 7.4.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt as _;

use super::copy::{Attempt, attempt};
use super::{Action, Bodies, Group, Kept, Passed, PutRecord, Record, Seq, WriteMode};
use crate::{Error, FaultyBackend, MemoryBackend, Op, PartBody, TreeDigest};

const BODY: &[u8] = b"mine!!";

/// Gives `BODY` back for every record.
struct Same;

#[async_trait]
impl Bodies for Same {
    async fn open(&self, _record: &Record) -> Result<PartBody<'static>, Error> {
        Ok(futures::stream::iter([Ok(Bytes::from_static(BODY))]).boxed())
    }
}

fn record(action: Action) -> Record {
    Record {
        seq: Seq(1),
        key: "k".to_owned(),
        group: Group("g".to_owned()),
        action,
    }
}

fn put(mode: WriteMode) -> Record {
    record(Action::Put(PutRecord {
        mode,
        len: BODY.len() as u64,
        sha256: TreeDigest::of(BODY),
    }))
}

fn faulty_store() -> (Arc<MemoryBackend>, FaultyBackend) {
    let memory = Arc::new(MemoryBackend::new());
    let store = FaultyBackend::new(memory.clone());
    (memory, store)
}

/// Every error a backend gives, each with whether a copy that meets it is tried again.
fn every_error() -> Vec<(Error, bool)> {
    let text = || "k".to_owned();
    vec![
        (Error::NotFound(text()), true),
        (Error::AlreadyExists(text()), false),
        (Error::Conflict(text()), true),
        (Error::PreconditionFailed(text()), false),
        (Error::Full(text()), true),
        (Error::Reserved(text()), false),
        (Error::InvalidKey(text()), false),
        (Error::InvalidSegment(text()), false),
        (Error::BadDigest(text()), false),
        (Error::TooLarge(text()), false),
        (Error::InvalidPart(text()), false),
        (Error::Unsupported(text()), false),
        (Error::SlowDown(text()), true),
        (Error::Denied(text()), false),
        (Error::Unavailable(text()), true),
        (Error::Other(text()), false),
    ]
}

fn judged(error: Error, retried: bool) -> Attempt {
    if retried {
        Attempt::Retry(error)
    } else {
        Attempt::Kept(Kept::Refused(error))
    }
}

/// 7.2: a plain put or a delete that fails is retried when the failure can pass (404, 409, full,
/// busy, unavailable) and kept as a refusal when it will not (412, 403, 400s, a call
/// the store does not do); a delete of a key that is not there has passed.
#[tokio::test]
async fn each_failure_of_a_put_or_a_delete_is_retried_or_kept() {
    for (error, retried) in every_error() {
        let (_, store) = faulty_store();
        store.fail_next_with(Op::Put, error.clone());
        let got = attempt(&store, &Same, &put(WriteMode::Replace)).await;
        assert_eq!(got, judged(error.clone(), retried), "put: {error:?}");

        let (_, store) = faulty_store();
        store.fail_next_with(Op::Delete, error.clone());
        let got = attempt(&store, &Same, &record(Action::Delete)).await;
        let expected = match error.clone() {
            Error::NotFound(_) => Attempt::Passed(Passed::Deleted),
            other => judged(other, retried),
        };
        assert_eq!(got, expected, "delete: {error:?}");
    }
}

/// 7.4: a `HEAD` or a read of the key found upstream that fails is a failed attempt, retried,
/// whatever its error.
#[tokio::test]
async fn a_failed_head_or_read_back_of_a_key_found_upstream_is_retried() {
    let denied = Error::Denied("AccessDenied".to_owned());
    for op in [Op::Head, Op::Get] {
        let (memory, store) = faulty_store();
        let theirs = Bytes::from_static(b"theirs");
        crate::Backend::put(&*memory, "k", theirs).await.unwrap();
        store.fail_next_with(op, denied.clone());
        let got = attempt(&store, &Same, &put(WriteMode::Create)).await;
        assert_eq!(got, Attempt::Retry(denied.clone()), "{op:?}");
    }
}

/// A copy that is acknowledged passes as created, a put as a put and a delete as a delete.
#[tokio::test]
async fn an_acknowledged_copy_passes() {
    let (memory, store) = faulty_store();
    let got = attempt(&store, &Same, &put(WriteMode::Create)).await;
    assert_eq!(got, Attempt::Passed(Passed::Created));
    let stored = crate::Backend::get(&*memory, "k", None).await.unwrap();
    assert_eq!(stored, Bytes::from_static(BODY));
    let got = attempt(&store, &Same, &record(Action::Delete)).await;
    assert_eq!(got, Attempt::Passed(Passed::Deleted));
    let calls = vec![(Op::Put, "k".to_owned()), (Op::Delete, "k".to_owned())];
    assert_eq!(store.call_log(), calls);
}
