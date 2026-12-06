//! A model of a Mac for the update check's tests: launchd's system domain (jobs by label, the
//! disabled set, `print`, `bootstrap`, `bootout`), the installer and `pkgutil`, the node's process,
//! mount, `/readyz` and `/metricz`, and the update hook of a release, which runs when the check
//! bootstraps a step's job (the step and the params file are read from the plist the check
//! wrote, so the plist and the params are the check's own). The clock moves only when the check
//! pauses, and a node starts [`STARTUP`] after its job is bootstrapped.
//!
//! The hook is today's ([`Hook::Fixed`]) or the release of an incident:
//!
//! - [`Hook::BootsFsJob`], 0.3.203's: a manifest that names `fs_launchd_label` makes the
//!   cutover a restart, which bootstraps that job after the node's, and the rollback the same;
//!   the job being disabled, `launchctl bootstrap` exits 5 and the step fails with `unit_failed`.
//! - [`Hook::ReadsAsRoot`], 0.3.212's: its verify reads the volume from the step, which
//!   has no Full Disk Access: every verify defers with `Operation not permitted`.
//! - [`Hook::SignalsStopped`], 0.3.224's: its cutover and its rollback send `SIGUSR2` to a
//!   process that is stopped, which does not answer: the step looks 1000 times and fails with
//!   `not_ready`.
//!
//! A step's job runs the hook only when its program is the package's binary in the tree of a staged
//! release (`<releases>/<version>/tree/<path of the binary>`); a job of any other program ends with
//! launchd's status 78, having written nothing. A tree placed through a node's process that is
//! stopped is lost when the process is replaced: a read of it fails with a stale handle.
//!
//! Every switch of the model that is a `pub` field takes away or adds one thing the check must
//! answer to. Faults ([`Fault`]) make the nth call of a method fail, so a test can fail each call
//! of a case in turn.

mod hook;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tierstore_trees_api::provider::v1::Source;

use super::cases::{self, Case, Sizes};
use super::launchctl::LAUNCHCTL;
use super::manifest::Manifest;
use super::plist::step_plist;
use super::steps::STEP_PREFIX;
use super::{
    CHECK_STATE, ERR_LOG, Host, INSTALLER, Inputs, KILL, LABEL, MAIN_PLIST, MOUNT, MOUNT_LISTING,
    NODE_FILE, OUT_LOG, PAYLOAD_BINARY, PKGUTIL, TAIL, UMOUNT,
};
use crate::mac::{Asked, Ran};
use crate::tree::Tree;

/// The root the runner put the update's files onto, and the three files below it.
pub(crate) const ROOT: &str = "/job/blackbox-root";
pub(crate) const PREVIOUS_PKG: &str = "/job/blackbox-root/update/previous.pkg";
pub(crate) const CANDIDATE_PKG: &str = "/job/blackbox-root/update/candidate.pkg";
pub(crate) const MANIFEST: &str = "/job/blackbox-root/update/manifest.json";

/// The versions the two packages hold, as `--version` of their binary says them.
pub(crate) const PREVIOUS: &str = "0.3.100+000000000100";
pub(crate) const CANDIDATE: &str = "0.3.101+000000000101";

/// The address of the model's upstream.
pub(crate) const UPSTREAM: &str = "127.0.0.1:9999";

/// The manifests of the releases of the red runs.
pub(crate) const V0_3_203: &str = include_str!("manifests/0.3.203.json");
pub(crate) const V0_3_212: &str = include_str!("manifests/0.3.212.json");
pub(crate) const V0_3_224: &str = include_str!("manifests/0.3.224.json");
pub(crate) const V0_3_244: &str = include_str!("manifests/0.3.244.json");

/// The time from the bootstrap of the node's job to its `/readyz` 200 and its mount.
const STARTUP: Duration = Duration::from_secs(3);

/// The hook the Mac's candidate release has (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hook {
    Fixed,
    BootsFsJob,
    ReadsAsRoot,
    SignalsStopped,
}

/// A call that fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    /// The nth call (from 0) of the method answers an error.
    Fails(&'static str, u32),
    /// The nth call (from 0) of `run` exits 1.
    Exits(u32),
}

