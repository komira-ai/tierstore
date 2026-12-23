//! The fake machine of the systemd arm: both instances, their start markers, the copy of a
//! release's binary the units run, hostkeeper's link `current`, the node's configuration, the
//! releases' capabilities, the record and the clock, in one world in memory.
//!
//! The hook never reads the link, only the releases the params name; the link is in the world
//! because the unit's root `ExecStartPre=` installs the binary of the release it names at every
//! start. [`SystemdFake::run`] moves it as hostkeeper does around each step, and
//! [`SystemdFake::set_current`] moves it with no step of the hook, as a force does.
//!
//! `start(x)` models systemd and the binary ([`fake_unit`]): the template has no condition, so
//! the unit starts whether or not a marker is there; its `ExecStartPre=` commands run, then the
//! program of its `ExecStart=` as its `User=`. That program, [`SERVICE_BINARY`](
//! crate::server::update_hook::SERVICE_BINARY), runs the release whose binary is installed there
//! (by the unit's own `ExecStartPre=` or by the hook's `install_binary`); with none, or with any
//! other program (the binary inside a release, which hostkeeper keeps closed to every user but
//! root), the unit fails. When the other instance serves, a hand-over makes the new one serve and
//! the old one drain, which is running without serving for a chosen number of `state` looks and
//! then inactive (exit 0, not restarted); with no hand-over the new instance cannot bind and
//! fails. `set_takeover_looks(n)` makes a hand-over slow: the new instance runs without serving,
//! the old one answering, for `n` looks at `/readyz` (a stop of either during them is not
//! modelled). `reboot` starts both instances, one after the other, so the later one serves in the
//! end; `restart` ends one instance and starts it again, as systemd does after a crash. The
//! instances answer `/readyz` and `/metricz` of port 9300 from the serving one. The clock is a
//! number that `pause` moves on.
//!
//! The host's programs and the files a first install looks for ([`Lookup`]) are none until a test
//! adds them ([`SystemdFake::add_program`], [`SystemdFake::add_file`]); each look is kept apart
//! ([`SystemdFake::lookups`]).
//!
//! Every call of a port except the clock, `Markers::present` and [`Lookup`] is counted and logged.
//! `halt_at(n)` makes that call and every later one fail without effect (a crash);
//! `fail_on(prefix)` makes the calls whose log line starts with `prefix` fail without effect,
//! and `late_on(prefix)` makes them fail after their effect.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use crate::server::build_info::gauge;
use crate::server::update_hook::{
    CACHE_HANDOFF_CAPABILITY, Clock, Done, HANDOFF_CAPABILITY, HANDOFF_STATE_DIR_CAPABILITY, Host,
    Instance, Instances, Lock, Lookup, Markers, Outcome, Params, PortError, PortKind, Reason,
    Record, Reply, StateDir, Step, SystemdPorts, UnitState, Units, marker_path,
};
use crate::server::update_hook::{provider_fake::FakeProvider, systemd::run_step};

/// The release that runs at first.
pub const OLD: &str = "/var/lib/hostkeeper/packages/tierstore/0.3.0";
/// The release the first update installs.
pub const NEW: &str = "/var/lib/hostkeeper/packages/tierstore/0.4.0";
/// The release a second update installs.
pub const NEWER: &str = "/var/lib/hostkeeper/packages/tierstore/0.5.0";
/// The release a third update installs.
pub const NEWEST: &str = "/var/lib/hostkeeper/packages/tierstore/0.6.0";
/// The node's configuration file.
pub const CONFIG: &str = "/etc/tierstore/config.toml";
/// A configuration that names the hand-over socket.
pub const WITH_SOCKET: &str = "[server]\nhandoff_socket = \"/var/lib/tierstore/handoff.sock\"\n";
/// A configuration of a cache node or a storage node with a cache that names the hand-over
/// socket.
pub const WITH_CACHE_SOCKET: &str = "[server]\nhandoff_socket = \"/var/lib/tierstore/handoff.sock\"\n\n[local_cache]\npath = \"/var/lib/tierstore/cache\"\n";
/// A configuration that leaves the hand-over socket out: its default is the socket.
pub const WITHOUT_SOCKET: &str = "[server]\nproxy_id = \"p1\"\n";
/// A configuration with a directory as the hot tier, and the hand-over socket named.
pub const DIR_HOT: &str = "[server]\nhandoff_socket = \"/var/lib/tierstore/handoff.sock\"\n\n[hot_store]\nkind = \"dir\"\npath = \"/var/lib/tierstore/hot\"\n";
/// The commit of every release's build.
const COMMIT: &str = "0123456789ab";
/// The version of a release: its directory is named after the crate version.
pub fn version_of(release: &str) -> String {
    let name = release.rsplit('/').next().expect("a release has a name");
    format!("{name}+{COMMIT}")
}

