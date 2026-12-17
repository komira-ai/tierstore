//! `tierstore-blackbox`: runs the cases, each against a node of its own, and reports them.
//!
//! ```text
//! tierstore-blackbox --tierstore <binary> --fake-s3 <binary> --scratch <dir>
//!     [--tierstore-from <binary> --tierstore-to <binary>]
//!     [--case <name>]... [--small-disk <dir>] [the numbers of the cases]
//! tierstore-blackbox <root> [--tierstore-from <binary> --tierstore-to <binary>] [--case <name>]...
//! ```
//!
//! A case that mounts needs a user and a mount namespace in which the program is root, to open
//! `/dev/fuse` and mount in. A run that is not root and selects such a case runs itself again,
//! with the same arguments and the hidden flag `--in-namespace`, under `unshare --user
//! --map-root-user --mount` ([`in_namespace`]); the node, its files and its ids are then the
//! namespace's, and nothing outside sees its mount. A run that is root, or has the flag, runs the
//! cases where it is.
//!
//! The second form is the driver of a `blackbox_test` of buildrules, which runs it with one
//! argument, the root the package under test was unpacked onto: the binary is
//! `<root>/usr/libexec/tierstore/tierstore`, `fake-s3` is the program beside the driver's own,
//! the scratch directory is `<root>/var/tmp/tierstore-blackbox` (made if it is not there), and
//! with no `--case` only the cases that need no mount run (`start-without-fs`): such a run is an
//! ordinary user with no capabilities and no `/dev/fuse`.
//!
//! `--tierstore` is the binary of the package under test (`/usr/libexec/tierstore/tierstore` of
//! the `.deb`); it is started as `<binary> --config <node file>`. Each case gets the directory
//! `<scratch>/<case>`, which must not exist yet. `--small-disk` is a file system of its own (a
//! tmpfs of a few hundred MiB) for the case `disk-full`, which fills it; that case is refused
//! without it. With no `--case`, every case runs.
//!
//! A case that runs a stand-in job in the mount (`presentation`) runs this program again with the
//! hidden flag `--stand-in-job` and the job's arguments, as uid 1000 of a user namespace of its
//! own ([`stand_in_job`], `crate::job`); that run is the job, and does nothing else.
//!
//! The cases of write-behind ownership (`owner-reads`, `claims-upstream`) run only when they are
//! named: they mount nothing, and need a package that has write-behind ownership, and for
//! `claims-upstream`, a SeaweedFS program (`--weed`, or `<root>/usr/bin/weed` under a root), which
//! the case starts as the node's upstream on loopback, with a bucket and a scratch directory of its
//! own in the case's directory, and removes what it made at the end.
//!
//! `--tierstore-from` and `--tierstore-to`, given together, are the two binaries of the case
//! `switch`: its unit `a`, which starts first, runs `--tierstore-from` and its unit `b` runs
//! `--tierstore-to`, so its hand-over switches from the one to the other on the same node file and
//! cache directory, and its force starts both at once. Every other case runs `--tierstore` (or the
//! root's binary). Without them, both units of `switch` run `--tierstore`.
//!
//! A binary a flag names (`--tierstore`, `--tierstore-from`, `--tierstore-to`) that is not there is
//! refused before any case runs, naming the flag and the path.
//!
//! It prints one line per case, `PASS <case>: <what it saw>` or `FAIL <case>: <what failed>`,
//! and exits 0 when every case passed, 1 when one failed, and 2 when its flags are refused.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use clap::Parser;

use crate::cases::{self, Case, Outcome, Params};
use crate::during::Loads;
use crate::live::{HANDOVER_WAIT, Live, NodeCommand, Ownership, Setup, Tuning};
use crate::rig::Rig;
use crate::{job, os};

/// How long a node may take to serve its provider's socket after its start line.
const SOCKET_WAIT: Duration = Duration::from_secs(60);

/// The most budget of a case with its cache in its directory: less on a scratch file system of
/// under twice this size, such as a farm job's of 1 GiB.
const BUDGET_MIB: u64 = 1024;

