//! How a node learns that a higher generation took its claim (slice C3 of
//! `docs/design/write-behind-ownership.md`, 5.3): a claim refused at a higher generation, a record
//! fenced by a `HEAD`, and one read of the claim object at the first copy after the claim lapsed;
//! and what each does to the claim in memory.

use std::sync::Arc;
use std::time::Duration;

use super::{Asked, ClaimError, ClaimState, Claims, HandedClaim, MAX_CLAIMS, claim_key};
use crate::faulty::{FaultyBackend, Op};
use crate::{Backend, Clock, Error, MemoryBackend, Mono};

const STATE: &str = "state/";
const PREFIX: &str = "wb/t1/";
const MINUTE: u64 = 60_000;

fn store() -> Arc<FaultyBackend> {
    Arc::new(FaultyBackend::new(Arc::new(MemoryBackend::new())))
}

/// The claims of the node `node` over `store`, with their deadlines on `boot`.
fn claims_on(node: &str, store: &Arc<FaultyBackend>, boot: &Arc<Mono>) -> Claims {
    let (store, boot): (Arc<dyn Backend>, Arc<dyn Clock>) = (store.clone(), boot.clone());
    Claims::new(node.to_owned(), Some(STATE.to_owned()), store, boot)
}

/// The reads of the claim object of `PREFIX` the store has had.
fn reads(store: &FaultyBackend) -> u64 {
    store.calls_on(Op::Get, &claim_key(STATE, PREFIX))
}

fn lapse(boot: &Mono) {
    boot.advance(Duration::from_millis(MINUTE));
}

/// A node that holds `PREFIX` at generation 2, and another that claimed it at 3.
async fn superseded_pair() -> (Claims, Claims, Arc<FaultyBackend>, Arc<Mono>) {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let (a, b) = (
        claims_on("node-a", &store, &boot),
        claims_on("node-b", &store, &boot),
    );
    a.claim(PREFIX, Asked::At(2), MINUTE).await.unwrap();
    b.claim(PREFIX, Asked::At(3), MINUTE).await.unwrap();
    (a, b, store, boot)
}

/// A claim of a higher generation than a record's, noted, ends the node's claim at once: it is no
/// longer live, a renewal is refused as not held, the claim shows as released with the generation
/// that superseded it, and a later claim at a higher generation replaces it. A generation that is
/// not above the record's, and a claim of the node's own at a higher generation than the record's,
/// change nothing; the highest generation noted is kept.
#[tokio::test]
async fn a_superseded_claim_ends_at_once_and_a_later_claim_replaces_it() {
    let (a, _, _, _) = superseded_pair().await;
    a.note_superseded(PREFIX, 2, 2);
    a.note_superseded(PREFIX, 2, 1);
    assert_eq!(a.live(PREFIX), Some(2), "not above the record's");
    a.note_superseded(PREFIX, 1, 2);
    assert_eq!(a.live(PREFIX), Some(2), "the claim is above the record's");
    assert_eq!(a.superseded(PREFIX), None);

    a.note_superseded(PREFIX, 2, 3);
    assert_eq!(a.live(PREFIX), None);
    assert_eq!(a.state(PREFIX), (ClaimState::Released, Some(2)));
    assert_eq!(a.superseded(PREFIX), Some(3));
    let renewed = a.renew(PREFIX, 2, MINUTE);
    assert!(
        matches!(renewed, Err(ClaimError::NotHeld { held: None, .. })),
        "{renewed:?}"
    );
    a.note_superseded(PREFIX, 2, 5);
    a.note_superseded(PREFIX, 2, 4);
    assert_eq!(a.superseded(PREFIX), Some(5), "the highest");
    assert!(a.handed().is_empty(), "a superseded claim is not handed on");

    assert_eq!(a.claim(PREFIX, Asked::At(6), MINUTE).await.unwrap(), 6);
    assert_eq!(a.state(PREFIX), (ClaimState::Held, Some(6)));
    assert_eq!(a.superseded(PREFIX), None);
}

