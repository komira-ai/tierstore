//! The claims of a node (slice C1 of `docs/design/write-behind-ownership.md`): the claimable
//! prefixes, the claim object, the answers of a claim, the renewal from memory, the deadline on a
//! clock that counts a suspension, the release, the bound, and what a hand-over passes on.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use serde_json::{Value, json};
use tokio::sync::Barrier;

use super::{
    Answered, Asked, BootClock, ClaimError, ClaimObject, ClaimState, Claims, HandedClaim,
    MAX_CLAIMS, ROUNDS, Unreadable, claim_key, claimable, is_claimable,
};
use crate::faulty::{FaultyBackend, Op};
use crate::{Backend, ByteRange, Clock as _, Error, MemoryBackend, Mono};

const STATE: &str = "state/";
const PREFIX: &str = "wb/t1/";
const MINUTE: u64 = 60_000;

fn k(segments: u32) -> NonZeroU32 {
    NonZeroU32::new(segments).unwrap()
}

/// The claims of the node `node` over `store`, with their deadlines on `boot`.
fn claims_on(node: &str, store: Arc<dyn Backend>, boot: &Arc<Mono>) -> Claims {
    let boot: Arc<dyn crate::Clock> = boot.clone();
    Claims::new(node.to_owned(), Some(STATE.to_owned()), store, boot)
}

/// The store, counting its calls, over memory.
fn store() -> Arc<FaultyBackend> {
    Arc::new(FaultyBackend::new(Arc::new(MemoryBackend::new())))
}

