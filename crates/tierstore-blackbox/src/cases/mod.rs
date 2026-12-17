//! The cases of the black-box test, each against a node of its own (README.md has what each
//! asserts and which failure of the farm it is the test of):
//!
//! - [`Case::NoFs`]: the node started without its `fs` interface and its mount provider, as a farm
//!   job can run it (an ordinary user, no capability, no FUSE device): it serves through its S3
//!   front, and a Prepare has no answer.
//! - [`Case::NodeFile`]: the node started on the farm's own Linux build node file: the update
//!   check's two trees served from the node itself, the cold store asked for none of their keys,
//!   and a tree with its sidecar, one without (its list alone) and a large one each read
//!   byte-exact through the mount.
//! - [`Case::Presentation`]: on the farm's file, a Mount answers the documented path
//!   (`mount-provider/<agent>/<run>/[a<attempt>/]<index>`), and a stand-in job of uid 1000 sees its
//!   tree's directory and its put directory owned by it (0755 and 0700), reads its tree and
//!   commits a file to the cold store.
//! - [`Case::Cycles`] (T1): Prepare, Mount, read and Release, over and over, at the node's
//!   defaults: every cycle succeeds, and no placement is left a while after the last Release.
//! - [`Case::Placements`] (T2): a burst of Prepares past `trees.max_placements`: each Mount past it
//!   is refused "unavailable" with its reason, and the places free soon after the Releases.
//! - [`Case::ReleaseBurst`]: `max_placements` mounts held open, by a file of each, and
//!   released while held: the node's holds (`holders`) name none of them, and a burst of Prepares
//!   and Mounts then gets every one of its trees.
//! - [`Case::Stall`] (T3): the upstream stalled while Prepares arrive: every bounded gauge the
//!   node shows stays within the limit it shows, and its preparations are idle and it holds no
//!   source soon after.
//! - [`Case::Restart`]: the node killed between a Prepare and its Mount, and started again: the
//!   agent, asking again, gets its tree.
//! - [`Case::RestartHeld`]: mounts held open across a restart and a crash of the node (its
//!   descriptor store keeping the mount): the node's holds name every held source before any read
//!   or Mount, and not a source released before, the held files read as their trees, and a Prepare
//!   and a Mount of each source again get its tree, with no restart of the agent; a Sweep that
//!   omits a run ends its holds.
//! - [`Case::Errors`]: the upstream answering only errors for a while: every start waits
//!   (unavailable, never a refusal), the memory stays bounded, and the trees come after.
//! - [`Case::Disk`]: the disk of the cache full: each answer is a success or a refusal with its
//!   reason, nothing reads wrong, the node lives on, and a tree comes once the disk has room.
//! - [`Case::FuseHandOver`], [`Case::FuseStalled`], [`Case::FuseLostReply`], [`Case::FuseWays`]:
//!   tierstore switched while lanes call on its mount (`during`): every request is answered within
//!   a bound of its arrival during the switch, a handle opened before reads after it, and no
//!   request is left waiting.
//! - [`Case::Switch`]: tierstore switched to another process by each way an update, a restart, a
//!   crash or hostkeeper's force switches it: a job that reads through the mount afterwards gets
//!   its tree, or `/readyz` says the node is not ready; never an error of the mount behind a 200.
//!
//! - [`Case::OwnerReads`]: two nodes over one upstream, write-behind ownership (no mount): one
//!   claims a prefix and answers a segment at `disk`, the other claims at the next generation and
//!   reads the segment, and the first, with no claim, answers a put at `hot`.
//! - [`Case::ClaimsUpstream`]: one node over a SeaweedFS the case starts, whose outbox has a
//!   prefix with claim segments: the node's start checks the upstream's conditions, and opens the
//!   outbox, or says which condition the upstream refused.
//!
//! A case asks as the job agent does: a Mount answered "unavailable" is followed, after a pause,
//! by a Prepare and a Mount again, until the agent's budget for a tree is spent. Every wait of a
//! case is a bound on a condition it looks for, read on the rig's clock.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tierstore_trees_api::provider::v1::Source;

use crate::during::Loads;
use crate::provider::{Code, Refusal, source};
use crate::rig::Rig;
use crate::tree::{Tree, TreeFault};

