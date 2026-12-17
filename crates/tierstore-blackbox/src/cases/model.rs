//! A rig of the cases' tests: a model of a node as the cases see it from outside, whose clock
//! moves only when a case pauses, with a switch for each way a node can go wrong that a case is
//! the test of.
//!
//! A Prepare places its tree at once, unless the upstream fails (the source
//! waits), the disk is full and the model refuses then, or the node holds `max_placements` (the
//! preparation is unmade; the next Prepare or Mount tries again). A Mount answers the placed
//! source's directory, or "unavailable" with the node's reason. A Release frees the place, unless
//! the model keeps it (komira-ai/tierstore#619 undone). A restart forgets the sources and keeps the
//! placements, as the node keeps them on disk. A switch ends with the instances the model has
//! running; a force can leave the mount dead for a time, with `/readyz` as the model has it say,
//! and any switch can cut the sources mounted before it.
//!
//! A Mount answers the directory where the documentation puts a source's (`documented`), under
//! the model's mount point. A stand-in job sees its tree and put directory owned by uid and gid
//! 1000, the tree's directory mode 0755 and the put directory's 0700, and its commit reach the
//! upstream as the key below `put/`. The gauges show each bounded gauge beside its limit. The
//! model's switches for the contract cases change each of those as a release once did, or would:
//! the shape of the path, the owner or mode the job sees, a commit that fails or never reaches
//! the upstream, a tree without its sidecar refused, the update check's trees read from the
//! upstream, gauges a release does not show, a place kept while a file of it is held open after
//! its Release, a Prepare refused after a restart for a source the agent held across it, and the
//! holds of the placed trees (`holders`) forgotten at a restart or kept past a Release or a Sweep.
//!
//! The model holds the tree of every placed source, as the node keeps the groups of a placed tree
//! from its evictor; a Release and a Sweep end the holds of their sources, and a restart keeps
//! them, as the node rebuilds them from its placements.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

use objstore_s3::s3::fake::Serving;
use tierstore_trees_api::provider::v1::Source;

use super::cluster_model::ClusterModel;
use super::during_model::LoadModel;
use crate::holders::Holds;
use crate::job::{CONTAINER_IDS, Job, Seen, Stat};
use crate::metrics::{Bounded, Gauges};
use crate::provider::{Code, Refusal};
use crate::rig::{Call, Reply, Rig, Switch, Target};
use crate::tree::{Tree, TreeFault};

use super::documented;

/// The model's mount point.
pub(crate) const MOUNTPOINT: &str = "/n/fs";

/// The limits the model shows beside the gauges of `crate::metrics::BOUNDED`, in that order:
/// 16,384 sources, 64 blocking threads.
pub(crate) const LIMITS: [u64; 2] = [16_384, 64];

/// The blocking threads the model shows.
const THREADS: u64 = 4;

/// What a Prepare or a Mount of a node with no mount provider has for an answer.
pub(crate) const NO_PROVIDER: &str = "/s/provider.sock: No such file or directory (os error 2)";

pub(crate) fn unavailable(message: &str) -> Refusal {
    Refusal {
        code: Code::Unavailable,
        message: message.to_owned(),
    }
}

/// A mount that a force leaves dead: what `/readyz` answers meanwhile, and for how long (none:
/// for good).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Dead {
    pub ready: u16,
    pub lasts: Option<Duration>,
}

/// The error a read through a dead mount gets.
const DEAD_READ: &str = "Transport endpoint is not connected (os error 107)";

