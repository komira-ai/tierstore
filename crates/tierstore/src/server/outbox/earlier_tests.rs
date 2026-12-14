//! The earlier claimants of a claim object (slice C2 of `docs/design/write-behind-ownership.md`,
//! 4.4 and 7): a claim moves the claimant it replaces into `earlier` and leaves its own node out of
//! it, the list is bounded by `earlier_max`, a node that no longer holds its claim takes itself out
//! once its records have passed, a claim refused over an object that lists the node tells it that
//! its claim has gone, and `outbox lost` takes a node that is gone out of every object.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use serde_json::{Value, json};

use super::drain::Drained;
use super::lost::LOST_PAGE;
use super::tests::Shifting;
use super::{
    Asked, ClaimError, ClaimObject, ClaimState, Claims, HandedClaim, LostFrom, ROUNDS, claim_key,
};
use crate::faulty::{FaultyBackend, Op};
use crate::{Backend, Clock as _, Error, MemoryBackend, Mono};

const STATE: &str = "state/";
const PREFIX: &str = "wb/t1/";
const MINUTE: u64 = 60_000;
/// The wait of a drain before it reads an object again: `report_interval` in milliseconds.
const INTERVAL: u64 = 10_000;

/// The claims of the node `node` over `store`, with their deadlines on `boot`.
fn claims_on(node: &str, store: Arc<dyn Backend>, boot: &Arc<Mono>) -> Claims {
    let boot: Arc<dyn crate::Clock> = boot.clone();
    Claims::new(node.to_owned(), Some(STATE.to_owned()), store, boot)
}