/// The params of an update to `staged` (a first install when `previous` is `None`), with the
/// optional lines `optional`.
pub fn params_with(staged: &str, previous: Option<&str>, optional: &str) -> Params {
    Params::parse(&params_text(staged, previous, optional)).expect("params")
}

/// The text of the params file of [`params_with`], as hostkeeper writes it.
pub fn params_text(staged: &str, previous: Option<&str>, optional: &str) -> String {
    let mut text = format!(
        "\"updater.staged_release\" = \"{staged}\"\n\"updater.target_version\" = \"{}\"\n",
        version_of(staged)
    );
    if let Some(previous) = previous {
        text.push_str(&format!(
            "\"updater.previous_release\" = \"{previous}\"\n\
             \"updater.previous_version\" = \"{}\"\n",
            version_of(previous)
        ));
    }
    text.push_str(optional);
    text
}

/// The params of an update to `staged`, with the node's configuration named.
pub fn params(staged: &str, previous: Option<&str>) -> Params {
    params_with(staged, previous, &format!("config_file = \"{CONFIG}\"\n"))
}

/// The words a step says of what it did.
pub fn detail(done: &Done) -> &str {
    done.report.detail.as_deref().unwrap_or_default()
}

/// Asserts that the step succeeded.
pub fn assert_ok(done: &Done) {
    assert_eq!(done.outcome, Outcome::Success, "{done:?}");
}

/// Asserts that the step failed (exit 1) with `reason`.
pub fn assert_failed(done: &Done, reason: Reason) {
    assert_eq!(done.outcome, Outcome::Failure, "{done:?}");
    assert_eq!(done.report.reason, Some(reason), "{done:?}");
}

/// Asserts that the step deferred (exit 75) with `reason`, to be run again after `retry` seconds.
pub fn assert_deferred(done: &Done, reason: Reason, retry: u64) {
    assert_eq!(done.outcome, Outcome::Deferred, "{done:?}");
    assert_eq!(done.report.reason, Some(reason), "{done:?}");
    assert_eq!(done.report.retry_after_secs, Some(retry), "{done:?}");
}

/// What the world looks like, without the counters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub record: Option<Record>,
    pub units: Vec<(Instance, UnitState, Option<PathBuf>)>,
    pub markers: Vec<Instance>,
    /// The units and markers of `tierstore-fs`.
    pub fs_units: Vec<(Instance, UnitState)>,
    pub fs_markers: Vec<Instance>,
    /// The release whose binary is at `SERVICE_BINARY`.
    pub installed: Option<PathBuf>,
}

#[path = "fake_cache.rs"]
mod fake_cache;
#[path = "fake_fs.rs"]
mod fake_fs;
#[path = "fake_unit.rs"]
mod fake_unit;

use fake_cache::CacheLock;
pub use fake_unit::{unit_conditions, unit_pre, unit_program};

#[derive(Clone)]
struct Unit {
    state: UnitState,
    release: Option<PathBuf>,
    serving: bool,
    /// While draining: the `state` looks that still see it running.
    left: u32,
}

impl Unit {
    fn off() -> Unit {
        Unit {
            state: UnitState::Inactive,
            release: None,
            serving: false,
            left: 0,
        }
    }
}

