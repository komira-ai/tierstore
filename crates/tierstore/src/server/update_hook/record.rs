//! The record: `state.json` in the hook's state directory ([`super::STATE_DIR`]).
//!
//! ```json
//! {"schema":1,"kind":"single","updating":true,"markers":["swapped"],
//!  "from":"/var/lib/hostkeeper/packages/tierstore/0.4.0","to":"/var/lib/hostkeeper/packages/tierstore/0.5.0",
//!  "version":"0.5.0","live":"a","next":"b","mode":"handover","fs_live":"a","fs_next":"b"}
//! ```
//!
//! One record for both service managers: the launchd arm writes the keys of the previous
//! release's single-instance record and nothing else (but `mode` in the config hook's own record,
//! below), and the systemd arm adds optional keys. A
//! key this hook does not know is ignored, as the previous release ignored them, so a record of
//! this hook is read by the previous release's hook and the other way round (the design's rule
//! that a hook's record is readable one version back).
//!
//! - `kind`: always `single`, the tag the previous release gave this record.
//! - `updating`: an update is in flight: `prepare` recorded it. `rollback` and the end of
//!   `cleanup` clear it; so do `prepare` and the boot step, for an update that is committed
//!   and that a `cleanup` did not finish, and `prepare`, `rollback` and the boot step, for an
//!   update not committed that a force ended (`updater.after_force`, `Record::ended_by_force`).
//! - `from`: while an update is in flight, the release the host ran before
//!   (`updater.previous_release`); absent on a first install.
//! - `to` and `version`: the staged release and the version it must report. Every later step
//!   refuses params that name another release or version. They stay after the commit, for the
//!   `verify` that watches the promotion.
//! - `markers`: `swapped` (the new release serves on the public port), `verified` (a `verify`
//!   succeeded), `stopping` (`cleanup` has begun: the commit). Each needs the one before it.
//!   After `cleanup` has finished, `updating` is false and the three markers stay; the next
//!   `prepare` starts them afresh. `swapped` and `verified` follow their acts, `stopping`
//!   precedes its act.
//! - `live` (systemd only): the instance that serves when no update is in flight; while one is,
//!   the instance that served before it (absent when none did: a first install).
//! - `next` (systemd only, while an update is in flight): the instance `cutover` starts.
//! - `mode` (while an update is in flight): on systemd, `handover` (the new instance takes the
//!   listening sockets of the old) or `restart` (the old one is stopped first: a gap); on a Mac,
//!   only in the config hook's record, `handover` (the job's process hands over to the next image
//!   on the new file), which `cleanup` and `rollback` clear. A hook before this key on a Mac
//!   refuses such a record (`state_invalid`): it is read only by the config hook of the binary that
//!   serves, while its update is in flight.
//!
//! - `fs_live`, `fs_next` and `fs_switch` are read and never written by the systemd arm (the
//!   config hook's switch of a Mac sets `fs_switch`, `config_hook/switch.rs`): they are the
//!   keys of the earlier two-process layout, which an earlier release wrote and this one still
//!   decodes (and holds to their rules), so that the record of a node that has not left that
//!   layout is understood. `fs_live` (systemd only) is the instance of `tierstore-fs@.service`
//!   that served the mount; `prepare` refuses a node whose record names one. `fs_next` (while an
//!   update was in flight that handed the fs process over) is the instance `cutover` started;
//!   `prepare` and `rollback` refuse a record of an update in flight that names one. `fs_switch`
//!   (written only when true) says the update in flight, or the last one when it is committed,
//!   was the switch of a node from two processes to one; `prepare` and `rollback` refuse a
//!   record of an update in flight that says it. `cleanup` writes a record at rest with no
//!   `fs_live` and no `fs_next`. A hook that does not know the keys ignores them.
//! - `reload` (optional, written only when set; the config hook's record): the configuration
//!   update in flight, or the last one when it is committed, is applied in place by the instance
//!   that serves, `live`, and starts no other: the staged file differs from the one that served
//!   in nothing but the keys a running process takes, or in nothing at all. `guard` says the
//!   package changes the guard's file; `tree_list_ram_bytes`, when the package changes that param
//!   of the `fs` interface, holds the value of the file that served (`from`), of the staged one
//!   (`to`), the control socket that sets it, and, once `cutover` has set it, the `mount` whose
//!   gauge shows it:
//!   `{"guard":false,"tree_list_ram_bytes":{"from":536870912,"to":1073741824,"control_socket":"/run/tierstore-fs/control.sock","mount":"..."}}`.
//!   The key is set only with an update in flight or committed, and never with `next`, `mode`,
//!   `fs_next` or `fs_switch`. A hook that does not know it ignores it: it reads a record at rest
//!   as it is, and one with a reload in flight as an update that names no instance to start,
//!   which its steps refuse (`state_invalid`) rather than act on.
//!
//! An absent `live` with no update in flight means no instance is known to serve: launchd's one
//! job has no letter, and a systemd host that was never installed has none.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::json;