/// A step's job as the check wrote it.
#[derive(Clone, Debug)]
pub(crate) struct StepJob {
    pub label: String,
    pub arguments: Vec<String>,
    pub out: PathBuf,
    pub err: PathBuf,
    pub plist: String,
}

/// What `launchctl print` shows of a job.
#[derive(Clone, Copy, Debug)]
enum State {
    /// A process that goes on.
    Serving(u32),
    /// A process that shows for `looks` more prints, and then is gone: `then` is its exit status,
    /// or none when a signal ended it.
    Running {
        pid: u32,
        looks: u32,
        then: Option<i32>,
    },
    Exited(i32),
    Killed,
}

/// The node: its process, its build, and when it answers.
#[derive(Clone, Debug)]
struct Node {
    pid: u32,
    version: String,
    ready_at: Duration,
    /// Whether the file it started on had an `fs` interface: it serves a mount.
    fs: bool,
}

/// The model (module docs).
pub(crate) struct Model {
    pub hook: Hook,
    pub ids: (u32, u32),
    clock: Duration,
    pub files: BTreeMap<PathBuf, (Vec<u8>, u32)>,
    pub dirs: Vec<PathBuf>,
    ran: Vec<String>,
    pub puts: Vec<String>,
    pub steps: Vec<StepJob>,
    /// The lines of the node's standard error.
    pub log: Vec<String>,
    /// The version each package holds, by path.
    pub pkgs: BTreeMap<String, &'static str>,
    pub unstartable: Vec<String>,
    failing: Vec<(String, String)>,
    pub fault: Option<Fault>,
    fired: Option<String>,
    calls: BTreeMap<&'static str, u32>,
    jobs: BTreeMap<String, State>,
    disabled: BTreeSet<String>,
    installed: Option<String>,
    expanded: BTreeMap<String, String>,
    next_pid: u32,
    alive: BTreeSet<u32>,
    stopped: BTreeSet<u32>,
    node: Option<Node>,
    starts: u32,
    reads: u32,
    /// Whether the hook has prepared an update that is not over.
    in_flight: bool,
    /// What `--version` of a staged binary says, in place of `tierstore <version>`.
    pub version_says: Option<String>,
    /// Whether the hook refuses the two-process layout in `prepare`.
    pub refuses_two_process: bool,
    pub prepare_fails: bool,
    pub verify_fails: bool,
    pub rollback_fails: bool,
    /// Whether the cutover restarts the node when it could hand it over.
    pub restarts: bool,
    /// Whether a step's job is gone from launchd at the first look.
    pub vanishes: bool,
    /// Whether the node never answers `/readyz` 200 or mounts.
    pub never_ready: bool,
    /// How long after its `/readyz` 200 the node's mount is listed.
    pub mount_delay: Duration,
    /// The verifies that defer before one passes, and the seconds they ask to be asked again after.
    pub verify_defers: u32,
    pub defer_retry: Option<u64>,
    pub cleanup_fails: u32,
    /// The prints that show a step's job running before it ends: `u32::MAX` is a step that does
    /// not end.
    pub step_looks: u32,
    /// Whether a step's job ends by a signal, with no exit status.
    pub step_signal: bool,
    /// The start (from 0) of the node's job from which the job exits 2, as for a file it refuses.
    pub refuses_from: u32,
    /// Whether a bootout leaves a process that is stopped where it is.
    pub survivors: bool,
    /// Whether `trees` is a directory of the mount.
    pub trees_dir: bool,
    /// The directories the Mount answered for the node's process.
    placed: BTreeSet<PathBuf>,
    /// The directories of trees placed through a process that was stopped when it was replaced:
    /// the process that serves now has no such tree.
    lost: BTreeSet<PathBuf>,
    /// A mount of tierstore's that an earlier run left at the mount point.
    pub stale_mount: bool,
    /// The read through the mount (from 0) from which every read fails.
    pub read_fails_from: Option<u32>,
    pub read_tree_error: Option<String>,
    /// The files, by number, that were read through the mount, in order.
    pub reads_of: Vec<usize>,
    /// Whether `print-disabled` says `true` for a disabled label, as before macOS 14.
    pub old_print_disabled: bool,
    /// The Prepares answered `UNAVAILABLE` before one is answered.
    pub again: u32,
    pub refuses_provider: bool,
    /// Whether the Mount answers a directory outside the mount point.
    pub outside: bool,
    pub release_fails: bool,
}

