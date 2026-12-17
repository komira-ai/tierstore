//! The rig of a running node: `fake-s3` started as its upstream, the node file written for it
//! ([`crate::config`], or the farm's own moved onto the case, `crate::farm`), the node started
//! from the command the driver gives (the binary of the package under test with
//! `--config <file>`), and everything a case asks done from outside: the
//! provider's socket, the mount, `/metricz` on the node's S3 front, the placements in its cache
//! directory, `/proc/<pid>/status`, the upstream's control socket, a ballast file on its disk.
//!
//! A node counts as started once it has printed its start line and, when it has its mount
//! provider, once the provider's socket takes a connection.
//!
//! The rig of the case `switch` runs the node as the two units `tierstore@a` and `tierstore@b`
//! (`Setup::switching`): the one node file, with a fixed port for the S3 front and a hand-over
//! socket, and for each unit a notify socket with a descriptor store, as systemd gives it
//! ([`crate::manager`]). A unit is started with the descriptor its store holds, and [`Rig::switch`]
//! does what an update, a restart, a crash or hostkeeper's force does to the two units. Both units
//! run the one command, or, for a switch between two binaries ([`Live::start_two`]), unit `a` the
//! first and unit `b` the second.

use std::ffi::OsString;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use hyper::Method;
use objstore_s3::s3::fake::Serving;
use objstore_s3::s3::{Addressing, Credentials, S3Config, S3Store};
use objstore_s3::{ByteRange, Capabilities, ObjectKey, ObjectStore as _};
use tierstore_trees_api::provider::v1::Source;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;

use crate::clock::Stopwatch;
pub use crate::config::Tuning;
use crate::config::{FRONT_KEY, Node, Paths};
use crate::during::calls::Marker;
use crate::farm;
use crate::held::{self, Held};
use crate::holders::{Holds, holds_of};
use crate::job::{Job, Seen};
use crate::manager::{self, Manager};
use crate::metrics::Gauges;
use crate::os::{self, OsError, Process};
use crate::port::Lent;
use crate::provider::{Bounds, Provider, Refusal};
use crate::rig::{Call, Reply, Rig, Switch, Target};
use crate::tree::{Tree, TreeFault};

/// How often a start looks at the provider's socket.
const SOCKET_LOOK: Duration = Duration::from_millis(50);

/// How long a started program may take to print its start line (a node mounts first).
const START_WAIT: Duration = Duration::from_secs(60);

/// How long a stopped program may take to end after SIGTERM before it is killed: the node's
/// drain (`server.drain_lb_wait` and `server.drain_deadline` of its file) and the unmount.
const STOP_GRACE: Duration = Duration::from_secs(30);

/// How long the live unit of a hand-over may take to exit by itself, in a run of the driver: as
/// long as a stop's grace.
pub const HANDOVER_WAIT: Duration = STOP_GRACE;

/// The command that runs a node with the node file at a path.
pub type NodeCommand = Box<dyn Fn(&Path) -> Command + Send>;

/// What the cases of write-behind ownership add to a rig (`crate::config::Ownership` is the part
/// of the node's file).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ownership {
    /// Whether the rig starts a second node, `b`, in the `b` directory of the case's, over the
    /// same upstream as the first.
    pub second: bool,
    /// Whether the nodes have the peer channel: a listen address on the loopback and the peer key.
    pub peers: bool,
    /// The SeaweedFS program, when the upstream is a SeaweedFS and not `fake-s3`.
    pub weed: Option<PathBuf>,
}