use super::args::Step;
use super::params::{AFTER_FORCE_KEY, Params, Previous};
use super::ports::Instance;

/// The schema this hook writes and reads.
pub const SCHEMA: u32 = 1;

/// The most bytes of a record that are read. A real record is under a kilobyte.
pub const RECORD_MAX: usize = 64 * 1024;

/// The one kind of record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The tag of the record, as the previous release wrote it.
    Single,
}

/// How the new release of the systemd arm takes over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// The new instance takes the old one's listening sockets; no gap.
    Handover,
    /// The old instance is stopped, then the new one started: a gap.
    Restart,
}

impl Mode {
    /// The word in the record.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Mode::Handover => "handover",
            Mode::Restart => "restart",
        }
    }
}

/// A step of the update that has been done.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Marker {
    /// The new release answered on the public port.
    Swapped,
    /// A `verify` succeeded.
    Verified,
    /// `cleanup` has begun: the commit.
    Stopping,
}

impl Marker {
    /// The word in the record.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Marker::Swapped => "swapped",
            Marker::Verified => "verified",
            Marker::Stopping => "stopping",
        }
    }
}

/// Why a record could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RecordError {
    /// More than [`RECORD_MAX`] bytes.
    #[error("the record is larger than {RECORD_MAX} bytes")]
    TooBig,
    /// Not a record.
    #[error("the record is not readable: {0}")]
    Corrupt(String),
    /// A schema newer than [`SCHEMA`]: read-only to this hook.
    #[error("the record has schema {found}, newer than {SCHEMA}")]
    Newer {
        /// The record's.
        found: u32,
    },
    /// A schema older than [`SCHEMA`]: none was ever written.
    #[error("the record has schema {found}, which this hook never wrote")]
    Older {
        /// The record's.
        found: u32,
    },
}

/// The rule a record broke.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Invalid {
    /// A key is set without the one it follows from.
    #[error("{mark} is set but {needs} is not")]
    Marks {
        /// What is set.
        mark: &'static str,
        /// What it needs.
        needs: &'static str,
    },
    /// Markers with no update in flight and no commit.
    #[error("markers are set with no update in flight")]
    Orphan,
    /// `live` and `next` name the same instance.
    #[error("live and next are the same instance")]
    Same,
    /// `fs_live` and `fs_next` name the same instance.
    #[error("fs_live and fs_next are the same instance")]
    FsSame,
    /// `fs_switch` and `fs_next` are both set: the switch hands no fs process over.
    #[error("fs_switch and fs_next are both set")]
    FsSwitchNext,
    /// `reload` is set with a key of an update that starts an instance: a reload starts none.
    #[error("reload is set with next, mode, fs_next or fs_switch: a reload starts no instance")]
    ReloadStarts,
}

/// A configuration update that the instance that serves applies in place: see the key `reload`
/// in the module docs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Reload {
    /// Whether the package changes the guard's file, which `cutover` and `rollback` then reload.
    #[serde(default)]
    pub guard: bool,
    /// `tree_list_ram_bytes` of the `fs` interface, when the package changes it.
    #[serde(default)]
    pub tree_list_ram_bytes: Option<ListCap>,
}

