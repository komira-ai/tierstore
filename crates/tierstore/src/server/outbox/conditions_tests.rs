//! The probe of the conditions at the start of a node whose open prefixes have claim segments
//! (`docs/design/write-behind-ownership.md` 5.2): which condition each answer of a store names,
//! and how a store that lacks one ends the start of a cache.

use std::num::NonZeroU32;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use objstore_s3::s3::fake::FakeS3;
use tierstore_limits::Manager;

use super::conditions::{MissingCondition, probe_conditions};
use super::node::{OpenPrefix, OutboxSettings};
use crate::s3::Capabilities;
use crate::server::local_cache::testing::Rig;
use crate::server::testing::live_proxy;
use crate::{
    Backend, ByteRange, Error, FaultyBackend, Listed, MemoryBackend, Meta, Op, PartBody, Proxy,
    ProxyConfig, PutCondition, S3Backend, TestClock,
};

/// The probe object of the node `node-a`, under the state prefix `state/`.
const KEY: &str = "state/probe/node-a";

/// What a store of a case does wrong, besides what the case's `FaultyBackend` injects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Quirk {
    /// Nothing: it does every condition.
    Honest,
    /// A put on a tag (`If-Match`) replaces the object whatever its tag.
    PutIgnoresIfMatch,
    /// It keeps no generation: `put_stream_generation` is refused.
    NoGenerations,
    /// A put of a generation with `If-None-Match: *` replaces an object that is there.
    ReplacesOnAbsent,
    /// A put of a generation with `If-None-Match: *` fails.
    AbsentFails,
    /// A put of a generation on a tag fails.
    TagFails,
    /// A HEAD does not give the generation back.
    NoMetadata,
    /// A HEAD gives another generation than the one written.
    WrongGeneration,
    /// A put of a generation on a tag replaces the object whatever its tag.
    TagIgnored,
    /// A put of a generation on a tag other than the object's fails with an error of its own, not
    /// the refusal of the tag.
    OtherTagFails,
    /// A DELETE on a tag deletes whatever the tag.
    DeleteIgnoresTag,
    /// A DELETE on another tag deletes the object, and says the tag was not its.
    DeleteRemovesThenRefuses,
}

/// A store in memory that does every condition, but for what its quirk says.
struct Store {
    memory: MemoryBackend,
    quirk: Quirk,
}

impl Store {
    fn new(quirk: Quirk) -> Self {
        Self {
            memory: MemoryBackend::new(),
            quirk,
        }
    }

    /// The tag of the object of `key`.
    async fn tag_of(&self, key: &str) -> Result<String, Error> {
        Ok(self.memory.head(key).await?.tag)
    }
}

fn down() -> Error {
    Error::Unavailable("down".to_owned())
}