/// The most of its file system's size a cache's budget takes (the small disk of `disk-full`, or
/// the scratch's): the node refuses a budget over the file system less its free floor.
const SMALL_DISK_SHARE: u64 = 2;

/// The flags of `tierstore-blackbox`.
#[derive(Debug, Parser)]
#[command(
    name = "tierstore-blackbox",
    about = "The black-box test of a released tierstore: its mount provider, driven from outside"
)]
struct Args {
    /// The root the package under test was unpacked onto, in place of the three flags below.
    #[arg(conflicts_with_all = ["tierstore", "fake_s3", "scratch"])]
    root: Option<PathBuf>,
    /// The binary of the package under test.
    #[arg(long, required_unless_present = "root")]
    tierstore: Option<PathBuf>,
    /// The `fake-s3` program, the node's upstream.
    #[arg(long, required_unless_present = "root")]
    fake_s3: Option<PathBuf>,
    /// The directory of the cases' directories.
    #[arg(long, required_unless_present = "root")]
    scratch: Option<PathBuf>,
    /// The binary unit `a` of the case switch runs, the one switched from; with --tierstore-to.
    #[arg(long, requires = "tierstore_to")]
    tierstore_from: Option<PathBuf>,
    /// The binary unit `b` of the case switch runs, the one switched to; with --tierstore-from.
    #[arg(long, requires = "tierstore_from")]
    tierstore_to: Option<PathBuf>,
    /// A case to run (start-without-fs, node-file, presentation, t1-cycles, t2-placements,
    /// release-burst, t3-stall, restart, restart-held, upstream-errors, disk-full, fuse-handover,
    /// fuse-stalled, fuse-lost-reply, fuse-ways, switch, owner-reads, claims-upstream);
    /// again for more. Every case but the last two when none is named.
    #[arg(long = "case", value_parser = case_of)]
    cases: Vec<Case>,
    /// A file system of its own for the cache of `disk-full`, which fills it.
    #[arg(long)]
    small_disk: Option<PathBuf>,
    /// The SeaweedFS program (`weed`) the case `claims-upstream` starts as the node's upstream;
    /// under a root, `usr/bin/weed` of it when left out.
    #[arg(long)]
    weed: Option<PathBuf>,
    /// Set by the program itself when it runs again in its own namespaces: this run is inside them.
    #[arg(long, hide = true)]
    in_namespace: bool,
    /// T1: the cycles.
    #[arg(long, default_value_t = Params::defaults().cycles)]
    cycles: usize,
    /// T2: the node's trees.max_placements.
    #[arg(long, default_value_t = Params::defaults().max_placements, value_parser = clap::value_parser!(u32).range(1..))]
    max_placements: u32,
    /// T2: the Prepares past it.
    #[arg(long, default_value_t = Params::defaults().burst)]
    burst: usize,
    /// T3: the Prepares that arrive while the upstream stalls.
    #[arg(long, default_value_t = u32::try_from(Params::defaults().prepares).unwrap_or(u32::MAX), value_parser = clap::value_parser!(u32).range(1..))]
    prepares: u32,
    /// T3: the seconds they arrive over.
    #[arg(long, default_value_t = Params::defaults().arrival.as_secs())]
    arrival_secs: u64,
    /// T3: the seconds the upstream stalls.
    #[arg(long, default_value_t = Params::defaults().stall.as_secs())]
    stall_secs: u64,
    /// T3: the files of its tree.
    #[arg(long, default_value_t = Params::defaults().stall_files)]
    stall_files: usize,
    /// The case of errors: the MiB the resident memory may be above its idle size.
    #[arg(long, default_value_t = Params::defaults().memory_bound >> 20)]
    memory_bound_mib: u64,
    /// The case of errors: the seconds the upstream fails.
    #[arg(long, default_value_t = Params::defaults().errors_for.as_secs())]
    errors_secs: u64,
    /// The case switch: the trees a job reads before the hand-over, each a pack of the cache.
    #[arg(long, default_value_t = Params::defaults().handover_trees)]
    handover_trees: usize,
    /// The fuse cases: the node's fs.threads.
    #[arg(long, default_value_t = Params::defaults().fs_threads, value_parser = clap::value_parser!(u32).range(1..=252))]
    fs_threads: u32,
    /// The fuse cases: the client threads of the load.
    #[arg(long, default_value_t = Params::defaults().load_lanes)]
    load_lanes: usize,
    /// The fuse cases: the big trees the load reads.
    #[arg(long, default_value_t = Params::defaults().load_trees)]
    load_trees: usize,
    /// The fuse cases: the files of each big tree.
    #[arg(long, default_value_t = Params::defaults().load_files)]
    load_files: usize,
    /// The fuse cases: the hand-overs (a to b, b to a, and so on).
    #[arg(long, default_value_t = Params::defaults().handovers)]
    handovers: usize,
    /// The seconds a sample of the memory (the case of errors) or of the gauges (T3) is read every.
    #[arg(long, default_value_t = Params::defaults().sample.as_secs(), value_parser = clap::value_parser!(u64).range(1..))]
    sample_secs: u64,
}