/// The change of the cap of the tree lists a mount keeps mapped (`fs.tree_list_ram_bytes`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ListCap {
    /// The value of the file that served: what `rollback` sets again.
    pub from: u64,
    /// The value of the staged file: what `cutover` sets.
    pub to: u64,
    /// The control socket of the `fs` interface, as both files name it.
    pub control_socket: PathBuf,
    /// The id of the mount the control socket named when `cutover` set the cap: the `mount`
    /// label of the gauge `verify` reads back.
    #[serde(default)]
    pub mount: Option<String>,
}

/// What [`Record::stale`] finds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Stale {
    /// The record is at rest, committed, or of the update the params name: the step goes by
    /// its own rules.
    Not,
    /// The record is of another update, in flight and not committed, that returns the host to
    /// the release the params name as the one it runs (`updater.previous_release`, the release
    /// `current` names): hostkeeper gave that update up and moved `current` back, and its
    /// rollback never ran. A `prepare` or a `rollback` rolls it back first with the params it
    /// was written under.
    Own(Box<Written>),
    /// The record is of another update, in flight and not committed, that these params do not
    /// roll back, and why: a first install, or one that returns the host to another release than
    /// the one `current` names, as an update still in its cutover does (hostkeeper moved
    /// `current` to its staged release). It is kept, and the step refuses as before.
    Kept(String),
}

/// The params an update on record was written under, as [`Stale::Own`] finds them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Written {
    /// The params of the step, with the update's own staged release and version: its previous
    /// release is the params', which is the update's own (`from`).
    pub(super) params: Params,
    /// That previous release and its version: what the rollback brings back.
    pub(super) previous: Previous,
}

/// Only the schema of a record, read before the rest is trusted.
#[derive(Deserialize)]
struct Header {
    schema: u32,
}

/// The hook record.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Record {
    /// The format; see [`SCHEMA`].
    pub schema: u32,
    /// Always [`Kind::Single`].
    pub kind: Kind,
    /// Whether an update is in flight.
    pub updating: bool,
    /// What has been done.
    pub markers: BTreeSet<Marker>,
    /// The release the host ran before the update in flight; `None` on a first install.
    #[serde(default)]
    pub from: Option<PathBuf>,
    /// The staged release `prepare` recorded.
    #[serde(default)]
    pub to: Option<PathBuf>,
    /// The version `to` must report.
    #[serde(default)]
    pub version: Option<String>,
    /// systemd: the instance that serves at rest, or that served before the update in flight.
    #[serde(default)]
    pub live: Option<Instance>,
    /// systemd: the instance the update in flight starts.
    #[serde(default)]
    pub next: Option<Instance>,
    /// systemd: how the update in flight takes over.
    #[serde(default)]
    pub mode: Option<Mode>,
    /// systemd, read and never written (see the module docs): the `tierstore-fs` instance that
    /// served the mount at rest, or before the update in flight.
    #[serde(default)]
    pub fs_live: Option<Instance>,
    /// systemd, read and never written: the `tierstore-fs` instance the update in flight started.
    #[serde(default)]
    pub fs_next: Option<Instance>,
    /// Read and never written: the update in flight, or the last committed one, was the switch to
    /// one process: see the key `fs_switch` above.
    #[serde(default)]
    pub fs_switch: bool,
    /// The update in flight, or the last committed one, is applied in place: see the key
    /// `reload` above.
    #[serde(default)]
    pub reload: Option<Reload>,
}

impl Record {
    /// The record of a host with no update in flight, `live` serving (`None` for launchd's one
    /// job, or for a systemd host nothing serves on).
    #[must_use]
    pub fn idle(live: Option<Instance>) -> Record {
        Record {
            schema: SCHEMA,
            kind: Kind::Single,
            updating: false,
            markers: BTreeSet::new(),
            from: None,
            to: None,
            version: None,
            live,
            next: None,
            mode: None,
            fs_live: None,
            fs_next: None,
            fs_switch: false,
            reload: None,
        }
    }

    /// Whether `cleanup` has begun: nothing is reversible.
    #[must_use]
    pub fn committed(&self) -> bool {
        self.markers.contains(&Marker::Stopping)
    }