/// The model (module docs); every switch is off in [`Model::healthy`].
#[derive(Debug)]
pub(crate) struct Model {
    pub now: Duration,
    sources: BTreeMap<PathBuf, String>,
    placed: BTreeSet<PathBuf>,
    lingering: usize,
    pub max_placements: usize,
    serving: Serving,
    pub idle: u64,
    stalled: u64,
    alive: bool,
    disk_full: bool,
    pub calls: Vec<String>,
    /// A Release leaves the place counted (#619 undone).
    pub release_keeps_place: bool,
    /// A stall reaches none of the node's reads.
    pub stall_unreached: bool,
    /// The preparations stay under way after a stall.
    pub preparations_stuck: bool,
    /// The node shows more blocking threads than the limit it shows beside them.
    pub threads_over_limit: bool,
    /// How a Mount is answered while the upstream fails.
    pub failing_answer: Refusal,
    /// How a Prepare and a Mount are answered with the disk full; none: the tree is served.
    pub full_answer: Option<Refusal>,
    /// How a read is answered with the disk full; none: as the tree.
    pub full_read: Option<TreeFault>,
    /// The node dies at a Mount with its disk full.
    pub full_kills: bool,
    /// The disk stays full after the rig frees it.
    pub full_sticks: bool,
    /// A restart drops the placements too.
    pub restart_drops_places: bool,
    /// How every read is answered; none: as the tree.
    pub read_fault: Option<TreeFault>,
    /// How a Mount past `max_placements` is answered; none: as the node answers it.
    pub too_many_answer: Option<Refusal>,
    /// A failing upstream still lets the trees be placed.
    pub failing_serves: bool,
    /// The bytes the resident memory grows by at each read of it.
    pub leak_per_read: u64,
    /// The time each Mount takes, on the model's clock.
    pub mount_takes: Duration,
    /// The upstream goes on as it was when the rig has it serve all again (a failure goes on).
    pub failing_sticks: bool,
    /// The stop of the rig fails, saying this.
    pub stop_fails: Option<String>,
    /// The node has no mount provider: a Prepare has no answer.
    pub no_fs: bool,
    /// The status of `/readyz`.
    pub ready: u16,
    /// The objects put into the upstream, which the S3 front serves; `front_wrong` changes the
    /// first byte of each it serves, `front_fails` fails each read.
    objects: BTreeMap<String, Vec<u8>>,
    pub front_wrong: bool,
    pub front_fails: bool,
    /// The next answers of a call, by its name and the run of its source ("" for any), before
    /// the model's own.
    pub next: VecDeque<(&'static str, &'static str, Refusal)>,
    /// The rig fails at this call, by its name (`serve_as all`: only a `serve_as` that has the
    /// upstream serve all again).
    pub rig_fails: Option<&'static str>,
    /// The instances that run, by letter.
    pub running: Vec<char>,
    /// A force leaves the mount dead as this says; none: it leaves it working.
    pub force_dead: Option<Dead>,
    /// A force leaves these instances running; none: the live one alone.
    pub force_leaves: Option<Vec<char>>,
    /// A hand-over, a restart and a crash cut the sources mounted before them, as a force does.
    pub switch_cuts_held: bool,
    /// How long a hand-over begun ([`Rig::begin_hand_over`]) runs, on the model's clock.
    pub handover_takes: Duration,
    /// The provider's socket takes no connection while a hand-over runs (released tierstore: the
    /// old instance closes it at `ready`, the new one binds it once it holds the cache's lock).
    pub handover_gap: bool,
    /// A read through the mount fails while a hand-over runs.
    pub handover_read_fault: bool,
    /// The hand-over under way: when it ends, and the instance it ends with.
    handing: Option<(Duration, char)>,
    /// Until when the mount is dead, and what `/readyz` answers meanwhile.
    dead: Option<(u16, Duration)>,
    /// The directories of the sources a switch has cut, until they are mounted again.
    cut: BTreeSet<PathBuf>,
    /// A Mount answers `<mountpoint>/<run>`, not the documented path.
    pub shape_wrong: bool,
    /// The owner and group a job sees its tree and put directory owned by, and the mode of each.
    pub owner: (u32, u32),
    pub tree_mode: u32,
    pub put_mode: u32,
    /// A job's commit fails, saying this.
    pub commit_fails: Option<String>,
    /// A job's commit succeeds and never reaches the upstream.
    pub commit_unsent: bool,
    /// A Mount of a tree written without its sidecar is answered so.
    pub list_only_answer: Option<Refusal>,
    /// The update check's trees (any tree not put into the upstream) are read from the upstream.
    pub check_reads_upstream: bool,
    /// The node shows none of the bounded gauges and limits.
    pub gauges_unshown: bool,
    /// A Release of a source whose file is held open keeps its place until the file is closed.
    pub release_keeps_held: bool,
    /// A Prepare of a source the model knew before the last switch is answered so.
    pub reprepare_answer: Option<Refusal>,
    /// A restart or a switch forgets the holds of the sources placed before it, until each is
    /// mounted again (no rebuild from the placements).
    pub restart_forgets_holds: bool,
    /// A Release or a Sweep leaves the holds of its sources.
    pub release_keeps_holds: bool,
    /// The run of each source's directory.
    runs: BTreeMap<PathBuf, String>,
    /// The placed sources whose holds a restart forgot, and the released ones whose holds stay.
    unheld: BTreeSet<PathBuf>,
    stale: BTreeSet<PathBuf>,
    /// The trees put into the upstream, by key: whether each has its sidecar there.
    trees: BTreeMap<String, bool>,
    /// The upstream's requests, by key.
    requests: BTreeMap<String, u64>,
    /// The directories of the files held open, and of those whose places their Releases kept.
    held: Vec<PathBuf>,
    kept: BTreeSet<PathBuf>,
    /// The sources known at the last switch.
    switched: BTreeSet<PathBuf>,
    /// Each switch made, with when it began and when it ends.
    pub(crate) switches_made: Vec<(Switch, Duration, Duration)>,
    /// The load on the mount and its switches (`during_model`).
    pub(crate) load: LoadModel,
    /// The nodes and the upstream of the cases of write-behind ownership (`cluster_model`).
    pub(crate) cluster: ClusterModel,
}