struct World {
    units: BTreeMap<Instance, Unit>,
    markers: BTreeSet<PathBuf>,
    /// The release whose binary is at `SERVICE_BINARY`: the hook put it there, or the unit's
    /// `ExecStartPre=` did.
    installed: Option<PathBuf>,
    /// The release hostkeeper's link `current` names: what the root `ExecStartPre=` of the unit
    /// installs. Every step moves it as hostkeeper does ([`SystemdFake::run`]); a force or a
    /// person moves it with [`SystemdFake::set_current`].
    current: Option<PathBuf>,
    config: Option<String>,
    capabilities: BTreeMap<PathBuf, Vec<String>>,
    refusals: BTreeMap<PathBuf, String>,
    lies: BTreeMap<PathBuf, String>,
    mute: BTreeSet<PathBuf>,
    read_only: bool,
    /// The cache lock as the server holds it, when a test asks for it
    /// ([`SystemdFake::hold_cache_lock`]); `read_only` then says nothing.
    cache_lock: Option<CacheLock>,
    record: Option<Vec<u8>>,
    busy: bool,
    now: u64,
    log: Vec<String>,
    calls: usize,
    halt_from: Option<usize>,
    fail_prefix: Option<String>,
    late_prefix: Option<String>,
    drain_looks: u32,
    /// How many of the next looks at `/readyz` the old instance answers, still draining on the
    /// same sockets.
    draining_looks: u32,
    /// How many looks at `/readyz` a new instance of a hand-over takes to open its cache and
    /// take the sockets; the old instance answers them.
    takeover_looks: u32,
    /// A hand-over under way: the new instance, the old one, and the looks left before the new
    /// one takes the sockets.
    taking: Option<(Instance, Instance, u32)>,
    /// The second unit of the earlier layout, `tierstore-fs`, only looked at: see [`fake_fs`].
    fs: fake_fs::FsWorld,
    /// The programs of the host, each in `/usr/sbin`.
    programs: BTreeSet<String>,
    /// The files of the host a first install looks for.
    files: BTreeSet<PathBuf>,
    /// Every look of [`Lookup`], in order.
    lookups: Vec<String>,
}

impl World {
    /// The instance that answers on the public port.
    fn serving(&self) -> Option<Instance> {
        Instance::ALL.into_iter().find(|i| {
            let unit = &self.units[i];
            unit.serving && unit.state == UnitState::Active
        })
    }
}

/// The world, and every port over it.
pub struct SystemdFake {
    w: Rc<RefCell<World>>,
    /// The ports of the second unit, over the same world, for the looks at it.
    fs: fake_fs::FsPorts,
    pub provider: FakeProvider,
}

impl SystemdFake {
    fn world() -> SystemdFake {
        let capable = vec![
            HANDOFF_CAPABILITY.to_owned(),
            CACHE_HANDOFF_CAPABILITY.to_owned(),
            HANDOFF_STATE_DIR_CAPABILITY.to_owned(),
        ];
        let w = Rc::new(RefCell::new(World {
            units: Instance::ALL
                .into_iter()
                .map(|i| (i, Unit::off()))
                .collect(),
            markers: BTreeSet::new(),
            installed: None,
            current: None,
            config: Some(WITH_SOCKET.to_owned()),
            capabilities: [OLD, NEW, NEWER, NEWEST]
                .into_iter()
                .map(|release| (PathBuf::from(release), capable.clone()))
                .collect(),
            refusals: BTreeMap::new(),
            lies: BTreeMap::new(),
            mute: BTreeSet::new(),
            read_only: false,
            cache_lock: None,
            record: None,
            busy: false,
            now: 0,
            log: Vec::new(),
            calls: 0,
            halt_from: None,
            fail_prefix: None,
            late_prefix: None,
            drain_looks: 0,
            draining_looks: 0,
            takeover_looks: 0,
            taking: None,
            fs: fake_fs::FsWorld::new(),
            programs: BTreeSet::new(),
            files: BTreeSet::new(),
            lookups: Vec::new(),
        }));
        SystemdFake {
            fs: fake_fs::FsPorts::new(Rc::clone(&w)),
            w,
            provider: FakeProvider::default(),
        }
    }

    /// A host with nothing installed: no instance, no marker, no binary, no record.
    pub fn empty() -> SystemdFake {
        SystemdFake::world()
    }

