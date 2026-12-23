//! `tierstore update-hook`: tierstore's side of hostkeeper's hook contract, on Linux (systemd)
//! and on macOS (launchd).
//!
//! ```text
//! tierstore update-hook prepare <staged release> --params <file>
//! tierstore update-hook <cutover|verify|rollback|cleanup|uninstall|restore> --params <file>
//! tierstore update-hook install-binary [--release <dir>] [--run-as <account> -- <program> <args>...]
//! ```
//!
//! The last form is not a step: no params file, no record, no report on standard output. A start
//! of the service runs it (the unit's `ExecStartPre`; the job of a Mac through `--run-as`) to put
//! the binary of the release `current` names at [`SERVICE_BINARY`], so that a start the hook does
//! not drive runs that binary too (`install_binary.rs`).
//!
//! hostkeeper runs one step per process, as root, and reads two things: the exit status and the
//! last line of standard output, a JSON object ([`Report`]). Exit 0 is success, 1 failure and 75
//! deferred (not now; the step is run again later). The verb is answered before the server's
//! flags are parsed: a hook is a short-lived process of hostkeeper, not a server.
//!
//! The params file names the service manager (`service_manager`, [`ServiceManager`]):
//!
//! - **systemd** ([`systemd`]): the package ships one template, `tierstore@.service`, and the hook
//!   alternates between its two instances, `tierstore@a` and `tierstore@b`. Both run
//!   [`SERVICE_BINARY`] and serve port 9300. In `cutover` the idle one is started and takes
//!   the listening sockets of the live one over the hand-over socket (`server.handoff_socket`),
//!   and the live one drains and exits on its own. Each instance starts only when its marker file
//!   ([`MARKER_DIR`]) is there, so at boot only the recorded one does.
//!   The hook has no step for the second template of the earlier layout, `tierstore-fs@.service`
//!   (the instances `a` and `b`, the markers `run-fs-a` and `run-fs-b`): it only looks at it, and
//!   `prepare` refuses a node that still runs it ([`Reason::ModeUnsupported`]; `old_layout.rs`).
//! - **launchd** ([`launchd`]): one job, the label in `launchd_label`. An update between releases
//!   that both list [`HANDOFF_EXEC_CAPABILITY`] is a hand-over: the job's process is sent
//!   `SIGUSR2` and executes the next image of its program, keeping its sockets and its mount.
//!   Any other update is a restart with a gap: `bootout`, then `bootstrap` of the linked plist
//!   ([`LAUNCHD_PLIST`]), which unmounts, so a node whose file has an `fs` interface refuses it
//!   ([`Reason::ModeUnsupported`]) unless the params say `mode = "restart"`. An update of a node
//!   whose file has a mount provider and no `fs` interface (the two-process layout, whose
//!   `tierstore fs` job no release runs since 0.3.196) is refused too, and `verify` requires the
//!   mount of a node's `fs` interface listed and answering. When the params name the job of
//!   `tierstore fs` (`fs_launchd_label`, plist [`FS_LAUNCHD_PLIST`]; the config hook's switch
//!   names it for its rollback, and no release's manifest does), the update is a restart; that
//!   job is booted out before the main one, the update goes on only when its mount is gone, and it
//!   is booted in after the main job serves.
//!
//! hostkeeper switches the release link `current` before `cutover` and back before `rollback`;
//! the hook never moves it. hostkeeper keeps every package closed to every user but root, so the
//! units do not run the binary through that link: before `cutover`, `rollback` and `restore`
//! start the service, the hook copies the binary of the release the link names to
//! [`SERVICE_BINARY`] (an archive release's; the package manager places a Debian or RPM
//! release's). The steps keep a [`Record`] in [`STATE_DIR`], set state rather than do
//! things once, and reach the machine only through the ports of [`SystemdPorts`] and
//! [`LaunchdPorts`]. [`Machine::system`] builds those ports from the machine's implementations
//! ([`machine`]). Both arms are built and tested on every system: the arm is chosen by the
//! params, not by the system the hook was built for.

mod args;
pub mod config_hook;
mod install_binary;
pub(super) mod launchd;
mod look;
pub mod machine;
mod mount_check;
mod old_layout;
mod params;
mod plain;
mod ports;
mod probe;
mod record;
mod report;
mod shape;
mod system;
mod systemd;

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