mod claims_upstream;
mod cycles;
mod disk;
mod during;
mod errors;
mod node_file;
mod nofs;
mod owner_reads;
mod placements;
mod presentation;
mod release_burst;
mod restart;
mod restart_held;
mod stall;
mod switch;

/// The agent every case's sources are of.
pub(crate) const AGENT: &str = "blackbox-agent";

/// A case of the test (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Case {
    NoFs,
    NodeFile,
    Presentation,
    Cycles,
    Placements,
    ReleaseBurst,
    Stall,
    Restart,
    RestartHeld,
    Errors,
    Disk,
    FuseHandOver,
    FuseStalled,
    FuseLostReply,
    FuseWays,
    Switch,
    OwnerReads,
    ClaimsUpstream,
}

/// How a case of write-behind ownership shapes its rig ([`Case::owns`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Owns {
    /// A second node over the same upstream.
    pub second: bool,
    /// The nodes serve and ask the peer channel.
    pub peers: bool,
    /// The upstream is SeaweedFS, which the rig starts, and not `fake-s3`.
    pub seaweed: bool,
}

impl Case {
    /// Every case, in the order the driver runs them.
    pub(crate) const ALL: [Case; 18] = [
        Case::NoFs,
        Case::NodeFile,
        Case::Presentation,
        Case::Cycles,
        Case::Placements,
        Case::ReleaseBurst,
        Case::Stall,
        Case::Restart,
        Case::RestartHeld,
        Case::Errors,
        Case::Disk,
        Case::FuseHandOver,
        Case::FuseStalled,
        Case::FuseLostReply,
        Case::FuseWays,
        Case::Switch,
        Case::OwnerReads,
        Case::ClaimsUpstream,
    ];

    /// The case's name, as `--case` takes it and the report prints it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Case::NoFs => "start-without-fs",
            Case::NodeFile => "node-file",
            Case::Presentation => "presentation",
            Case::Cycles => "t1-cycles",
            Case::Placements => "t2-placements",
            Case::ReleaseBurst => "release-burst",
            Case::Stall => "t3-stall",
            Case::Restart => "restart",
            Case::RestartHeld => "restart-held",
            Case::Errors => "upstream-errors",
            Case::Disk => "disk-full",
            Case::FuseHandOver => "fuse-handover",
            Case::FuseStalled => "fuse-stalled",
            Case::FuseLostReply => "fuse-lost-reply",
            Case::FuseWays => "fuse-ways",
            Case::Switch => "switch",
            Case::OwnerReads => "owner-reads",
            Case::ClaimsUpstream => "claims-upstream",
        }
    }

    /// Whether the case's node serves the `fs` interface, the FUSE mount, which takes
    /// `/dev/fuse` and a right to mount; `start-without-fs` and the cases of write-behind
    /// ownership have none.
    pub(crate) fn mounts(self) -> bool {
        !matches!(self, Case::NoFs | Case::OwnerReads | Case::ClaimsUpstream)
    }

    /// How the case shapes its rig when it is a case of write-behind ownership: its node files
    /// have an outbox, a policy that opens a prefix to write-behind and a cold store that does
    /// the conditional delete, and `local_cache.write_through = true`.
    pub(crate) fn owns(self) -> Option<Owns> {
        match self {
            Case::OwnerReads => Some(Owns {
                second: true,
                peers: true,
                seaweed: false,
            }),
            Case::ClaimsUpstream => Some(Owns {
                second: false,
                peers: false,
                seaweed: true,
            }),
            _ => None,
        }
    }

    /// Whether the case runs only when it is named (`--case`), not in a run of every case or of
    /// the cases that need no mount: the cases of write-behind ownership need a package that has
    /// them (`owner-reads`) or a SeaweedFS (`claims-upstream`), which the other drivers do not give.
    pub(crate) fn named_only(self) -> bool {
        self.owns().is_some()
    }

    /// The case of the mount during an update this case is, if it is one (`during`).
    pub(crate) fn during(self) -> Option<during::Scenario> {
        match self {
            Case::FuseHandOver => Some(during::Scenario::HandOver),
            Case::FuseStalled => Some(during::Scenario::Stalled),
            Case::FuseLostReply => Some(during::Scenario::LostReply),
            Case::FuseWays => Some(during::Scenario::Ways),
            _ => None,
        }
    }

    /// Whether the case's node runs as the two units of a switch.
    pub(crate) fn switches(self) -> bool {
        matches!(self, Case::Switch | Case::RestartHeld) || self.during().is_some()
    }

    /// Whether the case stalls the fills of a tree (`fuse-stalled`, `fuse-lost-reply`): its node
    /// file sets `fs.fetch_timeout` and has trees prepared without their files read.
    pub(crate) fn stalls(self) -> bool {
        self.during().is_some_and(during::Scenario::stalls)
    }

    /// Whether the case's node runs on the farm's own node file (`crate::farm`).
    pub(crate) fn farm_file(self) -> bool {
        matches!(self, Case::NodeFile | Case::Presentation)
    }

    /// The `trees.max_placements` the case's node is given, when it sets one: T2's and the burst's
    /// limit, and room for every source of T3.
    pub(crate) fn max_placements(self, params: &Params) -> Option<u32> {
        match self {
            Case::Placements | Case::ReleaseBurst => Some(params.max_placements),
            Case::Stall => Some(
                u32::try_from(params.prepares)
                    .unwrap_or(u32::MAX)
                    .saturating_add(1024),
            ),
            _ => None,
        }
    }

    /// The case named `name`.
    pub(crate) fn of(name: &str) -> Option<Case> {
        Case::ALL.into_iter().find(|case| case.name() == name)
    }
}