/// A node with no claim in memory notes the generation it found: it gets an entry with no
/// deadline, at the record's generation, which shows as released and superseded; with no room for
/// one, it notes nothing.
#[tokio::test]
async fn a_node_with_no_claim_in_memory_notes_the_generation_it_found() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let a = claims_on("node-a", &store, &boot);
    a.note_superseded(PREFIX, 2, 3);
    assert_eq!(a.state(PREFIX), (ClaimState::Released, Some(2)));
    assert_eq!(a.superseded(PREFIX), Some(3));

    let full = claims_on("node-a", &store, &boot);
    let handed: Vec<HandedClaim> = (0..MAX_CLAIMS)
        .map(|at| HandedClaim {
            prefix: format!("wb/p{at}/"),
            generation: 1,
            until: MINUTE,
        })
        .collect();
    full.adopt(handed);
    full.note_superseded(PREFIX, 2, 3);
    assert_eq!(full.state(PREFIX), (ClaimState::None, None));
    assert_eq!(full.superseded(PREFIX), None);
}

/// A claim refused because the stored claim is of a higher generation than the node's own claim in
/// memory supersedes it (the first way, 5.3): the node renewed from memory and could not tell. A
/// refusal at a generation that is not above the node's, one of a claim the node holds nothing of,
/// and one that does not name a generation (an object that does not read) leave it as it is.
#[tokio::test]
async fn a_claim_refused_at_a_higher_generation_supersedes_the_nodes_claim() {
    let (a, _b, store, boot) = superseded_pair().await;
    assert_eq!(a.live(PREFIX), Some(2), "a renewal could not tell");
    lapse(&boot);
    let refused = a.claim(PREFIX, Asked::At(2), MINUTE).await.unwrap_err();
    assert!(
        matches!(refused, ClaimError::Conflict { generation: 3, .. }),
        "{refused:?}"
    );
    assert_eq!(a.superseded(PREFIX), Some(3));
    assert_eq!(a.state(PREFIX), (ClaimState::Released, Some(2)));

    let stranger = claims_on("node-c", &store, &boot);
    let refused = stranger.claim(PREFIX, Asked::At(3), MINUTE).await;
    assert!(matches!(refused, Err(ClaimError::Conflict { .. })));
    assert_eq!(stranger.state(PREFIX), (ClaimState::None, None));
    assert_eq!(stranger.superseded(PREFIX), None);

    let key = claim_key(STATE, "wb/t2/");
    store.put_tagged(&key, "not a claim".into()).await.unwrap();
    let unread = stranger.claim("wb/t2/", Asked::At(1), MINUTE).await;
    assert!(matches!(unread, Err(ClaimError::Unreadable { .. })));
    assert_eq!(stranger.superseded("wb/t2/"), None);
}

/// A node whose claim lapsed reads the claim object once, at its first copy after (the third way,
/// 5.3), however many records it copies: a higher stored generation supersedes the claim; a lower
/// one, or none, does not. A live claim reads nothing; a claim that lapses again is read again; a
/// node with no `state_prefix` reads nothing.
#[tokio::test]
async fn a_lapsed_claim_reads_the_claim_object_once() {
    let (a, _b, store, boot) = superseded_pair().await;
    let before = reads(&store);
    a.read_after_lapse(PREFIX, 2).await;
    assert_eq!(reads(&store), before, "the claim is live");
    lapse(&boot);
    for _ in 0..3 {
        a.read_after_lapse(PREFIX, 2).await;
    }
    assert_eq!(reads(&store), before + 1, "once for the lapse");
    assert_eq!(a.superseded(PREFIX), Some(3));
    assert_eq!(a.state(PREFIX), (ClaimState::Released, Some(2)));

    let c = claims_on("node-c", &store, &boot);
    c.claim("wb/t9/", Asked::At(1), MINUTE).await.unwrap();
    lapse(&boot);
    c.read_after_lapse("wb/t9/", 1).await;
    assert_eq!(c.superseded("wb/t9/"), None, "the stored claim is its own");
    c.claim("wb/t9/", Asked::At(1), MINUTE).await.unwrap();
    lapse(&boot);
    let before = store.calls(Op::Get);
    c.read_after_lapse("wb/t9/", 1).await;
    assert_eq!(
        store.calls(Op::Get),
        before + 1,
        "read again after the next lapse"
    );

    let none: Arc<dyn Backend> = store.clone();
    let clock: Arc<dyn Clock> = boot.clone();
    let stateless = Claims::new("node-d".to_owned(), None, none, clock);
    let before = store.calls(Op::Get);
    stateless.read_after_lapse(PREFIX, 2).await;
    assert_eq!(store.calls(Op::Get), before);
    assert_eq!(stateless.state(PREFIX), (ClaimState::None, None));
}