impl Model {
    pub(crate) fn healthy() -> Self {
        Self {
            now: Duration::ZERO,
            sources: BTreeMap::new(),
            placed: BTreeSet::new(),
            lingering: 0,
            max_placements: 1024,
            serving: Serving::All,
            idle: 200 << 20,
            stalled: 0,
            alive: true,
            disk_full: false,
            calls: Vec::new(),
            release_keeps_place: false,
            stall_unreached: false,
            preparations_stuck: false,
            threads_over_limit: false,
            failing_answer: unavailable("the read of cas/l/... failed: 503 SlowDown"),
            full_answer: Some(unavailable(
                "the tree was not made: No space left on device (os error 28)",
            )),
            full_read: None,
            full_kills: false,
            full_sticks: false,
            restart_drops_places: false,
            read_fault: None,
            too_many_answer: None,
            failing_serves: false,
            leak_per_read: 0,
            mount_takes: Duration::ZERO,
            failing_sticks: false,
            stop_fails: None,
            no_fs: false,
            ready: 200,
            objects: BTreeMap::new(),
            front_wrong: false,
            front_fails: false,
            next: VecDeque::new(),
            rig_fails: None,
            running: vec!['a'],
            force_dead: None,
            force_leaves: None,
            switch_cuts_held: false,
            handover_takes: Duration::from_secs(3),
            handover_gap: false,
            handover_read_fault: false,
            handing: None,
            dead: None,
            cut: BTreeSet::new(),
            shape_wrong: false,
            owner: CONTAINER_IDS,
            tree_mode: 0o755,
            put_mode: 0o700,
            commit_fails: None,
            commit_unsent: false,
            list_only_answer: None,
            check_reads_upstream: false,
            gauges_unshown: false,
            release_keeps_held: false,
            reprepare_answer: None,
            restart_forgets_holds: false,
            release_keeps_holds: false,
            runs: BTreeMap::new(),
            unheld: BTreeSet::new(),
            stale: BTreeSet::new(),
            trees: BTreeMap::new(),
            requests: BTreeMap::new(),
            held: Vec::new(),
            kept: BTreeSet::new(),
            switched: BTreeSet::new(),
            switches_made: Vec::new(),
            load: LoadModel::default(),
            cluster: ClusterModel::default(),
        }
    }