impl Model {
    /// A Mac with the two packages and the manifest of 0.3.244 at the paths of the default
    /// inputs, whose candidate release has the hook `hook`.
    pub(crate) fn new(hook: Hook) -> Self {
        let mut model = Self {
            hook,
            ids: (0, 0),
            clock: Duration::ZERO,
            files: BTreeMap::new(),
            dirs: Vec::new(),
            ran: Vec::new(),
            puts: Vec::new(),
            steps: Vec::new(),
            log: Vec::new(),
            pkgs: BTreeMap::new(),
            unstartable: Vec::new(),
            failing: Vec::new(),
            fault: None,
            fired: None,
            calls: BTreeMap::new(),
            jobs: BTreeMap::new(),
            disabled: BTreeSet::new(),
            installed: None,
            expanded: BTreeMap::new(),
            next_pid: 100,
            alive: BTreeSet::new(),
            stopped: BTreeSet::new(),
            node: None,
            starts: 0,
            reads: 0,
            in_flight: false,
            version_says: None,
            refuses_two_process: true,
            prepare_fails: false,
            verify_fails: false,
            rollback_fails: false,
            restarts: false,
            vanishes: false,
            never_ready: false,
            mount_delay: Duration::ZERO,
            verify_defers: 0,
            defer_retry: None,
            cleanup_fails: 0,
            step_looks: 1,
            step_signal: false,
            refuses_from: u32::MAX,
            survivors: false,
            trees_dir: true,
            placed: BTreeSet::new(),
            lost: BTreeSet::new(),
            stale_mount: false,
            read_fails_from: None,
            read_tree_error: None,
            reads_of: Vec::new(),
            old_print_disabled: false,
            again: 0,
            refuses_provider: false,
            outside: false,
            release_fails: false,
        };
        model.add_pkg(PREVIOUS_PKG, PREVIOUS);
        model.add_pkg(CANDIDATE_PKG, CANDIDATE);
        model.set_manifest(V0_3_244);
        model
    }

    /// A Mac whose candidate release has today's hook.
    pub(crate) fn fixed() -> Self {
        Self::new(Hook::Fixed)
    }

    /// The package at `path`, which holds `version`.
    pub(crate) fn add_pkg(&mut self, path: &str, version: &'static str) {
        self.pkgs.insert(path.to_owned(), version);
        self.files
            .insert(PathBuf::from(path), (version.as_bytes().to_vec(), 0o644));
    }

    /// The manifest the check reads.
    pub(crate) fn set_manifest(&mut self, text: &str) {
        self.files
            .insert(PathBuf::from(MANIFEST), (text.as_bytes().to_vec(), 0o644));
    }

    /// The previous release installed and the node's job bootstrapped with a file that has an `fs`
    /// interface, as a case's setup leaves them.
    pub(crate) fn boot(&mut self) {
        self.files.insert(
            PathBuf::from(NODE_FILE),
            (b"[[interface]]\ntype = \"fs\"\n".to_vec(), 0o640),
        );
        self.installer(&["-pkg", PREVIOUS_PKG, "-target", "/"]);
        self.bootstrap(Path::new(MAIN_PLIST));
    }

    /// A job of `label`, with a process, that an earlier run left loaded.
    pub(crate) fn leave_loaded(&mut self, label: &str) {
        let pid = self.new_pid();
        self.jobs.insert(label.to_owned(), State::Serving(pid));
    }

    /// A command line that starts with `prefix` exits 1 with `stderr`.
    pub(crate) fn fail(&mut self, prefix: &str, stderr: &str) {
        self.failing.push((prefix.to_owned(), stderr.to_owned()));
    }

    /// The command lines run of `program`, in order.
    pub(crate) fn ran_of(&self, program: &str) -> Vec<String> {
        let start = format!("{program} ");
        self.ran
            .iter()
            .filter(|line| line.starts_with(&start) || *line == program)
            .cloned()
            .collect()
    }

