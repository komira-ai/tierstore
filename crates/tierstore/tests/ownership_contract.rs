//! The black-box contract of write-behind ownership (`docs/design/write-behind-ownership.md`,
//! section 12.2): in-process nodes, each the real S3 front over a cache whose outbox has a prefix
//! open to write-behind, built from the text of a node file by the loader the binary uses, driven
//! only through their S3 fronts, the claim calls and `/metricz`, with clocks that the tests step
//! and a sleeper that returns only when a test ticks it. Nothing here waits for time to pass.
//!
//! The nodes of a schedule share one store (a memory backend), each through a link of its own that
//! a test can cut (`FaultyBackend::set_down`), and a fake coordinator places the claims.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

#[path = "ownership_contract/schedule.rs"]
mod schedule;
#[path = "ownership_contract/world.rs"]
mod world;

use schedule::{NODES, PREFIXES, Rule, Run, Stats, THRESHOLD_MS};
use tierstore::Op;
use tierstore::server::claim_node::{BUCKET, claim_key_of, node_file};
use world::{STEP_MS, VALID_FOR_MS, World, answered_at, claim_call, claim_state, put};

/// The seeds of the schedules: each is one schedule, the same on every run.
const SEEDS: [u64; 6] = [1, 2, 3, 0x00C0_FFEE, 0x0BAD_C0DE, 42];

/// The time each node's boot clock goes in a step of 1000 ms of the coordinator's, for `seed`:
/// between 990 and 1010 ms, so that no two clocks are more than 1% apart from the coordinator's.
fn steps_of(seed: u64) -> Vec<u64> {
    (0..NODES)
        .map(|node| 990 + ((seed >> (node * 5)) % 21))
        .collect()
}

/// Runs every seed under `rule`, and gives what the schedules did, added up.
async fn run_seeds(name: &str, rule: Rule) -> Stats {
    let mut total = Stats::default();
    for (index, seed) in SEEDS.iter().enumerate() {
        let mut world = World::new(&format!("{name}-{index}"), &steps_of(*seed)).await;
        let strict = rule == Rule::Follows;
        let stats = Run::new(*seed, index, rule).go(&mut world, strict).await;
        total.raises += stats.raises;
        total.disk += stats.disk;
        total.hot += stats.hot;
        total.plain_checked += stats.plain_checked;
        total.named_lost += stats.named_lost;
    }
    total
}

/// Asserts, for each seed of a fixed list, a schedule of create-only and plain puts at `disk` to
/// three nodes over one store that a fake coordinator follows the rule of 4.3 for (it raises a
/// prefix's generation only after the old owner released, or after `valid_for * (1 + 2 rho) +
/// margin` on its own stepped clock since it last heard from the old owner), with each node's
/// boot clock stepped at its own rate up to 1% from the coordinator's, and between steps the
/// links between the coordinator and a node cut (no renewals), the links between a node and the
/// store cut, nodes killed (some for good) and prefixes moved by release then claim:
/// - for each prefix, the answers at `disk`, in the order the steps made them, never come from
///   two nodes in one step, and their generations never go back;
/// - after the schedule, with every link restored and every node that runs having copied what it
///   can, the store holds every create-only key a node answered, but those of a node lost for
///   good, which its report names;
/// - each plain key holds the last write of its highest generation, but the keys of the
///   exceptions of 5.2 (a write answered at `hot` by a node with no claim has no generation, and
///   a key the lost node's report names).
#[tokio::test]
async fn two_nodes_never_both_answer_a_write_behind_put_of_one_prefix() {
    let total = run_seeds("contract-follows", Rule::Follows).await;
    assert!(
        total.disk > 0,
        "the schedules answered nothing at disk: {total:?} (hot {}, named {})",
        total.hot,
        total.named_lost
    );
    assert!(
        usize::try_from(total.raises).unwrap_or(0) > PREFIXES.len() * SEEDS.len(),
        "no prefix ever moved: {} generations raised",
        total.raises
    );
    assert!(total.plain_checked > 0, "no plain key was judged");
}

/// Asserts that the same schedules with a coordinator that raises the generation without waiting
/// (no release, and after two silent steps) leave the store right as well. Two nodes may answer at
/// `disk` for one prefix at once, which this test does not assert against; it asserts the store
/// outcome of the test above: every create-only key answered is in the store (but a lost node's
/// named ones), and each plain key holds the last write of its highest generation.
#[tokio::test]
async fn a_coordinator_that_breaks_the_rule_still_leaves_the_store_right() {
    let total = run_seeds("contract-breaks", Rule::Breaks).await;
    assert!(total.disk > 0, "the schedules answered nothing at disk");
    assert!(total.plain_checked > 0, "no plain key was judged");
}