    /// Ends the hand-over under way with the instance it hands over to running alone: that
    /// instance, or none when no hand-over runs.
    pub(crate) fn end_hand_over(&mut self) -> Option<char> {
        let (_, other) = self.handing.take()?;
        self.running = vec![other];
        Some(other)
    }

    /// The directory the model answers for `source`.
    fn dir_of(&self, source: &Source) -> PathBuf {
        if self.shape_wrong {
            Path::new(MOUNTPOINT).join(&source.run)
        } else {
            documented(Path::new(MOUNTPOINT), source)
        }
    }

    /// Ends the source at `at`, as a Release does.
    fn end(&mut self, at: PathBuf) {
        self.sources.remove(&at);
        if self.release_keeps_holds && self.placed.contains(&at) {
            self.stale.insert(at.clone());
        }
        if self.placed.remove(&at) {
            if self.release_keeps_held && self.held.contains(&at) {
                self.lingering += 1;
                self.kept.insert(at);
            } else if self.release_keeps_place {
                self.lingering += 1;
            }
        }
    }

    /// Forgets the holds of the placed sources, if a restart does.
    fn forget_holds(&mut self) {
        if self.restart_forgets_holds {
            self.unheld = self.placed.clone();
        }
    }

    /// Counts a request of the upstream for `key`.
    fn request(&mut self, key: &str) {
        *self.requests.entry(key.to_owned()).or_default() += 1;
    }

    fn count(&self) -> usize {
        self.placed.len() + self.lingering
    }

    /// The model's next answer of `call` of the source of `run`, if a test set one.
    fn scripted(&mut self, call: &'static str, run: &str) -> Result<(), Refusal> {
        let at = (self.next.iter())
            .position(|(name, of, _)| *name == call && (of.is_empty() || *of == run));
        at.and_then(|at| self.next.remove(at))
            .map_or(Ok(()), |(_, _, refusal)| Err(refusal))
    }

    fn rig(&self, call: &'static str) -> Result<(), String> {
        if self.rig_fails == Some(call) {
            return Err(format!("{call} failed"));
        }
        Ok(())
    }

    /// Places the source at `run` if the node can now: none, or why it cannot.
    fn place(&mut self, run: &Path) -> Result<(), Refusal> {
        if matches!(self.serving, Serving::Failing { .. }) && !self.failing_serves {
            return Err(self.failing_answer.clone());
        }
        if self.disk_full
            && let Some(refusal) = &self.full_answer
        {
            return Err(refusal.clone());
        }
        if self.placed.contains(run) {
            return Ok(());
        }
        if self.count() >= self.max_placements {
            return Err(self.too_many_answer.clone().unwrap_or_else(|| {
                let held = self.count();
                unavailable(&format!(
                    "the tree was not made: too many placements: placements: budget {}, held \
                     {held} ({held} in use), needed 1: every item that holds it is in use",
                    self.max_placements
                ))
            }));
        }
        self.placed.insert(run.to_path_buf());
        Ok(())
    }

    fn no_fs_or(&self) -> Result<(), Refusal> {
        if self.no_fs {
            return Err(Refusal {
                code: Code::NoAnswer,
                message: NO_PROVIDER.to_owned(),
            });
        }
        Ok(())
    }

    /// The status `/readyz` answers, and whether the mount is dead now.
    fn readiness(&self) -> (u16, bool) {
        match self.dead {
            Some((ready, until)) if self.now < until => (ready, true),
            _ => (self.ready, false),
        }
    }

    fn alive_or(&self) -> Result<(), Refusal> {
        if self.alive {
            Ok(())
        } else {
            Err(Refusal {
                code: Code::NoAnswer,
                message: "no node".to_owned(),
            })
        }
    }