pub use args::{ArgsError, Invocation, Step};
pub use look::{POLL_INTERVAL, PROBE_ATTEMPTS, PROBE_HITS, READY_ATTEMPTS};
/// The mount check of `verify`, for the tests that run it against a node started from a file of
/// the farm.
#[cfg(test)]
pub(in crate::server) use mount_check::check as check_provider;
pub use params::{
    AFTER_FORCE_KEY, CONFIG_FILE_KEY, FS_LAUNCHD_LABEL_KEY, LAUNCHD, LAUNCHD_LABEL_KEY, MODE_KEY,
    PREVIOUS_RELEASE_KEY, PREVIOUS_VERSION_KEY, PROMOTION_CEILING_KEY, Params, ParamsError,
    Previous, RESTART_MODE, SERVICE_MANAGER_KEY, STAGED_RELEASE_KEY, SYSTEMD, ServiceManager,
    TARGET_VERSION_KEY,
};
pub use ports::{
    Clock, Control, Family, Host, Instance, Instances, Launchd, LaunchdPorts, Lock, Lookup,
    Markers, MountProvider, PortError, PortKind, ProviderCode, ProviderFault, ReadFault, Reply,
    StateDir, SystemdPorts, TreeAt, TreeNode, UnitState, Units,
};
pub use probe::{Build, CacheMode, build_of, config_of, readiness};
pub use record::{
    Invalid, Kind, ListCap, Marker, Mode, RECORD_MAX, Record, RecordError, Reload, SCHEMA,
};
pub use report::{Class, Done, MAX_REASON_LEN, Outcome, Reason, Report, is_reason_token};
/// The provider entry the mount check is run against, for the same tests.
#[cfg(test)]
pub(in crate::server) use shape::ProviderShape;

/// The first argument that selects the verb.
pub const VERB: &str = "update-hook";

/// The port the service serves on, through both instances and the launchd job alike.
pub const PUBLIC_PORT: u16 = 9300;
/// The hook's own state directory: the record and its lock. root's alone (mode 0700); the hook
/// makes it when it is absent. hostkeeper does not remove it, and nor does `uninstall`.
pub const STATE_DIR: &str = "/var/lib/tierstore-hook";
/// The directory of the start markers of the systemd instances: the template's
/// `StateDirectory=` (`/var/lib/tierstore`), which also holds the hand-over socket. The markers
/// are read by the template of an earlier release only.
pub const MARKER_DIR: &str = "/var/lib/tierstore";
/// The start marker of `instance`, in [`MARKER_DIR`]: the path the template's
/// `ConditionPathExists=` names with `%i`.
#[must_use]
pub fn marker_path(instance: Instance) -> PathBuf {
    PathBuf::from(MARKER_DIR).join(Family::Store.marker_file(instance))
}
/// The account the service runs as on Linux: the template's `User=`, in `/etc/passwd`. A check
/// of the configuration by a release runs as this account when a hook of the systemd arm runs as
/// root, so that the release judges the files as the unit will.
pub const SERVICE_ACCOUNT: &str = "tierstore";
/// The account the service runs as on a Mac: the launchd job's `UserName`, which the macOS
/// package's postinstall makes in the directory service. A root hook of the launchd arm runs a
/// check of the configuration as this account, as [`SERVICE_ACCOUNT`] on Linux.
pub(crate) const MACOS_SERVICE_ACCOUNT: &str = "_tierstore";
/// The binary of a release, under its version directory (hostkeeper's archive package layout).
pub const RELEASE_BINARY: &str = "bin/tierstore";
/// The binary of a release of the Debian or RPM package, under its version directory: hostkeeper
/// extracts a native package's files into the version directory's `tree/`, and the package puts
/// the binary at `/usr/libexec/tierstore/tierstore`, the path its unit template runs. The hook
/// of the systemd arm asks this one when nothing is at [`RELEASE_BINARY`].
pub const PACKAGE_RELEASE_BINARY: &str = "tree/usr/libexec/tierstore/tierstore";
/// The cache volume's unit in a release of the Debian or RPM package, under its version directory
/// (as [`PACKAGE_RELEASE_BINARY`]): the unit that formats a new image, which a first install's
/// `prepare` waits for `mkfs.xfs` for. hostkeeper's archive package has none.
pub(crate) const VOLUME_UNIT_IN_RELEASE: &str =
    "tree/usr/lib/systemd/system/tierstore-cache-volume.service";
/// The binary of a release of the macOS installer package, under its version directory:
/// hostkeeper's `macos-pkg` installer expands the `.pkg`'s payload (install location `/`) into
/// the version directory's `tree/`, and the package puts the binary at
/// `/Library/Application Support/tierstore/bin/tierstore`, the path its plist runs. The hook of
/// the launchd arm asks this one when nothing is at [`RELEASE_BINARY`].
pub(crate) const MACOS_PACKAGE_RELEASE_BINARY: &str =
    "tree/Library/Application Support/tierstore/bin/tierstore";