    /// The calls of each method so far.
    pub(crate) fn calls(&self) -> BTreeMap<&'static str, u32> {
        self.calls.clone()
    }

    /// What the call the fault was made fail was, once it did.
    pub(crate) fn fired(&self) -> Option<&str> {
        self.fired.as_deref()
    }

    /// The process of the node's job, if it has one.
    pub(crate) fn node_pid(&self) -> Option<u32> {
        self.node.as_ref().map(|node| node.pid)
    }

    /// The build the node serves, as `--version` says it.
    pub(crate) fn node_version(&self) -> Option<&str> {
        self.node.as_ref().map(|node| node.version.as_str())
    }

    /// Whether the process `pid` is there, and whether it is stopped.
    pub(crate) fn process(&self, pid: u32) -> (bool, bool) {
        (self.alive.contains(&pid), self.stopped.contains(&pid))
    }

    /// Whether a job of `label` is loaded.
    pub(crate) fn loaded(&self, label: &str) -> bool {
        self.jobs.contains_key(label)
    }

    /// Whether `label` is disabled.
    pub(crate) fn is_disabled(&self, label: &str) -> bool {
        self.disabled.contains(label)
    }

    /// The version the installer last laid down.
    pub(crate) fn installed(&self) -> Option<&str> {
        self.installed.as_deref()
    }

    /// Counts a call of `method`, and fails it when the fault says: its index among the calls of
    /// the method.
    fn tick(&mut self, method: &'static str, what: impl FnOnce() -> String) -> Result<u32, String> {
        let count = self.calls.entry(method).or_insert(0);
        let this = *count;
        *count += 1;
        if self.fault == Some(Fault::Fails(method, this)) {
            let what = what();
            self.fired = Some(what.clone());
            return Err(format!("{what}: injected fault"));
        }
        Ok(this)
    }

    /// Whether the node file has an `fs` interface.
    fn node_file_has_fs(&self) -> bool {
        self.files
            .get(Path::new(NODE_FILE))
            .is_some_and(|(bytes, _)| String::from_utf8_lossy(bytes).contains("type = \"fs\""))
    }

    /// Whether the node's mount is listed: its process is there, started on a file with an `fs`
    /// interface, and has mounted.
    fn mounted(&self) -> bool {
        self.node.as_ref().is_some_and(|node| {
            (self.clock >= node.ready_at.saturating_add(self.mount_delay)) & node.fs
        })
    }

    /// Whether the node's process is stopped.
    fn node_stopped(&self) -> bool {
        self.node
            .as_ref()
            .is_some_and(|node| self.stopped.contains(&node.pid))
    }

    /// Whether the node answers: it has a process, which is not stopped.
    fn node_answers(&self) -> bool {
        self.node
            .as_ref()
            .is_some_and(|node| !self.stopped.contains(&node.pid))
    }

    fn new_pid(&mut self) -> u32 {
        self.next_pid += 1;
        self.alive.insert(self.next_pid);
        self.next_pid
    }

    /// The node's job is bootstrapped: a process that serves after [`STARTUP`], or a job that
    /// exits 2 from the start [`Model::refuses_from`].
    fn start_main(&mut self) {
        let started = self.starts;
        self.starts += 1;
        if started >= self.refuses_from {
            self.jobs.insert(LABEL.to_owned(), State::Exited(2));
            return;
        }
        let pid = self.new_pid();
        self.jobs.insert(LABEL.to_owned(), State::Serving(pid));
        self.node = Some(Node {
            pid,
            version: self.installed.clone().unwrap_or_default(),
            ready_at: if self.never_ready {
                Duration::MAX
            } else {
                self.clock + STARTUP
            },
            fs: self.node_file_has_fs(),
        });
    }

    /// The node's process ends with its job, unless a process that is stopped is left. The trees
    /// placed through a process that is stopped are lost with it; those of a process that answers
    /// are not (the hooks under test hand such a process over, and the model does not tell a
    /// restart of it from that).
    fn stop_main(&mut self) {
        if let Some(node) = self.node.take() {
            if self.stopped.contains(&node.pid) {
                self.lost.append(&mut self.placed);
            }
            if !self.survivors {
                self.alive.remove(&node.pid);
                self.stopped.remove(&node.pid);
            }
        }
    }

    /// The hook restarts the node and waits for it to answer.
    fn restart(&mut self) {
        self.jobs.remove(LABEL);
        self.stop_main();
        self.start_main();
        if let Some(node) = &self.node {
            self.clock = self.clock.max(node.ready_at);
        }
    }

    /// The hook hands the node over to the next image of its process: the same process, the
    /// build of the package installed.
    fn hand_over(&mut self) {
        let version = self.installed.clone().unwrap_or_default();
        for node in self.node.iter_mut() {
            node.version.clone_from(&version);
        }
    }

    fn launchctl(&mut self, args: &[&str]) -> Ran {
        match args {
            ["print", domain] => self.print(label_of(domain)),
            ["print-disabled", _] => {
                let mut text = "disabled services = {\n\t\"tierstore\" => enabled\n".to_owned();
                let word = if self.old_print_disabled {
                    "true"
                } else {
                    "disabled"
                };
                for label in &self.disabled {
                    text.push_str(&format!("\t\"{label}\" => {word}\n"));
                }
                text.push_str("}\n");
                ok(text)
            }
            ["bootout", domain] => self.bootout(label_of(domain)),
            ["bootstrap", _, plist] => self.bootstrap(Path::new(plist)),
            ["enable", domain] => {
                self.disabled.remove(label_of(domain));
                ok(String::new())
            }
            ["list"] => {
                let mut text = "PID\tStatus\tLabel\n".to_owned();
                for (label, state) in &self.jobs {
                    let pid = match state {
                        State::Serving(pid) | State::Running { pid, .. } => pid.to_string(),
                        State::Exited(_) | State::Killed => "-".to_owned(),
                    };
                    text.push_str(&format!("{pid}\t0\t{label}\n"));
                }
                ok(text)
            }
            // The check runs no other: `disable`.
            _ => {
                self.disabled.insert(label_of(args[1]).to_owned());
                ok(String::new())
            }
        }
    }

    fn print(&mut self, label: &str) -> Ran {
        let Some(state) = self.jobs.get_mut(label) else {
            return failed(
                113,
                &format!("Could not find service \"{label}\" in domain for system"),
            );
        };
        if let State::Running { looks: 0, then, .. } = *state {
            *state = then.map_or(State::Killed, State::Exited);
        }
        let shown = match state {
            State::Serving(pid) => format!("\tpid = {pid}\n"),
            State::Running { pid, looks, .. } => {
                *looks -= 1;
                format!("\tpid = {pid}\n\tlast exit code = (never exited)\n")
            }
            State::Exited(code) => format!("\tlast exit code = {code}\n"),
            State::Killed => "\tlast terminating signal = Killed: 9\n".to_owned(),
        };
        ok(format!("system/{label} = {{\n{shown}}}\n"))
    }

    fn bootout(&mut self, label: &str) -> Ran {
        if self.jobs.remove(label).is_none() {
            return failed(3, "Boot-out failed: 3: No such process");
        }
        if label == LABEL {
            self.stop_main();
        }
        ok(String::new())
    }

    /// `launchctl bootstrap system <plist>`: a disabled label, and a label that is loaded,
    /// cannot be; the node's job starts the node; a step's job runs the hook at once, and shows
    /// as running for [`Model::step_looks`] prints.
    fn bootstrap(&mut self, plist: &Path) -> Ran {
        let text = String::from_utf8_lossy(&self.files[plist].0).into_owned();
        let strings = plist_strings(&text);
        let label = strings[0].clone();
        if self.disabled.contains(&label) | self.jobs.contains_key(&label) {
            return failed(5, "Bootstrap failed: 5: Input/output error");
        }
        if label == LABEL {
            self.start_main();
        } else if label.starts_with(STEP_PREFIX) {
            let end = strings.len() - 2;
            let arguments = strings[1..end].to_vec();
            let out = PathBuf::from(&strings[end]);
            let err = PathBuf::from(&strings[end + 1]);
            self.run_step(&label, arguments, out, err, text);
        } else {
            let pid = self.new_pid();
            self.jobs.insert(label, State::Serving(pid));
        }
        ok(String::new())
    }

    /// The step the arguments name, run by the hook now.
    fn run_step(
        &mut self,
        label: &str,
        arguments: Vec<String>,
        out: PathBuf,
        err: PathBuf,
        plist: String,
    ) {
        let after = |word: &str| {
            arguments
                .iter()
                .position(|argument| argument == word)
                .map(|at| arguments[at + 1].clone())
                .unwrap_or_default()
        };
        let step = after("update-hook");
        let params_file = after("--params");
        let params: toml::Table = String::from_utf8_lossy(&self.files[Path::new(&params_file)].0)
            .parse()
            .unwrap();
        // The program is a copy of the package's binary in a staged release's tree; any other
        // path is not one the hook of the candidate can be run from.
        let staged = arguments.first().is_some_and(|program| {
            program.starts_with(&format!("{CHECK_STATE}/releases/"))
                && program.ends_with(&format!("/tree/{PAYLOAD_BINARY}"))
        });
        let outcome = if staged {
            self.hook_step(&step, &params)
        } else {
            self.not_started()
        };
        self.files
            .insert(out.clone(), (outcome.stdout.into_bytes(), 0o644));
        let pid = self.new_pid();
        let then = if self.step_signal {
            None
        } else {
            Some(outcome.code)
        };
        if !self.vanishes {
            self.jobs.insert(
                label.to_owned(),
                State::Running {
                    pid,
                    looks: outcome.looks,
                    then,
                },
            );
        }
        self.steps.push(StepJob {
            label: label.to_owned(),
            arguments,
            out,
            err,
            plist,
        });
    }

    fn installer(&mut self, args: &[&str]) -> Ran {
        let Some(version) = self.pkgs.get(args[1]) else {
            return failed(1, "installer: Package path does not exist");
        };
        self.installed = Some((*version).to_owned());
        let plist = step_plist(
            LABEL,
            &["tierstore".to_owned()],
            Path::new(OUT_LOG),
            Path::new(ERR_LOG),
        );
        self.files
            .insert(PathBuf::from(MAIN_PLIST), (plist.into_bytes(), 0o644));
        ok("installer: The install was successful.\n".to_owned())
    }

    fn pkgutil(&mut self, args: &[&str]) -> Ran {
        let Some(version) = self.pkgs.get(args[1]) else {
            return failed(1, "pkgutil: no such package");
        };
        self.expanded
            .insert(args[2].to_owned(), (*version).to_owned());
        ok(String::new())
    }

    /// `<dir>/tierstore.pkg/Payload/<binary> --version`.
    fn version(&self, program: &str) -> Ran {
        let dir = program
            .strip_suffix(&format!("/tierstore.pkg/Payload/{PAYLOAD_BINARY}"))
            .unwrap();
        let said = self
            .version_says
            .clone()
            .unwrap_or_else(|| format!("tierstore {}\n", self.expanded[dir]));
        ok(said)
    }

    fn kill(&mut self, args: &[&str]) -> Ran {
        let pid: u32 = args[1].parse().unwrap();
        if !self.alive.contains(&pid) {
            return failed(1, &format!("kill: {pid}: No such process"));
        }
        match args[0] {
            "-STOP" => {
                self.stopped.insert(pid);
            }
            "-CONT" => {
                self.stopped.remove(&pid);
            }
            _ => {}
        }
        ok(String::new())
    }

    fn listing(&self) -> String {
        let mut text = "/dev/disk3s1s1 on / (apfs, sealed, local, read-only)\n".to_owned();
        if self.mounted() | self.stale_mount {
            text.push_str(&format!(
                "127.0.0.1:/ on {MOUNT} (nfs, nodev, nosuid, mounted by tierstore)\n"
            ));
        }
        text
    }
}