/// The numbers of the cases (the driver's flags; README.md gives their defaults and why).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Params {
    /// How soon the placements must be gone after the last Release, and the places free after
    /// the Releases of the held sources (T1, T2).
    pub settle: Duration,
    /// How soon the preparations must be idle after the stall ends (T3).
    pub drain: Duration,
    /// The agent's budget for a tree: how long it asks again (`--mount-provider-wait`).
    pub tree_wait: Duration,
    /// The pause between two looks at a condition, and between two asks of the agent.
    pub look: Duration,
    /// How often the resident memory (the case of errors) and the gauges (T3) are read.
    pub sample: Duration,
    /// The most the resident memory may be above its idle size (the case of errors).
    pub memory_bound: u64,
    /// T1: the cycles, and the shape of the tree.
    pub cycles: usize,
    pub cycle_files: usize,
    pub cycle_file_bytes: usize,
    /// T2 and the burst after the Releases: the node's `trees.max_placements`, and the Prepares
    /// past it.
    pub max_placements: u32,
    pub burst: usize,
    /// The node's file: the shape of its large tree.
    pub large_files: usize,
    pub large_file_bytes: usize,
    /// A restart with mounts held: the sources held.
    pub held_sources: usize,
    /// T3: the Prepares, the time they arrive over, how long the upstream stalls, the tree.
    pub prepares: usize,
    pub arrival: Duration,
    pub stall: Duration,
    pub stall_files: usize,
    pub stall_file_bytes: usize,
    /// The case of errors: how long the upstream fails, and the sources that ask meanwhile.
    pub errors_for: Duration,
    pub errors_sources: usize,
    /// The case switch: the trees of one file each that a job reads and releases before the
    /// hand-over, so that the live instance has that many entries of its cache open (each tree
    /// is a pack of its own) and lets go of them at the hand-over (20,000 by default: node-02,
    /// whose hand-over left its mount's lookups failing for 4 minutes, had 15,845); and the pause
    /// between two looks during the hand-over.
    pub handover_trees: usize,
    pub probe: Duration,
    /// The case of a full disk: the cycles while it is full, and the tree.
    pub disk_cycles: usize,
    pub disk_files: usize,
    pub disk_file_bytes: usize,
    /// The cases of the mount during an update (`during`): the node's `fs.threads`; the lanes of
    /// the load; the trees it holds mounted and reads, their files and the bytes of each; the
    /// handles it opens before the switches; the hand-overs of `fuse-handover` and
    /// `fuse-stalled`; how long the load runs before the first switch and after each; and the
    /// stalled tree's files and the node's `fs.fetch_timeout` while it stalls (its parked-read
    /// bound is the fetch engine's wait for a store that does not answer and that).
    pub fs_threads: u32,
    pub load_lanes: usize,
    pub load_trees: usize,
    pub load_files: usize,
    pub load_file_bytes: usize,
    pub handles: usize,
    pub handovers: usize,
    pub between: Duration,
    pub cold_files: usize,
    pub cold_fetch_timeout: Duration,
}

