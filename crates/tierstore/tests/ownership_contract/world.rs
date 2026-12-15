//! The world the contract runs nodes in: one shared store, a wall clock that moves a step at each
//! step of the schedule and a little at each tick while a call waits, a sleeper that returns only
//! when the test ticks it, and nodes, each with its own boot clock and its own link to the store
//! that the test can cut. The claims run on the boot clocks; the wall clock times the waits the
//! nodes measure by it (the retries of a copy, a barrier's `barrier_wait`).

use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use bytes::Bytes;
use serde_json::{Value, json};
use tierstore::server::claim_node::{BUCKET, ClaimNode, Reply, STATE_PREFIX, Wiring, node_file};
use tierstore::{Backend, Clock, Error, FaultyBackend, MemoryBackend, Mono, Sleeper, TestClock};
use tierstore_testkit::dir::TestDir;
use tokio::sync::watch;

/// How long a claim lasts, which the coordinator asks for at each heartbeat.
pub const VALID_FOR_MS: u64 = 10_000;

/// The time a step takes on the coordinator's clock.
pub const STEP_MS: u64 = 1_000;

/// The time the wall clock moves at a tick of a call that waits (see [`World::drive`]).
const TICK_MS: u64 = 100;

/// The turns of the scheduler a wait gives an event before it fails the test.
const TURNS: u32 = 2_000_000;

/// The turns between two ticks of the sleeper in a wait.
const TICK_EVERY: u32 = 16;

/// The time the wall clock starts at: 2027-01-15 08:00:00 UTC.
const NOW: u64 = 1_800_000_000_000;

/// A sleeper whose sleeps end when the test ticks it, not before: the retries of a copy, the
/// report's interval and the deadline of a read all wait for the next tick.
pub struct Ticks {
    turn: watch::Sender<u64>,
}

impl Ticks {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            turn: watch::channel(0).0,
        })
    }

    /// Ends every sleep that is waiting now.
    pub fn tick(&self) {
        self.turn.send_modify(|turn| *turn += 1);
    }
}

#[async_trait::async_trait]
impl Sleeper for Ticks {
    async fn sleep(&self, _duration: Duration) {
        let mut turns = self.turn.subscribe();
        let seen = *turns.borrow_and_update();
        let _ = turns.wait_for(|turn| *turn != seen).await;
    }
}

/// One node of the world: its files, its clock, its link to the store, and the node while it runs.
pub struct Slot {
    /// The node while it runs; none after a stop.
    pub node: Option<ClaimNode>,
    /// Its link to the store: every call of the node to the store goes through it.
    pub link: Arc<FaultyBackend>,
    /// The clock its claims run on.
    pub boot: Arc<Mono>,
    /// The time its clock moves in a step of the coordinator's: up to 1% more or less.
    pub step_ms: u64,
    /// The id the node was given at its first start, which its claim objects and report name.
    pub id: String,
    /// Its files.
    pub dir: TestDir,
}

/// The nodes, the store they share and the clocks.
pub struct World {
    /// The store, as every node's link reaches it.
    pub store: Arc<MemoryBackend>,
    /// The wall clock.
    pub wall: Arc<TestClock>,
    /// The sleeper of every node.
    pub ticks: Arc<Ticks>,
    /// The nodes.
    pub slots: Vec<Slot>,
}

impl World {
    /// A world of nodes started over one store, whose clocks go `steps_ms` milliseconds in a step
    /// of 1000 on the coordinator's.
    pub async fn new(name: &str, steps_ms: &[u64]) -> Self {
        let wall = Arc::new(TestClock::new());
        wall.set(NOW);
        let store = Arc::new(MemoryBackend::with_clock(Arc::clone(&wall)));
        let mut slots = Vec::new();
        for (at, step_ms) in steps_ms.iter().enumerate() {
            let shared: Arc<dyn Backend> = store.clone();
            slots.push(Slot {
                node: None,
                link: Arc::new(FaultyBackend::new(shared)),
                boot: Arc::new(Mono::new()),
                step_ms: *step_ms,
                id: String::new(),
                dir: TestDir::under(env!("CARGO_TARGET_TMPDIR"), &format!("{name}-n{at}")),
            });
        }
        let mut world = Self {
            store,
            wall,
            ticks: Ticks::new(),
            slots,
        };
        for at in 0..world.slots.len() {
            world.start(at).await;
        }
        world
    }

    /// Starts node `at` over its files: the first start, or a start after a stop, which replays
    /// what its outbox held and holds no claim.
    pub async fn start(&mut self, at: usize) {
        let slot = &mut self.slots[at];
        slot.node = None;
        let upstream: Arc<dyn Backend> = slot.link.clone();
        let (clock, boot): (Arc<dyn Clock>, Arc<dyn Clock>) =
            (self.wall.clone(), slot.boot.clone());
        let sleeper: Arc<dyn Sleeper> = self.ticks.clone();
        let wiring = Wiring {
            upstream,
            clock,
            boot,
            sleeper,
        };
        let text = node_file(slot.dir.path());
        let opened = ClaimNode::open(slot.dir.path(), &text, wiring).await;
        let node = opened.unwrap_or_else(|error| panic!("node {at} does not open: {error}"));
        slot.id = node.id().to_owned();
        slot.node = Some(node);
    }

    /// Stops node `at` as a kill of its process does, and drops it.
    pub async fn stop(&mut self, at: usize) {
        if let Some(node) = self.slots[at].node.take() {
            self.drive("a stop", node.stop()).await;
        }
    }

    /// Node `at`, if it runs.
    pub fn node(&self, at: usize) -> Option<&ClaimNode> {
        self.slots[at].node.as_ref()
    }

