//! One attempt of a copy against a memory bucket under a counter that fails the calls a test
//! names: which answers are retried and which keep the record (`docs/design/ack-levels.md` 7.2),
//! and the failures of the read-back of 7.4; and the attempt of a record with a generation
//! (`docs/design/write-behind-ownership.md` 5.1 and 5.2): what it sends, in which order, and what
//! it does with each answer.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt as _;

use super::copy::{Attempt, attempt};
use super::{
    Action, Bodies, Claimed, Failure, Group, Kept, Passed, PutRecord, Record, Seq, WriteMode,
};
use crate::{
    Backend, ByteRange, Error, FaultyBackend, Listed, MemoryBackend, Meta, Op, PartBody,
    PutCondition, TreeDigest,
};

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
        generation: 0,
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
        let got = attempt(&store, &store, None, &Same, &put(WriteMode::Replace)).await;
        assert_eq!(got, judged(error.clone(), retried), "put: {error:?}");

        let (_, store) = faulty_store();
        store.fail_next_with(Op::Delete, error.clone());
        let got = attempt(&store, &store, None, &Same, &record(Action::Delete)).await;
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
        let got = attempt(&store, &store, None, &Same, &put(WriteMode::Create)).await;
        assert_eq!(got, Attempt::Retry(denied.clone()), "{op:?}");
    }
}

/// A copy that is acknowledged passes as created, a put as a put and a delete as a delete.
#[tokio::test]
async fn an_acknowledged_copy_passes() {
    let (memory, store) = faulty_store();
    let got = attempt(&store, &store, None, &Same, &put(WriteMode::Create)).await;
    assert_eq!(got, Attempt::Passed(Passed::Created));
    let stored = crate::Backend::get(&*memory, "k", None).await.unwrap();
    assert_eq!(stored, Bytes::from_static(BODY));
    let got = attempt(&store, &store, None, &Same, &record(Action::Delete)).await;
    assert_eq!(got, Attempt::Passed(Passed::Deleted));
    let calls = vec![(Op::Put, "k".to_owned()), (Op::Delete, "k".to_owned())];
    assert_eq!(store.call_log(), calls);
}

pub(super) const OTHER: &[u8] = b"theirs";

/// The record `record`, at `generation`.
fn at(generation: u64, record: Record) -> Record {
    Record {
        generation,
        ..record
    }
}