impl Params {
    /// The numbers of the plan of the black-box tests (README.md): T1's 2,100 cycles, T2's burst of
    /// 64 past the default 1,024 placements, T3's 3,000 Prepares of a tree of 16,384 files in 60 s
    /// over a stall of 300 s, preparations idle within 120 s, places free within 60 s, the case of
    /// errors' resident memory under idle plus 1 GiB, and the agent's budget for a tree of 120 s
    /// (`--mount-provider-wait`'s default).
    pub(crate) fn defaults() -> Self {
        Self {
            settle: Duration::from_secs(60),
            drain: Duration::from_secs(120),
            tree_wait: Duration::from_secs(120),
            look: Duration::from_secs(1),
            sample: Duration::from_secs(5),
            memory_bound: 1 << 30,
            cycles: 2100,
            cycle_files: 16,
            cycle_file_bytes: 4096,
            max_placements: 1024,
            burst: 64,
            large_files: 16_384,
            large_file_bytes: 1024,
            held_sources: 4,
            prepares: 3000,
            arrival: Duration::from_secs(60),
            stall: Duration::from_secs(300),
            stall_files: 16_384,
            stall_file_bytes: 64,
            errors_for: Duration::from_secs(60),
            errors_sources: 8,
            handover_trees: 20_000,
            probe: Duration::from_millis(100),
            disk_cycles: 5,
            disk_files: 64,
            disk_file_bytes: 64 << 10,
            fs_threads: 16,
            load_lanes: 64,
            load_trees: 8,
            load_files: 32_768,
            load_file_bytes: 64,
            handles: 64,
            handovers: 3,
            between: Duration::from_secs(5),
            cold_files: 64,
            cold_fetch_timeout: Duration::from_secs(20),
        }
    }
}

/// What came of a case: what failed (none: it passed) and what it saw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Outcome {
    pub failures: Vec<String>,
    pub notes: Vec<String>,
}

impl Outcome {
    fn fail(&mut self, what: impl Into<String>) {
        self.failures.push(what.into());
    }

    fn note(&mut self, what: impl Into<String>) {
        self.notes.push(what.into());
    }

    /// Whether the case passed.
    pub(crate) fn passed(&self) -> bool {
        self.failures.is_empty()
    }
}

/// Runs `case` on `rig`: its outcome, with a failure of the rig itself as a failure of the case,
/// and a node that no longer runs at its end as another.
pub(crate) async fn run<R: Rig + Loads>(case: Case, rig: &mut R, params: &Params) -> Outcome {
    let mut out = Outcome::default();
    let ran = match case {
        Case::NoFs => nofs::run(rig, params, &mut out).await,
        Case::NodeFile => node_file::run(rig, params, &mut out).await,
        Case::Presentation => presentation::run(rig, params, &mut out).await,
        Case::Cycles => cycles::run(rig, params, &mut out).await,
        Case::Placements => placements::run(rig, params, &mut out).await,
        Case::ReleaseBurst => release_burst::run(rig, params, &mut out).await,
        Case::Stall => stall::run(rig, params, &mut out).await,
        Case::Restart => restart::run(rig, params, &mut out).await,
        Case::RestartHeld => restart_held::run(rig, params, &mut out).await,
        Case::Errors => errors::run(rig, params, &mut out).await,
        Case::Disk => disk::run(rig, params, &mut out).await,
        Case::FuseHandOver => during::run(rig, params, &mut out, during::Scenario::HandOver).await,
        Case::FuseStalled => during::run(rig, params, &mut out, during::Scenario::Stalled).await,
        Case::FuseLostReply => {
            during::run(rig, params, &mut out, during::Scenario::LostReply).await
        }
        Case::FuseWays => during::run(rig, params, &mut out, during::Scenario::Ways).await,
        Case::Switch => switch::run(rig, params, &mut out).await,
        Case::OwnerReads => owner_reads::run(rig, params, &mut out).await,
        Case::ClaimsUpstream => claims_upstream::run(rig, params, &mut out).await,
    };
    if let Err(why) = ran {
        out.fail(format!("the rig: {why}"));
    }
    if !rig.alive() {
        out.fail("the node is not running at the end of the case");
    }
    out
}