/// The label of a domain target, `system/<label>`.
fn label_of(domain: &str) -> &str {
    domain.strip_prefix("system/").unwrap_or(domain)
}

/// What a program that exited 0 said.
fn ok(stdout: String) -> Ran {
    Ran {
        code: Some(0),
        stdout,
        stderr: String::new(),
    }
}

/// What a program that exited `code` said.
fn failed(code: i32, stderr: &str) -> Ran {
    Ran {
        code: Some(code),
        stdout: String::new(),
        stderr: stderr.to_owned(),
    }
}

/// The values of the `<string>` elements of a plist, in order.
fn plist_strings(text: &str) -> Vec<String> {
    text.split("<string>")
        .skip(1)
        .filter_map(|rest| {
            rest.split_once("</string>")
                .map(|(text, _)| text.to_owned())
        })
        .collect()
}

impl Host for Model {
    fn ids(&self) -> (u32, u32) {
        self.ids
    }

    fn run(&mut self, program: &str, args: &[&str]) -> Result<Ran, String> {
        let line = std::iter::once(program)
            .chain(args.iter().copied())
            .collect::<Vec<_>>()
            .join(" ");
        self.ran.push(line.clone());
        let this = self.tick("run", || format!("run {line}"))?;
        if self.unstartable.iter().any(|name| name == program) {
            return Err(format!("{program} could not be started"));
        }
        if self.fault == Some(Fault::Exits(this)) {
            self.fired = Some(format!("run {line}"));
            return Ok(failed(1, "injected fault"));
        }
        if let Some((_, stderr)) = self
            .failing
            .iter()
            .find(|(prefix, _)| line.starts_with(prefix))
        {
            return Ok(failed(1, stderr));
        }
        Ok(match program {
            LAUNCHCTL => self.launchctl(args),
            MOUNT_LISTING => ok(self.listing()),
            UMOUNT => {
                self.stale_mount = false;
                ok(String::new())
            }
            INSTALLER => self.installer(args),
            PKGUTIL => self.pkgutil(args),
            KILL => self.kill(args),
            TAIL => {
                let wanted: usize = args[1].parse().unwrap();
                let from = self.log.len().saturating_sub(wanted);
                ok(self.log[from..]
                    .iter()
                    .map(|line| format!("{line}\n"))
                    .collect())
            }
            _ if program.ends_with(PAYLOAD_BINARY) => self.version(program),
            // `cp`, `chown` and `chmod`.
            _ => ok(String::new()),
        })
    }