    /// Moves every node's boot clock by its own step, and ends the sleeps that wait for a tick.
    pub fn step(&self) {
        self.wall.advance(STEP_MS);
        for slot in &self.slots {
            slot.boot.advance(Duration::from_millis(slot.step_ms));
        }
        self.ticks.tick();
    }

    /// Cuts the link of node `at` to the store, or restores it.
    pub fn cut_store(&self, at: usize, cut: bool) {
        self.slots[at].link.set_down(cut);
    }

    /// The bytes of `key` in the store, if it is there.
    pub async fn stored(&self, key: &str) -> Option<Bytes> {
        match self.store.get(key, None).await {
            Ok(bytes) => Some(bytes),
            Err(Error::NotFound(_)) => None,
            Err(error) => panic!("reading {key} from the store: {error}"),
        }
    }

    /// Waits, giving up the thread, and moving the wall clock on by [`TICK_MS`] and ticking the
    /// sleeper now and then, until `done` says so.
    pub async fn wait_for<F, Fut>(&self, what: &str, mut done: F)
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = bool>,
    {
        for turn in 0..TURNS {
            if done().await {
                return;
            }
            if turn % TICK_EVERY == 0 {
                self.wall.advance(TICK_MS);
                self.ticks.tick();
            }
            tokio::task::yield_now().await;
        }
        panic!("after {TURNS} turns of the scheduler, this never happened: {what}");
    }

    /// Waits for `call`, a call to a node, moving the wall clock on by [`TICK_MS`] and ticking the
    /// sleeper now and then while it has not answered: a wait of the node (a retry, a barrier)
    /// ends as it would when time passes.
    pub async fn drive<T>(&self, what: &str, call: impl Future<Output = T>) -> T {
        let mut call = pin!(call);
        for turn in 0..TURNS {
            if let Poll::Ready(answer) = poll_fn(|cx| Poll::Ready(call.as_mut().poll(cx))).await {
                return answer;
            }
            if turn % TICK_EVERY == 0 {
                self.wall.advance(TICK_MS);
                self.ticks.tick();
            }
            tokio::task::yield_now().await;
        }
        panic!("after {TURNS} turns of the scheduler, this was never answered: {what}");
    }

    /// Gives the other tasks some turns.
    pub async fn turns(&self, count: u32) {
        for _ in 0..count {
            tokio::task::yield_now().await;
        }
    }

    /// What node `at` says of its outbox: `(records not passed, records kept for the operator)`.
    pub async fn outbox(&self, at: usize) -> (u64, u64) {
        let Some(node) = self.node(at) else {
            return (0, 0);
        };
        let said = get(node, "/_tierstore/v1/outbox").await;
        let unpassed = said["unpassed"].as_u64().unwrap_or(u64::MAX);
        let kept = said["kept"].as_array().map_or(0, Vec::len);
        let kept = u64::try_from(kept).unwrap_or(u64::MAX);
        let more = said["more_kept"].as_u64().unwrap_or(0);
        (unpassed, kept + more)
    }

    /// The last report node `at` wrote to the store, if it wrote one.
    pub async fn report(&self, at: usize) -> Option<Value> {
        let prefix = format!("{STATE_PREFIX}nodes/{}/report/", self.slots[at].id);
        let listed = self.store.list(&prefix).await.expect("a listing");
        let last = listed.iter().map(|object| &object.key).max()?;
        let bytes = self.stored(last).await?;
        Some(serde_json::from_slice(&bytes).expect("a report is JSON"))
    }
}

/// The JSON answer of a signed `GET` of `path` on `node`.
pub async fn get(node: &ClaimNode, path: &str) -> Value {
    let reply = node.send("GET", path, &[], b"").await.expect("a request");
    assert_eq!(reply.status, 200, "GET {path}: {}", reply.text());
    serde_json::from_slice(&reply.body).expect("a JSON answer")
}

/// A `POST` of the JSON `body` to the call `path` of `node`.
pub async fn post(node: &ClaimNode, path: &str, body: &Value) -> Reply {
    let text = body.to_string();
    node.send("POST", path, &[], text.as_bytes())
        .await
        .expect("a request")
}

/// The call of the claim API `call` (`claim`, `claim/renew`, `claim/release`) for `prefix` at
/// `generation`.
pub async fn claim_call(node: &ClaimNode, call: &str, prefix: &str, generation: u64) -> Reply {
    let body = json!({"prefix": prefix, "generation": generation, "valid_for_ms": VALID_FOR_MS});
    post(node, &format!("/_tierstore/v1/{call}"), &body).await
}

/// What `node` says of its claim of `prefix`: `(state, generation)`.
pub async fn claim_state(node: &ClaimNode, prefix: &str) -> (String, Option<u64>) {
    let said = get(node, &format!("/_tierstore/v1/claims/{prefix}")).await;
    let state = said["state"].as_str().unwrap_or_default().to_owned();
    (state, said["generation"].as_u64())
}

/// A put of `key` asking for `disk`, create-only when `create_only`, answered.
pub async fn put(node: &ClaimNode, key: &str, create_only: bool, body: &[u8]) -> Reply {
    let length = body.len().to_string();
    let mut extra = vec![
        ("x-tierstore-ack", "disk"),
        ("content-length", length.as_str()),
    ];
    if create_only {
        extra.push(("if-none-match", "*"));
    }
    let uri = format!("/{BUCKET}/{key}");
    node.send("PUT", &uri, &extra, body)
        .await
        .expect("a request")
}

/// The level a put was answered at, if it was answered 200.
pub fn answered_at(reply: &Reply) -> Option<String> {
    if reply.status != 200 {
        return None;
    }
    reply.header("x-tierstore-ack").map(str::to_owned)
}