fn body_of(bytes: &'static [u8]) -> PartBody<'static> {
    futures::stream::iter([Ok(Bytes::from_static(bytes))]).boxed()
}

/// Writes `bytes` to `key` as an object of generation `generation`.
pub(super) async fn seed(memory: &MemoryBackend, key: &str, bytes: &'static [u8], generation: u64) {
    let written = memory
        .put_stream_generation(key, None, body_of(bytes), PutCondition::Absent, generation)
        .await;
    written.unwrap();
}

pub(super) async fn generation_of(memory: &MemoryBackend, key: &str) -> Option<u64> {
    memory.head(key).await.unwrap().generation
}

pub(super) async fn bytes_of(memory: &MemoryBackend, key: &str) -> Bytes {
    memory.get(key, None).await.unwrap()
}

/// The kind of each call that reached the store, in order.
fn ops(store: &FaultyBackend) -> Vec<Op> {
    store.call_log().into_iter().map(|(op, _)| op).collect()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 5.2: a plain put or a delete at a generation that fails is judged as one without: retried when
/// the failure can pass and kept when it will not; a 412, 404 or 409 (and for a put of an absent
/// key the 412 of `If-None-Match`) says the key changed, so the `HEAD` is sent again and the
/// second round makes the copy. A create-only copy judges every answer as a create-only copy does.
#[tokio::test]
async fn each_failure_of_a_generation_write_is_judged_or_sends_head_again() {
    for (error, retried) in every_error() {
        let (_, store) = faulty_store();
        store.fail_next_with(Op::Put, error.clone());
        let record = at(3, put(WriteMode::Replace));
        let got = attempt(&store, &store, None, &Same, &record).await;
        let again = matches!(
            error,
            Error::NotFound(_)
                | Error::AlreadyExists(_)
                | Error::Conflict(_)
                | Error::PreconditionFailed(_)
        );
        let expected = if again {
            Attempt::Passed(Passed::Created)
        } else {
            judged(error.clone(), retried)
        };
        assert_eq!(got, expected, "put: {error:?}");

        let (memory, store) = faulty_store();
        seed(&memory, "k", OTHER, 3).await;
        store.fail_next_with(Op::DeleteIfMatch, error.clone());
        let got = attempt(&store, &store, None, &Same, &at(3, record_of_delete())).await;
        let again = matches!(
            error,
            Error::NotFound(_) | Error::Conflict(_) | Error::PreconditionFailed(_)
        );
        let expected = if again {
            Attempt::Passed(Passed::Deleted)
        } else {
            judged(error.clone(), retried)
        };
        assert_eq!(got, expected, "delete: {error:?}");

        if matches!(error, Error::AlreadyExists(_)) {
            continue;
        }
        let (_, store) = faulty_store();
        store.fail_next_with(Op::Put, error.clone());
        let record = at(3, put(WriteMode::Create));
        let got = attempt(&store, &store, None, &Same, &record).await;
        assert_eq!(
            got,
            judged(error.clone(), retried),
            "create-only: {error:?}"
        );
        assert_eq!(ops(&store), [Op::Put], "create-only: {error:?}");
    }
}

fn record_of_delete() -> Record {
    record(Action::Delete)
}

/// 5.1: a create-only copy at a generation is a put that fills an absent key and keeps the
/// generation as the object's metadata; no `HEAD` comes before it.
#[tokio::test]
async fn a_create_only_copy_at_a_generation_writes_it_with_no_head() {
    let (memory, store) = faulty_store();
    let record = at(3, put(WriteMode::Create));
    let got = attempt(&store, &store, None, &Same, &record).await;
    assert_eq!(got, Attempt::Passed(Passed::Created));
    assert_eq!(ops(&store), [Op::Put]);
    assert_eq!(bytes_of(&memory, "k").await, Bytes::from_static(BODY));
    assert_eq!(generation_of(&memory, "k").await, Some(3));
}

/// 5.1 and 7.4: a create-only copy at a generation that finds its key held is copied whatever
/// generation holds it: its own bytes pass it as the same, other bytes of the size or of another
/// size are a conflict that is kept (never sent again, the object left as it was).
#[tokio::test]
async fn a_create_only_copy_at_a_generation_finds_the_same_bytes_or_a_conflict() {
    let (memory, store) = faulty_store();
    seed(&memory, "k", BODY, 7).await;
    let record = at(3, put(WriteMode::Create));
    let got = attempt(&store, &store, None, &Same, &record).await;
    assert_eq!(got, Attempt::Passed(Passed::Same));
    assert_eq!(ops(&store), [Op::Put, Op::Head, Op::Get]);
    assert_eq!(generation_of(&memory, "k").await, Some(7));

    let (memory, store) = faulty_store();
    seed(&memory, "k", OTHER, 2).await;
    let got = attempt(&store, &store, None, &Same, &record).await;
    assert_eq!(got, Attempt::Kept(Kept::Conflict));
    assert_eq!(ops(&store), [Op::Put, Op::Head, Op::Get]);
    assert_eq!(bytes_of(&memory, "k").await, Bytes::from_static(OTHER));
    assert_eq!(generation_of(&memory, "k").await, Some(2));

    let (memory, store) = faulty_store();
    seed(&memory, "k", b"another size", 2).await;
    let got = attempt(&store, &store, None, &Same, &record).await;
    assert_eq!(got, Attempt::Kept(Kept::Conflict));
    assert_eq!(ops(&store), [Op::Put, Op::Head]);
    assert_eq!(
        bytes_of(&memory, "k").await,
        Bytes::from_static(b"another size")
    );
}

/// 5.2: a `HEAD` that fails is a failed attempt that is retried, whatever its error, and nothing
/// is sent after it; a `HEAD` that finds no object is not a failure.
#[tokio::test]
async fn a_failed_head_of_a_generation_write_is_retried_and_sends_nothing() {
    let denied = Error::Denied("AccessDenied".to_owned());
    for error in [denied, Error::Unavailable("down".to_owned())] {
        let (memory, store) = faulty_store();
        seed(&memory, "k", OTHER, 1).await;
        store.fail_next_with(Op::Head, error.clone());
        let record = at(3, put(WriteMode::Replace));
        let got = attempt(&store, &store, None, &Same, &record).await;
        assert_eq!(got, Attempt::Retry(error.clone()));
        assert_eq!(ops(&store), [Op::Head]);

        store.fail_next_with(Op::Head, error.clone());
        let got = attempt(&store, &store, None, &Same, &at(3, record_of_delete())).await;
        assert_eq!(got, Attempt::Retry(error));
        assert_eq!(ops(&store), [Op::Head, Op::Head]);
        assert_eq!(bytes_of(&memory, "k").await, Bytes::from_static(OTHER));
    }
}

/// 5.2: a plain put at a generation whose `HEAD` finds no object is sent create-only.
#[tokio::test]
async fn a_plain_put_at_a_generation_of_an_absent_key_is_sent_create_only() {
    let (memory, store) = faulty_store();
    let record = at(3, put(WriteMode::Replace));
    let got = attempt(&store, &store, None, &Same, &record).await;
    assert_eq!(got, Attempt::Passed(Passed::Created));
    assert_eq!(ops(&store), [Op::Head, Op::Put]);
    assert_eq!(bytes_of(&memory, "k").await, Bytes::from_static(BODY));
    assert_eq!(generation_of(&memory, "k").await, Some(3));
}

/// 5.2: a plain put at a generation replaces the object its `HEAD` showed if that was written at
/// the same generation, at a lower one, or at none, and the new object keeps the record's
/// generation.
#[tokio::test]
async fn a_plain_put_at_a_generation_replaces_an_object_of_an_equal_or_lower_one() {
    for held in [Some(3), Some(2), None] {
        let (memory, store) = faulty_store();
        match held {
            Some(generation) => seed(&memory, "k", OTHER, generation).await,
            None => memory.put("k", Bytes::from_static(OTHER)).await.unwrap(),
        }
        let record = at(3, put(WriteMode::Replace));
        let got = attempt(&store, &store, None, &Same, &record).await;
        assert_eq!(got, Attempt::Passed(Passed::Created), "{held:?}");
        assert_eq!(ops(&store), [Op::Head, Op::PutIfMatch], "{held:?}");
        assert_eq!(bytes_of(&memory, "k").await, Bytes::from_static(BODY));
        assert_eq!(generation_of(&memory, "k").await, Some(3));
    }
}

/// 5.2: a plain put at a generation whose `HEAD` shows a higher one is passed as fenced with that
/// generation: nothing is sent after the `HEAD`, and the object is as it was.
#[tokio::test]
async fn a_plain_put_at_a_generation_below_the_heads_is_fenced_and_sends_nothing() {
    let (memory, store) = faulty_store();
    seed(&memory, "k", OTHER, 4).await;
    let record = at(3, put(WriteMode::Replace));
    let got = attempt(&store, &store, None, &Same, &record).await;
    assert_eq!(got, Attempt::Passed(Passed::Fenced(4)));
    assert_eq!(ops(&store), [Op::Head]);
    assert_eq!(bytes_of(&memory, "k").await, Bytes::from_static(OTHER));
    assert_eq!(generation_of(&memory, "k").await, Some(4));
}

/// 5.2: a delete at a generation of a key that is not there has passed with no delete sent.
#[tokio::test]
async fn a_delete_at_a_generation_of_an_absent_key_passes_with_nothing_sent() {
    let (_, store) = faulty_store();
    let got = attempt(&store, &store, None, &Same, &at(3, record_of_delete())).await;
    assert_eq!(got, Attempt::Passed(Passed::Deleted));
    assert_eq!(ops(&store), [Op::Head]);
}

/// 5.2: a delete at a generation deletes the object its `HEAD` showed, on its tag, if that was
/// written at an equal or lower generation or at none; one of a higher generation is fenced and
/// stays.
#[tokio::test]
async fn a_delete_at_a_generation_is_sent_on_the_tag_unless_the_head_shows_a_higher_one() {
    for held in [Some(3), Some(1), None] {
        let (memory, store) = faulty_store();
        match held {
            Some(generation) => seed(&memory, "k", OTHER, generation).await,
            None => memory.put("k", Bytes::from_static(OTHER)).await.unwrap(),
        }
        let got = attempt(&store, &store, None, &Same, &at(3, record_of_delete())).await;
        assert_eq!(got, Attempt::Passed(Passed::Deleted), "{held:?}");
        assert_eq!(ops(&store), [Op::Head, Op::DeleteIfMatch], "{held:?}");
        assert!(memory.head("k").await.is_err(), "{held:?}");
    }

    let (memory, store) = faulty_store();
    seed(&memory, "k", OTHER, 5).await;
    let got = attempt(&store, &store, None, &Same, &at(3, record_of_delete())).await;
    assert_eq!(got, Attempt::Passed(Passed::Fenced(5)));
    assert_eq!(ops(&store), [Op::Head]);
    assert_eq!(bytes_of(&memory, "k").await, Bytes::from_static(OTHER));
}

/// 5.2: a write that finds the key changed since the `HEAD` (412, 404 or 409; for a put of an
/// absent key, the 412 of `If-None-Match`) sends `HEAD` again, then the write again.
#[tokio::test]
async fn a_write_that_finds_the_key_changed_sends_head_again() {
    for error in [
        Error::PreconditionFailed("k".to_owned()),
        Error::NotFound("k".to_owned()),
        Error::Conflict("k".to_owned()),
    ] {
        let (memory, store) = faulty_store();
        seed(&memory, "k", OTHER, 1).await;
        store.fail_next_with(Op::PutIfMatch, error.clone());
        let record = at(3, put(WriteMode::Replace));
        let got = attempt(&store, &store, None, &Same, &record).await;
        assert_eq!(got, Attempt::Passed(Passed::Created), "{error:?}");
        let calls = [Op::Head, Op::PutIfMatch, Op::Head, Op::PutIfMatch];
        assert_eq!(ops(&store), calls, "{error:?}");

        let (memory, store) = faulty_store();
        seed(&memory, "k", OTHER, 1).await;
        store.fail_next_with(Op::DeleteIfMatch, error.clone());
        let got = attempt(&store, &store, None, &Same, &at(3, record_of_delete())).await;
        assert_eq!(got, Attempt::Passed(Passed::Deleted), "{error:?}");
        let calls = [Op::Head, Op::DeleteIfMatch, Op::Head, Op::DeleteIfMatch];
        assert_eq!(ops(&store), calls, "{error:?}");
    }

    let (_, store) = faulty_store();
    store.fail_next_with(Op::Put, Error::AlreadyExists("k".to_owned()));
    let record = at(3, put(WriteMode::Replace));
    let got = attempt(&store, &store, None, &Same, &record).await;
    assert_eq!(got, Attempt::Passed(Passed::Created));
    assert_eq!(ops(&store), [Op::Head, Op::Put, Op::Head, Op::Put]);
}

/// 5.2: eight rounds in which the key changes each time end the attempt as a conflict that is
/// retried later; nothing was written or deleted.
#[tokio::test]
async fn eight_rounds_that_never_settle_are_retried_as_a_conflict() {
    let changed = || Error::PreconditionFailed("k".to_owned());
    let (memory, store) = faulty_store();
    seed(&memory, "k", OTHER, 1).await;
    for _ in 0..8 {
        store.fail_next_with(Op::PutIfMatch, changed());
    }
    let record = at(3, put(WriteMode::Replace));
    let got = attempt(&store, &store, None, &Same, &record).await;
    let Attempt::Retry(error) = got else {
        panic!("expected a retry, got {got:?}");
    };
    assert!(matches!(error, Error::Conflict(_)), "{error:?}");
    assert_eq!(Failure::of_retry(&error), Failure::UpstreamConflict);
    assert_eq!(ops(&store), [Op::Head, Op::PutIfMatch].repeat(8));
    assert_eq!(bytes_of(&memory, "k").await, Bytes::from_static(OTHER));

    let (memory, store) = faulty_store();
    seed(&memory, "k", OTHER, 1).await;
    for _ in 0..8 {
        store.fail_next_with(Op::DeleteIfMatch, changed());
    }
    let got = attempt(&store, &store, None, &Same, &at(3, record_of_delete())).await;
    assert!(matches!(got, Attempt::Retry(Error::Conflict(_))), "{got:?}");
    assert_eq!(ops(&store), [Op::Head, Op::DeleteIfMatch].repeat(8));
    assert_eq!(bytes_of(&memory, "k").await, Bytes::from_static(OTHER));
}

/// A bucket that does the calls of 5.2 except the write of a generation: what a backend without
/// user metadata answers.
struct Plain {
    memory: Arc<MemoryBackend>,
}

#[async_trait]
impl Backend for Plain {
    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.memory.put(key, body).await
    }

    async fn put_if_match(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error> {
        self.memory.put_if_match(key, body, etag).await
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error> {
        self.memory.get(key, range).await
    }

    async fn head(&self, key: &str) -> Result<Meta, Error> {
        self.memory.head(key).await
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        self.memory.delete(key).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Listed>, Error> {
        self.memory.list(prefix).await
    }
}

/// 5.2: an upstream that cannot keep a generation (or cannot delete on a tag) answers
/// [`Error::Unsupported`], which will not change: the record is kept as refused, and nothing is
/// written without its generation.
#[tokio::test]
async fn an_upstream_that_answers_unsupported_keeps_the_record_refused() {
    let memory = Arc::new(MemoryBackend::new());
    let plain = Plain {
        memory: memory.clone(),
    };
    for mode in [WriteMode::Create, WriteMode::Replace] {
        let got = attempt(&plain, &plain, None, &Same, &at(3, put(mode))).await;
        let kept = matches!(got, Attempt::Kept(Kept::Refused(Error::Unsupported(_))));
        assert!(kept, "{mode:?}: {got:?}");
        assert!(memory.head("k").await.is_err(), "{mode:?}");
    }
    memory.put("k", Bytes::from_static(OTHER)).await.unwrap();
    let got = attempt(&plain, &plain, None, &Same, &at(3, record_of_delete())).await;
    let kept = matches!(got, Attempt::Kept(Kept::Refused(Error::Unsupported(_))));
    assert!(kept, "{got:?}");
    assert_eq!(bytes_of(&memory, "k").await, Bytes::from_static(OTHER));
}

/// How a record's body fails to read back.
#[derive(Clone, Copy)]
enum Fails {
    /// It cannot be opened.
    Unopened,
    /// It reads, then ends with an error.
    Torn,
    /// It reads to its end, shorter than the record says.
    Short,
}

struct Failing(Fails);

#[async_trait]
impl Bodies for Failing {
    async fn open(&self, _record: &Record) -> Result<PartBody<'static>, Error> {
        let chunk = || Ok(Bytes::from_static(b"min"));
        match self.0 {
            Fails::Unopened => Err(Error::Other("gone".to_owned())),
            Fails::Torn => {
                Ok(futures::stream::iter([chunk(), Err(Error::Other("torn".to_owned()))]).boxed())
            }
            Fails::Short => Ok(futures::stream::iter([chunk()]).boxed()),
        }
    }
}

/// 7.4 and 5.2: a body that does not read back keeps the record as a read-back failure in a
/// create-only copy at a generation and in each round of a plain put, and nothing of it is stored.
#[tokio::test]
async fn a_body_that_does_not_read_back_keeps_a_generation_record() {
    for fails in [Fails::Unopened, Fails::Torn, Fails::Short] {
        let bodies = Failing(fails);
        let (memory, store) = faulty_store();
        let record = at(3, put(WriteMode::Create));
        let got = attempt(&store, &store, None, &bodies, &record).await;
        assert!(matches!(got, Attempt::Kept(Kept::ReadBack(_))), "{got:?}");
        assert!(memory.head("k").await.is_err());

        let record = at(3, put(WriteMode::Replace));
        let got = attempt(&store, &store, None, &bodies, &record).await;
        assert!(matches!(got, Attempt::Kept(Kept::ReadBack(_))), "{got:?}");
        assert!(memory.head("k").await.is_err());

        seed(&memory, "k", OTHER, 1).await;
        let got = attempt(&store, &store, None, &bodies, &record).await;
        assert!(matches!(got, Attempt::Kept(Kept::ReadBack(_))), "{got:?}");
        assert_eq!(bytes_of(&memory, "k").await, Bytes::from_static(OTHER));
    }
    let torn = Failing(Fails::Torn);
    let (_, store) = faulty_store();
    let record = at(3, put(WriteMode::Replace));
    let got = attempt(&store, &store, None, &torn, &record).await;
    let torn_error = Error::Other("torn".to_owned());
    assert_eq!(got, Attempt::Kept(Kept::ReadBack(torn_error)));
}

/// What a [`Claimed`] was told, and how many calls had reached the store by then.
struct Told {
    store: Arc<FaultyBackend>,
    told: Mutex<Vec<(String, u64, usize)>>,
}

#[async_trait]
impl Claimed for Told {
    async fn before_copy(&self, key: &str, generation: u64) {
        let reached = self.store.call_log().len();
        lock(&self.told).push((key.to_owned(), generation, reached));
    }
}

/// 5.3: an attempt tells [`Claimed`] once, before it sends anything, when its record has a
/// generation, whatever the record does and however the attempt ends (a failed one tells again
/// when it is tried again); an attempt of a record with no generation tells nothing, and sends
/// the calls it always did.
#[tokio::test]
async fn an_attempt_tells_claimed_once_for_a_record_with_a_generation_only() {
    let store = Arc::new(FaultyBackend::new(Arc::new(MemoryBackend::new())));
    let told = Told {
        store: store.clone(),
        told: Mutex::new(Vec::new()),
    };
    let hook: Option<&dyn Claimed> = Some(&told);

    let got = attempt(&*store, &*store, hook, &Same, &put(WriteMode::Create)).await;
    assert_eq!(got, Attempt::Passed(Passed::Created));
    let got = attempt(&*store, &*store, hook, &Same, &record_of_delete()).await;
    assert_eq!(got, Attempt::Passed(Passed::Deleted));
    let got = attempt(&*store, &*store, hook, &Same, &put(WriteMode::Replace)).await;
    assert_eq!(got, Attempt::Passed(Passed::Created));
    assert!(lock(&told.told).is_empty());
    let plain_calls = [Op::Put, Op::Delete, Op::Put];
    assert_eq!(ops(&store), plain_calls);

    let reached = store.call_log().len();
    let first = at(3, put(WriteMode::Create));
    let got = attempt(&*store, &*store, hook, &Same, &first).await;
    assert_eq!(got, Attempt::Passed(Passed::Same));
    store.fail_next_with(Op::Head, Error::Unavailable("down".to_owned()));
    let second = at(4, put(WriteMode::Replace));
    let got = attempt(&*store, &*store, hook, &Same, &second).await;
    assert!(matches!(got, Attempt::Retry(_)), "{got:?}");
    let got = attempt(&*store, &*store, hook, &Same, &second).await;
    assert_eq!(got, Attempt::Passed(Passed::Created));
    let got = attempt(&*store, &*store, hook, &Same, &at(5, record_of_delete())).await;
    assert_eq!(got, Attempt::Passed(Passed::Deleted));
    let expected = vec![
        ("k".to_owned(), 3, reached),
        ("k".to_owned(), 4, reached + 3),
        ("k".to_owned(), 4, reached + 4),
        ("k".to_owned(), 5, reached + 6),
    ];
    assert_eq!(lock(&told.told).clone(), expected);
}