    /// How a read of the tree at `at` is answered.
    fn read_at(&self, at: &Path) -> Result<(), TreeFault> {
        if let Some(fault) = &self.read_fault {
            return Err(fault.clone());
        }
        let handing = self.handing.is_some() && self.handover_read_fault;
        if handing || self.readiness().1 || self.cut.contains(at) {
            return Err(TreeFault::Unreadable {
                path: "f0".to_owned(),
                why: DEAD_READ.to_owned(),
            });
        }
        match (&self.full_read, self.disk_full) {
            (Some(fault), true) => Err(fault.clone()),
            _ => Ok(()),
        }
    }
}

impl Rig for Model {
    async fn prepare(&mut self, source: &Source, tree: &str) -> Result<(), Refusal> {
        self.calls.push(format!("Prepare {}", source.run));
        self.alive_or()?;
        self.scripted("prepare", &source.run)?;
        self.no_fs_or()?;
        let at = self.dir_of(source);
        if let Some(refusal) = &self.reprepare_answer
            && self.switched.contains(&at)
        {
            return Err(refusal.clone());
        }
        if self.check_reads_upstream && !self.trees.contains_key(tree) {
            self.request(tree);
        }
        self.sources.insert(at.clone(), tree.to_owned());
        self.runs.insert(at.clone(), source.run.clone());
        if matches!(self.serving, Serving::Stalled { .. }) && !self.stall_unreached {
            self.stalled += 1;
        }
        // A preparation that cannot place the tree now is no answer of the Prepare's.
        let _ = self.place(&at);
        Ok(())
    }

    async fn mount(&mut self, source: &Source) -> Result<PathBuf, Refusal> {
        self.calls.push(format!("Mount {}", source.run));
        self.now += self.mount_takes;
        self.alive_or()?;
        self.scripted("mount", &source.run)?;
        if self.disk_full && self.full_kills {
            self.alive = false;
            return self.alive_or().map(|()| PathBuf::new());
        }
        let at = self.dir_of(source);
        let tree = self.sources.get(&at).cloned();
        if tree.is_none() && !self.placed.contains(&at) {
            return Err(unavailable("the source is not prepared here"));
        }
        if let (Some(refusal), Some(false)) = (
            &self.list_only_answer,
            tree.as_ref().and_then(|tree| self.trees.get(tree)),
        ) {
            return Err(refusal.clone());
        }
        if tree.is_some() {
            self.place(&at)?;
        }
        self.cut.remove(&at);
        self.unheld.remove(&at);
        Ok(at)
    }

    async fn release(&mut self, source: &Source) -> Result<(), Refusal> {
        self.calls.push(format!("Release {}", source.run));
        self.alive_or()?;
        self.scripted("release", &source.run)?;
        let at = self.dir_of(source);
        self.end(at);
        Ok(())
    }

    async fn sweep(&mut self, agent: &str, keep: &[String]) -> Result<u32, Refusal> {
        self.calls
            .push(format!("Sweep {agent} keep {}", keep.join(",")));
        self.alive_or()?;
        self.scripted("sweep", "")?;
        let ended: Vec<PathBuf> = (self.sources.keys().chain(&self.placed))
            .filter(|at| self.runs.get(*at).is_none_or(|run| !keep.contains(run)))
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let released = u32::try_from(ended.len()).unwrap_or(u32::MAX);
        for at in ended {
            self.end(at);
        }
        Ok(released)
    }

    async fn holders(&mut self) -> Result<Holds, String> {
        self.rig("holders")?;
        let held = (self.placed.difference(&self.unheld)).chain(&self.stale);
        let runs = held.filter_map(|at| self.runs.get(at).cloned()).collect();
        Ok(Holds { runs, omitted: 0 })
    }

    async fn read(&mut self, at: &Path, _tree: &Tree) -> Result<(), TreeFault> {
        self.read_at(at)
    }

    fn placements(&mut self) -> Result<usize, String> {
        self.rig("placements")?;
        Ok(self.count())
    }

    fn resident(&mut self) -> Result<u64, String> {
        self.rig("resident")?;
        self.idle += self.leak_per_read;
        Ok(self.idle)
    }