/// The claim object of `prefix` in `store`, as JSON.
async fn stored(store: &dyn Backend, prefix: &str) -> Value {
    let bytes = store.get(&claim_key(STATE, prefix), None).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// The calls the store has had, of every kind.
fn requests(store: &FaultyBackend) -> usize {
    store.call_log().len()
}

/// Asserts that a key's claimable prefix is the policy's prefix and exactly `claim_segments` more
/// segments, each with its `/`: two claimable prefixes never nest, and `is_claimable` says which
/// prefixes are one.
#[test]
fn a_claimable_prefix_is_the_policy_prefix_and_k_segments() {
    assert_eq!(claimable("wb/", k(1), "wb/t1/a"), Some("wb/t1/"));
    assert_eq!(claimable("wb/", k(1), "wb/t1/a/b/c"), Some("wb/t1/"));
    assert_eq!(claimable("wb/", k(2), "wb/t1/s/a"), Some("wb/t1/s/"));
    assert_eq!(claimable("wb/", k(2), "wb/t1/s/a/b"), Some("wb/t1/s/"));
    assert_eq!(claimable("", k(1), "t1/a"), Some("t1/"));
    assert_eq!(
        claimable("wb/", k(1), "other/t1/a"),
        None,
        "not under the policy"
    );
    assert!(is_claimable("wb/", k(1), "wb/t1/"));
    assert!(is_claimable("wb/", k(2), "wb/t1/s/"));
    for not in ["wb/", "wb/t1", "wb/t1/s/", "wb//", "other/t1/", "wb/t1/s"] {
        assert!(!is_claimable("wb/", k(1), not), "{not}");
    }
    assert!(!is_claimable("wb/", k(2), "wb/t1/"));
}

/// Asserts that a key with as many segments below the policy's prefix as `claim_segments`, or
/// fewer, or with an empty segment among them, has no claimable prefix: it is never claimed; and
/// that one segment more, at the boundary, has one.
#[test]
fn a_key_with_too_few_segments_is_never_claimed() {
    for key in ["wb/a", "wb/t1/", "wb/t1", "wb/", "wb//a", "wb/t1/s"] {
        let segments = if key == "wb/t1/s" { k(2) } else { k(1) };
        assert_eq!(claimable("wb/", segments, key), None, "{key}");
    }
    assert_eq!(claimable("wb/", k(2), "wb/t1//a"), None);
    assert_eq!(claimable("wb/", k(2), "wb/t1/s/a"), Some("wb/t1/s/"));
}

/// Asserts the key of a claim object: the SHA-256 of the prefix, as hex, under `claims/`.
#[test]
fn the_claim_object_is_named_by_the_hash_of_its_prefix() {
    assert_eq!(
        claim_key(STATE, "wb/t1/"),
        format!(
            "state/claims/{}",
            hex::encode(<sha2::Sha256 as sha2::Digest>::digest(b"wb/t1/"))
        )
    );
}

/// Asserts that a claim is granted over no object and over a lower generation (writing the object
/// each time), and refused over a higher generation and over the same generation of another node,
/// naming the stored claim and writing nothing.
#[tokio::test]
async fn a_claim_takes_only_a_higher_generation() {
    let store = store();
    let boot = Arc::new(Mono::new());
    let a = claims_on("node-a", store.clone(), &boot);
    let b = claims_on("node-b", store.clone(), &boot);
    assert_eq!(a.claim(PREFIX, Asked::At(3), MINUTE).await.unwrap(), 3);
    let object = stored(store.as_ref(), PREFIX).await;
    assert_eq!(
        object,
        json!({"format": 1, "prefix": PREFIX, "generation": 3, "node": "node-a", "peer": "", "earlier": []})
    );
    for (asked, node) in [(2, &b), (3, &b)] {
        let writes = store.calls(Op::Put) + store.calls(Op::PutIfMatch);
        let refused = node.claim(PREFIX, Asked::At(asked), MINUTE).await;
        let Err(ClaimError::Conflict {
            prefix,
            generation,
            node,
        }) = refused
        else {
            panic!("generation {asked} is refused: {refused:?}");
        };
        assert_eq!(
            (prefix.as_str(), generation, node.as_str()),
            (PREFIX, 3, "node-a")
        );
        assert_eq!(store.calls(Op::Put) + store.calls(Op::PutIfMatch), writes);
    }
    assert_eq!(b.claim(PREFIX, Asked::At(4), MINUTE).await.unwrap(), 4);
    assert_eq!(stored(store.as_ref(), PREFIX).await["node"], "node-b");
    assert_eq!(b.state(PREFIX), (ClaimState::Held, Some(4)));
    assert_eq!(b.answers(), [1, 0, 2]);
    assert_eq!(a.answers(), [1, 0, 0]);
    let refused = ClaimError::Conflict {
        prefix: PREFIX.to_owned(),
        generation: 4,
        node: "node-b".to_owned(),
    };
    assert_eq!(
        refused.to_string(),
        "the claim of wb/t1/ is at generation 4 on node node-b"
    );
}

/// A store whose first two reads of a claim object wait for each other, so that two claims read
/// the same object before either writes.
struct Lockstep {
    inner: MemoryBackend,
    reads: std::sync::atomic::AtomicUsize,
    barrier: Barrier,
}

#[async_trait]
impl Backend for Lockstep {
    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.inner.put(key, body).await
    }

    async fn put_tagged(&self, key: &str, body: Bytes) -> Result<String, Error> {
        self.inner.put_tagged(key, body).await
    }

    async fn put_if_match(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error> {
        self.inner.put_if_match(key, body, etag).await
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error> {
        self.inner.get(key, range).await
    }

    async fn get_tagged(
        &self,
        key: &str,
        range: Option<ByteRange>,
    ) -> Result<(Bytes, String), Error> {
        let read = self.inner.get_tagged(key, range).await;
        let order = std::sync::atomic::Ordering::SeqCst;
        if self.reads.fetch_add(1, order) < 2 {
            self.barrier.wait().await;
        }
        read
    }

    async fn head(&self, key: &str) -> Result<crate::Meta, Error> {
        self.inner.head(key).await
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        self.inner.delete(key).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<crate::Listed>, Error> {
        self.inner.list(prefix).await
    }
}

/// Asserts that two nodes that claim the same generation at once, each having read the object
/// absent (and then the same lower generation), both write, and exactly one wins: the other's
/// create-only write (or `If-Match` write) fails, it reads again, and it is refused, naming the
/// winner.
#[tokio::test]
async fn two_claims_of_one_generation_race_and_one_wins() {
    for lower in [None, Some(1)] {
        let store = Arc::new(Lockstep {
            inner: MemoryBackend::new(),
            reads: 0.into(),
            barrier: Barrier::new(2),
        });
        let boot = Arc::new(Mono::new());
        if let Some(lower) = lower {
            let first = claims_on("node-z", store.clone(), &boot);
            store.reads.store(2, std::sync::atomic::Ordering::SeqCst);
            first.claim(PREFIX, Asked::At(lower), MINUTE).await.unwrap();
            store.reads.store(0, std::sync::atomic::Ordering::SeqCst);
        }
        let a = claims_on("node-a", store.clone(), &boot);
        let b = claims_on("node-b", store.clone(), &boot);
        let (one, two) = tokio::join!(
            a.claim(PREFIX, Asked::At(2), MINUTE),
            b.claim(PREFIX, Asked::At(2), MINUTE)
        );
        let winner = stored(store.as_ref(), PREFIX).await["node"].clone();
        let (won, lost) = if winner == "node-a" {
            (one, two)
        } else {
            (two, one)
        };
        assert_eq!(won.unwrap(), 2, "{lower:?}");
        let Err(ClaimError::Conflict {
            generation, node, ..
        }) = lost
        else {
            panic!("the other is refused: {lost:?}");
        };
        assert_eq!((generation, Value::from(node)), (2, winner));
    }
}

/// Asserts that `next` asks for one more than the stored generation, or 1 over no object.
#[tokio::test]
async fn claim_next_takes_one_more_than_the_stored_generation() {
    let store = store();
    let boot = Arc::new(Mono::new());
    let a = claims_on("node-a", store.clone(), &boot);
    assert_eq!(a.claim(PREFIX, Asked::Next, MINUTE).await.unwrap(), 1);
    let b = claims_on("node-b", store.clone(), &boot);
    assert_eq!(b.claim(PREFIX, Asked::At(7), MINUTE).await.unwrap(), 7);
    assert_eq!(a.claim(PREFIX, Asked::Next, MINUTE).await.unwrap(), 8);
    assert_eq!(stored(store.as_ref(), PREFIX).await["generation"], 8);
}

/// Asserts that `next` on two nodes, one after the other, gives each a claim: the second takes one
/// more than the first. Until its deadline the first still holds its own (slice C1 has no peer
/// channel to tell it).
#[tokio::test]
async fn claim_next_twice_on_two_nodes_gives_both_a_claim() {
    let store = store();
    let boot = Arc::new(Mono::new());
    let a = claims_on("node-a", store.clone(), &boot);
    let b = claims_on("node-b", store.clone(), &boot);
    assert_eq!(a.claim(PREFIX, Asked::Next, MINUTE).await.unwrap(), 1);
    assert_eq!(b.claim(PREFIX, Asked::Next, MINUTE).await.unwrap(), 2);
    assert_eq!(a.live(PREFIX), Some(1));
    assert_eq!(b.live(PREFIX), Some(2));
}

/// Asserts that a claim of the generation a node holds live, and a renewal of it, are answered from
/// memory: no request reaches the store, and the deadline moves to now and the new time.
#[tokio::test]
async fn a_renewal_makes_no_request_to_the_upstream() {
    let store = store();
    let boot = Arc::new(Mono::new());
    let a = claims_on("node-a", store.clone(), &boot);
    a.claim(PREFIX, Asked::At(1), MINUTE).await.unwrap();
    let before = requests(&store);
    boot.advance(Duration::from_millis(MINUTE - 1));
    a.renew(PREFIX, 1, MINUTE).unwrap();
    boot.advance(Duration::from_millis(MINUTE - 1));
    assert_eq!(a.claim(PREFIX, Asked::At(1), MINUTE).await.unwrap(), 1);
    boot.advance(Duration::from_millis(MINUTE - 1));
    assert_eq!(a.live(PREFIX), Some(1));
    assert_eq!(requests(&store), before);
    assert_eq!(a.answers(), [1, 2, 0]);
    let Err(ClaimError::NotHeld { held, .. }) = a.renew(PREFIX, 2, MINUTE) else {
        panic!("generation 2 is not held");
    };
    assert_eq!(held, Some(1));
    let none = claims_on("node-b", store.clone(), &boot);
    let refused = none.renew(PREFIX, 1, MINUTE).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "this node does not hold a live claim of wb/t1/ at generation 1"
    );
    assert_eq!(requests(&store), before);
}

/// Asserts that a deadline is on the clock the claims are given, a stepped one here standing for
/// the boot clock: a node whose clock moved past the deadline while nothing ran (a machine that
/// slept) finds its claim lapsed, renews nothing, and claims again by reading the object; and that
/// the machine's boot clock reads.
#[tokio::test]
async fn a_suspended_node_finds_its_claim_expired() {
    let store = store();
    let boot = Arc::new(Mono::new());
    let a = claims_on("node-a", store.clone(), &boot);
    a.claim(PREFIX, Asked::At(1), MINUTE).await.unwrap();
    boot.advance(Duration::from_millis(MINUTE));
    assert_eq!(a.live(PREFIX), None);
    assert_eq!(a.state(PREFIX), (ClaimState::Lapsed, Some(1)));
    assert!(a.renew(PREFIX, 1, MINUTE).is_err());
    let reads = store.calls(Op::Get);
    assert_eq!(a.claim(PREFIX, Asked::At(1), MINUTE).await.unwrap(), 1);
    assert_eq!(
        store.calls(Op::Get),
        reads + 1,
        "a lapsed claim is read again"
    );
    assert_eq!(a.live(PREFIX), Some(1));
    assert!(
        BootClock.now() > 0,
        "the machine's boot clock counts from its start"
    );
}

/// Asserts that a node started again (its claims in memory gone) claims the generation its object
/// holds with no write: the object names this node.
#[tokio::test]
async fn a_restarted_node_reclaims_its_stored_generation_with_no_write() {
    let store = store();
    let boot = Arc::new(Mono::new());
    claims_on("node-a", store.clone(), &boot)
        .claim(PREFIX, Asked::At(5), MINUTE)
        .await
        .unwrap();
    let again = claims_on("node-a", store.clone(), &boot);
    let writes = store.calls(Op::Put) + store.calls(Op::PutIfMatch);
    assert_eq!(again.claim(PREFIX, Asked::At(5), MINUTE).await.unwrap(), 5);
    assert_eq!(store.calls(Op::Put) + store.calls(Op::PutIfMatch), writes);
    assert_eq!(again.live(PREFIX), Some(5));
    assert_eq!(again.answers(), [1, 0, 0]);
}

/// Asserts that a claim object names the peer address of the node that wrote it, and that a node
/// started again at another address claims its stored generation with one write that changes the
/// peer and nothing else, while a node at the same address writes nothing; and that a node that
/// replaces another keeps the replaced node's peer in `earlier`.
#[tokio::test]
async fn a_claim_names_its_peer_and_a_restart_at_another_address_rewrites_it() {
    let store = store();
    let boot = Arc::new(Mono::new());
    let at =
        |node: &str, peer: &str| claims_on(node, store.clone(), &boot).with_peer(peer.to_owned());
    at("node-a", "127.0.0.1:7001")
        .claim(PREFIX, Asked::At(5), MINUTE)
        .await
        .unwrap();
    let object = stored(store.as_ref(), PREFIX).await;
    assert_eq!(object["peer"], "127.0.0.1:7001");

    let writes = || store.calls(Op::Put) + store.calls(Op::PutIfMatch);
    let before = writes();
    let same = at("node-a", "127.0.0.1:7001");
    assert_eq!(same.peer(), "127.0.0.1:7001");
    assert_eq!(same.claim(PREFIX, Asked::At(5), MINUTE).await.unwrap(), 5);
    assert_eq!(writes(), before, "the same address writes nothing");

    let moved = at("node-a", "127.0.0.1:7002");
    assert_eq!(moved.claim(PREFIX, Asked::At(5), MINUTE).await.unwrap(), 5);
    assert_eq!(
        writes(),
        before + 1,
        "another address writes the object once"
    );
    let object = stored(store.as_ref(), PREFIX).await;
    assert_eq!(object["peer"], "127.0.0.1:7002");
    assert_eq!(object["generation"], 5);
    assert_eq!(object["node"], "node-a");

    let taker = at("node-b", "127.0.0.1:7003");
    assert_eq!(taker.claim(PREFIX, Asked::At(6), MINUTE).await.unwrap(), 6);
    let object = stored(store.as_ref(), PREFIX).await;
    assert_eq!(object["peer"], "127.0.0.1:7003");
    assert_eq!(object["earlier"][0]["node"], "node-a");
    assert_eq!(object["earlier"][0]["peer"], "127.0.0.1:7002");
}

/// Asserts that a claim object of a later release, with fields this one does not know at the top
/// and in `earlier`, reads, and that a claim written over it keeps every one of them and the
/// entries of `earlier` it read, adding the claimant it replaces; one of another format, of another prefix or not JSON does not read, is
/// refused and left as it is.
#[tokio::test]
async fn a_claim_object_with_fields_of_a_later_release_reads() {
    let store = store();
    let boot = Arc::new(Mono::new());
    let later = json!({
        "format": 1, "prefix": PREFIX, "generation": 2, "node": "node-b",
        "peer": "peer-of-b", "earlier": [{"node": "node-z", "generation": 1, "hint": [1]}],
        "lease": {"kind": "later"},
    });
    let key = claim_key(STATE, PREFIX);
    store
        .put(&key, Bytes::from(later.to_string()))
        .await
        .unwrap();
    let a = claims_on("node-a", store.clone(), &boot);
    assert_eq!(a.claim(PREFIX, Asked::Next, MINUTE).await.unwrap(), 3);
    let mut wanted = later.clone();
    wanted["generation"] = json!(3);
    wanted["node"] = json!("node-a");
    wanted["peer"] = json!("");
    // Slice C2: the claimant replaced is listed in `earlier`, after the entries already there.
    let replaced = json!({"generation": 2, "node": "node-b", "peer": "peer-of-b"});
    wanted["earlier"].as_array_mut().unwrap().push(replaced);
    assert_eq!(stored(store.as_ref(), PREFIX).await, wanted);

    for (bytes, why) in [
        (
            json!({"format": 2, "prefix": PREFIX, "generation": 9, "node": "x"}).to_string(),
            Unreadable::Format(2),
        ),
        (
            json!({"format": 1, "prefix": "wb/t2/", "generation": 9, "node": "x"}).to_string(),
            Unreadable::Prefix("wb/t2/".to_owned()),
        ),
    ] {
        store.delete(&key).await.unwrap();
        store.put(&key, Bytes::from(bytes.clone())).await.unwrap();
        let refused = a.claim(PREFIX, Asked::At(10), MINUTE).await;
        let Err(ClaimError::Unreadable { why: got, .. }) = refused else {
            panic!("{bytes} does not read: {refused:?}");
        };
        assert_eq!(got, why);
        assert_eq!(store.get(&key, None).await.unwrap(), bytes, "left as it is");
    }
    store.delete(&key).await.unwrap();
    store.put(&key, Bytes::from_static(b"{")).await.unwrap();
    let refused = a.claim(PREFIX, Asked::At(10), MINUTE).await.unwrap_err();
    assert!(
        refused
            .to_string()
            .starts_with(&format!("the claim object {key} does not read, and is left as it is: it is not the JSON of a claim object: ")),
        "{refused}"
    );
    assert_eq!(
        Unreadable::Format(2).to_string(),
        "it is of format 2, and this release reads format 1"
    );
    assert_eq!(
        Unreadable::Prefix("p/".into()).to_string(),
        "it is the claim of \"p/\""
    );
}

/// Asserts what a claim answers when the store fails a read or a write (the store's error, and
/// nothing held), and on a node with no `state_prefix` (no claim at all).
#[tokio::test]
async fn a_claim_the_store_fails_holds_nothing() {
    let store = store();
    let boot = Arc::new(Mono::new());
    let a = claims_on("node-a", store.clone(), &boot);
    store.fail_next(Op::Get, 1);
    let read = a.claim(PREFIX, Asked::At(1), MINUTE).await.unwrap_err();
    assert!(matches!(read, ClaimError::Store { .. }), "{read:?}");
    store.fail_next(Op::Put, 1);
    let written = a.claim(PREFIX, Asked::At(1), MINUTE).await.unwrap_err();
    let ClaimError::Store { key, .. } = &written else {
        panic!("{written:?}");
    };
    assert_eq!(key, &claim_key(STATE, PREFIX));
    assert!(
        written
            .to_string()
            .starts_with(&format!("the claim object {key}: "))
    );
    assert_eq!(a.live(PREFIX), None);
    assert_eq!(a.state(PREFIX), (ClaimState::None, None));

    let boot_clock: Arc<dyn crate::Clock> = boot.clone();
    let without = Claims::new("node-a".to_owned(), None, store.clone(), boot_clock);
    let refused = without
        .claim(PREFIX, Asked::At(1), MINUTE)
        .await
        .unwrap_err();
    assert_eq!(
        refused.to_string(),
        "this node has no outbox.state_prefix to keep its claims under"
    );
}

/// A store whose object changes under every write: each write of a claim finds another object,
/// or, with `gone`, each create finds no bucket to write in and each `If-Match` write finds the
/// object deleted (both `NotFound`). It counts the writes.
pub(super) struct Shifting {
    inner: MemoryBackend,
    gone: bool,
    writes: AtomicUsize,
}

impl Shifting {
    pub(super) fn new(gone: bool) -> Self {
        Self {
            inner: MemoryBackend::new(),
            gone,
            writes: AtomicUsize::new(0),
        }
    }

    pub(super) fn writes(&self) -> usize {
        self.writes.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Backend for Shifting {
    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.inner.put(key, body).await
    }

    async fn put_tagged(&self, key: &str, _body: Bytes) -> Result<String, Error> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        if self.gone {
            return Err(Error::NotFound(key.to_owned()));
        }
        Err(Error::AlreadyExists(key.to_owned()))
    }

    async fn put_if_match(&self, key: &str, _body: Bytes, _etag: &str) -> Result<String, Error> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        if self.gone {
            return Err(Error::NotFound(key.to_owned()));
        }
        Err(Error::PreconditionFailed(key.to_owned()))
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

    async fn head(&self, key: &str) -> Result<crate::Meta, Error> {
        self.inner.head(key).await
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        self.inner.delete(key).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<crate::Listed>, Error> {
        self.inner.list(prefix).await
    }
}

/// Asserts that a claim whose object changes under each of its writes gives up after
/// [`ROUNDS`] writes, holding nothing, whether the object was absent (each create finds one) or
/// not (each `If-Match` finds another).
#[tokio::test]
async fn a_claim_whose_object_never_settles_gives_up() {
    let store = Arc::new(Shifting::new(false));
    let boot = Arc::new(Mono::new());
    let a = claims_on("node-a", store.clone(), &boot);
    let refused = a.claim(PREFIX, Asked::At(1), MINUTE).await.unwrap_err();
    assert_eq!(
        refused.to_string(),
        format!("the claim object of wb/t1/ changed under each of {ROUNDS} writes; retry")
    );
    assert_eq!(store.writes(), ROUNDS);
    let object = ClaimObject::next(None, PREFIX, 1, "node-b", "");
    let key = claim_key(STATE, PREFIX);
    store.put(&key, Bytes::from(object.bytes())).await.unwrap();
    let refused = a.claim(PREFIX, Asked::At(2), MINUTE).await.unwrap_err();
    assert!(matches!(refused, ClaimError::Unsettled(_)), "{refused:?}");
    assert_eq!(store.writes(), 2 * ROUNDS);
    assert_eq!(a.state(PREFIX), (ClaimState::None, None));
}

/// Asserts that a create of the claim object answered `NotFound` (no bucket to write in) is the
/// store's error at once, not a race to read again: one write, and nothing held. An `If-Match`
/// write answered `NotFound` is a race (the object was deleted since the read): it reads again,
/// up to [`ROUNDS`] writes.
#[tokio::test]
async fn a_create_the_store_answers_not_found_is_its_error() {
    let store = Arc::new(Shifting::new(true));
    let boot = Arc::new(Mono::new());
    let a = claims_on("node-a", store.clone(), &boot);
    let refused = a.claim(PREFIX, Asked::At(1), MINUTE).await.unwrap_err();
    let ClaimError::Store { key, error } = &refused else {
        panic!("{refused:?}");
    };
    assert_eq!(key, &claim_key(STATE, PREFIX));
    assert!(matches!(error, Error::NotFound(_)), "{error:?}");
    assert_eq!(store.writes(), 1);
    assert_eq!(a.state(PREFIX), (ClaimState::None, None));
    let object = ClaimObject::next(None, PREFIX, 1, "node-b", "");
    let key = claim_key(STATE, PREFIX);
    store.put(&key, Bytes::from(object.bytes())).await.unwrap();
    let refused = a.claim(PREFIX, Asked::At(2), MINUTE).await.unwrap_err();
    assert!(matches!(refused, ClaimError::Unsettled(_)), "{refused:?}");
    assert_eq!(store.writes(), 1 + ROUNDS);
    assert_eq!(a.state(PREFIX), (ClaimState::None, None));
}

/// A store over memory whose reads take `STEP` milliseconds of `boot`'s time.
struct Slow {
    inner: MemoryBackend,
    boot: Arc<Mono>,
}

/// How long a read of [`Slow`] takes.
const STEP: u64 = 30_000;

#[async_trait]
impl Backend for Slow {
    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.inner.put(key, body).await
    }

    async fn put_tagged(&self, key: &str, body: Bytes) -> Result<String, Error> {
        self.inner.put_tagged(key, body).await
    }

    async fn put_if_match(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error> {
        self.inner.put_if_match(key, body, etag).await
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error> {
        self.inner.get(key, range).await
    }

    async fn get_tagged(
        &self,
        key: &str,
        range: Option<ByteRange>,
    ) -> Result<(Bytes, String), Error> {
        self.boot.advance(Duration::from_millis(STEP));
        self.inner.get_tagged(key, range).await
    }

    async fn head(&self, key: &str) -> Result<crate::Meta, Error> {
        self.inner.head(key).await
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        self.inner.delete(key).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<crate::Listed>, Error> {
        self.inner.list(prefix).await
    }
}

/// Asserts that a claim's deadline counts from the call, not from the store's answer: a claim for
/// a minute whose read takes half of it has lapsed a minute after the call, as the application
/// that sent it counts.
#[tokio::test]
async fn a_claims_deadline_counts_from_the_call() {
    let boot = Arc::new(Mono::new());
    let store = Arc::new(Slow {
        inner: MemoryBackend::new(),
        boot: Arc::clone(&boot),
    });
    let a = claims_on("node-a", store, &boot);
    assert_eq!(a.claim(PREFIX, Asked::At(1), MINUTE).await.unwrap(), 1);
    assert_eq!(a.live(PREFIX), Some(1));
    boot.advance(Duration::from_millis(MINUTE - STEP - 1));
    assert_eq!(a.live(PREFIX), Some(1), "a millisecond before the minute");
    boot.advance(Duration::from_millis(1));
    assert_eq!(a.live(PREFIX), None, "a minute after the call");
}

/// Asserts the release: it ends a claim at once, live or lapsed, with no request; a release of a
/// claim the node does not hold, or released, is done; one of another generation than the node
/// holds is refused.
#[tokio::test]
async fn a_release_ends_the_claim_at_once() {
    let store = store();
    let boot = Arc::new(Mono::new());
    let a = claims_on("node-a", store.clone(), &boot);
    a.release(PREFIX, 1).unwrap();
    a.claim(PREFIX, Asked::At(2), MINUTE).await.unwrap();
    let before = requests(&store);
    let Err(ClaimError::NotHeld { held, .. }) = a.release(PREFIX, 1) else {
        panic!("generation 1 is not held");
    };
    assert_eq!(held, Some(2));
    a.release(PREFIX, 2).unwrap();
    assert_eq!(a.live(PREFIX), None);
    assert_eq!(a.state(PREFIX), (ClaimState::Released, Some(2)));
    a.release(PREFIX, 2).unwrap();
    a.release(PREFIX, 3).unwrap();
    assert_eq!(requests(&store), before);
    assert!(a.renew(PREFIX, 2, MINUTE).is_err());
    assert_eq!(a.states(), vec![(PREFIX.to_owned(), ClaimState::Released)]);
    let words: Vec<&str> = [
        ClaimState::Held,
        ClaimState::Lapsed,
        ClaimState::Released,
        ClaimState::None,
    ]
    .iter()
    .map(|state| state.label())
    .collect();
    assert_eq!(words, ["held", "lapsed", "released", "none"]);
}

/// Asserts the bound: a node holds at most [`MAX_CLAIMS`] claims; past it a new claim first drops
/// the lapsed and the released ones, and is refused when that leaves no room. A claim it holds
/// already is not refused, and a hand-over at the bound still takes a claim of a prefix it holds.
#[tokio::test]
async fn a_node_holds_at_most_max_claims() {
    let store = store();
    let boot = Arc::new(Mono::new());
    let a = claims_on("node-a", store.clone(), &boot);
    let handed: Vec<HandedClaim> = (0..MAX_CLAIMS)
        .map(|at| HandedClaim {
            prefix: format!("wb/p{at}/"),
            generation: 1,
            until: MINUTE,
        })
        .collect();
    a.adopt(handed);
    assert_eq!(a.handed().len(), MAX_CLAIMS);
    let refused = a.claim(PREFIX, Asked::At(1), MINUTE).await.unwrap_err();
    assert_eq!(
        refused.to_string(),
        format!("this node holds {MAX_CLAIMS} claims, the most it holds; release one")
    );
    assert_eq!(a.claim("wb/p0/", Asked::At(1), MINUTE).await.unwrap(), 1);
    a.release("wb/p1/", 1).unwrap();
    assert_eq!(a.claim(PREFIX, Asked::At(1), MINUTE).await.unwrap(), 1);
    assert_eq!(a.state("wb/p1/"), (ClaimState::None, None), "dropped");
    let more = vec![HandedClaim {
        prefix: "wb/more/".to_owned(),
        generation: 1,
        until: MINUTE,
    }];
    a.adopt(more);
    assert_eq!(a.state("wb/more/"), (ClaimState::None, None), "no room");
    let again = vec![HandedClaim {
        prefix: "wb/p2/".to_owned(),
        generation: 3,
        until: MINUTE,
    }];
    a.adopt(again);
    assert_eq!(
        a.state("wb/p2/"),
        (ClaimState::Held, Some(3)),
        "held already"
    );
}

/// Asserts what a hand-over passes on and takes: the live claims with their deadlines; a lapsed
/// or released claim is not passed on (`wb/short/` once its deadline came), and one whose deadline
/// passed meanwhile is not taken.
#[tokio::test]
async fn the_live_claims_are_handed_on_with_their_deadlines() {
    let store = store();
    let boot = Arc::new(Mono::new());
    let a = claims_on("node-a", store.clone(), &boot);
    a.claim("wb/live/", Asked::At(4), MINUTE).await.unwrap();
    a.claim("wb/short/", Asked::At(1), 10).await.unwrap();
    a.claim("wb/gone/", Asked::At(1), MINUTE).await.unwrap();
    a.release("wb/gone/", 1).unwrap();
    boot.advance(Duration::from_millis(5));
    let handed = a.handed();
    assert_eq!(
        handed,
        vec![
            HandedClaim {
                prefix: "wb/live/".to_owned(),
                generation: 4,
                until: MINUTE,
            },
            HandedClaim {
                prefix: "wb/short/".to_owned(),
                generation: 1,
                until: 10,
            },
        ]
    );
    boot.advance(Duration::from_millis(5));
    let prefixes: Vec<String> = a.handed().into_iter().map(|claim| claim.prefix).collect();
    assert_eq!(prefixes, ["wb/live/"], "wb/short/ lapsed");
    let b = claims_on("node-a", store.clone(), &boot);
    b.adopt(handed);
    assert_eq!(b.live("wb/live/"), Some(4));
    assert_eq!(b.state("wb/short/"), (ClaimState::None, None));
    boot.advance(Duration::from_millis(MINUTE - 10));
    assert_eq!(b.live("wb/live/"), None, "the deadline came with it");
    assert_eq!(
        Answered::ALL.map(Answered::label),
        ["granted", "renewed", "refused"]
    );
}