    /// A host that runs `OLD` on instance a, with nothing in flight.
    pub fn installed() -> SystemdFake {
        let fake = SystemdFake::world();
        {
            let mut w = fake.w.borrow_mut();
            w.current = Some(PathBuf::from(OLD));
            w.markers.insert(marker_path(Instance::A));
            w.start_unit(Instance::A);
            w.record = Some(Record::idle(Some(Instance::A)).encode());
            w.log.clear();
        }
        fake
    }

    /// The ports over this world.
    pub fn ports(&self) -> SystemdPorts<'_> {
        SystemdPorts {
            units: self,
            markers: self,
            fs_units: &self.fs,
            fs_markers: &self.fs,
            instances: self,
            host: self,
            lookup: self,
            provider: &self.provider,
            clock: self,
            state: self,
        }
    }

    /// Runs `step` with `params`.
    ///
    /// hostkeeper moves the link `current` around each step, and so does this: `prepare` finds it
    /// on the previous release (a first install has none yet); `cutover`, `verify` and `cleanup`
    /// on the staged one; `rollback` on the previous one (none on a first install, whose package
    /// is taken off the host); the boot step on the release the params name as the one in use.
    pub fn run(&self, step: Step, params: &Params) -> Done {
        let previous = params.previous.as_ref().map(|p| p.release.clone());
        {
            let mut w = self.w.borrow_mut();
            match step {
                Step::Prepare => {
                    if previous.is_some() {
                        w.current = previous;
                    }
                }
                Step::Cutover | Step::Verify | Step::Cleanup | Step::Restore => {
                    w.current = Some(params.staged_release.clone());
                }
                Step::Rollback => w.current = previous,
                Step::Uninstall => w.current = None,
            }
        }
        run_step(step, params, &self.ports())
    }

    /// The link `current` names `release` (`None`: no release), with no step of the hook: what
    /// hostkeeper's force does.
    pub fn set_current(&self, release: Option<&str>) {
        self.w.borrow_mut().current = release.map(PathBuf::from);
    }

    /// systemd ends the unit of `instance` and starts it again by itself (a crash, or
    /// `systemctl restart`), with no step of the hook.
    pub fn restart(&self, instance: Instance) {
        let mut w = self.w.borrow_mut();
        w.units.insert(instance, Unit::off());
        w.start_unit(instance);
    }

    /// The instance that answers on the public port, if one does.
    pub fn serving(&self) -> Option<Instance> {
        self.w.borrow().serving()
    }

    /// The version the instance that answers on the public port reports, if one does.
    pub fn serving_version(&self) -> Option<String> {
        let w = self.w.borrow();
        let release = w.units[&w.serving()?].release.clone()?;
        Some(version_of(&release.to_string_lossy()))
    }

    /// Runs `steps` in order as hostkeeper does. Each must succeed.
    pub fn drive(&self, params: &Params, steps: &[Step]) {
        for step in steps {
            let done = self.run_as_hostkeeper(*step, params);
            assert_ok(&done);
        }
    }

    /// The four steps of an update that succeeds.
    pub fn complete(&self, params: &Params) {
        self.drive(
            params,
            &[Step::Prepare, Step::Cutover, Step::Verify, Step::Cleanup],
        );
    }

    /// Runs `step` as `drive` does, and gives its result. hostkeeper moves `current` to the
    /// staged release before `cutover` and back to the previous one before `rollback`; the
    /// world has no link to move, since the hook reads the releases from the params alone.
    pub fn run_as_hostkeeper(&self, step: Step, params: &Params) -> Done {
        self.run(step, params)
    }

    /// The node's configuration; `None` is no file.
    pub fn set_config(&self, text: Option<&str>) {
        self.w.borrow_mut().config = text.map(str::to_owned);
    }

    /// What `release` says it can do.
    pub fn set_capabilities(&self, release: &str, words: &[&str]) {
        self.w.borrow_mut().capabilities.insert(
            PathBuf::from(release),
            words.iter().map(|word| (*word).to_owned()).collect(),
        );
    }

    /// `release` refuses the node's configuration when asked to check it, with `line`; every
    /// release accepts it unless this says otherwise.
    pub fn set_refusal(&self, release: &str, line: &str) {
        self.w
            .borrow_mut()
            .refusals
            .insert(PathBuf::from(release), line.to_owned());
    }

    /// The `(release, configuration)` pairs the step asked to check, in order.
    pub fn config_checks(&self) -> Vec<(String, String)> {
        self.log()
            .iter()
            .filter_map(|line| line.strip_prefix("host.check_config "))
            .filter_map(|rest| rest.split_once(' '))
            .map(|(release, config)| (release.to_owned(), config.to_owned()))
            .collect()
    }

    /// The record on disk, as bytes.
    pub fn set_record_bytes(&self, bytes: Option<&[u8]>) {
        self.w.borrow_mut().record = bytes.map(<[u8]>::to_vec);
    }

    /// The record on disk.
    pub fn set_record(&self, record: &Record) {
        self.set_record_bytes(Some(&record.encode()));
    }

    /// The record on disk, decoded.
    pub fn record(&self) -> Record {
        let w = self.w.borrow();
        Record::decode(w.record.as_deref().expect("a record")).expect("a record that decodes")
    }

    /// Another step holds the lock.
    pub fn set_busy(&self, busy: bool) {
        self.w.borrow_mut().busy = busy;
    }

    /// How many `state` looks a draining instance is still seen running.
    pub fn set_drain_looks(&self, looks: u32) {
        self.w.borrow_mut().drain_looks = looks;
    }

    /// The next `looks` looks at `/readyz` reach the old instance, which drains on the same
    /// sockets and says 503 `draining`.
    pub fn answer_draining(&self, looks: u32) {
        self.w.borrow_mut().draining_looks = looks;
    }

    /// A new instance of a hand-over opens its cache and takes the sockets after `looks` looks at
    /// `/readyz`, which the old instance answers; 0 (the default) is at once.
    pub fn set_takeover_looks(&self, looks: u32) {
        self.w.borrow_mut().takeover_looks = looks;
    }

    /// The instance of `release` reports `version` instead of its own.
    pub fn lie(&self, release: &str, version: &str) {
        self.w
            .borrow_mut()
            .lies
            .insert(PathBuf::from(release), version.to_owned());
    }

    /// The instance of `release` never answers.
    pub fn mute(&self, release: &str) {
        self.w.borrow_mut().mute.insert(PathBuf::from(release));
    }

    /// Whether `/readyz` says the cache is read-only.
    pub fn set_read_only(&self, read_only: bool) {
        self.w.borrow_mut().read_only = read_only;
    }

    /// From now on `/readyz` says what the cache lock says ([`CacheLock`]): the instance that
    /// serves now holds it, and an instance that finds it free takes it `promote_secs` seconds
    /// later.
    pub fn hold_cache_lock(&self, promote_secs: u32) {
        let mut w = self.w.borrow_mut();
        let holder = w.serving();
        w.cache_lock = Some(CacheLock {
            holder,
            promote_secs,
            promoting: None,
        });
    }

    /// Sets `instance` deactivating, running `release`, for `looks` asks of its state: the old
    /// instance of a hand-over that drains and then ends by itself.
    pub fn set_draining(&self, instance: Instance, release: &str, looks: u32) {
        self.set_unit(instance, UnitState::Deactivating, Some(release), false);
        self.w
            .borrow_mut()
            .units
            .get_mut(&instance)
            .expect("both instances")
            .left = looks;
    }

    /// Puts `instance` in a state, running `release` and serving or not; a hand-over under way ends
    /// there.
    pub fn set_unit(
        &self,
        instance: Instance,
        state: UnitState,
        release: Option<&str>,
        serving: bool,
    ) {
        let mut w = self.w.borrow_mut();
        // The state set is the end of any hand-over under way.
        w.taking = None;
        w.units.insert(
            instance,
            Unit {
                state,
                release: release.map(PathBuf::from),
                serving,
                left: 0,
            },
        );
    }

    /// Lays down or removes the marker of `instance`, as a person or an old run did.
    pub fn set_marker(&self, instance: Instance, present: bool) {
        let mut w = self.w.borrow_mut();
        let path = marker_path(instance);
        if present {
            w.markers.insert(path);
        } else {
            w.markers.remove(&path);
        }
    }

    /// The host boots: no instance runs, and systemd starts both instances, `a` first. The later
    /// one takes the sockets of the earlier one, which then drains.
    pub fn reboot(&self) {
        let mut w = self.w.borrow_mut();
        for instance in Instance::ALL {
            w.units.insert(instance, Unit::off());
        }
        for instance in Instance::ALL {
            w.start_unit(instance);
        }
    }

    /// The state of `instance`, without a look that counts.
    pub fn peek(&self, instance: Instance) -> UnitState {
        self.w.borrow().units[&instance].state
    }

    /// The instances whose process may run.
    pub fn running(&self) -> Vec<Instance> {
        let w = self.w.borrow();
        Instance::ALL
            .into_iter()
            .filter(|i| w.units[i].state.running())
            .collect()
    }

    /// The instances that have their marker.
    pub fn markers(&self) -> Vec<Instance> {
        Instance::ALL
            .into_iter()
            .filter(|i| Markers::present(self, *i).expect("a look at a marker"))
            .collect()
    }

    /// The world without the counters.
    pub fn snapshot(&self) -> Snapshot {
        let record = self
            .w
            .borrow()
            .record
            .as_deref()
            .map(|bytes| Record::decode(bytes).expect("a record that decodes"));
        let w = self.w.borrow();
        Snapshot {
            record,
            units: Instance::ALL
                .into_iter()
                .map(|i| (i, w.units[&i].state, w.units[&i].release.clone()))
                .collect(),
            markers: Instance::ALL
                .into_iter()
                .filter(|i| w.markers.contains(&marker_path(*i)))
                .collect(),
            installed: w.installed.clone(),
            fs_units: w.fs_snapshot(),
            fs_markers: w.fs_marker_set(),
        }
    }

    /// The release whose binary is at [`SERVICE_BINARY`], as a person or an old run left it.
    pub fn set_installed(&self, release: Option<&str>) {
        self.w.borrow_mut().installed = release.map(PathBuf::from);
    }

    /// The calls that put a binary in place, remove it, or start an instance, in order.
    pub fn binary_acts(&self) -> Vec<String> {
        self.log()
            .into_iter()
            .filter(|line| {
                ["host.install_binary", "host.remove_binary", "units.start"]
                    .iter()
                    .any(|prefix| line.starts_with(prefix))
            })
            .collect()
    }

    /// Every call so far, in order.
    pub fn log(&self) -> Vec<String> {
        self.w.borrow().log.clone()
    }

    /// The calls that change a unit or a marker, in order.
    pub fn actions(&self) -> Vec<String> {
        self.log()
            .into_iter()
            .filter(|line| {
                ["units.start", "units.stop", "markers.set", "markers.clear"]
                    .iter()
                    .any(|prefix| line.starts_with(prefix))
            })
            .collect()
    }

    /// The paths the step asked the host for the configuration of.
    pub fn config_paths(&self) -> Vec<String> {
        self.log()
            .iter()
            .filter_map(|line| line.strip_prefix("host.config "))
            .map(str::to_owned)
            .collect()
    }

    /// Puts the program `name` on the host, in `/usr/sbin`.
    pub fn add_program(&self, name: &str) {
        self.w.borrow_mut().programs.insert(name.to_owned());
    }

    /// Puts a file at `path` on the host.
    pub fn add_file(&self, path: &str) {
        self.w.borrow_mut().files.insert(PathBuf::from(path));
    }

    /// Every look at the host's programs and files, in order: `program <name>` and
    /// `exists <path>`.
    pub fn lookups(&self) -> Vec<String> {
        self.w.borrow().lookups.clone()
    }

    /// How many calls so far.
    pub fn calls(&self) -> usize {
        self.w.borrow().calls
    }

    /// The n-th call from now fails, and so does every later one, without effect; `None` lets
    /// every call through.
    pub fn halt_at(&self, n: Option<usize>) {
        let mut w = self.w.borrow_mut();
        w.halt_from = n.map(|n| w.calls + n);
    }

    /// The calls whose log line starts with `prefix` fail without effect.
    pub fn fail_on(&self, prefix: Option<&str>) {
        self.w.borrow_mut().fail_prefix = prefix.map(str::to_owned);
    }

    /// The calls whose log line starts with `prefix` fail after their effect.
    pub fn late_on(&self, prefix: Option<&str>) {
        self.w.borrow_mut().late_prefix = prefix.map(str::to_owned);
    }

    /// Counts and logs one call, and says whether it is to fail after its effect. A call that is
    /// to fail without effect is the error.
    fn count(&self, what: String, kind: PortKind) -> Result<bool, PortError> {
        count_in(&self.w, what, kind)
    }

    /// The failure of a call whose effect has happened, if it is to fail.
    fn after(late: bool, kind: PortKind) -> Result<(), PortError> {
        if late {
            Err(PortError::failed(kind, "injected failure after its effect"))
        } else {
            Ok(())
        }
    }
}