    async fn gauges(&mut self) -> Result<Gauges, String> {
        self.rig("gauges")?;
        let threads = if self.threads_over_limit {
            LIMITS[1] + 1
        } else {
            THREADS
        };
        let values = [(self.sources.len() + self.lingering) as u64, threads];
        let mut bounded = [Bounded::default(); 2];
        if !self.gauges_unshown {
            for (at, value) in values.into_iter().enumerate() {
                bounded[at] = Bounded {
                    value: Some(value),
                    limit: Some(LIMITS[at]),
                };
            }
        }
        Ok(Gauges {
            preparing: Some(u64::from(self.preparations_stuck)),
            bounded,
        })
    }

    async fn put(&mut self, tree: &Tree) -> Result<(), String> {
        self.rig("put")?;
        self.objects.extend(tree.objects().iter().cloned());
        let sidecar = self.objects.contains_key(tree.sidecar_key());
        self.trees.insert(tree.key().to_owned(), sidecar);
        Ok(())
    }

    async fn ready(&mut self) -> Result<(u16, String), String> {
        self.rig("ready")?;
        Ok((self.readiness().0, "ready read-cache\n".to_owned()))
    }

    async fn front_read(&mut self, key: &str, len: u64) -> Result<Vec<u8>, String> {
        if self.front_fails {
            return Err("403 SignatureDoesNotMatch".to_owned());
        }
        let mut bytes = self.objects.get(key).cloned().unwrap_or_default();
        bytes.truncate(usize::try_from(len).unwrap_or(usize::MAX));
        if self.front_wrong {
            bytes[0] ^= 1;
        }
        Ok(bytes)
    }

    async fn serve_as(&mut self, serving: Serving) -> Result<(), String> {
        self.rig("serve_as")?;
        if serving == Serving::All {
            self.rig("serve_as all")?;
        }
        // A stall armed after the load began reading the stalled tree finds its pack, one cell,
        // filled by the first read: it holds none of the node's reads.
        if matches!(serving, Serving::Stalled { .. }) && self.load.reads_cold() {
            self.stall_unreached = true;
        }
        self.cluster.serving(&serving);
        if !(self.failing_sticks && serving == Serving::All) {
            self.serving = serving;
        }
        Ok(())
    }

    async fn stalled(&mut self) -> Result<u64, String> {
        self.rig("stalled")?;
        // A read of the load's stalled tree is held by a stall of the upstream, as a Prepare's is.
        let cold = self.load.reads_cold()
            && matches!(self.serving, Serving::Stalled { .. })
            && !self.stall_unreached;
        let held = self.cluster.held.len() as u64;
        Ok(self.stalled + u64::from(cold) + held)
    }

    async fn requests_of(&mut self, key: &str) -> Result<u64, String> {
        self.rig("requests_of")?;
        Ok(self.requests.get(key).copied().unwrap_or_default())
    }

    async fn call(&mut self, target: Target, call: &Call) -> Result<Reply, String> {
        self.rig("call")?;
        self.calls.push(format!("{} {}", call.method, call.path));
        self.cluster.call(target, call)
    }

    fn mountpoint(&self) -> PathBuf {
        PathBuf::from(MOUNTPOINT)
    }

    async fn job(&mut self, job: &Job) -> Result<Seen, String> {
        self.rig("job")?;
        let (uid, gid) = self.owner;
        let stat = |mode| Stat {
            uid,
            gid,
            mode,
            dir: true,
        };
        let commit = self.commit_fails.clone().map_or(Ok(()), Err);
        if commit.is_ok() && !self.commit_unsent {
            let below = job.put.strip_prefix(Path::new(MOUNTPOINT).join("put"));
            let dir = below.map_err(|_| format!("{} is no put directory", job.put.display()))?;
            self.request(&format!("{}/{}", dir.display(), job.name));
        }
        let read = self.read_at(&job.tree).map_err(|fault| fault.to_string());
        Ok(Seen {
            ids: CONTAINER_IDS,
            tree: Ok(stat(self.tree_mode)),
            read,
            put: Ok(stat(self.put_mode)),
            commit,
        })
    }