fn case_of(name: &str) -> Result<Case, String> {
    Case::of(name).ok_or_else(|| {
        let names: Vec<&str> = Case::ALL.iter().map(|case| case.name()).collect();
        format!("no case {name:?}; the cases: {}", names.join(", "))
    })
}

impl Args {
    /// The numbers of the cases.
    fn params(&self) -> Params {
        let defaults = Params::defaults();
        Params {
            cycles: self.cycles,
            max_placements: self.max_placements,
            burst: self.burst,
            prepares: self.prepares as usize,
            arrival: Duration::from_secs(self.arrival_secs),
            stall: Duration::from_secs(self.stall_secs),
            stall_files: self.stall_files,
            memory_bound: self.memory_bound_mib << 20,
            errors_for: Duration::from_secs(self.errors_secs),
            handover_trees: self.handover_trees,
            fs_threads: self.fs_threads,
            load_lanes: self.load_lanes,
            load_trees: self.load_trees,
            load_files: self.load_files,
            handovers: self.handovers,
            sample: Duration::from_secs(self.sample_secs),
            ..defaults
        }
    }

    /// The cases to run, in their order: those named, or every one (under a root, every one that
    /// needs no mount).
    fn cases(&self) -> Result<Vec<Case>, String> {
        let mut cases = match (self.cases.is_empty(), &self.root) {
            (false, _) => self.cases.clone(),
            (true, None) => Case::ALL.into_iter().filter(|c| !c.named_only()).collect(),
            (true, Some(_)) => {
                let plain = |case: &Case| !case.mounts() && !case.named_only();
                Case::ALL.into_iter().filter(plain).collect()
            }
        };
        cases.sort_unstable();
        cases.dedup();
        if cases.contains(&Case::Disk) && self.small_disk.is_none() {
            return Err(
                "the case disk-full needs --small-disk, a file system of its own that it fills; give one, or name the other cases with --case".to_owned(),
            );
        }
        Ok(cases)
    }
}

/// The flag that tells the program it runs inside its own namespaces ([`in_namespace`]).
const INSIDE: &str = "--in-namespace";

/// Whether a run must run itself again in namespaces of its own: it selects a case that mounts,
/// is not inside them already, and is not root.
fn needs_namespace(cases: &[Case], inside: bool, root: bool) -> bool {
    !inside && !root && cases.iter().any(|case| case.mounts())
}

/// The command that runs `exe` with `args` again in a user namespace and a mount namespace of its
/// own, where its user and group are root's (`unshare` of util-linux), and the flag that says it
/// is inside.
fn in_namespace(exe: &Path, args: impl IntoIterator<Item = OsString>) -> Command {
    let mut command = Command::new("unshare");
    command
        .args(["--user", "--map-root-user", "--mount"])
        .arg(exe)
        .args(args)
        .arg(INSIDE);
    command
}