/// Counts and logs one call of the world `w`; see [`SystemdFake::count`].
fn count_in(w: &RefCell<World>, what: String, kind: PortKind) -> Result<bool, PortError> {
    let mut w = w.borrow_mut();
    w.calls += 1;
    let n = w.calls;
    let matches = |prefix: &Option<String>| {
        prefix
            .as_deref()
            .is_some_and(|prefix| what.starts_with(prefix))
    };
    let refused = w.halt_from.is_some_and(|from| n >= from) || matches(&w.fail_prefix);
    let late = matches(&w.late_prefix);
    w.log.push(what);
    if refused {
        Err(PortError::failed(kind, "injected failure"))
    } else {
        Ok(late)
    }
}

impl Units for SystemdFake {
    fn start(&self, instance: Instance) -> Result<(), PortError> {
        let late = self.count(format!("units.start {instance}"), PortKind::Units)?;
        self.w.borrow_mut().start_unit(instance);
        SystemdFake::after(late, PortKind::Units)
    }

    fn stop(&self, instance: Instance) -> Result<(), PortError> {
        let late = self.count(format!("units.stop {instance}"), PortKind::Units)?;
        self.w.borrow_mut().units.insert(instance, Unit::off());
        SystemdFake::after(late, PortKind::Units)
    }