/// Where a root hook on a Mac puts a copy of the binary of a release of the installer package
/// (from [`MACOS_PACKAGE_RELEASE_BINARY`]) to have `_tierstore` check the node's file with it:
/// hostkeeper keeps such a version directory root's alone (mode 0700), so the account cannot
/// execute the binary inside it, and `sudo` hands it no descriptor. Beside [`SERVICE_BINARY`],
/// held to the same checks; the hook removes it when the check has answered.
pub(crate) const CHECK_BINARY: &str = "/usr/local/libexec/tierstore/tierstore-check";
/// Where the units of the archive package run the binary from, on Linux and on a Mac alike: a
/// copy of the binary of the release `current` names, which the hook puts there before it starts
/// the service ([`Host::install_binary`]). hostkeeper keeps the release itself closed to every
/// user but root, and the service runs as its own account, which can read and run this copy: the
/// file is root's, mode 0755, in directories that are root's and that no other user can write.
/// Only a release of the archive package is copied; a native package's is placed by its package
/// manager.
pub const SERVICE_BINARY: &str = "/usr/local/libexec/tierstore/tierstore";
/// The plist of the launchd job, as hostkeeper links it from the package's `units/`.
pub const LAUNCHD_PLIST: &str = "/Library/LaunchDaemons/tierstore.plist";
/// The plist of the launchd job of `tierstore fs`, as the macOS package installs it.
pub const FS_LAUNCHD_PLIST: &str = "/Library/LaunchDaemons/tierstore-fs.plist";
/// The label of the launchd job of `tierstore fs`, which the config hook's switch of a Mac boots
/// out and disables.
pub const FS_LAUNCHD_LABEL: &str = "tierstore-fs";
/// The configuration of `tierstore fs` on a Mac, whose `[fs] mountpoint` names the mount the
/// launchd arm checks after it boots the fs job out.
pub const FS_CONFIG_FILE: &str = "/usr/local/tierstore/etc/fs.toml";
/// The capability (`tierstore --capabilities`) of a release that offers and takes listening
/// sockets over `server.handoff_socket`. Both releases need it for a hand-over.
pub const HANDOFF_CAPABILITY: &str = crate::server::build_info::HANDOFF_SOCKET_CAPABILITY;
/// The capability of a release whose cache node and storage node with `[local_cache]` hand their
/// sockets over too. Both releases need it, beside [`HANDOFF_CAPABILITY`], for a hand-over of a
/// node whose configuration has `[local_cache]`.
pub const CACHE_HANDOFF_CAPABILITY: &str = crate::server::build_info::HANDOFF_CACHE_CAPABILITY;
/// The capability of a release whose `server.handoff_socket` defaults to `handoff.sock` in the
/// service's state directory (`STATE_DIRECTORY`, which the template's `StateDirectory=` sets).
/// Both releases need it, beside [`HANDOFF_CAPABILITY`], for a hand-over of a node whose
/// configuration leaves the key out.
pub const HANDOFF_STATE_DIR_CAPABILITY: &str =
    crate::server::build_info::HANDOFF_STATE_DIR_CAPABILITY;
/// The capability of a release whose cache node with an `fs` interface hands its mount over with
/// its sockets, and takes them from the processes that run. Both releases need it for an update of
/// a node whose file has an `fs` interface on Linux; without it `prepare` refuses the update
/// ([`Reason::ModeUnsupported`]) unless the params say `mode = "restart"`.
pub const HANDOFF_SERVICE_CAPABILITY: &str = crate::server::build_info::HANDOFF_SERVICE_CAPABILITY;
/// The capability of a release whose cache node hands over to the next image of its program on
/// SIGUSR2 (macOS). Both releases need it for the launchd arm to hand a node over that way: an
/// update of a Mac whose file has an `fs` interface is refused without it
/// ([`Reason::ModeUnsupported`]) unless the params say `mode = "restart"`.
pub const HANDOFF_EXEC_CAPABILITY: &str = crate::server::build_info::HANDOFF_EXEC_CAPABILITY;
/// The table of the configuration that holds the hot tier.
pub const HOT_STORE_TABLE: &str = "hot_store";
/// The `kind` of a tier that is a directory of the file system.
pub const DIR_TIER_KIND: &str = "dir";
/// The table of the configuration that makes a node one with a local cache.
pub const LOCAL_CACHE_TABLE: &str = "local_cache";
/// The configuration key of the hand-over socket, in the `[server]` table.
pub const HANDOFF_SOCKET_KEY: &str = "handoff_socket";

/// What the verb takes from the machine it runs on: the body of the steps.
pub struct Machine<'a> {
    /// Runs the step `invocation` names, with the params already read.
    pub step: &'a dyn Fn(&Invocation, &Params) -> Done,
}