/// Moves `boot` on by `ms` milliseconds.
fn step(boot: &Mono, ms: u64) {
    boot.advance(Duration::from_millis(ms));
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

/// The earlier claimants of the claim object of `prefix`: each node and its generation.
async fn earlier(store: &dyn Backend, prefix: &str) -> Vec<(String, u64)> {
    let object = stored(store, prefix).await;
    let entries = object["earlier"].as_array().unwrap().iter();
    let entry = |e: &Value| {
        (
            e["node"].as_str().unwrap().to_owned(),
            e["generation"].as_u64().unwrap(),
        )
    };
    entries.map(entry).collect()
}

/// The earlier claimants `(node, generation)`, as [`earlier`] gives them.
fn listed(entries: &[(&str, u64)]) -> Vec<(String, u64)> {
    entries
        .iter()
        .map(|(node, generation)| ((*node).to_owned(), *generation))
        .collect()
}

/// The writes the store has had.
fn writes(store: &FaultyBackend) -> u64 {
    store.calls(Op::Put) + store.calls(Op::PutIfMatch)
}

/// Puts `object` as the claim object of its prefix.
async fn put_object(store: &dyn Backend, object: &Value) {
    let prefix = object["prefix"].as_str().unwrap();
    let key = claim_key(STATE, prefix);
    let _ = store.delete(&key).await;
    store
        .put(&key, Bytes::from(object.to_string()))
        .await
        .unwrap();
}

/// Asserts the earlier list (design 12.1, `earlier_is_bounded_and_drained`): a claim over another
/// node's claim lists that node at its generation, and a node that claims again is not listed in
/// its own `earlier`; a claim that would list more than `earlier_max` is refused `EarlierFull`,
/// naming the nodes, and writes nothing; a release with nothing unpassed takes the node out once
/// another claim has replaced its own, which makes room for the refused claim; and a lapsed claim
/// is drained as a released one is. Each drain is one read and one `If-Match` write.
#[tokio::test]
async fn earlier_is_bounded_and_drained() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let node = |name: &str| claims_on(name, store.clone(), &boot).with_earlier_max(2);
    let (a, b, c, d) = (
        node("node-a"),
        node("node-b"),
        node("node-c"),
        node("node-d"),
    );
    assert_eq!(a.claim(PREFIX, Asked::At(1), MINUTE).await.unwrap(), 1);
    assert_eq!(earlier(store.as_ref(), PREFIX).await, listed(&[]));
    a.release(PREFIX, 1).unwrap();
    assert_eq!(b.claim(PREFIX, Asked::At(2), MINUTE).await.unwrap(), 2);
    assert_eq!(
        earlier(store.as_ref(), PREFIX).await,
        listed(&[("node-a", 1)])
    );
    assert_eq!(a.claim(PREFIX, Asked::At(3), MINUTE).await.unwrap(), 3);
    assert_eq!(
        earlier(store.as_ref(), PREFIX).await,
        listed(&[("node-b", 2)]),
        "a node that claims again is not in its own earlier"
    );
    assert_eq!(a.due(), Vec::<String>::new(), "a live claim owes no drain");
    b.release(PREFIX, 2).unwrap();
    assert_eq!(c.claim(PREFIX, Asked::At(4), MINUTE).await.unwrap(), 4);
    assert_eq!(
        earlier(store.as_ref(), PREFIX).await,
        listed(&[("node-b", 2), ("node-a", 3)])
    );

    let before = (writes(&store), stored(store.as_ref(), PREFIX).await);
    let refused = d.claim(PREFIX, Asked::At(5), MINUTE).await.unwrap_err();
    assert_eq!(
        refused.to_string(),
        "the claim of wb/t1/ would list 3 earlier claimants, more than the 2 kept (earlier_max): retry once one of node-b, node-a, node-c has copied its records of the prefix, or name a node that is gone with tierstore outbox lost"
    );
    assert!(matches!(
        refused,
        ClaimError::EarlierFull {
            listed: 3,
            most: 2,
            ..
        }
    ));
    assert_eq!(
        (writes(&store), stored(store.as_ref(), PREFIX).await),
        before
    );
    assert_eq!(d.state(PREFIX), (ClaimState::None, None));
    assert_eq!(d.answers(), [0, 0, 1], "counted refused");

    a.release(PREFIX, 3).unwrap();
    assert_eq!(a.due(), vec![PREFIX.to_owned()]);
    let calls = (store.calls(Op::Get), writes(&store));
    assert_eq!(a.drain(PREFIX, INTERVAL).await, Drained::Out);
    let after = (store.calls(Op::Get), writes(&store));
    assert_eq!(after, (calls.0 + 1, calls.1 + 1), "one read and one write");
    assert_eq!(
        earlier(store.as_ref(), PREFIX).await,
        listed(&[("node-b", 2)])
    );
    assert_eq!(a.due(), Vec::<String>::new(), "drained once");
    assert_eq!(a.drain(PREFIX, INTERVAL).await, Drained::Skipped);
    assert_eq!(a.state(PREFIX), (ClaimState::Released, Some(3)));

    assert_eq!(d.claim(PREFIX, Asked::At(5), MINUTE).await.unwrap(), 5);
    assert_eq!(
        earlier(store.as_ref(), PREFIX).await,
        listed(&[("node-b", 2), ("node-c", 4)])
    );
    assert_eq!(b.drain(PREFIX, INTERVAL).await, Drained::Out);
    assert_eq!(
        earlier(store.as_ref(), PREFIX).await,
        listed(&[("node-c", 4)])
    );

    assert_eq!(c.due(), Vec::<String>::new(), "c holds its claim live");
    step(&boot, MINUTE);
    assert_eq!(c.state(PREFIX), (ClaimState::Lapsed, Some(4)));
    assert_eq!(c.due(), vec![PREFIX.to_owned()]);
    assert_eq!(c.drain(PREFIX, INTERVAL).await, Drained::Out);
    assert_eq!(earlier(store.as_ref(), PREFIX).await, listed(&[]));
}

/// Asserts that a node is listed in `earlier` once: a node replaced again, after another node's
/// claim, has its entry take the newer generation and peer, and keeps the fields of a later
/// release that entry has; and that a claim over a list longer than `earlier_max` that adds no
/// entry is not refused.
#[tokio::test]
async fn a_node_is_listed_in_earlier_once_at_its_newest_generation() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    put_object(
        store.as_ref(),
        &json!({
            "format": 1, "prefix": PREFIX, "generation": 4, "node": "node-b", "peer": "peer-of-b",
            "earlier": [
                {"generation": 2, "node": "node-b", "peer": "", "hint": [1]},
                {"generation": 3, "node": "node-c", "peer": ""},
                "a later release's entry",
            ],
        }),
    )
    .await;
    let a = claims_on("node-a", store.clone(), &boot).with_earlier_max(1);
    assert_eq!(a.claim(PREFIX, Asked::At(5), MINUTE).await.unwrap(), 5);
    assert_eq!(
        stored(store.as_ref(), PREFIX).await["earlier"],
        json!([
            {"generation": 4, "node": "node-b", "peer": "peer-of-b", "hint": [1]},
            {"generation": 3, "node": "node-c", "peer": ""},
            "a later release's entry",
        ])
    );
    let object = ClaimObject::read(
        &store.get(&claim_key(STATE, PREFIX), None).await.unwrap(),
        PREFIX,
    )
    .unwrap();
    assert!(object.lists("node-b") && !object.lists("node-a"));
    assert_eq!(object.earlier_generation("node-c"), Some(3));
    assert_eq!(object.earlier_generation("node-a"), None);
}