/// The source `n` of the case `case`: run `js.<case>-<n>`, index 0.
fn source_of(case: &str, n: usize) -> Source {
    source(AGENT, &format!("js.{case}-{n}"), 0)
}

/// The directory tierstore's documentation says a Mount of `source` answers under the mount at
/// `mountpoint` (`params.mountpoint` of crates/tierstore/docs/configuration.md):
/// `<mountpoint>/mount-provider/<agent>/<run>/<index>`, or `.../<run>/a<attempt>/<index>` for a
/// source that names its attempt, the agent and the run in lowercase hex of their bytes.
pub(crate) fn documented(mountpoint: &Path, source: &Source) -> PathBuf {
    let run = mountpoint
        .join("mount-provider")
        .join(hex::encode(&source.agent))
        .join(hex::encode(&source.run));
    let run = if source.attempt == 0 {
        run
    } else {
        run.join(format!("a{}", source.attempt))
    };
    run.join(source.index.to_string())
}

/// Releases each of `sources`, failing the case for each Release refused, then waits for the
/// node to keep no placement, at most `settle`.
async fn release_all<R: Rig>(
    rig: &mut R,
    sources: &[Source],
    p: &Params,
    out: &mut Outcome,
) -> Result<(), String> {
    for source in sources {
        if let Err(refusal) = rig.release(source).await {
            out.fail(format!("the Release of {}: {refusal}", source.run));
        }
    }
    match drained(rig, p.settle, p.look).await? {
        Ok(waited) => out.note(format!(
            "no placement left {waited:?} after the last Release"
        )),
        Err(left) => out.fail(format!(
            "{left} placements left {:?} after the last Release",
            p.settle
        )),
    }
    Ok(())
}

/// A step of a cycle that did not succeed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    Prepare(Refusal),
    Mount(Refusal),
    Read(TreeFault),
    Release(Refusal),
    /// The tree came, but this long past the deadline it was asked by.
    Late(Duration),
}

impl Step {
    /// The provider's answer, when this is a Prepare or a Mount that did not succeed.
    fn refusal(&self) -> Option<&Refusal> {
        match self {
            Step::Prepare(refusal) | Step::Mount(refusal) => Some(refusal),
            Step::Read(_) | Step::Release(_) | Step::Late(_) => None,
        }
    }
}

impl std::fmt::Display for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Step::Prepare(refusal) => write!(f, "Prepare: {refusal}"),
            Step::Mount(refusal) => write!(f, "Mount: {refusal}"),
            Step::Read(fault) => write!(f, "the read: {fault}"),
            Step::Release(refusal) => write!(f, "Release: {refusal}"),
            Step::Late(late) => write!(f, "the tree came {late:?} past the deadline"),
        }
    }
}

/// One cycle of a job's input, each step answered at its first ask: Prepare, Mount, a read of the
/// tree, Release.
async fn cycle<R: Rig>(rig: &mut R, source: &Source, tree: &Tree) -> Result<(), Step> {
    let at = held(rig, source, tree).await?;
    rig.read(&at, tree).await.map_err(Step::Read)?;
    rig.release(source).await.map_err(Step::Release)
}

/// Prepare and Mount of `source`, each answered at its first ask: the tree's directory.
async fn held<R: Rig>(rig: &mut R, source: &Source, tree: &Tree) -> Result<PathBuf, Step> {
    rig.prepare(source, tree.key())
        .await
        .map_err(Step::Prepare)?;
    rig.mount(source).await.map_err(Step::Mount)
}

/// The agent's asks for the tree of `source` until the rig's time `until`: Prepare and Mount,
/// and after a Mount answered as one the agent waits on, a pause and both again. The tree's
/// directory, read as the tree, or the step that failed: a refusal that fails the start, a read
/// that is not the tree's, the last answer when the time ran out, or a tree that came, but after
/// `until` (a Mount can wait for its tree). The agent pauses `look` between two asks.
async fn obtain<R: Rig>(
    rig: &mut R,
    source: &Source,
    tree: &Tree,
    until: Duration,
    look: Duration,
) -> Result<PathBuf, Step> {
    loop {
        let asked = held(rig, source, tree).await;
        let failed = match asked {
            Ok(at) => {
                rig.read(&at, tree).await.map_err(Step::Read)?;
                let late = rig.now().saturating_sub(until);
                return if late.is_zero() {
                    Ok(at)
                } else {
                    Err(Step::Late(late))
                };
            }
            Err(failed) => failed,
        };
        let waiting = failed
            .refusal()
            .filter(|refusal| !refusal.fails_the_start());
        let Some(refusal) = waiting.cloned() else {
            return Err(failed);
        };
        if rig.now() >= until {
            return Err(Step::Mount(Refusal {
                code: refusal.code,
                message: format!(
                    "no tree by the agent's deadline; the last answer: {}",
                    refusal.message
                ),
            }));
        }
        rig.pause(look).await;
    }
}