/// Runs `command` and exits as it does (1 when it was ended by a signal); when it cannot be
/// started, 1, saying why on `err`.
fn rerun(command: &mut Command, err: &mut impl Write) -> ExitCode {
    match command.status() {
        Ok(status) => ExitCode::from(
            status
                .code()
                .and_then(|c| u8::try_from(c).ok())
                .unwrap_or(1),
        ),
        Err(why) => {
            let _ = writeln!(err, "tierstore-blackbox: unshare: {why}");
            ExitCode::from(1)
        }
    }
}

/// The programs a run starts and the directory of its cases.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Programs {
    tierstore: PathBuf,
    fake_s3: PathBuf,
    scratch: PathBuf,
    /// The binaries of the units `a` and `b` of the case `switch`, when two are given.
    switch: Option<(PathBuf, PathBuf)>,
}

/// Where the binary of the package is under the root it was unpacked onto.
pub(crate) const PACKAGED_BINARY: &str = "usr/libexec/tierstore/tierstore";

/// Where the SeaweedFS program is under the root it was unpacked onto.
pub(crate) const PACKAGED_WEED: &str = "usr/bin/weed";

/// The scratch directory under the root.
const ROOT_SCRATCH: &str = "var/tmp/tierstore-blackbox";

impl Args {
    /// The SeaweedFS program: the flag's, or `usr/bin/weed` of the root; none with neither.
    fn weed(&self) -> Option<PathBuf> {
        let packaged = || self.root.as_ref().map(|root| root.join(PACKAGED_WEED));
        self.weed.clone().or_else(packaged)
    }

    /// The binaries of the case `switch`, when both flags are given.
    fn pair(&self) -> Option<(PathBuf, PathBuf)> {
        self.tierstore_from.clone().zip(self.tierstore_to.clone())
    }

    /// Refuses the first binary a flag names that is not there, naming the flag and the path.
    fn binaries(&self) -> Result<(), String> {
        let named = [
            ("--tierstore", &self.tierstore),
            ("--tierstore-from", &self.tierstore_from),
            ("--tierstore-to", &self.tierstore_to),
            ("--weed", &self.weed),
        ];
        for (flag, path) in named {
            if let Some(path) = path {
                std::fs::metadata(path)
                    .map_err(|why| format!("{flag} {}: {why}", path.display()))?;
            }
        }
        Ok(())
    }

    /// The programs and the scratch directory: the flags', or, under a root, the package's binary,
    /// the `fake-s3` beside `driver` (the path of this program) and the root's scratch directory,
    /// made if it is not there.
    fn programs(&self, driver: std::io::Result<PathBuf>) -> Result<Programs, String> {
        let Some(root) = &self.root else {
            return match (&self.tierstore, &self.fake_s3, &self.scratch) {
                (Some(tierstore), Some(fake_s3), Some(scratch)) => Ok(Programs {
                    tierstore: tierstore.clone(),
                    fake_s3: fake_s3.clone(),
                    scratch: scratch.clone(),
                    switch: self.pair(),
                }),
                _ => {
                    Err("--tierstore, --fake-s3 and --scratch are needed without a root".to_owned())
                }
            };
        };
        let driver = driver.map_err(|why| format!("the path of this program: {why}"))?;
        let beside = driver
            .parent()
            .ok_or_else(|| format!("{} is in no directory", driver.display()))?;
        let scratch = root.join(ROOT_SCRATCH);
        std::fs::create_dir_all(&scratch).map_err(|why| format!("{}: {why}", scratch.display()))?;
        Ok(Programs {
            tierstore: root.join(PACKAGED_BINARY),
            fake_s3: beside.join("fake-s3"),
            scratch,
            switch: self.pair(),
        })
    }
}

/// Where the rigs of the cases come from: a rig per case, which the driver stops after it.
pub(crate) trait Rigs {
    type Rig: Rig + Loads;

    /// The rig of `case`.
    async fn start(&mut self, case: Case, params: &Params) -> Result<Self::Rig, String>;
}