/// What a case's rig is made of.
#[derive(Clone, Debug)]
pub struct Setup {
    /// The case's directory, which holds every file of the case.
    pub dir: PathBuf,
    /// The `fake-s3` program.
    pub fake_s3: PathBuf,
    /// A file system of its own for the cache, which the case may fill; none: the cache is in the
    /// case's directory.
    pub small_disk: Option<PathBuf>,
    /// The cache's budget, in MiB.
    pub budget_mib: u64,
    /// `trees.max_placements`, when the case sets it.
    pub max_placements: Option<u32>,
    /// `local_cache.write_through = true` in the node's file: it takes PUTs (a bench's, a fuse
    /// case's, and the node of `tests/tstr_integration.rs`, whose records are written through its
    /// S3 front).
    pub write_through: bool,
    /// `local_cache.max_concurrent_fills` in the node's file, when set.
    pub max_concurrent_fills: Option<u32>,
    /// The milliseconds `fake-s3` holds each answer (`--answer-delay-ms`); 0 holds none.
    pub answer_delay_ms: u64,
    /// Whether the node has its `fs` interface (the FUSE mount, which needs `/dev/fuse` and root)
    /// and the mount provider under it.
    pub fs: bool,
    /// How long a started node may take to take a connection on its provider's socket.
    pub socket_wait: Duration,
    /// Whether the node runs as the two units of a switch (module docs): a fixed port, a hand-over
    /// socket, and a notify socket and descriptor store for each unit.
    pub switching: bool,
    /// How long the live unit of a hand-over may take to exit by itself once the other serves
    /// ([`HANDOVER_WAIT`] in a run of the driver).
    pub handover_wait: Duration,
    /// Whether the node's file is the farm's Linux build node's, moved onto the case
    /// (`crate::farm`), in place of the file of `crate::config`: the cache then has the farm's
    /// layout and keys, and the trees are written into the farm's bucket. `small_disk`,
    /// `max_placements`, `write_through` and `max_concurrent_fills` are not read.
    pub farm: bool,
    /// The command that runs a stand-in job ([`crate::job::run`]): its program and first
    /// arguments; empty: the rig runs no job.
    pub job: Vec<OsString>,
    /// The keys of the node file the cases of the mount during an update set.
    pub tuning: Tuning,
    /// What the cases of write-behind ownership add; none for every other case.
    pub ownership: Option<Ownership>,
}

/// One of the two units a node runs as: its process, when it runs, and its manager, when the rig
/// emulates one. A rig that does not switch uses the first unit alone, with no manager.
struct Unit {
    name: String,
    letter: char,
    process: Option<Process>,
    manager: Option<Manager>,
}

impl Unit {
    /// The unit `letter` of a node whose case's directory is `dir`.
    fn of(dir: &Path, letter: char, switching: bool) -> Result<Self, String> {
        if !switching {
            let name = if letter == 'a' {
                "tierstore".to_owned()
            } else {
                format!("tierstore-{letter}")
            };
            return Ok(Self {
                name,
                letter,
                process: None,
                manager: None,
            });
        }
        let socket = dir.join(format!("notify-{letter}.sock"));
        let manager = Manager::start(&socket)
            .map_err(|why| format!("the notify socket {}: {why}", socket.display()))?;
        Ok(Self {
            name: format!("tierstore-{letter}"),
            letter,
            process: None,
            manager: Some(manager),
        })
    }

    /// Whether its process runs.
    fn runs(&mut self) -> bool {
        self.process.as_mut().is_some_and(Process::alive)
    }
}

/// A unit's index and what came of its start.
type Launched = (usize, Result<Process, OsError>);

/// The rig of a running node (module docs).
pub struct Live {
    paths: Paths,
    file: PathBuf,
    command: NodeCommand,
    /// The command of unit `b` when it is not `command` ([`Live::start_two`]).
    to: Option<NodeCommand>,
    units: [Unit; 2],
    current: usize,
    metrics: String,
    upstream: Process,
    upstream_address: String,
    /// The second node of a case of write-behind ownership, once started.
    second: Option<owner::Second>,
    control: PathBuf,
    provider: Provider,
    cache: PathBuf,
    ballast: Option<PathBuf>,
    provides: bool,
    socket_wait: Duration,
    handover_wait: Duration,
    /// The hand-over under way ([`Rig::begin_hand_over`]): when it began, on the rig's clock, and
    /// what came of the other instance's start.
    handing: Option<(Duration, String)>,
    clock: Stopwatch,
    bucket: &'static str,
    job: Vec<OsString>,
    held: Vec<Held>,
    /// The ports the rig named to the programs it started, held for as long as it lives
    /// ([`crate::port`]): the S3 port of a switch's units and the ports of a SeaweedFS.
    _ports: Vec<Lent>,
    /// The load on the mount and the reading of the units' logs (`crate::during::Loads`).
    during: loads::State,
}

impl Live {
    /// Starts the upstream and the node of `setup`, the node by `command`.
    ///
    /// # Errors
    /// What did not start, and why.
    pub async fn start(setup: Setup, command: NodeCommand) -> Result<Self, String> {
        Self::start_with(setup, command, None).await
    }

