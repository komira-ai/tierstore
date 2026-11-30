//! A streamed put of a proxy whose format is active writes its body to the hot tier while the
//! tiers are asked under the entry, and makes the object only once they said they do not hold the
//! key. The hot tier is a real directory behind a wrapper that says when a staged write is done;
//! the cold tier's head is held by a gate. No test waits on time: each waits for an event.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt, stream};
use tierstore_testkit::dir::TestDir;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;

use super::entry_put::{Checked, Failed};
use super::entry_put_tests::{ACTIVE_FORMAT, BUDGET, body, chunks, pending};
use crate::entry::Entries;
use crate::journal::FORMAT_KEY;
use crate::{
    Backend, ByteRange, DirBackend, Error, GateBackend, Listed, MemoryBackend, Meta, Mono, Op,
    PartBody, Phase, Proxy, ProxyConfig, PutAnswer, Staged, TestClock,
};

/// What the hot tier's wrapper does with a staged put.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Stages it in the directory and says so when that is done, however it went.
    Report,
    /// Answers that the tier is full, and takes nothing of the body.
    Full,
}

/// A directory tier that says on a channel when a staged write of it has ended, or refuses to
/// stage as a full tier does.
struct Watched {
    inner: Arc<DirBackend>,
    stage: Stage,
    staged: UnboundedSender<Result<(), Error>>,
}

#[async_trait]
impl Backend for Watched {
    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.inner.put(key, body).await
    }

    async fn put_tagged(&self, key: &str, body: Bytes) -> Result<String, Error> {
        self.inner.put_tagged(key, body).await
    }

    async fn put_if_match(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error> {
        self.inner.put_if_match(key, body, etag).await
    }

    async fn stage_stream<'a>(
        &'a self,
        key: &'a str,
        len: Option<u64>,
        body: PartBody<'a>,
        hot_only: bool,
    ) -> Result<Staged<'a>, Error> {
        if self.stage == Stage::Full {
            return Err(Error::Full(key.to_owned()));
        }
        let staged = self.inner.stage_stream(key, len, body, hot_only).await;
        let _ = self
            .staged
            .send(staged.as_ref().map(drop).map_err(Clone::clone));
        staged
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error> {
        self.inner.get(key, range).await
    }

    async fn get_tagged(
        &self,
        key: &str,
        range: Option<ByteRange>,
    ) -> Result<(Bytes, String), Error> {
        self.inner.get_tagged(key, range).await
    }

    async fn head(&self, key: &str) -> Result<Meta, Error> {
        self.inner.head(key).await
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        self.inner.delete(key).await
    }

    async fn delete_if_match(&self, key: &str, etag: &str) -> Result<(), Error> {
        self.inner.delete_if_match(key, etag).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Listed>, Error> {
        self.inner.list(prefix).await
    }
}

/// A live proxy over a watched directory tier and a cold tier behind a gate.
struct StageRig {
    dir: TestDir,
    clock: Arc<TestClock>,
    hot: Arc<DirBackend>,
    cold_mem: Arc<MemoryBackend>,
    cold: Arc<GateBackend>,
    proxy: Arc<Proxy>,
    staged: UnboundedReceiver<Result<(), Error>>,
}

impl StageRig {
    async fn new(stage: Stage) -> Self {
        let dir = TestDir::under(std::env::temp_dir(), "tierstore-stageput");
        let clock = Arc::new(TestClock::new());
        let mono = Arc::new(Mono::new());
        let hot = Arc::new(DirBackend::open(dir.path()).unwrap());
        hot.put(FORMAT_KEY, body(ACTIVE_FORMAT)).await.unwrap();
        let (sender, staged) = unbounded_channel();
        let watched = Arc::new(Watched {
            inner: hot.clone(),
            stage,
            staged: sender,
        });
        let cold_mem = Arc::new(MemoryBackend::with_clock(clock.clone()));
        let cold = Arc::new(GateBackend::new(cold_mem.clone()));
        let mut config = ProxyConfig::new("p1", BUDGET, clock.clone());
        config.mono = mono.clone();
        let proxy = Proxy::open(watched, cold.clone(), config).await.unwrap();
        let until = crate::Clock::now(&*mono) + 600_000;
        proxy.inner.heartbeat.deadline.extend_to(until);
        Self {
            dir,
            clock,
            hot,
            cold_mem,
            cold,
            proxy: Arc::new(proxy),
            staged,
        }
    }

    /// Starts a streamed put of `key` with `body`.
    fn put(
        &self,
        key: &'static str,
        body: PartBody<'static>,
    ) -> tokio::task::JoinHandle<Result<(), Error>> {
        let proxy = Arc::clone(&self.proxy);
        tokio::spawn(async move { proxy.put_stream(key, None, body).await })
    }

    /// The names of the temporary files in the hot tier's directory.
    fn temps(&self) -> Vec<String> {
        let names = std::fs::read_dir(self.dir.path()).unwrap();
        let names = names.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned());
        names.filter(|name| name.starts_with(".tmp-")).collect()
    }

    async fn shape(
        &self,
        key: &str,
    ) -> Option<(
        crate::entry::EntryOp,
        crate::entry::EntryState,
        Option<String>,
    )> {
        let entries = Entries::new(self.hot.clone(), "other", self.clock.clone());
        let seen = entries.read(key).await.unwrap()?;
        Some((seen.entry.op, seen.entry.st, seen.entry.owner))
    }
}