/// Waits until the node keeps no placement, at most `within` from now: how long that took, or the
/// placements left.
async fn drained<R: Rig>(
    rig: &mut R,
    within: Duration,
    look: Duration,
) -> Result<Result<Duration, usize>, String> {
    let since = rig.now();
    loop {
        let left = rig.placements()?;
        let waited = rig.now().saturating_sub(since);
        if left == 0 {
            return Ok(Ok(waited));
        }
        if waited >= within {
            return Ok(Err(left));
        }
        rig.pause(look).await;
    }
}

/// Waits, at most `within` of the rig's time and looking every `look`, for the node's holds
/// (`holders`) to name the runs of every source of `kept` and of none of `ended`: none once they
/// do, or what the last look found.
async fn holds_as<R: Rig>(
    rig: &mut R,
    kept: &[&Source],
    ended: &[&Source],
    (within, look): (Duration, Duration),
) -> Result<Option<String>, String> {
    let since = rig.now();
    loop {
        let holds = rig.holders().await?;
        let missing: Vec<&str> = (kept.iter())
            .filter(|source| !holds.runs.contains(&source.run))
            .map(|source| source.run.as_str())
            .collect();
        let left: Vec<&str> = (ended.iter())
            .filter(|source| holds.runs.contains(&source.run))
            .map(|source| source.run.as_str())
            .collect();
        if missing.is_empty() && left.is_empty() {
            return Ok(None);
        }
        if rig.now().saturating_sub(since) >= within {
            return Ok(Some(format!(
                "within {within:?} the node held the trees of {} of {} sources it places, not \
                 {missing:?}, and still held those of {left:?}, which had ended ({} holders \
                 omitted from the list)",
                kept.len() - missing.len(),
                kept.len(),
                holds.omitted
            )));
        }
        rig.pause(look).await;
    }
}

/// The resident memory of the node, read at times of the rig, against its idle size.
#[derive(Debug)]
struct Memory {
    idle: u64,
    samples: Vec<(Duration, u64)>,
}

impl Memory {
    /// The memory of a node whose idle size is its resident memory now.
    fn idle<R: Rig>(rig: &mut R) -> Result<Self, String> {
        Ok(Self {
            idle: rig.resident()?,
            samples: Vec::new(),
        })
    }

    /// Reads the resident memory now.
    fn sample<R: Rig>(&mut self, rig: &mut R) -> Result<(), String> {
        let resident = rig.resident()?;
        self.samples.push((rig.now(), resident));
        Ok(())
    }

    /// The samples over the idle size plus `bound`, as failures.
    fn over(&self, bound: u64) -> Vec<String> {
        let most = self.idle.saturating_add(bound);
        self.samples
            .iter()
            .filter(|(_, resident)| *resident > most)
            .map(|(at, resident)| {
                format!(
                    "at {at:?} the resident memory was {} MiB, over the idle {} MiB and {} MiB",
                    resident >> 20,
                    self.idle >> 20,
                    bound >> 20
                )
            })
            .collect()
    }

    /// The largest sample.
    fn peak(&self) -> u64 {
        self.samples
            .iter()
            .map(|(_, r)| *r)
            .max()
            .unwrap_or(self.idle)
    }
}

/// Whether `refusal` is the agent's "wait and ask again" with a reason.
fn waits(refusal: &Refusal) -> bool {
    refusal.code == Code::Unavailable && !refusal.message.is_empty()
}

#[cfg(test)]
mod cluster_model;
#[cfg(test)]
mod cluster_tests;
#[cfg(test)]
mod contract_tests;
#[cfg(test)]
mod during_model;
#[cfg(test)]
mod during_tests;
#[cfg(test)]
pub(crate) mod model;
#[cfg(test)]
mod switch_tests;
#[cfg(test)]
mod tests;