    fn state(&self, instance: Instance) -> Result<UnitState, PortError> {
        self.count(format!("units.state {instance}"), PortKind::Units)?;
        let mut w = self.w.borrow_mut();
        let unit = w.units.get_mut(&instance).expect("both instances");
        if unit.state == UnitState::Deactivating {
            if unit.left == 0 {
                *unit = Unit::off();
            } else {
                unit.left -= 1;
            }
        }
        Ok(unit.state)
    }
}

impl Markers for SystemdFake {
    fn present(&self, instance: Instance) -> Result<bool, PortError> {
        Ok(self.w.borrow().markers.contains(&marker_path(instance)))
    }

    fn set(&self, instance: Instance) -> Result<(), PortError> {
        let late = self.count(format!("markers.set {instance}"), PortKind::Markers)?;
        self.w.borrow_mut().markers.insert(marker_path(instance));
        SystemdFake::after(late, PortKind::Markers)
    }

    fn clear(&self, instance: Instance) -> Result<(), PortError> {
        let late = self.count(format!("markers.clear {instance}"), PortKind::Markers)?;
        self.w.borrow_mut().markers.remove(&marker_path(instance));
        SystemdFake::after(late, PortKind::Markers)
    }
}

impl Instances for SystemdFake {
    fn get(&self, _port: u16, path: &str) -> Result<Reply, PortError> {
        self.count(format!("get {path}"), PortKind::Instances)?;
        let mut w = self.w.borrow_mut();
        if path == "/readyz" {
            w.tick_takeover();
        }
        if path == "/readyz" && w.draining_looks > 0 {
            w.draining_looks -= 1;
            return Ok(Reply {
                status: 503,
                body: "draining".to_owned(),
            });
        }
        let release = w
            .units
            .values()
            .filter(|unit| unit.serving && unit.state == UnitState::Active)
            .find_map(|unit| unit.release.as_ref())
            .ok_or_else(|| PortError::failed(PortKind::Instances, "connection refused"))?;
        if w.mute.contains(release) {
            return Err(PortError::failed(PortKind::Instances, "timed out"));
        }
        let body = if path == "/readyz" {
            if w.store_read_only() {
                "ready read-only".to_owned()
            } else {
                "ready read-write".to_owned()
            }
        } else {
            let full = w
                .lies
                .get(release)
                .cloned()
                .unwrap_or_else(|| version_of(&release.to_string_lossy()));
            let (version, commit) = full.split_once('+').expect("a version with a commit");
            // The text the server renders, so that the fake and the server cannot drift.
            gauge(version, commit, None)
        };
        Ok(Reply { status: 200, body })
    }
}