/// The rigs of running nodes (`crate::live`).
struct Nodes<'a> {
    args: &'a Args,
    programs: &'a Programs,
    /// The command that runs a stand-in job ([`stand_in_job`]).
    job: Vec<OsString>,
}

impl Rigs for Nodes<'_> {
    type Rig = Live;

    async fn start(&mut self, case: Case, params: &Params) -> Result<Live, String> {
        let dir = self.programs.scratch.join(case.name());
        std::fs::create_dir(&dir).map_err(|why| format!("{}: {why}", dir.display()))?;
        let small_disk = (case == Case::Disk)
            .then(|| self.args.small_disk.clone())
            .flatten();
        let cache_on = small_disk.as_deref().unwrap_or(&self.programs.scratch);
        let size = os::disk_bytes(cache_on).map_err(|e| e.to_string())?;
        let budget_mib = budget_mib(size, small_disk.is_some());
        let write_through = case.during().is_some() || case.owns().is_some();
        let ownership = ownership_of(case, self.args.weed())?;
        let setup = Setup {
            dir,
            fake_s3: self.programs.fake_s3.clone(),
            small_disk,
            budget_mib,
            max_placements: case.max_placements(params),
            write_through,
            max_concurrent_fills: None,
            answer_delay_ms: 0,
            fs: case.mounts(),
            socket_wait: SOCKET_WAIT,
            switching: case.switches(),
            handover_wait: HANDOVER_WAIT,
            farm: case.farm_file(),
            job: self.job.clone(),
            tuning: tuning(case, params),
            ownership,
        };
        match (&self.programs.switch, case) {
            (Some((from, to)), Case::Switch) => {
                Live::start_two(setup, node_command(from), node_command(to)).await
            }
            _ => Live::start(setup, node_command(&self.programs.tierstore)).await,
        }
    }
}

/// The write-behind part of the rig of `case`, when it is a case of write-behind ownership: the
/// second node and the peer channel of `owner-reads`, the SeaweedFS at `weed` of `claims-upstream`.
///
/// # Errors
/// The case needs SeaweedFS and there is no program for it (`--weed`, or a root).
pub(crate) fn ownership_of(case: Case, weed: Option<PathBuf>) -> Result<Option<Ownership>, String> {
    let Some(owns) = case.owns() else {
        return Ok(None);
    };
    let weed = if owns.seaweed {
        let program = weed.ok_or_else(|| {
            format!(
                "the case {} needs the SeaweedFS program: give --weed, or a root that has usr/bin/weed",
                case.name()
            )
        })?;
        Some(program)
    } else {
        None
    };
    Ok(Some(Ownership {
        second: owns.second,
        peers: owns.peers,
        weed,
    }))
}

/// The tuning of the node of `case`: for the fuse cases, the fs threads of `params`, the put
/// interface, and for a case that stalls the upstream, the fill's timeout of `params` and trees
/// whose first Mount reads no file; the node's defaults for every other case.
pub(crate) fn tuning(case: Case, params: &Params) -> Tuning {
    if case.during().is_none() {
        return Tuning::default();
    }
    Tuning {
        fs_threads: Some(params.fs_threads),
        fetch_timeout: case.stalls().then_some(params.cold_fetch_timeout),
        put: true,
        lazy_trees: case.stalls(),
    }
}

/// The ids a stand-in job runs as: those of a farm job's process in its container.
const JOB_IDS: &str = "1000";

/// The command that runs a stand-in job ([`crate::job`]): this program at `exe` with the job's
/// flag, in a user namespace of its own (`unshare` of util-linux) whose uid and gid 1000 are the
/// ids of the run's own namespace, the owner its node's mount is served as. So the job is uid
/// 1000 of a container, as a farm job is, over the ids `fs.owner` names.
fn stand_in_job(exe: &Path) -> Vec<OsString> {
    vec![
        "unshare".into(),
        "--user".into(),
        format!("--map-user={JOB_IDS}").into(),
        format!("--map-group={JOB_IDS}").into(),
        exe.into(),
    ]
}