/// Asserts that a drain that finds the object still naming this node's claim (no node has claimed
/// since its release) writes nothing and reads again after `report_interval`, then after twice
/// that, and so on up to 64 times it; and that once another node has claimed, the drain takes this
/// node out.
#[tokio::test]
async fn a_drain_waits_until_another_claim_has_replaced_its_own() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let a = claims_on("node-a", store.clone(), &boot);
    a.claim(PREFIX, Asked::At(1), MINUTE).await.unwrap();
    a.release(PREFIX, 1).unwrap();
    let before = writes(&store);
    let mut waits = Vec::new();
    for _ in 0..9 {
        assert_eq!(a.due(), vec![PREFIX.to_owned()]);
        assert_eq!(a.drain(PREFIX, INTERVAL).await, Drained::NotYet);
        assert_eq!(
            a.drain(PREFIX, INTERVAL).await,
            Drained::Skipped,
            "not due again until the wait has passed"
        );
        let mut waited = 0;
        while a.due().is_empty() {
            step(&boot, INTERVAL);
            waited += 1;
        }
        waits.push(waited);
    }
    assert_eq!(waits, [1, 2, 4, 8, 16, 32, 64, 64, 64]);
    assert_eq!(writes(&store), before, "nothing written");
    let b = claims_on("node-b", store.clone(), &boot);
    b.claim(PREFIX, Asked::At(2), MINUTE).await.unwrap();
    assert_eq!(
        earlier(store.as_ref(), PREFIX).await,
        listed(&[("node-a", 1)])
    );
    assert_eq!(a.drain(PREFIX, INTERVAL).await, Drained::Out);
    assert_eq!(earlier(store.as_ref(), PREFIX).await, listed(&[]));
    assert_eq!(a.due(), Vec::<String>::new());
}

