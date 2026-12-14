//! A seeded schedule: a fake coordinator that places two claimable prefixes on three nodes, and
//! the cuts, kills and moves a seed makes between steps, with the puts it sends and what it
//! checks of their answers and of the store at the end.

use std::collections::{BTreeMap, BTreeSet};

use crate::world::{STEP_MS, VALID_FOR_MS, World, answered_at, claim_call, claim_state, put};

/// The nodes of a schedule.
pub const NODES: usize = 3;

/// The claimable prefixes of a schedule (`wb/<topic>/<partition>/`).
pub const PREFIXES: [&str; 2] = ["wb/t0/p0/", "wb/t0/p1/"];

/// The steps of a schedule.
pub const STEPS: u32 = 48;

/// How long a coordinator that follows the rule of 4.3 waits after it last heard from an owner
/// that it cannot release: `valid_for * (1 + 2 * rho) + margin` with `rho` = 1% and a margin of 2 s.
pub const THRESHOLD_MS: u64 = VALID_FOR_MS * 102 / 100 + 2_000;

/// A small deterministic generator (splitmix64), so that a seed is one schedule.
pub struct Rng(u64);

impl Rng {
    /// The generator of `seed`.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number below `n` (`n` above 0).
    pub fn below(&mut self, n: usize) -> usize {
        let n = u64::try_from(n).unwrap_or(u64::MAX).max(1);
        usize::try_from(self.next() % n).unwrap_or(0)
    }

    /// True `per_mille` times in a thousand.
    pub fn chance(&mut self, per_mille: usize) -> bool {
        self.below(1000) < per_mille
    }
}

/// Whether the coordinator keeps the rule of 4.3 or breaks it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    /// It raises a generation only after the old owner released, or after `THRESHOLD_MS` on its
    /// own clock since it last heard from the old owner.
    Follows,
    /// It raises the generation at once, whatever the old owner may still hold.
    Breaks,
}

/// What the coordinator knows of one prefix.
struct Assign {
    generation: u64,
    owner: Option<usize>,
    /// The coordinator's clock when it last heard from the owner.
    last_heard: u64,
    /// Whether the owner has answered a claim of this generation.
    claimed: bool,
}

/// The fake coordinator: it renews the claims of the owners it can reach, and raises the
/// generation of a prefix to give it to another node.
pub struct Coordinator {
    rule: Rule,
    now: u64,
    /// The links between the coordinator and each node that are cut.
    pub cut: [bool; NODES],
    assigns: Vec<Assign>,
    /// The generations raised.
    pub raises: u32,
}

impl Coordinator {
    /// A coordinator at time 0 that has placed nothing.
    pub fn new(rule: Rule) -> Self {
        let assigns = PREFIXES
            .iter()
            .map(|_| Assign {
                generation: 0,
                owner: None,
                last_heard: 0,
                claimed: false,
            })
            .collect();
        Self {
            rule,
            now: 0,
            cut: [false; NODES],
            assigns,
            raises: 0,
        }
    }

    fn reachable(&self, world: &World, at: usize) -> bool {
        !self.cut[at] && world.node(at).is_some()
    }

    fn stale_after(&self) -> u64 {
        match self.rule {
            Rule::Follows => THRESHOLD_MS,
            Rule::Breaks => 2 * STEP_MS,
        }
    }

    /// The node that owns prefix `at` now.
    pub fn owner(&self, at: usize) -> Option<usize> {
        self.assigns[at].owner
    }

    /// Moves the coordinator's clock one step on and does its work of the step: the heartbeat of
    /// each owner it reaches, and the moves in `wanted` (a prefix's new owner), and the moves
    /// that an owner it has not heard from makes of its own.
    pub async fn tend(&mut self, world: &World, rng: &mut Rng, wanted: &[Option<usize>]) {
        self.now += STEP_MS;
        for (at, &wish) in wanted.iter().enumerate().take(PREFIXES.len()) {
            self.heartbeat(world, at).await;
            let owner = self.assigns[at].owner;
            let silent = owner.is_some()
                && self.now.saturating_sub(self.assigns[at].last_heard) > self.stale_after();
            let target = match wish {
                Some(target) if Some(target) != owner && self.reachable(world, target) => {
                    Some(target)
                }
                _ if silent || owner.is_none() => self.pick(world, rng, owner),
                _ => None,
            };
            let Some(target) = target else { continue };
            if !self.may_raise(world, at, wish.is_some()).await {
                continue;
            }
            let assign = &mut self.assigns[at];
            assign.generation += 1;
            assign.owner = Some(target);
            assign.claimed = false;
            assign.last_heard = self.now;
            self.raises += 1;
            self.heartbeat(world, at).await;
        }
    }