/// The path of this program, or its name when that cannot be had (the job then fails, saying
/// so).
fn exe_or_name(exe: std::io::Result<PathBuf>) -> PathBuf {
    exe.unwrap_or_else(|_| PathBuf::from("tierstore-blackbox"))
}

/// The command that runs the node `binary` with the node file at a path: `<binary> --config <file>`.
fn node_command(binary: &Path) -> NodeCommand {
    let binary = binary.to_owned();
    Box::new(move |file: &Path| {
        let mut command = Command::new(&binary);
        command.arg("--config").arg(file);
        command
    })
}

/// The budget, in MiB, of a cache on a file system of `size` bytes: a share of it, and at most
/// [`BUDGET_MIB`] unless the file system is the case's own disk.
pub(crate) fn budget_mib(size: u64, own_disk: bool) -> u64 {
    let share = ((size / SMALL_DISK_SHARE) >> 20).max(1);
    if own_disk {
        share
    } else {
        share.min(BUDGET_MIB)
    }
}

/// Runs `cases` with `params` on the rigs of `rigs`, writing a line per case to `out`: whether
/// every case passed.
pub(crate) async fn drive<S: Rigs>(
    rigs: &mut S,
    cases: &[Case],
    params: &Params,
    out: &mut impl Write,
) -> bool {
    let mut passed = true;
    for case in cases {
        let outcome = match rigs.start(*case, params).await {
            Ok(mut rig) => {
                let mut outcome = cases::run(*case, &mut rig, params).await;
                if let Err(why) = rig.stop().await {
                    outcome.failures.push(format!("stopping the rig: {why}"));
                }
                outcome
            }
            Err(why) => Outcome {
                failures: vec![format!("the rig did not start: {why}")],
                notes: Vec::new(),
            },
        };
        passed &= outcome.passed();
        let _ = writeln!(out, "{}", line(*case, &outcome));
        let _ = out.flush();
    }
    passed
}

/// The report line of `case`.
fn line(case: Case, outcome: &Outcome) -> String {
    if outcome.passed() {
        format!("PASS {}: {}", case.name(), outcome.notes.join("; "))
    } else {
        format!(
            "FAIL {}: {} (saw: {})",
            case.name(),
            outcome.failures.join("; "),
            outcome.notes.join("; ")
        )
    }
}

/// Runs the program at `exe` again with `args` in namespaces of its own ([`in_namespace`]) by
/// `run`, and exits as it does; a path of the program that cannot be had is said on `err`, and is
/// status 1.
fn into_namespaces(
    exe: std::io::Result<PathBuf>,
    args: impl IntoIterator<Item = OsString>,
    run: impl FnOnce(&mut Command) -> ExitCode,
) -> ExitCode {
    into_namespaces_saying(exe, args, run, &mut std::io::stderr())
}

/// [`into_namespaces`], saying on `err` why it cannot.
fn into_namespaces_saying(
    exe: std::io::Result<PathBuf>,
    args: impl IntoIterator<Item = OsString>,
    run: impl FnOnce(&mut Command) -> ExitCode,
    err: &mut impl Write,
) -> ExitCode {
    match exe {
        Ok(exe) => run(&mut in_namespace(&exe, args)),
        Err(why) => {
            let _ = writeln!(err, "tierstore-blackbox: the path of this program: {why}");
            ExitCode::from(1)
        }
    }
}

/// [`rerun`] of `command`, saying a failure on this program's standard error; its own failure to
/// find the program is said there too.
fn rerun_here(command: &mut Command) -> ExitCode {
    rerun(command, &mut std::io::stderr())
}

/// The file of further arguments a `blackbox_driver` (blackbox.bzl) puts beside the driver, one
/// per line: the runner of a `blackbox_test` gives the driver the root alone.
pub(crate) const ARGS_FILE: &str = "tierstore-blackbox.args";