    fn write(&mut self, path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
        self.tick("write", || format!("write {}", path.display()))?;
        self.files.insert(path.to_owned(), (bytes.to_vec(), mode));
        Ok(())
    }

    fn read(&mut self, path: &Path) -> Result<Vec<u8>, String> {
        self.tick("read", || format!("read {}", path.display()))?;
        self.files
            .get(path)
            .map(|(bytes, _)| bytes.clone())
            .ok_or_else(|| format!("{}: No such file or directory (os error 2)", path.display()))
    }

    fn size(&mut self, path: &Path) -> Result<u64, String> {
        self.tick("size", || format!("size {}", path.display()))?;
        self.files
            .get(path)
            .map(|(bytes, _)| bytes.len() as u64)
            .ok_or_else(|| format!("{}: No such file or directory (os error 2)", path.display()))
    }

    fn remove(&mut self, path: &Path) -> Result<(), String> {
        self.tick("remove", || format!("remove {}", path.display()))?;
        self.files.retain(|file, _| !file.starts_with(path));
        Ok(())
    }

    fn make_dir(&mut self, dir: &Path) -> Result<(), String> {
        self.tick("make_dir", || format!("make_dir {}", dir.display()))?;
        self.dirs.push(dir.to_owned());
        Ok(())
    }