    /// Whether the record is of the update `params` name: its `to` and `version` are theirs.
    pub(super) fn is_of(&self, params: &Params) -> bool {
        self.to.as_deref() == Some(params.staged_release.as_path())
            && self.version.as_deref() == Some(params.target_version.as_str())
    }

    /// Whether the record, as a step of the update `params` name finds or leaves it, is that
    /// update's commit. A record at rest is the last update's: a `prepare` starts another one,
    /// which nothing has committed yet, and a `rollback` of an update that was never recorded
    /// (its `prepare` failed) finds nothing of it committed.
    pub(super) fn commits(&self, step: Step, params: &Params) -> bool {
        self.committed()
            && (self.updating
                || match step {
                    Step::Prepare => false,
                    Step::Rollback => self.is_of(params),
                    _ => true,
                })
    }

    /// The success of a `rollback` whose update was never recorded: a `prepare` that failed
    /// records nothing, and the record is at rest on the last update, which the params do not
    /// name. `None` when the record is of an update in flight, of the one `params` name, or of
    /// none (a record at rest with no update on it says so itself).
    pub(super) fn nothing_to_roll_back(&self, params: &Params) -> Option<String> {
        self.nothing_to_roll_back_over(params, false)
    }

    /// [`Record::nothing_to_roll_back`], and, when `finished_by_prepare`, also over a record that
    /// is committed and still in flight on the last update, which a `prepare` of the systemd arm
    /// finishes before it records its own.
    pub(super) fn nothing_to_roll_back_over(
        &self,
        params: &Params,
        finished_by_prepare: bool,
    ) -> Option<String> {
        let at_rest = !self.updating || (finished_by_prepare && self.committed());
        let last = self
            .to
            .as_ref()
            .filter(|_| at_rest && !self.is_of(params))?;
        let how = if self.updating {
            "committed, and still in flight,"
        } else {
            "at rest"
        };
        Some(format!(
            "nothing to roll back: the update to {} {} was never recorded (its prepare failed \
             or never ran); the record is {how} on the last update ({} {})",
            params.staged_release.display(),
            params.target_version,
            last.display(),
            self.version.as_deref().unwrap_or("of no version"),
        ))
    }

    /// What a step of the update `params` name makes of a record of another update, in flight and
    /// not committed, that no updater will finish: an updater that started it and is gone (its
    /// host lost its network or its power) left it, and its rollback never ran. See
    /// [`Stale`].
    pub(super) fn stale(&self, params: &Params) -> Stale {
        if !self.updating || self.committed() || self.is_of(params) {
            return Stale::Not;
        }
        // `check` holds an update in flight to naming both.
        let to = self.to.clone().unwrap_or_default();
        let version = self.version.clone().unwrap_or_default();
        let Some(from) = &self.from else {
            return Stale::Kept(format!(
                "the first install of {version} is rolled back only with the params it was \
                 written under: it stops the instance it started, which no other order may do"
            ));
        };
        match &params.previous {
            Some(previous) if &previous.release == from => Stale::Own(Box::new(Written {
                params: Params {
                    staged_release: to,
                    target_version: version,
                    ..params.clone()
                },
                previous: previous.clone(),
            })),
            other => Stale::Kept(format!(
                "the update to {version} returns the host to {}, and the params name {} as the \
                 release the host runs: it is rolled back only by params that name the release \
                 it started from",
                from.display(),
                other.as_ref().map_or_else(
                    || "no release".to_owned(),
                    |previous| previous.release.display().to_string()
                ),
            )),
        }
    }