    /// A node the coordinator can reach, other than `owner`.
    fn pick(&self, world: &World, rng: &mut Rng, owner: Option<usize>) -> Option<usize> {
        let nodes: Vec<usize> = (0..NODES)
            .filter(|at| Some(*at) != owner && self.reachable(world, *at))
            .collect();
        if nodes.is_empty() {
            return None;
        }
        Some(nodes[rng.below(nodes.len())])
    }

    /// Renews the claim of the owner of prefix `at`, or claims it for it, if the owner is
    /// reachable: the coordinator has then heard from it.
    async fn heartbeat(&mut self, world: &World, at: usize) {
        let Some(owner) = self.assigns[at].owner else {
            return;
        };
        let Some(node) = world.node(owner).filter(|_| !self.cut[owner]) else {
            return;
        };
        let (prefix, generation) = (PREFIXES[at], self.assigns[at].generation);
        if self.assigns[at].claimed {
            let renew = claim_call(node, "claim/renew", prefix, generation);
            let renewed = world.drive("a renewal", renew).await;
            if renewed.status == 200 {
                self.assigns[at].last_heard = self.now;
                return;
            }
        }
        let claimed = world
            .drive("a claim", claim_call(node, "claim", prefix, generation))
            .await;
        if claimed.status == 200 {
            self.assigns[at].claimed = true;
            self.assigns[at].last_heard = self.now;
        }
    }

    /// Whether the generation of prefix `at` may be raised now: for a coordinator that follows
    /// the rule, only if the prefix has no owner, or its owner released (a planned move asks the
    /// owner to), or the coordinator last heard from the owner more than `THRESHOLD_MS` ago.
    async fn may_raise(&self, world: &World, at: usize, planned: bool) -> bool {
        let assign = &self.assigns[at];
        if self.rule == Rule::Breaks || assign.owner.is_none() {
            return true;
        }
        if let Some(owner) = assign.owner
            && planned
            && assign.claimed
            && let Some(node) = world.node(owner).filter(|_| !self.cut[owner])
        {
            let release = claim_call(node, "claim/release", PREFIXES[at], assign.generation);
            let released = world.drive("a release", release).await;
            if released.status == 200 {
                return true;
            }
        }
        self.now.saturating_sub(self.assigns[at].last_heard) > THRESHOLD_MS
    }
}

/// An answer at `disk` or `hot` to a put, which a schedule counts on.
struct Ack {
    node: usize,
    /// The generation of the claim the node answered at `disk` under, if it did.
    generation: Option<u64>,
    key: String,
    body: Vec<u8>,
    create_only: bool,
}

/// What a schedule did, to show it was not empty.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// The generations the coordinator raised.
    pub raises: u32,
    /// The puts answered at `disk`.
    pub disk: u32,
    /// The puts answered at `hot`.
    pub hot: u32,
    /// The plain keys whose store state was judged.
    pub plain_checked: u32,
    /// The create-only keys that were not in the store of a lost node, and were named.
    pub named_lost: u32,
}

/// One run of a seed.
pub struct Run {
    seed: u64,
    rng: Rng,
    coordinator: Coordinator,
    /// Whether a node is killed for good in this seed (at most one), or only for a while.
    for_good: bool,
    lost: Option<usize>,
    store_cut: [bool; NODES],
    restart_at: [Option<u32>; NODES],
    acks: Vec<Ack>,
    /// The plain keys that a node answered at `hot` for: written without a generation.
    hot_plain: BTreeSet<String>,
    /// The last generation each prefix was answered at `disk` under.
    last_generation: [u64; PREFIXES.len()],
    stats: Stats,
    /// The puts sent so far, which numbers the keys.
    sent: u32,
}

impl Run {
    /// The run of `seed` under `rule`; every other seed kills a node for good.
    pub fn new(seed: u64, index: usize, rule: Rule) -> Self {
        Self {
            seed,
            rng: Rng::new(seed),
            coordinator: Coordinator::new(rule),
            for_good: index.is_multiple_of(2),
            lost: None,
            store_cut: [false; NODES],
            restart_at: [None; NODES],
            acks: Vec::new(),
            hot_plain: BTreeSet::new(),
            last_generation: [0; PREFIXES.len()],
            stats: Stats::default(),
            sent: 0,
        }
    }