    /// The check looks at `trees` only.
    fn is_dir(&mut self, _path: &Path, _within: Duration) -> bool {
        self.trees_dir & self.mounted()
    }

    fn upstream(&self) -> String {
        UPSTREAM.to_owned()
    }

    fn put(&mut self, bucket: &str, key: &str, _bytes: &[u8]) -> Result<(), String> {
        self.tick("put", || format!("put /{bucket}/{key}"))?;
        self.puts.push(format!("/{bucket}/{key}"));
        Ok(())
    }

    fn get(
        &mut self,
        address: &str,
        path: &str,
        within: Duration,
    ) -> Result<(u16, String), String> {
        self.tick("get", || format!("get {address} {path}"))?;
        let what = format!("GET http://{address}{path}");
        let Some(node) = &self.node else {
            return Err(format!("{what}: Connection refused"));
        };
        if self.stopped.contains(&node.pid) {
            return Err(format!("{what}: no answer within {within:?}"));
        }
        if path == "/readyz" {
            return Ok(if self.clock >= node.ready_at {
                (200, "ready read-write\n".to_owned())
            } else {
                (503, "not ready: starting\n".to_owned())
            });
        }
        let (version, commit) = node
            .version
            .split_once('+')
            .unwrap_or((node.version.as_str(), ""));
        Ok((
            200,
            format!(
                "# TYPE tierstore_build_info gauge\ntierstore_build_info{{version=\"{version}\",commit=\"{commit}\"}} 1\n"
            ),
        ))
    }