impl Host for SystemdFake {
    fn config(&self, path: &Path) -> Result<Option<String>, PortError> {
        self.count(format!("host.config {}", path.display()), PortKind::Host)?;
        Ok(self.w.borrow().config.clone())
    }

    // The systemd arm lists no mounts.
    fn mounted(&self, path: &Path) -> Result<bool, PortError> {
        self.count(format!("host.mounted {}", path.display()), PortKind::Host)?;
        Ok(false)
    }

    // The systemd arm looks no directory up.
    fn is_dir(&self, _path: &Path) -> Result<bool, PortError> {
        Ok(false)
    }

    fn capabilities(&self, release: &Path) -> Result<Vec<String>, PortError> {
        self.count(
            format!("host.capabilities {}", release.display()),
            PortKind::Host,
        )?;
        self.w
            .borrow()
            .capabilities
            .get(release)
            .cloned()
            .ok_or_else(|| PortError::failed(PortKind::Host, "not a release of this host"))
    }

    fn check_config(&self, release: &Path, config: &Path) -> Result<Option<String>, PortError> {
        self.check_config_of(release, config)
    }

    fn install_binary(&self, release: &Path) -> Result<(), PortError> {
        let late = self.count(
            format!("host.install_binary {}", release.display()),
            PortKind::Host,
        )?;
        self.w.borrow_mut().installed = Some(release.to_path_buf());
        SystemdFake::after(late, PortKind::Host)
    }