/// A node that holds nothing of the prefix (a process that started again) reads the claim object
/// once, and keeps an entry with no deadline for the generation of its record, so that it reads
/// no more; an object that is not there, and a read that fails, supersede nothing and are not
/// read again for the lapse; a node with no room for an entry reads each time and keeps none. An
/// object that does not list the node owes no drain of `earlier`; one that lists it owes the
/// drain, as a claim refused over it does (4.4).
#[tokio::test]
async fn a_node_that_holds_nothing_reads_the_claim_object_once() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let a = claims_on("node-a", &store, &boot);
    a.read_after_lapse(PREFIX, 2).await;
    assert_eq!(reads(&store), 1);
    assert_eq!(a.state(PREFIX), (ClaimState::Released, Some(2)));
    a.read_after_lapse(PREFIX, 2).await;
    assert_eq!(reads(&store), 1, "the object was not there; once");
    assert_eq!(a.superseded(PREFIX), None);

    let b = claims_on("node-b", &store, &boot);
    store.fail_next_with(Op::Get, Error::Unavailable("down".to_owned()));
    b.read_after_lapse(PREFIX, 2).await;
    b.read_after_lapse(PREFIX, 2).await;
    assert_eq!(
        reads(&store),
        2,
        "a failed read is not repeated for the lapse"
    );
    assert_eq!(b.superseded(PREFIX), None);

    let c = claims_on("node-c", &store, &boot);
    c.claim(PREFIX, Asked::At(5), MINUTE).await.unwrap();
    let d = claims_on("node-d", &store, &boot);
    d.read_after_lapse(PREFIX, 2).await;
    assert_eq!(
        d.superseded(PREFIX),
        Some(5),
        "a higher generation is stored"
    );
    assert_eq!(d.due(), Vec::<String>::new(), "node-d is not listed");

    let f = claims_on("node-f", &store, &boot);
    f.claim(PREFIX, Asked::At(6), MINUTE).await.unwrap();
    let restarted = claims_on("node-c", &store, &boot);
    restarted.read_after_lapse(PREFIX, 5).await;
    assert_eq!(restarted.superseded(PREFIX), Some(6));
    assert_eq!(restarted.due(), vec![PREFIX.to_owned()], "node-c is listed");

    let full = claims_on("node-e", &store, &boot);
    let handed: Vec<HandedClaim> = (0..MAX_CLAIMS)
        .map(|at| HandedClaim {
            prefix: format!("wb/p{at}/"),
            generation: 1,
            until: MINUTE,
        })
        .collect();
    full.adopt(handed);
    let before = reads(&store);
    full.read_after_lapse(PREFIX, 2).await;
    full.read_after_lapse(PREFIX, 2).await;
    assert_eq!(reads(&store), before + 2);
    assert_eq!(full.state(PREFIX), (ClaimState::None, None));
    assert_eq!(full.superseded(PREFIX), None);
}

/// The store the claims keep their objects in is the one they were given.
#[tokio::test]
async fn the_claims_name_their_store() {
    let (store, boot) = (store(), Arc::new(Mono::new()));
    let a = claims_on("node-a", &store, &boot);
    store.put_tagged("probe", "bytes".into()).await.unwrap();
    assert_eq!(a.store().get("probe", None).await.unwrap(), "bytes");
}