/// Asserts that the body of a streamed put is written and synced to the hot tier while the cold
/// tier's head of the key is still unanswered, that nothing is visible under the key until that
/// head has answered, and that the put then lands the staged body as the object with its entry
/// pending. Before this change the body was read only after the head had answered, so the staged
/// write never ended while the head was held, and the test was stopped by the runner's hang guard.
#[tokio::test]
async fn a_streamed_put_writes_its_body_while_the_cold_tier_is_asked() {
    let mut rig = StageRig::new(Stage::Report).await;
    let head = rig.cold.gate(Op::Head, "k", Phase::Pre);
    let put = rig.put("k", chunks(&["ab", "cd"]));
    head.parked().await;
    assert_eq!(rig.staged.recv().await, Some(Ok(())));
    assert_eq!(rig.temps().len(), 1);
    assert_eq!(
        rig.hot.head("k").await,
        Err(Error::NotFound("k".to_owned()))
    );

    assert!(head.release());
    put.await.unwrap().unwrap();
    assert_eq!(rig.hot.get("k", None).await.unwrap(), "abcd");
    assert_eq!(rig.shape("k").await, pending());
    assert_eq!(rig.temps(), Vec::<String>::new());
}

/// Asserts that a put whose key the cold tier holds is refused once the cold tier's head has
/// answered, after its body was staged: the staged file is removed, nothing is made in the hot
/// tier, and the entry is gone.
#[tokio::test]
async fn a_put_the_cold_tier_refuses_drops_its_staged_body() {
    let mut rig = StageRig::new(Stage::Report).await;
    rig.cold_mem.put("k", body("old")).await.unwrap();
    let head = rig.cold.gate(Op::Head, "k", Phase::Pre);
    let put = rig.put("k", chunks(&["new"]));
    head.parked().await;
    assert_eq!(rig.staged.recv().await, Some(Ok(())));

    assert!(head.release());
    assert_eq!(
        put.await.unwrap(),
        Err(Error::AlreadyExists("k".to_owned()))
    );
    assert_eq!(
        rig.hot.head("k").await,
        Err(Error::NotFound("k".to_owned()))
    );
    assert_eq!(rig.temps(), Vec::<String>::new());
    assert_eq!(rig.shape("k").await, None);
}

/// Asserts that a body that fails while the tiers are asked is answered only once they have
/// answered: with the body's error when neither holds the key, and with "exists" when the cold
/// tier does, as when the body was read after the check. Either way nothing is left.
#[tokio::test]
async fn a_body_that_fails_while_the_tiers_are_asked_waits_for_their_answer() {
    let broken = Error::Other("the client went away".to_owned());
    for (cold_holds, answer) in [
        (false, Err(broken.clone())),
        (true, Err(Error::AlreadyExists("k".to_owned()))),
    ] {
        let mut rig = StageRig::new(Stage::Report).await;
        if cold_holds {
            rig.cold_mem.put("k", body("old")).await.unwrap();
        }
        let head = rig.cold.gate(Op::Head, "k", Phase::Pre);
        let failing: PartBody<'static> = stream::iter(vec![Err(broken.clone())]).boxed();
        let put = rig.put("k", failing);
        head.parked().await;
        assert_eq!(rig.staged.recv().await, Some(Err(broken.clone())));

        assert!(head.release());
        assert_eq!(put.await.unwrap(), answer);
        assert_eq!(
            rig.hot.head("k").await,
            Err(Error::NotFound("k".to_owned()))
        );
        assert_eq!(rig.temps(), Vec::<String>::new());
        assert_eq!(rig.shape("k").await, None);
    }
}

/// Asserts that a hot tier that is full when it is asked to stage, before it took any of the
/// body, sends the whole body to the cold tier once the tiers were found not to hold the key,
/// and that the put is acknowledged with its entry pending.
#[tokio::test]
async fn a_hot_tier_full_when_staging_sends_the_body_to_the_cold_tier() {
    let rig = StageRig::new(Stage::Full).await;
    let put = rig.put("k", chunks(&["ab", "cd"]));
    put.await.unwrap().unwrap();
    assert_eq!(rig.cold_mem.get("k", None).await.unwrap(), "abcd");
    assert_eq!(
        rig.hot.head("k").await,
        Err(Error::NotFound("k".to_owned()))
    );
    assert_eq!(rig.shape("k").await, pending());
}

/// Asserts that a landing told nothing by the check of the tiers (the check ended without a
/// word) is refused, and makes nothing.
#[tokio::test]
async fn a_landing_whose_check_ends_without_a_word_is_refused() {
    let (sender, receiver) = oneshot::channel::<()>();
    drop(sender);
    let passed = Checked(receiver).passed().await;
    let why = "the check of the tiers ended without an answer".to_owned();
    assert!(matches!(passed, Err(Failed::Definite(Error::Other(text))) if text == why));
}

/// Asserts that the answer of a streamed put to the hot tier is the hot tier's: the tag that a
/// head of the object gives, which the S3 front then answers without asking again.
#[tokio::test]
async fn a_streamed_put_to_a_directory_tier_answers_its_tag() {
    let rig = StageRig::new(Stage::Report).await;
    let answer = rig
        .proxy
        .put_stream_answered("k", Some(2), chunks(&["ab"]), false)
        .await
        .unwrap();
    let head = rig.hot.head("k").await.unwrap();
    let expected = PutAnswer {
        tag: head.tag,
        modified: None,
    };
    assert_eq!(answer, Some(expected));
}