/// Asserts what a drain does with what it reads: no object, an object of a lower generation, and
/// one that does not list the node are done with no write; one that does not read is done and left
/// as it is; a read the store fails is tried again after `report_interval`; a write that finds the
/// object changed reads again; an object that changes under every write is tried again after
/// [`ROUNDS`] writes; a node with no `state_prefix` drains nothing.
#[tokio::test]
async fn a_drain_decides_on_what_it_reads_and_tries_again_after_a_failure() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let key = claim_key(STATE, PREFIX);
    // A claim of generation 3 handed over with a millisecond left, which then lapses.
    let released = |name: &str| {
        let claims = claims_on(name, store.clone(), &boot);
        let handed = HandedClaim {
            prefix: PREFIX.to_owned(),
            generation: 3,
            until: boot.now() + 1,
        };
        claims.adopt(vec![handed]);
        step(&boot, 1);
        claims
    };
    // No object.
    let a = released("node-a");
    assert_eq!(a.state(PREFIX), (ClaimState::Lapsed, Some(3)));
    assert_eq!(a.drain(PREFIX, INTERVAL).await, Drained::Out);
    // A lower generation.
    put_object(store.as_ref(), &json!({"format": 1, "prefix": PREFIX, "generation": 2, "node": "node-b", "earlier": [{"generation": 1, "node": "node-a"}]})).await;
    let a = released("node-a");
    let before = writes(&store);
    assert_eq!(a.drain(PREFIX, INTERVAL).await, Drained::Out);
    // Not listed.
    put_object(
        store.as_ref(),
        &json!({"format": 1, "prefix": PREFIX, "generation": 4, "node": "node-b", "earlier": []}),
    )
    .await;
    let a = released("node-a");
    assert_eq!(a.drain(PREFIX, INTERVAL).await, Drained::Out);
    assert_eq!(writes(&store), before + 1, "only the test's own put");
    // The same generation, held by another node (written by hand: no claim writes one), that
    // lists this node: not this node's claim, so it takes itself out.
    let same = json!({"format": 1, "prefix": PREFIX, "generation": 3, "node": "node-b", "peer": "", "earlier": [{"generation": 3, "node": "node-a", "peer": ""}]});
    put_object(store.as_ref(), &same).await;
    let a = released("node-a");
    assert_eq!(a.drain(PREFIX, INTERVAL).await, Drained::Out);
    assert_eq!(earlier(store.as_ref(), PREFIX).await, listed(&[]));
    // Unreadable: left as it is.
    let unread = json!({"format": 2, "prefix": PREFIX, "generation": 9, "node": "x", "earlier": [{"node": "node-a"}]});
    put_object(store.as_ref(), &unread).await;
    let a = released("node-a");
    assert_eq!(a.drain(PREFIX, INTERVAL).await, Drained::Out);
    assert_eq!(stored(store.as_ref(), PREFIX).await, unread);
    // A read that fails, then a write that finds the object changed: read again, and out.
    let listing = json!({"format": 1, "prefix": PREFIX, "generation": 4, "node": "node-b", "peer": "", "earlier": [{"generation": 3, "node": "node-a", "peer": ""}]});
    put_object(store.as_ref(), &listing).await;
    let a = released("node-a");
    store.fail_next(Op::Get, 1);
    assert_eq!(a.drain(PREFIX, INTERVAL).await, Drained::Failed);
    assert_eq!(a.due(), Vec::<String>::new());
    step(&boot, INTERVAL);
    assert_eq!(a.due(), vec![PREFIX.to_owned()]);
    store.fail_next_with(Op::PutIfMatch, Error::PreconditionFailed(key.clone()));
    let gets = store.calls(Op::Get);
    assert_eq!(a.drain(PREFIX, INTERVAL).await, Drained::Out);
    assert_eq!(store.calls(Op::Get), gets + 2, "read again after the 412");
    assert_eq!(earlier(store.as_ref(), PREFIX).await, listed(&[]));
    // A write the store fails.
    put_object(store.as_ref(), &listing).await;
    let a = released("node-a");
    store.fail_next(Op::PutIfMatch, 1);
    assert_eq!(a.drain(PREFIX, INTERVAL).await, Drained::Failed);
    assert_eq!(
        earlier(store.as_ref(), PREFIX).await,
        listed(&[("node-a", 3)])
    );
    step(&boot, INTERVAL);
    assert_eq!(a.drain(PREFIX, INTERVAL).await, Drained::Out);

    let shifting = Arc::new(Shifting::new(false));
    shifting
        .put(&key, Bytes::from(listing.to_string()))
        .await
        .unwrap();
    let on_shifting = claims_on("node-a", shifting.clone(), &boot);
    on_shifting.adopt(vec![HandedClaim {
        prefix: PREFIX.to_owned(),
        generation: 3,
        until: boot.now() + 1,
    }]);
    step(&boot, 1);
    assert_eq!(on_shifting.drain(PREFIX, INTERVAL).await, Drained::Failed);
    assert_eq!(shifting.writes(), ROUNDS);

    let boot_clock: Arc<dyn crate::Clock> = boot.clone();
    let without = Claims::new("node-a".to_owned(), None, store.clone(), boot_clock);
    assert_eq!(without.drain(PREFIX, INTERVAL).await, Drained::Skipped);
    let live = claims_on("node-a", store.clone(), &boot);
    live.claim("wb/t2/", Asked::At(1), MINUTE).await.unwrap();
    assert_eq!(
        live.drain("wb/t2/", INTERVAL).await,
        Drained::Skipped,
        "live"
    );
    assert_eq!(
        live.drain("wb/t9/", INTERVAL).await,
        Drained::Skipped,
        "never held"
    );
}