    fn hold(&mut self, at: &Path, _tree: &Tree) -> Result<(), String> {
        self.rig("hold")?;
        self.held.push(at.to_path_buf());
        Ok(())
    }

    async fn read_held(&mut self) -> Vec<String> {
        let dead = self.readiness().1;
        (self.held.iter())
            .filter(|at| dead || self.cut.contains(*at))
            .map(|at| format!("the held {}/f0: {DEAD_READ}", at.display()))
            .collect()
    }

    fn let_go(&mut self) {
        self.held.clear();
        self.lingering -= self.kept.len();
        self.kept.clear();
    }

    async fn restart(&mut self) -> Result<(), String> {
        self.rig("restart")?;
        self.calls.push("restart".to_owned());
        self.forget_holds();
        self.sources.clear();
        if self.restart_drops_places {
            self.placed.clear();
        }
        Ok(())
    }

    async fn begin_hand_over(&mut self) -> Result<String, String> {
        self.rig("switch")?;
        self.calls.push("switch hand-over".to_owned());
        let live = *self.running.first().ok_or("no instance runs")?;
        let other = if live == 'a' { 'b' } else { 'a' };
        self.running = vec![live, other];
        let until = self.now.saturating_add(self.handover_takes);
        self.handing = Some((until, other));
        self.switches_made.push((Switch::HandOver, self.now, until));
        Ok(format!("the model started {other}"))
    }

    async fn hand_over_ended(&mut self) -> Option<Result<String, String>> {
        let (until, other) = self.handing?;
        if self.now < until {
            return None;
        }
        self.handing = None;
        self.running = vec![other];
        self.forget_holds();
        if self.switch_cuts_held {
            self.cut = self.placed.clone();
        }
        Some(Ok("the model ran hand-over".to_owned()))
    }

    fn socket_listens(&mut self) -> bool {
        self.alive && !self.no_fs && !(self.handing.is_some() && self.handover_gap)
    }

    async fn switch(&mut self, how: Switch) -> Result<String, String> {
        self.rig("switch")?;
        self.calls.push(format!("switch {}", how.name()));
        self.switches_made.push((how, self.now, self.now));
        let live = *self.running.first().ok_or("no instance runs")?;
        let other = if live == 'a' { 'b' } else { 'a' };
        self.running = match how {
            Switch::HandOver => vec![other],
            Switch::Restart | Switch::Crash => vec![live],
            Switch::Force => self.force_leaves.clone().unwrap_or_else(|| vec![live]),
            Switch::ForceOne => vec![live],
        };
        // A start that finds the mount dead makes a new one.
        self.dead = None;
        if how == Switch::Force
            && let Some(dead) = self.force_dead
        {
            let until = dead
                .lasts
                .map_or(Duration::MAX, |lasts| self.now.saturating_add(lasts));
            self.dead = Some((dead.ready, until));
        }
        if !how.keeps_the_mount() || self.switch_cuts_held {
            self.cut = self.placed.clone();
        }
        self.switched = (self.sources.keys()).chain(&self.placed).cloned().collect();
        self.forget_holds();
        Ok(format!("the model ran {}", how.name()))
    }

    fn running(&mut self) -> Vec<char> {
        self.running.clone()
    }

    fn alive(&mut self) -> bool {
        self.alive
    }

    fn fill_disk(&mut self) -> Result<u64, String> {
        self.rig("fill_disk")?;
        self.disk_full = true;
        Ok(3 << 20)
    }

    fn free_disk(&mut self) -> Result<(), String> {
        self.rig("free_disk")?;
        self.disk_full = self.full_sticks;
        Ok(())
    }

    fn now(&self) -> Duration {
        self.now
    }

    async fn pause(&mut self, time: Duration) {
        self.now += time;
    }

    async fn stop(self) -> Result<(), String> {
        self.stop_fails.map_or(Ok(()), Err)
    }
}