impl Machine<'static> {
    /// This machine: its programs, files and loopback port.
    #[must_use]
    pub fn system() -> Self {
        Self {
            step: &system::on_this_machine,
        }
    }
}

/// Why no step ran.
#[derive(Debug, thiserror::Error)]
enum Refusal {
    #[error("{0}")]
    Args(ArgsError),
    #[error("{0}")]
    Params(ParamsError),
    #[error(
        "the artifact {given:?} is not the staged release {STAGED_RELEASE_KEY} names ({staged:?})"
    )]
    Artifact { given: PathBuf, staged: PathBuf },
}

impl Refusal {
    /// The failure hostkeeper is told of: nothing was done.
    fn done(&self) -> Done {
        let reason = match self {
            Refusal::Args(_) | Refusal::Artifact { .. } => Reason::BadArgs,
            Refusal::Params(_) => Reason::BadParams,
        };
        Done::fail(reason, self.to_string())
    }
}

/// How a verb reads its params file.
type ReadParams = fn(&std::path::Path) -> Result<Params, ParamsError>;

/// Reads the command line and the params file and runs the step they name.
fn step_of(args: &[OsString], machine: &Machine<'_>, read: ReadParams) -> Result<Done, Refusal> {
    let invocation = Invocation::parse(args.iter().skip(2).cloned()).map_err(Refusal::Args)?;
    let params = read(&invocation.params).map_err(Refusal::Params)?;
    // `prepare` is given the staged tree twice, by argument and by the table; they must agree.
    if let Some(given) = &invocation.artifact
        && given.as_os_str() != params.staged_release.as_os_str()
    {
        return Err(Refusal::Artifact {
            given: given.clone(),
            staged: params.staged_release.clone(),
        });
    }
    Ok((machine.step)(&invocation, &params))
}

/// Runs the verb on `args` (the program name and the verb first): the last line goes to `out`,
/// the words for a person to `err`.
pub fn run(
    args: &[OsString],
    out: &mut dyn Write,
    err: &mut dyn Write,
    machine: &Machine<'_>,
) -> ExitCode {
    run_verb(VERB, args, out, err, machine, Params::read)
}

/// Runs the verb `verb` on `args` with the params file read by `read`: the update hook's and the
/// config hook's command line, last line and exit status are one contract.
fn run_verb(
    verb: &str,
    args: &[OsString],
    out: &mut dyn Write,
    err: &mut dyn Write,
    machine: &Machine<'_>,
    read: ReadParams,
) -> ExitCode {
    let done = match step_of(args, machine, read) {
        Ok(done) => {
            if let Some(words) = unsuccessful(verb, args, &done) {
                let _ = writeln!(err, "{words}");
            }
            done
        }
        Err(refusal) => {
            let _ = writeln!(err, "tierstore {verb}: {refusal}");
            refusal.done()
        }
    };
    // A closed standard output cannot be reported anywhere; the status still is.
    let _ = done.report.write_to(out);
    done.outcome.into()
}

/// The words a step that did not succeed writes to standard error, beside its last line on
/// standard output: the step, the exit status, the reason and the detail, so that whoever keeps
/// the hook's standard error (a journal) can read why without the updater's state. `None` for a
/// success.
fn unsuccessful(verb: &str, args: &[OsString], done: &Done) -> Option<String> {
    if done.outcome == Outcome::Success {
        return None;
    }
    let step = args
        .get(2)
        .map(|word| word.to_string_lossy())
        .unwrap_or_default();
    let report = &done.report;
    let reason = report.reason.map_or("", Reason::as_str);
    let detail = report.detail.as_deref().unwrap_or_default();
    Some(format!(
        "tierstore {verb} {step}: exit {} {reason}: {detail}",
        done.outcome.code()
    ))
}

/// The verb as the binary runs it: `install-binary` is answered by its own form, any other word
/// is a step.
#[must_use]
pub fn main(args: &[OsString]) -> ExitCode {
    if install_binary::selected(args) {
        return install_binary::main(args, &mut std::io::stderr());
    }
    run(
        args,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
        &Machine::system(),
    )
}

#[cfg(test)]
mod args_tests;
#[cfg(test)]
mod docs_tests;
#[cfg(test)]
mod launchd_tests;
#[cfg(test)]
mod look_tests;
#[cfg(test)]
mod mount_check_tests;
#[cfg(test)]
mod params_tests;
#[cfg(test)]
mod probe_tests;
#[cfg(test)]
mod provider_fake;
#[cfg(test)]
mod record_tests;
#[cfg(test)]
mod report_tests;
#[cfg(test)]
mod system_tests;
#[cfg(test)]
mod systemd_tests;
#[cfg(test)]
mod verb_tests;