#[async_trait]
impl Backend for Store {
    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.memory.put(key, body).await
    }

    async fn put_tagged(&self, key: &str, body: Bytes) -> Result<String, Error> {
        self.memory.put_tagged(key, body).await
    }

    async fn put_if_match(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error> {
        if self.quirk == Quirk::PutIgnoresIfMatch {
            let current = self.tag_of(key).await?;
            return self.memory.put_if_match(key, body, &current).await;
        }
        self.memory.put_if_match(key, body, etag).await
    }

    async fn put_stream_generation(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        condition: PutCondition<'_>,
        generation: u64,
    ) -> Result<String, Error> {
        let current = self.tag_of(key).await.ok();
        let condition = match (self.quirk, condition, &current) {
            (Quirk::NoGenerations, _, _) => {
                let why = "put_stream_generation: this store keeps no metadata";
                return Err(Error::Unsupported(why.to_owned()));
            }
            (Quirk::AbsentFails, PutCondition::Absent, _)
            | (Quirk::TagFails, PutCondition::Tag(_), _) => return Err(down()),
            (Quirk::OtherTagFails, PutCondition::Tag(tag), Some(current))
                if tag != current.as_str() =>
            {
                return Err(down());
            }
            (Quirk::ReplacesOnAbsent, PutCondition::Absent, Some(_)) => {
                self.memory.delete(key).await?;
                PutCondition::Absent
            }
            (Quirk::TagIgnored, PutCondition::Tag(_), Some(current)) => {
                PutCondition::Tag(current.as_str())
            }
            (_, condition, _) => condition,
        };
        let put = self
            .memory
            .put_stream_generation(key, len, body, condition, generation);
        put.await
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error> {
        self.memory.get(key, range).await
    }

    async fn head(&self, key: &str) -> Result<Meta, Error> {
        let mut meta = self.memory.head(key).await?;
        match self.quirk {
            Quirk::NoMetadata => meta.generation = None,
            Quirk::WrongGeneration => meta.generation = Some(7),
            _ => {}
        }
        Ok(meta)
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        self.memory.delete(key).await
    }

    fn deletes_conditionally(&self) -> bool {
        true
    }

    async fn delete_if_match(&self, key: &str, etag: &str) -> Result<(), Error> {
        let current = self.tag_of(key).await?;
        match self.quirk {
            Quirk::DeleteIgnoresTag => self.memory.delete_if_match(key, &current).await,
            Quirk::DeleteRemovesThenRefuses if current != etag => {
                self.memory.delete(key).await?;
                Err(Error::PreconditionFailed(key.to_owned()))
            }
            _ => self.memory.delete_if_match(key, etag).await,
        }
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Listed>, Error> {
        self.memory.list(prefix).await
    }
}

/// What the probe says of a store of `quirk` that fails as `fault` says; and the probe object is
/// not left, whatever it said.
async fn probed(quirk: Quirk, fault: Fault) -> Result<(), MissingCondition> {
    let store = Arc::new(Store::new(quirk));
    let faulty = FaultyBackend::new(store.clone());
    fault.plan(&faulty);
    let said = probe_conditions(&faulty, KEY).await;
    let left = store.memory.head(KEY).await;
    assert!(
        matches!(left, Err(Error::NotFound(_))),
        "{quirk:?}: {left:?}"
    );
    said
}

/// The failures a case plans on the store, beside its quirk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    /// None.
    Nothing,
    /// The first put (the claim object's own create) fails.
    FirstPut,
    /// The first put on a tag (the claim object's own replace) fails with an error of its own.
    FirstPutOnTag,
    /// The first HEAD (of the generation) fails.
    FirstHead,
    /// The first DELETE on a tag fails with `NotFound`.
    FirstDeleteOnTag,
    /// The first DELETE on a tag is refused, as another tag is, and the second fails.
    SecondDeleteOnTag,
}

impl Fault {
    fn plan(self, store: &FaultyBackend) {
        match self {
            Self::Nothing => {}
            Self::FirstPut => store.fail_next_on(Op::Put, KEY, down()),
            Self::FirstPutOnTag => {
                let error = Error::Other("no If-Match".to_owned());
                store.fail_next_on(Op::PutIfMatch, KEY, error);
            }
            Self::FirstHead => store.fail_next_on(Op::Head, KEY, down()),
            Self::FirstDeleteOnTag => {
                let error = Error::NotFound(KEY.to_owned());
                store.fail_next_on(Op::DeleteIfMatch, KEY, error);
            }
            Self::SecondDeleteOnTag => {
                let refused = Error::PreconditionFailed(KEY.to_owned());
                store.fail_next_on(Op::DeleteIfMatch, KEY, refused);
                store.fail_next_on(Op::DeleteIfMatch, KEY, down());
            }
        }
    }
}

/// Asserts that the probe names, with the store's answer, the one condition a store lacks: a store
/// that refuses `put_stream_generation`, one that does not keep the generation, one that ignores
/// `If-None-Match` or `If-Match` on a PUT, one whose deletes send no `If-Match` and one that
/// ignores it, and each answer of a store that is not the one of a store that does the condition;
/// that a store with every condition passes and leaves no probe object, nor does one that fails,
/// and that a probe object a start left is no hindrance; that over the two-tier proxy, which
/// refuses `If-Match` on a PUT whatever the policy's writes are, the probe names `IfMatchOnPut`,
/// for the claim objects; and that `open_outbox` over a store that lacks one fails the start of
/// the cache naming it and attaches no outbox, where one that has them all opens it, and one with
/// no `state_prefix` to put the probe under is not asked.
#[tokio::test]
async fn an_upstream_without_the_conditions_refuses_the_policy_at_start() {
    assert_eq!(probed(Quirk::Honest, Fault::Nothing).await, Ok(()));

    let cases = [
        (
            Quirk::Honest,
            Fault::FirstPut,
            MissingCondition::IfNoneMatchOnPut("backend unavailable: down".to_owned()),
        ),
        (
            Quirk::PutIgnoresIfMatch,
            Fault::Nothing,
            MissingCondition::IfMatchOnPut("it replaced the probe object".to_owned()),
        ),
        (
            Quirk::Honest,
            Fault::FirstPutOnTag,
            MissingCondition::IfMatchOnPut("backend error: no If-Match".to_owned()),
        ),
        (
            Quirk::NoGenerations,
            Fault::Nothing,
            MissingCondition::GenerationMetadata(
                "not supported: put_stream_generation: this store keeps no metadata".to_owned(),
            ),
        ),
        (
            Quirk::ReplacesOnAbsent,
            Fault::Nothing,
            MissingCondition::IfNoneMatchOnPut("it replaced the probe object".to_owned()),
        ),
        (
            Quirk::AbsentFails,
            Fault::Nothing,
            MissingCondition::IfNoneMatchOnPut("backend unavailable: down".to_owned()),
        ),
        (
            Quirk::TagFails,
            Fault::Nothing,
            MissingCondition::GenerationMetadata("backend unavailable: down".to_owned()),
        ),
        (
            Quirk::NoMetadata,
            Fault::Nothing,
            MissingCondition::GenerationMetadata(
                "a HEAD of an object written at generation 1 shows none".to_owned(),
            ),
        ),
        (
            Quirk::WrongGeneration,
            Fault::Nothing,
            MissingCondition::GenerationMetadata(
                "a HEAD of an object written at generation 1 shows 7".to_owned(),
            ),
        ),
        (
            Quirk::Honest,
            Fault::FirstHead,
            MissingCondition::GenerationMetadata("backend unavailable: down".to_owned()),
        ),
        (
            Quirk::TagIgnored,
            Fault::Nothing,
            MissingCondition::IfMatchOnPut("it replaced the probe object".to_owned()),
        ),
        (
            Quirk::OtherTagFails,
            Fault::Nothing,
            MissingCondition::IfMatchOnPut("backend unavailable: down".to_owned()),
        ),
        (
            Quirk::DeleteIgnoresTag,
            Fault::Nothing,
            MissingCondition::IfMatchOnDelete("it deleted the probe object".to_owned()),
        ),
        (
            Quirk::Honest,
            Fault::FirstDeleteOnTag,
            MissingCondition::IfMatchOnDelete(format!("object {KEY} not found")),
        ),
        (
            Quirk::DeleteRemovesThenRefuses,
            Fault::Nothing,
            MissingCondition::IfMatchOnDelete(format!(
                "the probe object is not there after a refused DELETE: object {KEY} not found"
            )),
        ),
        (
            Quirk::Honest,
            Fault::SecondDeleteOnTag,
            MissingCondition::IfMatchOnDelete("backend unavailable: down".to_owned()),
        ),
    ];
    for (quirk, fault, expected) in cases {
        let said = probed(quirk, fault).await;
        assert_eq!(said, Err(expected), "{quirk:?} {fault:?}");
    }

    // A store whose DELETE sends no `If-Match`.
    let store = Arc::new(Store::new(Quirk::Honest));
    let faulty = FaultyBackend::new(store.clone()).without_conditional_delete();
    assert_eq!(
        probe_conditions(&faulty, KEY).await,
        Err(MissingCondition::IfMatchOnDelete(
            "its DELETE does not send If-Match".to_owned()
        ))
    );
    assert!(store.memory.head(KEY).await.is_err());

    // A probe object a start left is deleted first, and the probe leaves none.
    let store = Arc::new(Store::new(Quirk::Honest));
    store
        .memory
        .put(KEY, Bytes::from_static(b"left"))
        .await
        .unwrap();
    assert_eq!(
        probe_conditions(&FaultyBackend::new(store.clone()), KEY).await,
        Ok(())
    );
    assert!(store.memory.head(KEY).await.is_err());

    // The texts of the four conditions, which the start prints.
    let said = [
        (
            MissingCondition::IfMatchOnPut("a".to_owned()),
            "the upstream does not refuse a PUT whose If-Match names another tag, as the claim \
             objects need: a",
        ),
        (
            MissingCondition::IfNoneMatchOnPut("b".to_owned()),
            "the upstream does not refuse a PUT with If-None-Match: * of a key that has an \
             object: b",
        ),
        (
            MissingCondition::GenerationMetadata("c".to_owned()),
            "the upstream does not keep the generation of an object \
             (x-amz-meta-tierstore-generation): c",
        ),
        (
            MissingCondition::IfMatchOnDelete("d".to_owned()),
            "the upstream does not refuse a DELETE whose If-Match names another tag: d",
        ),
    ];
    for (condition, text) in said {
        assert_eq!(condition.to_string(), text);
    }

    // The two-tier proxy refuses `If-Match` on a PUT of an object, so it cannot serve the claim
    // objects, whatever its policy's writes are.
    let (hot, cold) = (
        Arc::new(MemoryBackend::new()),
        Arc::new(MemoryBackend::new()),
    );
    let config = ProxyConfig::new("p1", 1000, Arc::new(TestClock::new()));
    let proxy: Proxy = live_proxy(hot, cold, config).await.unwrap();
    assert_eq!(
        probe_conditions(&proxy, KEY).await,
        Err(MissingCondition::IfMatchOnPut(format!(
            "backend error: the proxy does not replace {KEY}"
        )))
    );
    assert!(
        proxy.head(KEY).await.is_err(),
        "the probe object is left in the proxy"
    );

    // The start of a cache: the outbox of a store that lacks a condition does not open.
    let claiming = |name: &str, state: Option<&str>| {
        Rig::with(name, |config| {
            config.write_through = true;
            let mut settings = OutboxSettings::at(config.path.with_file_name("outbox"), 1 << 30);
            settings.open = vec![OpenPrefix {
                prefix: "wb/".to_owned(),
                order: None,
                claim_segments: NonZeroU32::new(1),
            }];
            settings.state_prefix = state.map(str::to_owned);
            config.outbox = Some(settings);
        })
    };
    let rig = claiming("tsoutbox-conditions-refused", Some("state/"));
    let error = Error::Other("no If-Match".to_owned());
    rig.upstream
        .fail_next_on(Op::PutIfMatch, "state/probe/", error);
    let cache = rig.locked();
    let refused = cache.open_outbox(Manager::unlimited()).await.unwrap_err();
    assert_eq!(
        refused.to_string(),
        "outbox: a prefix with claim segments needs a condition the upstream does not do: the \
         upstream does not refuse a PUT whose If-Match names another tag, as the claim objects \
         need: backend error: no If-Match"
    );
    assert!(cache.outbox().is_none());
    let left = rig.tamper.memory.list("state/probe/").await.unwrap();
    assert!(left.is_empty(), "the probe object is left: {left:?}");
    // At a first start the probe is named by a nonce, and makes no id in the outbox directory.
    let outbox = rig.config.path.with_file_name("outbox");
    assert!(!outbox.join("node").exists(), "a refused start made an id");

    let rig = claiming("tsoutbox-conditions-met", Some("state/"));
    let cache = rig.locked();
    cache.open_outbox(Manager::unlimited()).await.unwrap();
    assert!(cache.outbox().is_some());
    let left = rig.tamper.memory.list("state/probe/").await.unwrap();
    assert!(left.is_empty(), "the probe object is left: {left:?}");

    // A node whose outbox directory keeps its id names the probe object by it.
    let rig = claiming("tsoutbox-conditions-named", Some("state/"));
    let id = "0123456789abcdef0123456789abcdef";
    let outbox = rig.config.path.with_file_name("outbox");
    std::fs::create_dir_all(&outbox).unwrap();
    std::fs::write(outbox.join("node"), format!("{id}\n")).unwrap();
    let cache = rig.locked();
    cache.open_outbox(Manager::unlimited()).await.unwrap();
    let probe = format!("state/probe/{id}");
    let log = rig.upstream.call_log();
    assert!(log.iter().any(|(_, key)| *key == probe), "{log:?}");
    assert!(
        log.iter()
            .all(|(_, key)| !key.starts_with("state/probe/") || *key == probe),
        "{log:?}"
    );
    let left = rig.tamper.memory.list("state/probe/").await.unwrap();
    assert!(left.is_empty(), "the probe object is left: {left:?}");

    let rig = claiming("tsoutbox-conditions-no-state", None);
    let cache = rig.locked();
    cache.open_outbox(Manager::unlimited()).await.unwrap();
    assert!(cache.outbox().is_some());
    let log = rig.upstream.call_log();
    assert!(
        log.iter().all(|(_, key)| !key.contains("probe/")),
        "{log:?}"
    );
}

/// Asserts that a store over S3 (a fake service) that does every condition passes the probe, with
/// the generation kept in the object's metadata and read back by a HEAD, and leaves no object.
#[tokio::test]
async fn a_store_over_s3_with_every_condition_passes_the_probe_and_keeps_nothing() {
    let s3 = FakeS3::start().await;
    let capabilities = Capabilities {
        conditional_put: true,
        ..Capabilities::default()
    };
    let backend = S3Backend::new(s3.config(capabilities))
        .unwrap()
        .with_conditional_delete(true);
    assert_eq!(probe_conditions(&backend, KEY).await, Ok(()));
    assert_eq!(s3.keys(), Vec::<String>::new());
}