    /// The previous release `params` name when this record is of an update that a force left:
    /// the update is in flight past its cutover (markers set) and not committed, it is not the
    /// update `params` name, and `current`, which the params' previous release names, is a third
    /// release, neither the update's staged release (`to`) nor the one it started from (`from`).
    /// During a real update `current` names `from` (before its cutover, and after its rollback) or
    /// `to` (from its cutover on), so a third release can only be one a force put there, with no
    /// step of the hook. `None` for any other record, and for one that an older release's way back
    /// goes through (`fs_next`, `fs_switch`) or that applies a reload in place: those keep the
    /// refusals of [`Record::stale`].
    pub(super) fn left_by_a_force<'p>(&self, params: &'p Params) -> Option<&'p Previous> {
        if !self.updating
            || self.committed()
            || self.markers.is_empty()
            || self.is_of(params)
            || self.fs_next.is_some()
            || self.fs_switch
            || self.reload.is_some()
        {
            return None;
        }
        let previous = params.previous.as_ref()?;
        let current = Some(previous.release.as_path());
        (current != self.to.as_deref() && current != self.from.as_deref()).then_some(previous)
    }

    /// The record of a host with no update in flight, as a step that found a force's record
    /// leaves it: `serving` is the instance that serves (`None` on launchd, whose one job has no
    /// letter), and the keys of the earlier two-process layout stay as they are, so that
    /// `prepare` still refuses a node that has not left it.
    pub(super) fn adopting(&self, serving: Option<Instance>) -> Record {
        Record {
            fs_live: self.fs_live,
            ..Record::idle(serving)
        }
    }

    /// The update on record that a force ended, as a step of the update `params` name finds it,
    /// with what the step says of it: `None` unless the params say `updater.after_force`.
    ///
    /// A force runs no step of an update: it moves `current` and starts the release it names, so
    /// an update in flight and not committed that it found is over, and no updater runs its
    /// rollback, which would stop the instance the force chose. Such a record is set at rest
    /// rather than refused or rolled back, by `prepare` and `rollback` when it is of another
    /// update than the params', and by the boot step, whose params name the release `current`
    /// names and never an update, whatever it is of. Kept as before: a record at rest or
    /// committed (a committed one is finished, never set aside), a record of the update a
    /// `prepare` or `rollback` names (its own prepare wrote it since the force), every other step
    /// (`cutover`, `verify` and `cleanup` follow a `prepare` of their own that ran to its exit, so
    /// they never carry the key), a first install, whose instance only its own rollback stops,
    /// and an update that moved the fs process (`fs_next`) or switched the node to one process
    /// (`fs_switch`), whose way back goes through the fs process or job and is that update's
    /// own.
    pub(super) fn ended_by_force(&self, step: Step, params: &Params) -> Option<String> {
        let asked = match step {
            Step::Prepare | Step::Rollback => !self.is_of(params),
            Step::Restore => true,
            _ => false,
        };
        if !params.after_force
            || !asked
            || !self.updating
            || self.committed()
            || self.fs_next.is_some()
            || self.fs_switch
        {
            return None;
        }
        let from = self.from.as_ref()?;
        // `check` holds an update in flight to naming both.
        let to = self.to.clone().unwrap_or_default();
        let version = self.version.as_deref().unwrap_or_default();
        Some(format!(
            "a force ended the update to {} {version} from {} ({AFTER_FORCE_KEY}): its record is \
             set at rest and its rollback is not run",
            to.display(),
            from.display(),
        ))
    }

    /// Whether `marker` is set.
    #[must_use]
    pub fn has(&self, marker: Marker) -> bool {
        self.markers.contains(&marker)
    }

    /// The same record with `marker` set.
    #[must_use]
    pub fn with(&self, marker: Marker) -> Record {
        let mut next = self.clone();
        next.markers.insert(marker);
        next
    }

    /// The bytes to store: pretty JSON and a newline. An absent optional key is left out, so a
    /// record of the launchd arm is byte for byte the previous release's single-instance record.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let markers: Vec<&str> = self.markers.iter().map(|m| m.as_str()).collect();
        let mut value = json!({
            "schema": self.schema,
            "kind": "single",
            "updating": self.updating,
            "markers": markers,
        });
        for (key, path) in [("from", &self.from), ("to", &self.to)] {
            if let Some(path) = path {
                value[key] = json!(path.to_string_lossy());
            }
        }
        if let Some(version) = &self.version {
            value["version"] = json!(version);
        }
        for (key, instance) in [
            ("live", self.live),
            ("next", self.next),
            ("fs_live", self.fs_live),
            ("fs_next", self.fs_next),
        ] {
            if let Some(instance) = instance {
                value[key] = json!(instance.letter());
            }
        }
        if let Some(mode) = self.mode {
            value["mode"] = json!(mode.as_str());
        }
        if self.fs_switch {
            value["fs_switch"] = json!(true);
        }
        if let Some(reload) = &self.reload {
            value["reload"] = json!({"guard": reload.guard});
            if let Some(cap) = &reload.tree_list_ram_bytes {
                let mut list = json!({
                    "from": cap.from,
                    "to": cap.to,
                    "control_socket": cap.control_socket.to_string_lossy(),
                });
                if let Some(mount) = &cap.mount {
                    list["mount"] = json!(mount);
                }
                value["reload"]["tree_list_ram_bytes"] = list;
            }
        }
        let mut text = format!("{value:#}");
        text.push('\n');
        text.into_bytes()
    }

    /// Reads stored bytes: the size and the schema first, the rest only then.
    ///
    /// # Errors
    /// [`RecordError`]: too big, not a record, or of another schema.
    pub fn decode(bytes: &[u8]) -> Result<Record, RecordError> {
        if bytes.len() > RECORD_MAX {
            return Err(RecordError::TooBig);
        }
        let header: Header =
            serde_json::from_slice(bytes).map_err(|e| RecordError::Corrupt(e.to_string()))?;
        if header.schema > SCHEMA {
            return Err(RecordError::Newer {
                found: header.schema,
            });
        }
        if header.schema < SCHEMA {
            return Err(RecordError::Older {
                found: header.schema,
            });
        }
        serde_json::from_slice(bytes).map_err(|e| RecordError::Corrupt(e.to_string()))
    }

    /// Holds the record to the order of its markers and to what it must name: an update in
    /// flight names `to` and `version`; a committed one too; a record at rest names neither,
    /// nor `from`, `next`, `mode` or `fs_next`; `fs_switch` and `reload` are held to an update in
    /// flight or a commit, `fs_switch` never goes with `fs_next`, and `reload` never with a key
    /// of an update that starts an instance.
    ///
    /// # Errors
    /// The first [`Invalid`] rule the record breaks.
    pub fn check(&self) -> Result<(), Invalid> {
        let marks = |mark, needs| Err(Invalid::Marks { mark, needs });
        if self.has(Marker::Verified) && !self.has(Marker::Swapped) {
            return marks("verified", "swapped");
        }
        if self.has(Marker::Stopping) && !self.has(Marker::Verified) {
            return marks("stopping", "verified");
        }
        if !self.updating && !self.markers.is_empty() && !self.committed() {
            return Err(Invalid::Orphan);
        }
        let named = self.to.is_some() && self.version.is_some();
        if self.updating && !named {
            return marks("updating", "to and version");
        }
        if self.committed() && !named {
            return marks("stopping", "to and version");
        }
        if !self.updating && self.from.is_some() {
            return marks("from", "updating");
        }
        if !self.updating && self.next.is_some() {
            return marks("next", "updating");
        }
        if !self.updating && self.mode.is_some() {
            return marks("mode", "updating");
        }
        if !self.updating && self.fs_next.is_some() {
            return marks("fs_next", "updating");
        }
        if self.fs_switch && !self.updating && !self.committed() {
            return marks("fs_switch", "updating or stopping");
        }
        if self.fs_switch && self.fs_next.is_some() {
            return Err(Invalid::FsSwitchNext);
        }
        if self.reload.is_some() && !self.updating && !self.committed() {
            return marks("reload", "updating or stopping");
        }
        if self.reload.is_some()
            && (self.next.is_some()
                || self.mode.is_some()
                || self.fs_next.is_some()
                || self.fs_switch)
        {
            return Err(Invalid::ReloadStarts);
        }
        if self.fs_next.is_some() && self.fs_live.is_none() {
            return marks("fs_next", "fs_live");
        }
        if !self.updating && !self.committed() && (self.to.is_some() || self.version.is_some()) {
            return marks("to or version", "updating or stopping");
        }
        if self.live.is_some() && self.live == self.next {
            return Err(Invalid::Same);
        }
        if self.fs_live.is_some() && self.fs_live == self.fs_next {
            return Err(Invalid::FsSame);
        }
        Ok(())
    }
}
