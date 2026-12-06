//! The reads of the hot tier where a stub is a miss (`hot_get`, `hot_head` and `hot_open`, which
//! `get`, `head`, `open_read` and `get_stream` of the proxy use): what each answers for an object,
//! a stub, a zero-byte object that is no stub and a failure, and which of them cost the one HEAD
//! that tells a stub, which only a proxy with a marks bucket sends.
//!
//! The hot tier is the rig's memory backend, which keeps the stub of a [`Stub`] with its object
//! and gives it in the metadata of a HEAD and of an open read; [`Blind`] is a hot tier whose open
//! read gives none, as the answer of a GET on S3 does not. The rig's hot tier opens a read as the
//! provided [`Backend::open_read`] does, with a HEAD and then a GET, so each open read counts one
//! HEAD of its own: the HEADs past those are the ones that tell a stub.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;

use crate::tiered::plain_put_tests::{MARKS_FORMAT, Rig, body};
use crate::{Backend, ByteRange, Error, GateBackend, Listed, Meta, Op, Opened, Span, Stub};

/// A hot tier whose open read leaves the stub out of its answer, as a GET does that carries no
/// metadata, and refuses a read of a range.
struct Blind(Arc<GateBackend>);

#[async_trait]
impl Backend for Blind {
    fn keeps_write_tokens(&self) -> bool {
        self.0.keeps_write_tokens()
    }