/// Asserts the failover of 6.1 against the stated bound: node N claims a prefix, the coordinator
/// hears it renew for four steps, and then N stops renewing (it stays up and the store stays
/// reachable, so its answers show what its own clock decided). N answers at `disk` while its
/// clock is within `valid_for` of its last renewal and gives no `disk` answer after it. The
/// coordinator raises the generation at its threshold and no earlier (the step after
/// `valid_for * (1 + 2 rho) + margin` since it last heard from N), M's claim is answered after one
/// conditional write of the claim object (counted at M's link to the store), and M answers at
/// `disk` under the new generation, no later than one step after the threshold.
#[tokio::test]
async fn a_dead_owners_prefix_is_claimed_again_within_the_stated_bound() {
    let world = World::new("contract-dead", &[STEP_MS, STEP_MS]).await;
    let (dead, next) = (world.node(0).unwrap(), world.node(1).unwrap());
    let prefix = PREFIXES[0];
    let claim_key = claim_key_of(prefix);
    let mut now = 0;
    let granted = claim_call(dead, "claim", prefix, 1).await;
    assert_eq!(granted.status, 200, "{}", granted.text());
    let mut last_heard = now;
    for _ in 0..4 {
        world.step();
        now += STEP_MS;
        let renewed = claim_call(dead, "claim/renew", prefix, 1).await;
        assert_eq!(renewed.status, 200, "{}", renewed.text());
        last_heard = now;
    }
    let mut raised_at = None;
    let mut last_disk = 0;
    for turn in 0..30 {
        world.step();
        now += STEP_MS;
        let key = format!("{prefix}seg-dead-{turn:03}");
        let reply = put(dead, &key, true, key.as_bytes()).await;
        let level = answered_at(&reply);
        let on_its_clock = now - last_heard;
        if on_its_clock <= VALID_FOR_MS - STEP_MS {
            assert_eq!(
                level.as_deref(),
                Some("disk"),
                "{on_its_clock} ms after its last renewal"
            );
        }
        if on_its_clock > VALID_FOR_MS + STEP_MS {
            assert_ne!(
                level.as_deref(),
                Some("disk"),
                "{on_its_clock} ms after its last renewal"
            );
        }
        if level.as_deref() == Some("disk") {
            last_disk = now;
        }
        if raised_at.is_none() && now - last_heard > THRESHOLD_MS {
            let before = world.slots[1].link.calls_on(Op::PutIfMatch, &claim_key);
            let claimed = claim_call(next, "claim", prefix, 2).await;
            assert_eq!(claimed.status, 200, "{}", claimed.text());
            let writes = world.slots[1].link.calls_on(Op::PutIfMatch, &claim_key) - before;
            assert_eq!(writes, 1, "one conditional write of the claim object");
            raised_at = Some(now);
        }
        if raised_at.is_some() {
            let key = format!("{prefix}seg-next-{turn:03}");
            let reply = put(next, &key, true, key.as_bytes()).await;
            assert_eq!(
                answered_at(&reply).as_deref(),
                Some("disk"),
                "{}",
                reply.text()
            );
            let (state, generation) = claim_state(next, prefix).await;
            assert_eq!((state.as_str(), generation), ("held", Some(2)));
            break;
        }
    }
    let raised_at = raised_at.expect("the coordinator raised the generation");
    // The first step on which more than the threshold (12.2 s) has passed since N's last
    // renewal is the thirteenth after it.
    assert_eq!(
        raised_at,
        last_heard + 13 * STEP_MS,
        "at its first step past the threshold"
    );
    assert!(
        last_disk < raised_at,
        "N answered at disk until {last_disk}, M claimed at {raised_at}"
    );
    assert!(
        last_disk <= last_heard + VALID_FOR_MS + STEP_MS,
        "N answered at disk at {last_disk}, more than valid_for after its last renewal at {last_heard}"
    );
}