    /// Runs the schedule over `world`, then restores every link, starts the nodes that were
    /// stopped for a while, waits until every node has copied what it can, and judges the store.
    /// `strict` also judges the answers: no two nodes answer at `disk` for one prefix in one step,
    /// and the generations of the answers of a prefix never go back.
    pub async fn go(mut self, world: &mut World, strict: bool) -> Stats {
        for step in 0..STEPS {
            world.step();
            let wanted = self.events(world, step).await;
            self.coordinator.tend(world, &mut self.rng, &wanted).await;
            self.puts(world, step, strict).await;
            world.turns(50).await;
        }
        self.settle(world).await;
        self.judge(world).await;
        self.stats.raises = self.coordinator.raises;
        self.stats
    }

    /// The cuts, kills, restarts and moves of the step: the moves are what the coordinator is
    /// asked to do, as the new owner of a prefix.
    async fn events(&mut self, world: &mut World, step: u32) -> Vec<Option<usize>> {
        if self.rng.chance(40) {
            let at = self.rng.below(NODES);
            self.coordinator.cut[at] = !self.coordinator.cut[at];
        }
        if self.rng.chance(40) {
            let at = self.rng.below(NODES);
            self.store_cut[at] = !self.store_cut[at];
            world.cut_store(at, self.store_cut[at]);
        }
        for at in 0..NODES {
            if self.restart_at[at] == Some(step) {
                self.restart_at[at] = None;
                world.start(at).await;
            }
        }
        if self.rng.chance(40) {
            let at = self.rng.below(NODES);
            self.kill(world, at, step).await;
        }
        let mut wanted = vec![None; PREFIXES.len()];
        if self.rng.chance(80) {
            let (at, target) = (self.rng.below(PREFIXES.len()), self.rng.below(NODES));
            wanted[at] = Some(target);
        }
        wanted
    }

    /// Kills node `at`: for good (once, with its link to the store up and its report current, so
    /// that the report names what it had not copied), or for a few steps.
    async fn kill(&mut self, world: &mut World, at: usize, step: u32) {
        if world.node(at).is_none() {
            return;
        }
        if !self.for_good {
            world.stop(at).await;
            self.restart_at[at] = Some(step + 3 + u32::try_from(self.rng.below(4)).unwrap_or(0));
            return;
        }
        if self.lost.is_some() || self.store_cut[at] {
            return;
        }
        {
            let world: &World = world;
            let what = "the report of the node that is to be lost names what it has not copied";
            world
                .wait_for(what, || async move {
                    let (unpassed, _) = world.outbox(at).await;
                    match world.report(at).await {
                        Some(report) => report["unpassed"]["records"].as_u64() == Some(unpassed),
                        None => false,
                    }
                })
                .await;
        }
        world.stop(at).await;
        self.lost = Some(at);
    }