/// Asserts that a claim refused over an object that lists this node in `earlier` tells the node
/// that its claim has gone: a node started again, which holds nothing in memory, owes a drain of
/// the generation `earlier` names, as a lapsed claim, and takes itself out; a refusal over an
/// object that does not list it teaches nothing; and a node that still holds its claim live owes
/// nothing until it ends.
#[tokio::test]
async fn a_node_that_learns_from_a_refused_claim_that_its_claim_has_gone_drains() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let listing = json!({"format": 1, "prefix": PREFIX, "generation": 2, "node": "node-b", "peer": "", "earlier": [{"generation": 1, "node": "node-a", "peer": ""}]});
    put_object(store.as_ref(), &listing).await;
    let a = claims_on("node-a", store.clone(), &boot);
    let refused = a.claim(PREFIX, Asked::At(1), MINUTE).await.unwrap_err();
    assert!(
        matches!(refused, ClaimError::Conflict { generation: 2, .. }),
        "{refused:?}"
    );
    // The refusal names a generation above the claim this node learned it held (slice C3, 5.3):
    // the claim is ended, and it still owes its drain.
    assert_eq!(a.state(PREFIX), (ClaimState::Released, Some(1)));
    assert_eq!(a.superseded(PREFIX), Some(2));
    assert_eq!(a.due(), vec![PREFIX.to_owned()]);
    assert_eq!(a.drain(PREFIX, INTERVAL).await, Drained::Out);
    assert_eq!(earlier(store.as_ref(), PREFIX).await, listed(&[]));

    let c = claims_on("node-c", store.clone(), &boot);
    c.claim(PREFIX, Asked::At(1), MINUTE).await.unwrap_err();
    assert_eq!(
        c.state(PREFIX),
        (ClaimState::None, None),
        "not listed: nothing learned"
    );

    let other = "wb/t2/";
    let a = claims_on("node-a", store.clone(), &boot);
    a.claim(other, Asked::At(2), MINUTE).await.unwrap();
    // The stored claim is of a generation below the node's own (so the refusal does not end it,
    // slice C3), of another node, and lists this node.
    let mut later = listing.clone();
    later["prefix"] = json!(other);
    later["generation"] = json!(1);
    put_object(store.as_ref(), &later).await;
    a.claim(other, Asked::At(1), MINUTE).await.unwrap_err();
    assert_eq!(
        a.state(other),
        (ClaimState::Held, Some(2)),
        "still live in memory"
    );
    assert_eq!(a.due(), Vec::<String>::new());
    a.release(other, 2).unwrap();
    assert_eq!(a.due(), vec![other.to_owned()]);
}

/// Asserts `outbox lost` on the claims: the node named is taken out of `earlier` in every claim
/// object that lists it, across more than one page of the listing, and nothing else changes; an
/// object that does not read is counted and left as it is; a second call changes nothing; and the
/// refusals: an empty name, this node's own id, a node with no `state_prefix`, a listing, a read
/// or a write the store fails, and an object that changes under every write. A write that finds
/// the object changed reads again.
#[tokio::test]
async fn lost_takes_a_node_out_of_every_claim_object_that_lists_it() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let entry =
        |node: &str, generation: u64| json!({"generation": generation, "node": node, "peer": ""});
    let object = |prefix: &str, earlier: Value| json!({"format": 1, "prefix": prefix, "generation": 9, "node": "node-m", "peer": "", "earlier": earlier});
    put_object(
        store.as_ref(),
        &object("wb/p1/", json!([entry("gone", 1), entry("node-y", 2)])),
    )
    .await;
    put_object(store.as_ref(), &object("wb/p2/", json!([entry("gone", 3)]))).await;
    let kept = object("wb/p3/", json!([entry("node-y", 1)]));
    put_object(store.as_ref(), &kept).await;
    let unread = json!({"format": 2, "prefix": "wb/p4/", "earlier": [entry("gone", 1)]});
    put_object(store.as_ref(), &unread).await;
    for n in 0..LOST_PAGE {
        put_object(store.as_ref(), &object(&format!("wb/f{n}/"), json!([]))).await;
    }
    let m = claims_on("node-m", store.clone(), &boot);
    assert_eq!(
        m.lost("gone").await.unwrap(),
        LostFrom {
            claims: 2,
            unreadable: 1
        }
    );
    assert_eq!(
        earlier(store.as_ref(), "wb/p1/").await,
        listed(&[("node-y", 2)])
    );
    assert_eq!(earlier(store.as_ref(), "wb/p2/").await, listed(&[]));
    assert_eq!(stored(store.as_ref(), "wb/p3/").await, kept);
    assert_eq!(stored(store.as_ref(), "wb/p4/").await, unread);
    assert_eq!(
        m.lost("gone").await.unwrap(),
        LostFrom {
            claims: 0,
            unreadable: 1
        }
    );

    assert_eq!(
        m.lost("").await.unwrap_err().to_string(),
        "name the node that is lost"
    );
    assert_eq!(
        m.lost("node-m").await.unwrap_err().to_string(),
        "node-m is this node: a node that answers is not lost"
    );
    let boot_clock: Arc<dyn crate::Clock> = boot.clone();
    let without = Claims::new("node-m".to_owned(), None, store.clone(), boot_clock);
    assert_eq!(
        without.lost("gone").await.unwrap_err().to_string(),
        "this node has no outbox.state_prefix, under which the claim objects are"
    );
    store.fail_next(Op::List, 1);
    assert!(matches!(
        m.lost("gone").await,
        Err(ClaimError::Store { .. })
    ));
    store.fail_next(Op::Get, 1);
    assert!(matches!(
        m.lost("gone").await,
        Err(ClaimError::Store { .. })
    ));
    // An object deleted between the listing and its read is not one that lists the node.
    put_object(store.as_ref(), &object("wb/p2/", json!([entry("gone", 3)]))).await;
    let p2 = claim_key(STATE, "wb/p2/");
    store.fail_next_on(Op::Get, &p2, Error::NotFound(p2.clone()));
    assert_eq!(
        m.lost("gone").await.unwrap(),
        LostFrom {
            claims: 0,
            unreadable: 1
        }
    );
    assert_eq!(
        earlier(store.as_ref(), "wb/p2/").await,
        listed(&[("gone", 3)])
    );
    store.fail_next(Op::PutIfMatch, 1);
    assert!(matches!(
        m.lost("gone").await,
        Err(ClaimError::Store { .. })
    ));
    let key = claim_key(STATE, "wb/p2/");
    store.fail_next_with(Op::PutIfMatch, Error::PreconditionFailed(key));
    assert_eq!(
        m.lost("gone").await.unwrap(),
        LostFrom {
            claims: 1,
            unreadable: 1
        }
    );

    let shifting = Arc::new(Shifting::new(false));
    let p1 = object("wb/p1/", json!([entry("gone", 1)]));
    shifting
        .put(&claim_key(STATE, "wb/p1/"), Bytes::from(p1.to_string()))
        .await
        .unwrap();
    let on_shifting = claims_on("node-m", shifting.clone(), &boot);
    let refused = on_shifting.lost("gone").await.unwrap_err();
    assert!(matches!(refused, ClaimError::Unsettled(_)), "{refused:?}");
    assert_eq!(shifting.writes(), ROUNDS);
}