    fn remove_binary(&self) -> Result<(), PortError> {
        let late = self.count("host.remove_binary".to_owned(), PortKind::Host)?;
        self.w.borrow_mut().installed = None;
        SystemdFake::after(late, PortKind::Host)
    }
}

impl Lookup for SystemdFake {
    fn program(&self, name: &str) -> Result<Option<PathBuf>, PortError> {
        let mut w = self.w.borrow_mut();
        w.lookups.push(format!("program {name}"));
        Ok(w.programs
            .contains(name)
            .then(|| Path::new("/usr/sbin").join(name)))
    }

    fn exists(&self, path: &Path) -> Result<bool, PortError> {
        let mut w = self.w.borrow_mut();
        w.lookups.push(format!("exists {}", path.display()));
        Ok(w.files.contains(path)
            || w.programs
                .iter()
                .any(|name| Path::new("/usr/sbin").join(name) == path))
    }
}

impl SystemdFake {
    fn check_config_of(&self, release: &Path, config: &Path) -> Result<Option<String>, PortError> {
        self.count(
            format!(
                "host.check_config {} {}",
                release.display(),
                config.display()
            ),
            PortKind::Host,
        )?;
        Ok(self.w.borrow().refusals.get(release).cloned())
    }
}

impl Clock for SystemdFake {
    fn now_ms(&self) -> u64 {
        self.w.borrow().now
    }

    fn pause(&self, span: Duration) {
        let mut w = self.w.borrow_mut();
        w.now += u64::try_from(span.as_millis()).unwrap_or(u64::MAX);
        for _ in 0..span.as_secs() {
            w.tick_second();
        }
    }
}

impl StateDir for SystemdFake {
    fn lock(&self) -> Result<Lock, PortError> {
        self.count("state.lock".to_owned(), PortKind::State)?;
        if self.w.borrow().busy {
            return Err(PortError::Busy);
        }
        Ok(Lock::new(()))
    }

    fn load(&self) -> Result<Option<Vec<u8>>, PortError> {
        self.count("state.load".to_owned(), PortKind::State)?;
        Ok(self.w.borrow().record.clone())
    }

    fn save(&self, bytes: &[u8]) -> Result<(), PortError> {
        let late = self.count("state.save".to_owned(), PortKind::State)?;
        self.w.borrow_mut().record = Some(bytes.to_vec());
        SystemdFake::after(late, PortKind::State)
    }
}