/// The arguments of a run, without the program's name: `args`, and when they are one (a root
/// alone) the lines of the file `name` beside `exe` before it, if that file is there: this
/// driver's [`ARGS_FILE`], or another program's of this crate (the bench's).
///
/// # Errors
/// Text: the file is there and cannot be read.
pub(crate) fn with_args_file(
    args: Vec<OsString>,
    exe: &std::io::Result<PathBuf>,
    name: &str,
) -> Result<Vec<OsString>, String> {
    let file = match (args.len(), exe) {
        (1, Ok(exe)) => exe.with_file_name(name),
        _ => return Ok(args),
    };
    match std::fs::read_to_string(&file) {
        Ok(text) => Ok(text
            .lines()
            .filter(|line| !line.is_empty())
            .map(OsString::from)
            .chain(args)
            .collect()),
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => Ok(args),
        Err(why) => Err(format!("{}: {why}", file.display())),
    }
}

/// The flags of a run whose command line is `argv` (the program's name first) and whose program
/// is at `exe`, with [`ARGS_FILE`]'s ([`with_args_file`]), and the arguments they were parsed from
/// without the name; a refusal is said on `out` (help) or `err`, and is the status to exit with.
fn parse(
    argv: Vec<OsString>,
    exe: &std::io::Result<PathBuf>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<(Args, Vec<OsString>), ExitCode> {
    let mut argv = argv.into_iter();
    let program = argv.next().unwrap_or_default();
    let given = with_args_file(argv.collect(), exe, ARGS_FILE).map_err(|why| {
        let _ = writeln!(err, "tierstore-blackbox: {why}");
        ExitCode::from(2)
    })?;
    match Args::try_parse_from(std::iter::once(program).chain(given.iter().cloned())) {
        Ok(args) => Ok((args, given)),
        Err(refused) => {
            let to = if refused.use_stderr() {
                err as &mut dyn Write
            } else {
                out
            };
            let _ = write!(to, "{}", refused.render());
            Err(ExitCode::from(
                u8::try_from(refused.exit_code()).unwrap_or(2),
            ))
        }
    }
}

/// The program: the flags, then every case.
pub fn main() -> ExitCode {
    let argv: Vec<OsString> = std::env::args_os().collect();
    if argv.get(1).is_some_and(|first| first == job::FLAG) {
        return job::main(&argv[2..], &mut std::io::stdout(), &mut std::io::stderr());
    }
    let exe = std::env::current_exe();
    let (args, given) = match parse(argv, &exe, &mut std::io::stdout(), &mut std::io::stderr()) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let cases = match args.cases() {
        Ok(cases) => cases,
        Err(why) => {
            let _ = writeln!(std::io::stderr(), "tierstore-blackbox: {why}");
            return ExitCode::from(2);
        }
    };
    if needs_namespace(
        &cases,
        args.in_namespace,
        rustix::process::geteuid().is_root(),
    ) {
        return into_namespaces(exe, given, rerun_here);
    }
    if let Err(why) = args.binaries() {
        let _ = writeln!(std::io::stderr(), "tierstore-blackbox: {why}");
        return ExitCode::from(2);
    }
    // The nodes inherit the open files the unit gives them (`os::open_files`).
    let programs = match os::open_files(None)
        .map_err(|why| why.to_string())
        .and_then(|_| args.programs(std::env::current_exe()))
    {
        Ok(programs) => programs,
        Err(why) => {
            let _ = writeln!(std::io::stderr(), "tierstore-blackbox: {why}");
            return ExitCode::from(1);
        }
    };
    let params = args.params();
    let mut nodes = Nodes {
        args: &args,
        programs: &programs,
        job: stand_in_job(&exe_or_name(std::env::current_exe())),
    };
    let ran = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map(|runtime| {
            runtime.block_on(drive(&mut nodes, &cases, &params, &mut std::io::stdout()))
        });
    exit_of(ran, &mut std::io::stderr())
}

/// The exit status of a run: 0 when every case passed, 1 when one failed or the runtime of the
/// run could not be made, which is said on `err`.
fn exit_of(ran: std::io::Result<bool>, err: &mut impl Write) -> ExitCode {
    match ran {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(why) => {
            let _ = writeln!(err, "tierstore-blackbox: the runtime: {why}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
#[path = "driver_tests.rs"]
mod tests;