    /// Starts the upstream and the node of `setup` as [`Live::start`] does, for a switch between
    /// two binaries: unit `a` by `from` at each of its starts, unit `b` by `to` at each of its own.
    ///
    /// # Errors
    /// What did not start, and why.
    pub async fn start_two(
        setup: Setup,
        from: NodeCommand,
        to: NodeCommand,
    ) -> Result<Self, String> {
        Self::start_with(setup, from, Some(to)).await
    }

    /// Starts the upstream and the node of `setup`, unit `a` by `command`, unit `b` by `to` or else
    /// by `command`.
    async fn start_with(
        setup: Setup,
        command: NodeCommand,
        to: Option<NodeCommand>,
    ) -> Result<Self, String> {
        let clock = Stopwatch::start();
        let paths = Paths::of(&setup.dir);
        std::fs::create_dir_all(&paths.logs)
            .map_err(|why| format!("{}: {why}", paths.logs.display()))?;
        let control = setup.dir.join("upstream.sock");
        let mut fake = Command::new(&setup.fake_s3);
        fake.arg("--control").arg(&control);
        if setup.answer_delay_ms > 0 {
            fake.arg("--answer-delay-ms")
                .arg(setup.answer_delay_ms.to_string());
        }
        let weed = setup.ownership.as_ref().and_then(|own| own.weed.clone());
        let (upstream, upstream_address, mut ports) = match weed {
            Some(weed) => owner::start_weed(&weed, &setup.dir, &paths.logs).await?,
            None => {
                let fake = Process::start(fake, "fake-s3", &paths.logs, START_WAIT)
                    .map_err(|e| e.to_string())?;
                let address = fake.listen().to_owned();
                (fake, address, Vec::new())
            }
        };
        let cache = match (&setup.small_disk, setup.farm) {
            (_, true) => setup.dir.join(farm::CACHE),
            (Some(disk), false) => disk.join("cache"),
            (None, false) => setup.dir.join("cache"),
        };
        // The units of a switch bind the S3 port one after another, so it is named in the node file
        // and held for as long as the rig lives.
        let s3_port = if setup.switching {
            let lent = Lent::new()?;
            let port = lent.port();
            ports.push(lent);
            port
        } else {
            0
        };
        let node = Node {
            cache: cache.clone(),
            budget_mib: setup.budget_mib,
            upstream: upstream_address.clone(),
            max_placements: setup.max_placements,
            write_through: setup.write_through,
            max_concurrent_fills: setup.max_concurrent_fills,
            fs: setup.fs,
            s3_port,
            handoff: setup.switching,
            uid: rustix::process::getuid().as_raw(),
            gid: rustix::process::getgid().as_raw(),
            tuning: setup.tuning.clone(),
            ownership: (setup.ownership.as_ref())
                .map(|own| crate::config::Ownership { peers: own.peers }),
        };
        let file = if setup.farm {
            let place = farm::Place {
                dir: setup.dir.clone(),
                upstream: upstream_address.clone(),
                uid: node.uid,
                gid: node.gid,
                budget_mib: setup.budget_mib,
            };
            farm::write(&paths, &place)?
        } else {
            node.write(&paths)?
        };
        let units = [
            Unit::of(&paths.dir, 'a', setup.switching)?,
            Unit::of(&paths.dir, 'b', setup.switching)?,
        ];
        let mut live = Self {
            provider: Provider::new(&paths.socket, Bounds::default()),
            paths,
            file,
            command,
            to,
            units,
            current: 0,
            metrics: String::new(),
            upstream,
            upstream_address,
            second: None,
            control,
            cache,
            ballast: setup.small_disk.map(|disk| disk.join("ballast")),
            provides: setup.fs,
            socket_wait: setup.socket_wait,
            handover_wait: setup.handover_wait,
            handing: None,
            clock,
            bucket: if setup.farm { farm::BUCKET } else { "cas" },
            job: setup.job,
            held: Vec::new(),
            _ports: ports,
            during: loads::State::default(),
        };
        live.start_node().await?;
        if setup.ownership.as_ref().is_some_and(|own| own.second) {
            let second = Paths::of(&owner::second_dir(&setup.dir));
            let file = Node {
                cache: second.dir.join("cache"),
                ..node
            }
            .write(&second)?;
            live.start_second(&file)?;
        }
        Ok(live)
    }