/// Asserts the edges of the bound and of what a refused claim teaches: a refusal names an entry of
/// `earlier` that names no node by its JSON; a node that holds a claim it no longer holds live
/// (lapsed) and is refused over an object that lists it owes its drain at once.
#[tokio::test]
async fn the_bound_names_an_entry_with_no_node_and_a_refusal_teaches_within_the_table() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    put_object(
        store.as_ref(),
        &json!({"format": 1, "prefix": PREFIX, "generation": 2, "node": "node-b", "peer": "", "earlier": ["odd"]}),
    )
    .await;
    let a = claims_on("node-a", store.clone(), &boot).with_earlier_max(1);
    assert_eq!(
        a.claim(PREFIX, Asked::At(3), MINUTE)
            .await
            .unwrap_err()
            .to_string(),
        "the claim of wb/t1/ would list 2 earlier claimants, more than the 1 kept (earlier_max): retry once one of \"odd\", node-b has copied its records of the prefix, or name a node that is gone with tierstore outbox lost"
    );

    let other = "wb/t2/";
    let a = claims_on("node-a", store.clone(), &boot);
    a.claim(other, Asked::At(1), MINUTE).await.unwrap();
    let b = claims_on("node-b", store.clone(), &boot);
    b.claim(other, Asked::At(2), MINUTE).await.unwrap();
    step(&boot, MINUTE);
    assert_eq!(a.state(other), (ClaimState::Lapsed, Some(1)));
    assert_eq!(
        a.drain(other, INTERVAL).await,
        Drained::Out,
        "a lapsed claim owes its drain"
    );
    // Listed again (as by a claim that read an older list), a refusal makes the drain owed again.
    let mut listing = stored(store.as_ref(), other).await;
    listing["earlier"] = json!([{"generation": 1, "node": "node-a", "peer": ""}]);
    put_object(store.as_ref(), &listing).await;
    assert_eq!(a.due(), Vec::<String>::new(), "drained");
    a.claim(other, Asked::At(1), MINUTE).await.unwrap_err();
    assert_eq!(a.due(), vec![other.to_owned()]);
    assert_eq!(a.drain(other, INTERVAL).await, Drained::Out);
}