/// Asserts that a node file with `writers = "node"` loads (the nodes are built from its text by
/// the loader that the binary uses, so the prefix is open because the file says so), and that two
/// nodes given one prefix by a coordinator that follows 4.3 never both answer a put of one key
/// at `disk` before the upstream has it: node A holds the claim and answers at `disk` with its
/// link to the store cut, node B, which holds none, answers a put of the same key at `hot`, which
/// is only after the store has it; a key A has not copied is read through B from A's record; and
/// after A releases and B claims the next generation, B answers at `disk` and A does not.
#[tokio::test]
async fn writers_node_loads_and_two_nodes_never_both_answer_a_put_of_one_key_before_the_upstream_has_it()
 {
    let world = World::new("contract-enable", &[STEP_MS, STEP_MS]).await;
    let world = &world;
    let text = node_file(world.slots[0].dir.path());
    assert!(
        text.contains("writers") && text.contains("\"node\""),
        "{text}"
    );
    let (a, b) = (world.node(0).unwrap(), world.node(1).unwrap());
    let prefix = PREFIXES[0];
    let granted = world
        .drive("a claim call", claim_call(a, "claim", prefix, 1))
        .await;
    assert_eq!(granted.status, 200, "{}", granted.text());
    let refused = world
        .drive("a claim call", claim_call(b, "claim", prefix, 1))
        .await;
    assert_eq!(
        refused.status,
        409,
        "one generation has one claimant: {}",
        refused.text()
    );

    world.cut_store(0, true);
    let (shared, held) = (format!("{prefix}k1"), format!("{prefix}k2"));
    let first = world
        .drive(
            "A's put of k1 at disk, its link cut",
            put(a, &shared, true, b"one key, one set of bytes"),
        )
        .await;
    assert_eq!(
        answered_at(&first).as_deref(),
        Some("disk"),
        "{}",
        first.text()
    );
    assert_eq!(
        world.stored(&shared).await,
        None,
        "the store has not got it"
    );
    let second = world
        .drive(
            "B's put of k1, which it holds no claim of",
            put(b, &shared, true, b"one key, one set of bytes"),
        )
        .await;
    assert_eq!(
        answered_at(&second).as_deref(),
        Some("hot"),
        "{}",
        second.text()
    );
    assert!(
        world.stored(&shared).await.is_some(),
        "B answered once the store had the key"
    );

    let kept = world
        .drive(
            "A's put of k2 at disk, its link cut",
            put(a, &held, true, b"only on A"),
        )
        .await;
    assert_eq!(
        answered_at(&kept).as_deref(),
        Some("disk"),
        "{}",
        kept.text()
    );
    assert_eq!(world.stored(&held).await, None, "the store has not got it");
    let read = b
        .send("GET", &format!("/{BUCKET}/{held}"), &[], b"")
        .await
        .unwrap();
    assert_eq!(read.status, 200, "{}", read.text());
    assert_eq!(read.body, b"only on A");
    let metrics = b.metricz().await;
    assert!(
        metrics.contains("tierstore_peer_reads_total{outcome=\"record\"} 1"),
        "{metrics}"
    );

    // The claim object is written at the release, so A's link to the store is restored first.
    world.cut_store(0, false);
    world.step();
    let released = world
        .drive("a claim call", claim_call(a, "claim/release", prefix, 1))
        .await;
    assert_eq!(released.status, 200, "{}", released.text());
    let moved = world
        .drive("a claim call", claim_call(b, "claim", prefix, 2))
        .await;
    assert_eq!(moved.status, 200, "{}", moved.text());
    let (late, new) = (format!("{prefix}k3"), format!("{prefix}k4"));
    let old_owner = world
        .drive(
            "A's put of k3 after it released",
            put(a, &late, true, b"after the move"),
        )
        .await;
    assert_ne!(
        answered_at(&old_owner).as_deref(),
        Some("disk"),
        "{}",
        old_owner.text()
    );
    let new_owner = world
        .drive(
            "B's put of k4 after its claim",
            put(b, &new, true, b"after the move"),
        )
        .await;
    assert_eq!(
        answered_at(&new_owner).as_deref(),
        Some("disk"),
        "{}",
        new_owner.text()
    );

    world.cut_store(0, false);
    for (at, key) in [(0, &held), (1, &new)] {
        let what = "a node copies what it holds to the store";
        world
            .wait_for(what, || async move {
                let (unpassed, kept) = world.outbox(at).await;
                unpassed == kept && world.stored(key).await.is_some()
            })
            .await;
    }
    assert_eq!(
        world.stored(&held).await.as_deref(),
        Some(&b"only on A"[..])
    );
}