    /// Starts the live unit and, when it has its mount provider, waits until the provider's socket
    /// takes a connection.
    async fn start_node(&mut self) -> Result<(), String> {
        let started = self.start_units(&[self.current])?;
        self.adopt(started)
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        self.provider_up().await
    }

    /// The command and the standard input that start the unit `which` (unit `b` by `to`, when the
    /// rig has it): with the descriptor its store holds, when it has a manager.
    fn launch(&self, which: usize) -> Result<(Command, Stdio), String> {
        let command = match (&self.to, which) {
            (Some(to), 1) => to(&self.file),
            _ => (self.command)(&self.file),
        };
        let unit = &self.units[which];
        let Some(manager) = &unit.manager else {
            return Ok((command, Stdio::null()));
        };
        let stored = manager
            .stored()
            .map_err(|why| format!("the descriptor stored for {}: {why}", unit.name))?;
        Ok(manager::for_unit(&command, manager.socket(), stored))
    }

    /// Starts the units `which` at once, each in a thread of its own, and waits for each one's
    /// start line: each with what came of its start.
    fn start_units(&self, which: &[usize]) -> Result<Vec<Launched>, String> {
        let mut launches = Vec::new();
        for &unit in which {
            let (command, stdin) = self.launch(unit)?;
            launches.push((unit, self.units[unit].name.clone(), command, stdin));
        }
        let logs = self.paths.logs.as_path();
        Ok(std::thread::scope(|scope| {
            let threads: Vec<_> = launches
                .into_iter()
                .map(|(unit, name, command, stdin)| {
                    scope.spawn(move || {
                        let started =
                            Process::start_with_stdin(command, &name, logs, START_WAIT, stdin);
                        (unit, started)
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| {
                    thread
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect()
        }))
    }

    /// Takes the processes that came up as the units' own, the last one's address as the node's:
    /// for each start, a sentence that says it came up, or why it did not.
    fn adopt(
        &mut self,
        started: Vec<(usize, Result<Process, OsError>)>,
    ) -> Vec<Result<String, String>> {
        started
            .into_iter()
            .map(|(unit, result)| match result {
                Ok(process) => {
                    self.metrics = process.listen().to_owned();
                    self.units[unit].process = Some(process);
                    Ok(format!("{} started", self.units[unit].name))
                }
                Err(why) => Err(why.to_string()),
            })
            .collect()
    }

    /// Waits until the provider's socket takes a connection, when the node has its provider.
    async fn provider_up(&mut self) -> Result<(), String> {
        let since = self.clock.elapsed();
        while self.provides && std::os::unix::net::UnixStream::connect(&self.paths.socket).is_err()
        {
            if self.clock.elapsed().saturating_sub(since) >= self.socket_wait {
                return Err(format!(
                    "the node's provider socket {} took no connection within {:?}",
                    self.paths.socket.display(),
                    self.socket_wait
                ));
            }
            tokio::time::sleep(SOCKET_LOOK).await;
        }
        self.provider = Provider::new(&self.paths.socket, Bounds::default());
        Ok(())
    }

    /// Makes the live unit the first of the two that runs, the one it was first.
    fn settle(&mut self) {
        let live = self.current;
        if let Some(unit) = [live, 1 - live]
            .into_iter()
            .find(|unit| self.units[*unit].runs())
        {
            self.current = unit;
        }
    }

    /// The unit `which` stopped, if it runs: its process asked to end (SIGTERM) and waited for.
    fn stop_unit(&mut self, which: usize) -> Result<(), String> {
        let unit = &mut self.units[which];
        let running = unit.runs();
        let Some(process) = unit.process.take().filter(|_| running) else {
            return Ok(());
        };
        let status = process.terminate(STOP_GRACE).map_err(|e| e.to_string())?;
        ended_as_asked(Some(status))
    }

    /// The hand-over of the update hook: the other unit started while the live one runs, and the
    /// live one exits by itself with status 0, looked at between pauses of the runtime.
    async fn hand_over(&mut self) -> Result<String, String> {
        self.begin_hand_over().await?;
        loop {
            if let Some(ended) = self.hand_over_ended().await {
                return ended;
            }
            tokio::time::sleep(SOCKET_LOOK).await;
        }
    }

    /// The other unit started while the live one runs ([`Rig::begin_hand_over`]).
    async fn begin(&mut self) -> Result<String, String> {
        let other = 1 - self.current;
        if self.units[other].runs() {
            return Err(format!("{} runs already", self.units[other].name));
        }
        let started = self.start_units(&[other])?;
        let said = (self.adopt(started).into_iter()).collect::<Result<Vec<_>, _>>()?;
        let said = said.join("; ");
        self.handing = Some((self.clock.elapsed(), said.clone()));
        Ok(said)
    }

    /// The end of the hand-over [`Live::begin`] began ([`Rig::hand_over_ended`]).
    async fn ended(&mut self) -> Option<Result<String, String>> {
        let (since, said) = self.handing.clone()?;
        let live = self.current;
        let name = self.units[live].name.clone();
        let ended = match self.units[live].process.as_mut() {
            Some(process) => process.ended(),
            None => {
                self.handing = None;
                return Some(Err("the live unit has no process".to_owned()));
            }
        };
        let waited = self.clock.elapsed().saturating_sub(since);
        if ended.is_some() {
            self.during.mark(self.units[live].letter, Marker::Exit);
        }
        let status = match ended {
            None if waited < self.handover_wait => return None,
            None => Err(format!(
                "{name} did not exit by itself within {:?}",
                self.handover_wait
            )),
            Some(status) if !status.success() => {
                Err(format!("{name} ended {status} after the hand-over"))
            }
            Some(_) => Ok(()),
        };
        self.handing = None;
        if let Err(why) = status {
            return Some(Err(why));
        }
        self.units[live].process = None;
        self.clear_store(live);
        self.current = 1 - live;
        Some(
            self.provider_up()
                .await
                .map(|()| format!("{said}; {name} exited 0 by itself")),
        )
    }

    /// `systemctl restart` or a crash and its restart: the live unit ended (by SIGTERM and a wait,
    /// or by SIGKILL), its store kept, and the same unit started with the descriptor in it.
    async fn cycle(&mut self, crash: bool) -> Result<String, String> {
        let live = self.current;
        let process = (self.units[live].process.take()).ok_or("the live unit has no process")?;
        if crash {
            process.kill().map_err(|e| e.to_string())?;
        } else {
            let status = process.terminate(STOP_GRACE).map_err(|e| e.to_string())?;
            ended_as_asked(Some(status))?;
        }
        let kept = self.stored_names(live).len();
        self.start_node().await?;
        Ok(format!(
            "{} started with {kept} stored descriptor(s)",
            self.units[live].name
        ))
    }

    /// hostkeeper's force: each running unit stopped, the stores dropped as the stops drop them,
    /// and then both units started at once, or the live one alone. Every start that came up is
    /// kept; the others are named.
    async fn force(&mut self, both: bool) -> Result<String, String> {
        for unit in 0..2 {
            self.stop_unit(unit)?;
            self.clear_store(unit);
        }
        let which: Vec<usize> = if both { vec![0, 1] } else { vec![self.current] };
        let started = self.start_units(&which)?;
        let said = self.adopt(started);
        if said.iter().all(Result::is_err) {
            let whys: Vec<String> = said.into_iter().filter_map(Result::err).collect();
            return Err(whys.join("; "));
        }
        self.provider_up().await?;
        let said: Vec<String> = said
            .into_iter()
            .map(|each| each.unwrap_or_else(|why| why))
            .collect();
        Ok(said.join("; "))
    }

    /// The names of the descriptors the store of the unit `which` holds.
    fn stored_names(&self, which: usize) -> Vec<String> {
        self.units[which]
            .manager
            .as_ref()
            .map_or_else(Vec::new, Manager::names)
    }

    /// Drops the store of the unit `which`: the manager does when a unit stops.
    fn clear_store(&self, which: usize) {
        if let Some(manager) = &self.units[which].manager {
            manager.clear();
        }
    }

    fn node(&mut self) -> Result<&mut Process, String> {
        self.units[self.current]
            .process
            .as_mut()
            .ok_or_else(|| "the node is not running".to_owned())
    }

    /// Sends `line` to the upstream's control socket: its answer.
    async fn control(&self, line: &str) -> Result<String, String> {
        control_line(&self.control, line).await
    }

    /// The address of the node's S3 front (and of its `/metricz`), from its start line.
    #[must_use]
    pub fn node_address(&self) -> &str {
        &self.metrics
    }

    /// The upstream's loopback address, from its start line.
    #[must_use]
    pub fn upstream_address(&self) -> &str {
        &self.upstream_address
    }

    /// The upstream's control socket.
    #[must_use]
    pub fn upstream_control(&self) -> &Path {
        &self.control
    }

    /// The directory of the node's cache.
    #[must_use]
    pub fn cache_dir(&self) -> &Path {
        &self.cache
    }

    /// The process ids of the node (none while it is not running) and of the upstream.
    #[must_use]
    pub fn pids(&self) -> (Option<u32>, u32) {
        (
            self.units[self.current].process.as_ref().map(Process::pid),
            self.upstream.pid(),
        )
    }

    /// The standard error of the node's unit now, which each of its starts appends to.
    #[must_use]
    pub fn node_log(&self) -> PathBuf {
        self.paths
            .logs
            .join(format!("{}.err", self.units[self.current].name))
    }

    /// The first line of the node's start (its version and addresses), empty while it is not
    /// running.
    #[must_use]
    pub fn node_line(&self) -> &str {
        self.units[self.current]
            .process
            .as_ref()
            .map_or("", Process::line)
    }
}

/// Sends `line` to the control socket of `fake-s3` at `socket`: its answer.
///
/// # Errors
/// The socket cannot be reached, written or read, as text naming the command.
pub async fn control_line(socket: &Path, line: &str) -> Result<String, String> {
    line_to(socket, line, "fake-s3's control socket").await
}

/// Sends `line` to the control socket `what` at `socket`, one line out and one back: its answer.
async fn line_to(socket: &Path, line: &str, what: &str) -> Result<String, String> {
    let said = |why: std::io::Error| format!("{what}, {line:?}: {why}");
    let mut stream = UnixStream::connect(socket).await.map_err(said)?;
    stream
        .write_all(format!("{line}\n").as_bytes())
        .await
        .map_err(said)?;
    let mut answer = String::new();
    BufReader::new(stream)
        .read_line(&mut answer)
        .await
        .map_err(said)?;
    Ok(answer.trim_end().to_owned())
}

/// Whether a node that ended with `status` when asked to stop ended as asked: with status 0, or by
/// the SIGTERM itself; a node that was not running ended as asked.
fn ended_as_asked(status: Option<std::process::ExitStatus>) -> Result<(), String> {
    match status {
        Some(status) if !status.success() && status.signal() != Some(15) => {
            Err(format!("the node ended {status} when asked to stop"))
        }
        _ => Ok(()),
    }
}

/// A client of the S3 front of the node at `address`, with the node's access key.
pub(crate) fn front_store(address: &str) -> Result<S3Store, objstore_s3::s3::S3ConfigError> {
    let (id, secret) = FRONT_KEY;
    S3Store::new(S3Config {
        endpoint: format!("http://{address}"),
        region: "us-east-1".to_owned(),
        bucket: "cas".to_owned(),
        addressing: Addressing::Path,
        ca_pem: None,
        credentials: Credentials::new(id, secret),
        capabilities: Capabilities {
            conditional_put: false,
            object_lock: false,
        },
        connect_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(30),
        min_body_rate: None,
    })
}

/// The gauges of a `/metricz` answer of `status` and `body` from the node at `address`.
fn gauges_of(status: u16, body: &[u8], address: &str) -> Result<Gauges, String> {
    if status != 200 {
        return Err(format!("GET http://{address}/metricz answered {status}"));
    }
    Ok(Gauges::of(&String::from_utf8_lossy(body)))
}

/// The count of held requests of fake-s3's answer `answer` to `stats`.
fn stalled_of(answer: &str) -> Result<u64, String> {
    answer
        .split_whitespace()
        .find_map(|word| word.strip_prefix("stalled="))
        .and_then(|count| count.parse().ok())
        .ok_or_else(|| format!("fake-s3 answered stats with {answer:?}"))
}

/// The control command of `serving`.
fn command_of(serving: &Serving) -> String {
    match serving {
        Serving::All => "serve".to_owned(),
        Serving::Stalled { prefix } => format!("stall {prefix}"),
        Serving::Failing { prefix, status } => format!("fail {status} {prefix}"),
    }
}

/// The placements in the `placements` directory of the cache `cache`: its files whose names are
/// placement ids (32 hex digits); none when there is no such directory.
fn placements_in(cache: &Path) -> Result<usize, String> {
    let dir = cache.join("placements");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(why) => return Err(format!("{}: {why}", dir.display())),
    };
    let is_id = |name: &str| name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit());
    Ok(entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_str().is_some_and(is_id))
        .count())
}

impl Rig for Live {
    async fn prepare(&mut self, source: &Source, tree: &str) -> Result<(), Refusal> {
        self.provider.prepare(source, tree).await
    }

    async fn mount(&mut self, source: &Source) -> Result<PathBuf, Refusal> {
        self.provider.mount(source).await
    }

    async fn release(&mut self, source: &Source) -> Result<(), Refusal> {
        self.provider.release(source).await
    }

    async fn sweep(&mut self, agent: &str, keep: &[String]) -> Result<u32, Refusal> {
        self.provider.sweep(agent, keep).await
    }

    async fn holders(&mut self) -> Result<Holds, String> {
        let socket = self.paths.dir.join("fsrun").join("control.sock");
        holds_of(&line_to(&socket, "holders", "the fs control socket").await?)
    }

    async fn read(&mut self, at: &Path, tree: &Tree) -> Result<(), TreeFault> {
        tokio::task::block_in_place(|| tree.check(at))
    }

    fn placements(&mut self) -> Result<usize, String> {
        placements_in(&self.cache)
    }

    fn resident(&mut self) -> Result<u64, String> {
        self.node()?.resident_bytes().map_err(|e| e.to_string())
    }

    async fn ready(&mut self) -> Result<(u16, String), String> {
        let (status, body) =
            crate::http::call(&self.metrics, Method::GET, "/readyz", Vec::new()).await?;
        Ok((status, String::from_utf8_lossy(&body).into_owned()))
    }

    async fn front_read(&mut self, key: &str, len: u64) -> Result<Vec<u8>, String> {
        let front = front_store(&self.metrics).map_err(|e| e.to_string())?;
        let key = ObjectKey::new(key).map_err(|e| e.to_string())?;
        let range = ByteRange::new(0, len).ok_or_else(|| format!("no range of {len} bytes"))?;
        let bytes = front
            .get_range(&key, range)
            .await
            .map_err(|e| e.to_string())?;
        Ok(bytes.to_vec())
    }

    async fn gauges(&mut self) -> Result<Gauges, String> {
        let (status, body) =
            crate::http::call(&self.metrics, Method::GET, "/metricz", Vec::new()).await?;
        gauges_of(status, &body, &self.metrics)
    }

    fn mountpoint(&self) -> PathBuf {
        self.paths.mountpoint.clone()
    }

    async fn job(&mut self, job: &Job) -> Result<Seen, String> {
        tokio::task::block_in_place(|| crate::job::run(&self.job, job))
    }

    fn hold(&mut self, at: &Path, tree: &Tree) -> Result<(), String> {
        if self.held.is_empty() {
            held::open_files_to_hard_limit()?;
        }
        let opened = tokio::task::block_in_place(|| held::open(at, tree))?;
        self.held.push(opened);
        Ok(())
    }

    async fn read_held(&mut self) -> Vec<String> {
        tokio::task::block_in_place(|| held::reread(&self.held))
    }

    fn let_go(&mut self) {
        self.held.clear();
    }

    async fn put(&mut self, tree: &Tree) -> Result<(), String> {
        for (key, bytes) in tree.objects() {
            let path = format!("/{}/{key}", self.bucket);
            let (status, _) =
                crate::http::call(&self.upstream_address, Method::PUT, &path, bytes.clone())
                    .await?;
            if status != 200 {
                return Err(format!("PUT {path} to fake-s3 answered {status}"));
            }
        }
        Ok(())
    }

    async fn serve_as(&mut self, serving: Serving) -> Result<(), String> {
        let line = command_of(&serving);
        let answer = self.control(&line).await?;
        (answer == "ok")
            .then_some(())
            .ok_or_else(|| format!("fake-s3 answered {line:?} with {answer:?}"))
    }

    async fn stalled(&mut self) -> Result<u64, String> {
        let answer = self.control("stats").await?;
        stalled_of(&answer)
    }

    async fn requests_of(&mut self, key: &str) -> Result<u64, String> {
        let answer = self.control(&format!("seen {key}")).await?;
        (answer.strip_prefix("seen="))
            .and_then(|count| count.parse().ok())
            .ok_or_else(|| format!("fake-s3 answered seen {key} with {answer:?}"))
    }

    async fn call(&mut self, target: Target, call: &Call) -> Result<Reply, String> {
        self.send(target, call).await
    }

    async fn restart(&mut self) -> Result<(), String> {
        let node = self.units[self.current]
            .process
            .take()
            .ok_or("the node is not running")?;
        node.kill().map_err(|e| e.to_string())?;
        self.start_node().await
    }

    async fn begin_hand_over(&mut self) -> Result<String, String> {
        self.begin().await
    }

    async fn hand_over_ended(&mut self) -> Option<Result<String, String>> {
        let ended = self.ended().await;
        if ended.is_some() {
            self.settle();
        }
        ended
    }

    fn socket_listens(&mut self) -> bool {
        std::os::unix::net::UnixStream::connect(&self.paths.socket).is_ok()
    }

    async fn switch(&mut self, how: Switch) -> Result<String, String> {
        // After a force that started both units, one took the mount over from the other, which
        // then ended: the live unit is the one that runs now.
        self.settle();
        if !self.units[self.current].runs() {
            return Err("the live instance is not running".to_owned());
        }
        let said = match how {
            Switch::HandOver => self.hand_over().await,
            Switch::Restart => self.cycle(false).await,
            Switch::Crash => self.cycle(true).await,
            Switch::Force => self.force(true).await,
            Switch::ForceOne => self.force(false).await,
        };
        self.settle();
        said
    }

    fn running(&mut self) -> Vec<char> {
        self.units
            .iter_mut()
            .filter_map(|unit| unit.runs().then_some(unit.letter))
            .collect()
    }

    fn alive(&mut self) -> bool {
        self.settle();
        let second = self
            .second
            .as_mut()
            .is_none_or(|second| second.process.alive());
        self.units[self.current].runs() && second
    }

    fn fill_disk(&mut self) -> Result<u64, String> {
        let ballast = self
            .ballast
            .as_ref()
            .ok_or("this case's cache has no disk of its own")?;
        os::fill(ballast).map_err(|e| e.to_string())
    }

    fn free_disk(&mut self) -> Result<(), String> {
        let ballast = self
            .ballast
            .as_ref()
            .ok_or("this case's cache has no disk of its own")?;
        std::fs::remove_file(ballast).map_err(|why| format!("{}: {why}", ballast.display()))
    }

    fn now(&self) -> Duration {
        self.clock.elapsed()
    }

    async fn pause(&mut self, time: Duration) {
        tokio::time::sleep(time).await;
    }

    /// Closes the held files, then stops every instance the rig started and did not see end
    /// (SIGTERM, so that it takes its mount down) and the upstream. A process that could not be stopped fails, and so does a node
    /// that did not end as asked, one that ended by itself before the stop among them.
    async fn stop(mut self) -> Result<(), String> {
        self.held.clear();
        let nodes: Vec<_> = self
            .units
            .iter_mut()
            .filter_map(|unit| unit.process.take())
            .map(|mut node| match node.ended() {
                // Ended by itself already: judged by how it ended.
                Some(status) => Ok(status),
                None => node.terminate(STOP_GRACE),
            })
            .collect();
        let second = self
            .second
            .take()
            .map(|mut second| match second.process.ended() {
                Some(status) => Ok(status),
                None => second.process.terminate(STOP_GRACE),
            });
        let upstream = self.upstream.terminate(STOP_GRACE);
        if let Some(second) = second {
            ended_as_asked(Some(second.map_err(|e| e.to_string())?))?;
        }
        for node in nodes {
            ended_as_asked(Some(node.map_err(|e| e.to_string())?))?;
        }
        upstream.map(drop).map_err(|e| e.to_string())
    }
}

#[path = "live_during.rs"]
mod loads;

#[path = "live_owner.rs"]
mod owner;

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