    fn prepare(&mut self, _socket: &Path, _source: &Source, _tree: &str) -> Result<(), Asked> {
        self.tick("prepare", || "prepare".to_owned())
            .map_err(Asked::Refused)?;
        if self.again > 0 {
            self.again -= 1;
            return Err(Asked::Again("Unavailable: too many placements".to_owned()));
        }
        if self.refuses_provider {
            return Err(Asked::Refused(
                "FailedPrecondition: no such tree".to_owned(),
            ));
        }
        Ok(())
    }

    fn mount(&mut self, _socket: &Path, source: &Source) -> Result<PathBuf, Asked> {
        self.tick("mount", || "mount".to_owned())
            .map_err(Asked::Refused)?;
        let root = if self.outside {
            PathBuf::from("/elsewhere")
        } else {
            Path::new(MOUNT).join("trees")
        };
        let dir = root.join(&source.run).join(source.index.to_string());
        self.placed.insert(dir.clone());
        Ok(dir)
    }

    fn release(&mut self, _socket: &Path, _source: &Source) -> Result<(), Asked> {
        self.tick("release", || "release".to_owned())
            .map_err(Asked::Refused)?;
        if self.release_fails {
            return Err(Asked::Again("no answer within 5s".to_owned()));
        }
        Ok(())
    }

    fn read_tree(
        &mut self,
        _tree: &Arc<Tree>,
        dir: &Path,
        _within: Duration,
    ) -> Result<(), String> {
        self.tick("read_tree", || format!("read_tree {}", dir.display()))?;
        match &self.read_tree_error {
            Some(why) => Err(format!("the tree at {}: {why}", dir.display())),
            None => Ok(()),
        }
    }

    fn read_one(
        &mut self,
        tree: &Arc<Tree>,
        n: usize,
        dir: &Path,
        within: Duration,
    ) -> Result<(), String> {
        self.tick("read_one", || format!("read_one {n}"))?;
        let this = self.reads;
        self.reads += 1;
        self.reads_of.push(n);
        let named = format!("{}/{}", dir.display(), tree.nth_path(n));
        if self.node_stopped() {
            return Err(format!("{named} was not read within {within:?}"));
        }
        if self.lost.contains(dir) {
            return Err(format!("{named}: Stale NFS file handle (os error 70)"));
        }
        if self.read_fails_from.is_some_and(|from| this >= from) {
            return Err(format!("{named}: Input/output error (os error 5)"));
        }
        Ok(())
    }

    fn now(&self) -> Duration {
        self.clock
    }

    fn pause(&mut self, span: Duration) {
        self.clock += span;
    }
}

/// The trees of the cases in the tests: a few files of a few bytes.
pub(crate) const TINY: Sizes = Sizes {
    files: 4,
    file_bytes: 16,
    large_files: 6,
    large_file_bytes: 16,
};

/// The inputs the check reads from `model`'s files, for every case, made without asking the model
/// anything.
pub(crate) fn inputs(model: &Model) -> Inputs {
    let manifest = &model.files[Path::new(MANIFEST)].0;
    Inputs {
        previous: PathBuf::from(PREVIOUS_PKG),
        candidate: PathBuf::from(CANDIDATE_PKG),
        manifest: Manifest::parse(&String::from_utf8_lossy(manifest)).unwrap(),
        cases: Case::ALL.to_vec(),
    }
}

/// Whether the case `case` passed on `model`, and the lines it printed.
pub(crate) fn run_case(model: &mut Model, case: Case) -> (bool, Vec<String>) {
    let inputs = inputs(model);
    let mut out = Vec::new();
    let passed = cases::execute(case, TINY, &inputs, model, &mut out).is_ok();
    let text = String::from_utf8(out).unwrap();
    (passed, text.lines().map(str::to_owned).collect())
}