    /// The puts of the step, each to a node and a key a seed picks, and what a schedule checks of
    /// their answers.
    async fn puts(&mut self, world: &World, step: u32, strict: bool) {
        let mut at_disk: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); PREFIXES.len()];
        for _ in 0..(1 + self.rng.below(3)) {
            let at = self.rng.below(PREFIXES.len());
            let create_only = self.rng.chance(600);
            let owner = self
                .coordinator
                .owner(at)
                .filter(|owner| world.node(*owner).is_some());
            let target = if create_only && (owner.is_none() || self.rng.chance(200)) {
                let running: Vec<usize> = (0..NODES).filter(|n| world.node(*n).is_some()).collect();
                if running.is_empty() {
                    continue;
                }
                running[self.rng.below(running.len())]
            } else if let Some(owner) = owner {
                owner
            } else {
                continue;
            };
            self.sent += 1;
            let key = if create_only {
                format!("{}seg-{:05}", PREFIXES[at], self.sent)
            } else {
                format!("{}meta-{}", PREFIXES[at], self.rng.below(3))
            };
            let body = format!("seed {} step {step} put {}", self.seed, self.sent).into_bytes();
            let Some(node) = world.node(target) else {
                continue;
            };
            let what = format!(
                "seed {} step {step}: the put of {key} (create-only {create_only}) to node {target}, \
                 its link to the store cut {}",
                self.seed, self.store_cut[target]
            );
            let reply = world
                .drive(&what, put(node, &key, create_only, &body))
                .await;
            let Some(level) = answered_at(&reply) else {
                continue;
            };
            let mut generation = None;
            if level == "disk" {
                let (state, held) = claim_state(node, PREFIXES[at]).await;
                assert_eq!(
                    state, "held",
                    "seed {}: node {target} answered at disk without a claim",
                    self.seed
                );
                generation = held;
                self.stats.disk += 1;
                at_disk[at].insert(target);
                let held = held.unwrap_or(0);
                if strict {
                    assert!(
                        held >= self.last_generation[at],
                        "seed {} step {step}: {} was answered at disk under generation {held} after generation {}",
                        self.seed,
                        PREFIXES[at],
                        self.last_generation[at]
                    );
                }
                self.last_generation[at] = self.last_generation[at].max(held);
            } else {
                self.stats.hot += 1;
                if !create_only {
                    self.hot_plain.insert(key.clone());
                }
            }
            self.acks.push(Ack {
                node: target,
                generation,
                key,
                body,
                create_only,
            });
        }
        if strict {
            for (at, nodes) in at_disk.iter().enumerate() {
                assert!(
                    nodes.len() <= 1,
                    "seed {} step {step}: nodes {nodes:?} both answered at disk for {}",
                    self.seed,
                    PREFIXES[at]
                );
            }
        }
    }

    /// Restores every link, starts the nodes that were stopped for a while, and waits until each
    /// node that runs has copied all it can: what it holds has passed or is kept for the operator.
    async fn settle(&mut self, world: &mut World) {
        for at in 0..NODES {
            world.cut_store(at, false);
            self.coordinator.cut[at] = false;
            if world.node(at).is_none() && self.lost != Some(at) {
                world.start(at).await;
            }
        }
        let world: &World = world;
        for at in 0..NODES {
            let what = "a node copies what it holds to the store";
            world
                .wait_for(what, || async move {
                    let (unpassed, kept) = world.outbox(at).await;
                    unpassed == kept
                })
                .await;
        }
    }

    /// Judges the store: every create-only key answered is there, but those of a node lost for
    /// good that its report names; every plain key holds the last write of its highest
    /// generation, but the keys of the exceptions of 5.2 (a write answered at `hot` has no
    /// generation, and a lost node's report names what it had not copied).
    async fn judge(&mut self, world: &World) {
        let mut named = BTreeSet::new();
        if let Some(at) = self.lost {
            let report = world
                .report(at)
                .await
                .expect("the lost node wrote a report");
            assert_eq!(
                report["more_unpassed"].as_u64(),
                Some(0),
                "seed {}: a report that lists all",
                self.seed
            );
            let oldest = report["oldest"].as_array().cloned().unwrap_or_default();
            named = oldest
                .iter()
                .filter_map(|entry| entry["key"].as_str().map(str::to_owned))
                .collect();
        }
        let mut plain: BTreeMap<&str, Vec<&Ack>> = BTreeMap::new();
        for ack in &self.acks {
            if !ack.create_only {
                plain.entry(&ack.key).or_default().push(ack);
                continue;
            }
            match world.stored(&ack.key).await {
                Some(bytes) => assert_eq!(
                    &bytes[..],
                    ack.body.as_slice(),
                    "seed {}: {}",
                    self.seed,
                    ack.key
                ),
                None => {
                    let named_by_lost = self.lost == Some(ack.node) && named.contains(&ack.key);
                    assert!(
                        named_by_lost,
                        "seed {}: {} was answered by node {} and is not in the store, and no report names it",
                        self.seed, ack.key, ack.node
                    );
                    self.stats.named_lost += 1;
                }
            }
        }
        for (key, writes) in plain {
            if self.hot_plain.contains(key) || named.contains(key) {
                continue;
            }
            let mut last = writes[0];
            for write in writes.iter().copied() {
                if write.generation >= last.generation {
                    last = write;
                }
            }
            let stored = world.stored(key).await;
            assert_eq!(
                stored.as_deref(),
                Some(last.body.as_slice()),
                "seed {}: {key} should hold the last write of generation {:?}",
                self.seed,
                last.generation
            );
            self.stats.plain_checked += 1;
        }
    }
}