    fn deletes_conditionally(&self) -> bool {
        self.0.deletes_conditionally()
    }

    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.0.put(key, body).await
    }

    async fn put_if_match(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error> {
        self.0.put_if_match(key, body, etag).await
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error> {
        self.0.get(key, range).await
    }

    async fn open_read(&self, key: &str, span: Option<Span>) -> Result<Opened, Error> {
        if span.is_some() {
            return Err(Error::Other("this store refuses a range".to_owned()));
        }
        let mut opened = self.0.open_read(key, span).await?;
        opened.meta.stub = None;
        Ok(opened)
    }

    async fn head(&self, key: &str) -> Result<Meta, Error> {
        self.0.head(key).await
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        self.0.delete(key).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Listed>, Error> {
        self.0.list(prefix).await
    }
}

fn missing(key: &str) -> Error {
    Error::NotFound(key.to_owned())
}

/// The error of a read that did not succeed.
fn failed<T>(read: Result<T, Error>) -> Error {
    match read {
        Ok(_) => panic!("the read was answered"),
        Err(error) => error,
    }
}

/// A rig whose proxy has a marks bucket, its hot tier the memory backend.
async fn rig() -> Rig {
    Rig::new().await
}

/// A rig whose proxy has no marks bucket.
async fn rig_without_marks() -> Rig {
    Rig::with(MARKS_FORMAT, |config| config.marks = None).await
}

/// A rig whose proxy has a marks bucket and whose hot tier is [`Blind`].
async fn blind_rig() -> Rig {
    let wrap = |hot: Arc<GateBackend>| -> Arc<dyn Backend> { Arc::new(Blind(hot)) };
    Rig::over(MARKS_FORMAT, false, |_| {}, wrap).await
}

/// Leaves the stub of an evicted object at `key` of the hot tier of the rig.
async fn stub_at(rig: &Rig, key: &str) {
    let stub = Stub::of("tag-of-the-evicted-object", None);
    rig.hot_mem.put_stub(key, &stub, None).await.unwrap();
}

/// Leaves a real object of no bytes at `key` of the hot tier of the rig.
async fn empty_at(rig: &Rig, key: &str) {
    rig.hot_mem.put(key, Bytes::new()).await.unwrap();
}

/// How many HEADs the hot tier has had of `key`.
fn heads(rig: &Rig, key: &str) -> u64 {
    rig.hot_faults.calls_on(Op::Head, key)
}

/// Asserts that a get of an object with bytes, whole or of a range, is served as the hot tier
/// answered and costs no HEAD, though the proxy has a marks bucket.
/// Catches: a HEAD after every read.
#[tokio::test]
async fn a_hot_get_of_an_object_with_bytes_is_served_with_no_head() {
    let rig = rig().await;
    rig.seed_hot("k", "abc").await;
    let inner = &rig.proxy.inner;
    assert_eq!(inner.hot_get("k", None).await, Ok(body("abc")));
    let range = Some(ByteRange::new(1, 1));
    assert_eq!(inner.hot_get("k", range).await, Ok(body("b")));
    assert_eq!(heads(&rig, "k"), 0);
    assert_eq!(rig.hot_faults.calls_on(Op::Get, "k"), 2);
}

/// Asserts that a get of an object of no bytes is served after one HEAD where the proxy has a
/// marks bucket (the HEAD says it is no stub), and with no HEAD where it has none.
/// Catches: a real empty object taken for a stub, and a proxy with no marks bucket that sends a
/// HEAD.
#[tokio::test]
async fn a_hot_get_of_an_empty_object_is_served_after_one_head_only_with_a_marks_bucket() {
    let rig = rig().await;
    empty_at(&rig, "e").await;
    assert_eq!(rig.proxy.inner.hot_get("e", None).await, Ok(Bytes::new()));
    assert_eq!(heads(&rig, "e"), 1);

    let rig = rig_without_marks().await;
    empty_at(&rig, "e").await;
    assert_eq!(rig.proxy.inner.hot_get("e", None).await, Ok(Bytes::new()));
    assert_eq!(heads(&rig, "e"), 0);
}

/// Asserts that a get of a stub is a miss ([`Error::NotFound`]) after one HEAD where the proxy has
/// a marks bucket, and that one with none, which cannot hold a stub, serves the zero bytes.
/// Catches: a stub served as an empty object.
#[tokio::test]
async fn a_hot_get_of_a_stub_is_a_miss_after_one_head_with_a_marks_bucket() {
    let rig = rig().await;
    stub_at(&rig, "k").await;
    assert_eq!(rig.proxy.inner.hot_get("k", None).await, Err(missing("k")));
    assert_eq!(heads(&rig, "k"), 1);

    let rig = rig_without_marks().await;
    stub_at(&rig, "k").await;
    assert_eq!(rig.proxy.inner.hot_get("k", None).await, Ok(Bytes::new()));
    assert_eq!(heads(&rig, "k"), 0);
}

/// Asserts that when the HEAD that tells a stub fails, the get is that failure, for a stub and for
/// an object of no bytes: it is not served as either.
/// Catches: a failed HEAD taken for "no stub".
#[tokio::test]
async fn a_hot_get_whose_head_fails_is_that_failure() {
    let rig = rig().await;
    stub_at(&rig, "s").await;
    empty_at(&rig, "e").await;
    for key in ["s", "e"] {
        let failure = Error::Other(format!("head of {key}"));
        rig.hot_faults.fail_next_on(Op::Head, key, failure.clone());
        assert_eq!(rig.proxy.inner.hot_get(key, None).await, Err(failure));
    }
}

/// Asserts that a ranged get the store refuses (a range past the end of a zero-byte stub) is a
/// miss when one HEAD says the key is a stub, and the store's own error when the HEAD says the
/// object is none or fails; and that a proxy with no marks bucket, or a read that is not of a
/// range, gives the error as it is, with no HEAD.
/// Catches: a stub whose range past its zero bytes is an error to the client, and a HEAD for an
/// error of a read of the whole.
#[tokio::test]
async fn a_hot_get_of_a_range_the_store_refuses_is_a_miss_for_a_stub_and_the_error_otherwise() {
    let past = Some(ByteRange::new(10, 3));
    let refused = Error::Other("range starting at 10 is past the end of the 3-byte object".into());

    let rig = rig().await;
    stub_at(&rig, "s").await;
    assert_eq!(rig.proxy.inner.hot_get("s", past).await, Err(missing("s")));
    assert_eq!(heads(&rig, "s"), 1);

    rig.seed_hot("o", "abc").await;
    assert_eq!(
        rig.proxy.inner.hot_get("o", past).await,
        Err(refused.clone())
    );
    assert_eq!(heads(&rig, "o"), 1);

    rig.seed_hot("f", "abc").await;
    let down = Error::Unavailable("the HEAD failed".to_owned());
    rig.hot_faults.fail_next_on(Op::Head, "f", down);
    assert_eq!(
        rig.proxy.inner.hot_get("f", past).await,
        Err(refused.clone())
    );
    assert_eq!(heads(&rig, "f"), 1);

    let boom = Error::Other("boom".to_owned());
    rig.hot_faults.fail_next_on(Op::Get, "w", boom.clone());
    assert_eq!(rig.proxy.inner.hot_get("w", None).await, Err(boom));
    assert_eq!(heads(&rig, "w"), 0);

    let rig = rig_without_marks().await;
    rig.seed_hot("o", "abc").await;
    assert_eq!(rig.proxy.inner.hot_get("o", past).await, Err(refused));
    assert_eq!(heads(&rig, "o"), 0);
}

/// Asserts that a get of a key hot does not hold, and a get that fails with another error than a
/// refused range, are answered as the hot tier answered them, with no HEAD.
/// Catches: a HEAD for a plain miss, which every read of a cold key would pay.
#[tokio::test]
async fn a_hot_get_of_a_missing_key_or_a_failed_read_is_as_the_store_answered() {
    let rig = rig().await;
    assert_eq!(rig.proxy.inner.hot_get("m", None).await, Err(missing("m")));
    let range = Some(ByteRange::new(0, 1));
    assert_eq!(rig.proxy.inner.hot_get("m", range).await, Err(missing("m")));
    let down = Error::Unavailable("the store is down".to_owned());
    rig.hot_faults.fail_next_on(Op::Get, "d", down.clone());
    assert_eq!(rig.proxy.inner.hot_get("d", range).await, Err(down));
    assert_eq!(heads(&rig, "m"), 0);
    assert_eq!(heads(&rig, "d"), 0);
}

/// Asserts that a HEAD of an object is its meta, a HEAD of a stub is a miss, whether the proxy has
/// a marks bucket or not (the meta of a HEAD says it), and a HEAD of a missing key or a HEAD that
/// fails is as the store answered; each costs the one HEAD.
/// Catches: a stub that a HEAD gives as the object it stands for, which the proxy would serve as
/// an empty object.
#[tokio::test]
async fn a_hot_head_of_a_stub_is_a_miss_and_of_an_object_its_meta() {
    for marks in [true, false] {
        let rig = if marks {
            rig().await
        } else {
            rig_without_marks().await
        };
        rig.seed_hot("o", "abc").await;
        stub_at(&rig, "s").await;
        empty_at(&rig, "e").await;

        let meta = rig.proxy.inner.hot_head("o").await.unwrap();
        assert_eq!((meta.size, meta.stub), (3, None), "marks {marks}");
        let meta = rig.proxy.inner.hot_head("e").await.unwrap();
        assert_eq!((meta.size, meta.stub), (0, None), "marks {marks}");
        let stubbed = rig.proxy.inner.hot_head("s").await;
        assert_eq!(failed(stubbed), missing("s"), "marks {marks}");
        let absent = rig.proxy.inner.hot_head("m").await;
        assert_eq!(failed(absent), missing("m"), "marks {marks}");
        let down = Error::Unavailable("the HEAD failed".to_owned());
        rig.hot_faults.fail_next_on(Op::Head, "o", down.clone());
        assert_eq!(failed(rig.proxy.inner.hot_head("o").await), down);
        for key in ["o", "s", "e", "m"] {
            let sent = if key == "o" { 2 } else { 1 };
            assert_eq!(heads(&rig, key), sent, "{key} marks {marks}");
        }
    }
}

/// Asserts that an open read of an object with bytes is served by the one call, whole or of a
/// range, and that an open read of a stub is a miss from the meta it gives, with no HEAD past the
/// open read's own.
/// Catches: a HEAD after an open read whose meta already says what the object is.
#[tokio::test]
async fn a_hot_open_of_an_object_is_served_and_of_a_stub_is_a_miss_with_no_head() {
    let rig = rig().await;
    rig.seed_hot("o", "abc").await;
    stub_at(&rig, "s").await;
    let whole = rig.proxy.inner.hot_open("o", None).await;
    assert_eq!(failed_not(whole).meta.size, 3);
    let span = Some(Span::From {
        first: 1,
        last: Some(1),
    });
    let part = rig.proxy.inner.hot_open("o", span).await;
    assert_eq!(failed_not(part).meta.size, 3);
    let stubbed = rig.proxy.inner.hot_open("s", None).await;
    assert_eq!(failed(stubbed), missing("s"));
    let stubbed = rig.proxy.inner.hot_open("s", span).await;
    assert_eq!(failed(stubbed), missing("s"));
    assert_eq!(heads(&rig, "o"), 2);
    assert_eq!(heads(&rig, "s"), 2);
}

/// The answer of a read that was made.
fn failed_not<T>(read: Result<T, Error>) -> T {
    match read {
        Ok(opened) => opened,
        Err(error) => panic!("the read failed: {error:?}"),
    }
}

/// Asserts that an open read of an object of no bytes is served after one HEAD past the open read's
/// own where the proxy has a marks bucket, and with none past it where it has none.
/// Catches: a real empty object taken for a stub.
#[tokio::test]
async fn a_hot_open_of_an_empty_object_is_served_after_one_head_only_with_a_marks_bucket() {
    let rig = rig().await;
    empty_at(&rig, "e").await;
    let opened = rig.proxy.inner.hot_open("e", None).await;
    assert_eq!(failed_not(opened).meta.size, 0);
    assert_eq!(heads(&rig, "e"), 2);

    let rig = rig_without_marks().await;
    empty_at(&rig, "e").await;
    let opened = rig.proxy.inner.hot_open("e", None).await;
    assert_eq!(failed_not(opened).meta.size, 0);
    assert_eq!(heads(&rig, "e"), 1);
}

/// Asserts that an open read whose answer has no stub in its meta but no bytes either (what a GET
/// on S3 gives for a stub) is a miss after one HEAD past the open read's own, which finds the stub,
/// and is served after one for an object of no bytes.
/// Catches: a stub that an S3 GET serves as an empty object because its answer does not say.
#[tokio::test]
async fn a_hot_open_whose_meta_does_not_say_is_told_by_one_head() {
    let rig = blind_rig().await;
    stub_at(&rig, "s").await;
    empty_at(&rig, "e").await;
    let stubbed = rig.proxy.inner.hot_open("s", None).await;
    assert_eq!(failed(stubbed), missing("s"));
    let opened = rig.proxy.inner.hot_open("e", None).await;
    assert_eq!(failed_not(opened).meta.size, 0);
    assert_eq!(heads(&rig, "s"), 2);
    assert_eq!(heads(&rig, "e"), 2);
}

/// Asserts that an open read of a range the store refuses is a miss when one HEAD says the key is a
/// stub, and the store's error when the object is none (a refused range costs no HEAD of its own);
/// and that an open read that fails and is not of a range is that failure with no HEAD past the
/// open read's own.
/// Catches: a stub whose range is an error to the client, and a HEAD for an error of a read of the
/// whole.
#[tokio::test]
async fn a_hot_open_of_a_range_the_store_refuses_is_a_miss_for_a_stub_and_the_error_otherwise() {
    let rig = blind_rig().await;
    stub_at(&rig, "s").await;
    rig.seed_hot("o", "abc").await;
    let span = Some(Span::From {
        first: 10,
        last: Some(12),
    });
    let refused = Error::Other("this store refuses a range".to_owned());
    assert_eq!(
        failed(rig.proxy.inner.hot_open("s", span).await),
        missing("s")
    );
    assert_eq!(failed(rig.proxy.inner.hot_open("o", span).await), refused);
    assert_eq!(heads(&rig, "s"), 1);
    assert_eq!(heads(&rig, "o"), 1);

    rig.seed_hot("w", "abc").await;
    let boom = Error::Other("boom".to_owned());
    rig.hot_faults.fail_next_on(Op::Get, "w", boom.clone());
    assert_eq!(failed(rig.proxy.inner.hot_open("w", None).await), boom);
    assert_eq!(heads(&rig, "w"), 1);
}

/// Asserts that a get, an open read and a HEAD of an empty object through the proxy are served from
/// the hot tier: the get and the open read send the one HEAD that tells it is no stub (the open read
/// past its own), the HEAD of the proxy sends no more than itself, and the cold tier is not asked.
/// Catches: a proxy that reads a real empty object from the cold tier, or that sends a second
/// HEAD for a HEAD.
#[tokio::test]
async fn a_read_of_an_empty_object_through_the_proxy_costs_one_extra_head() {
    let rig = rig().await;
    empty_at(&rig, "e").await;
    assert_eq!(rig.proxy.get("e", None).await, Ok(Bytes::new()));
    assert_eq!(
        rig.hot_log(),
        [(Op::Get, "e".to_owned()), (Op::Head, "e".to_owned())]
    );
    let opened = rig.proxy.open_read("e", None).await;
    assert_eq!(failed_not(opened).meta.size, 0);
    assert_eq!(heads(&rig, "e"), 3);
    let meta = rig.proxy.head("e").await.unwrap();
    assert_eq!(meta.size, 0);
    assert_eq!(heads(&rig, "e"), 4);
    assert!(rig.cold_faults.call_log().is_empty());
}
