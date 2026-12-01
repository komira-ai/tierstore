//! The unit of the template in the fake machine, read from the file the package ships: the
//! program of its `ExecStart=`, its conditions and the commands of its `ExecStartPre=`, and what
//! a start of an instance does with them.
//!
//! A start of a unit that is not active runs the `ExecStartPre=` commands in order, and the
//! `ExecStart=` program only when each of them succeeded; one that fails leaves the unit
//! `failed`, as systemd does, and the other instance is not touched. The two commands the fake
//! knows are the root install (`<package>/current/bin/tierstore update-hook install-binary`:
//! the binary of the release the link `current` names goes to [`SERVICE_BINARY`]) and the check
//! of the node's file by the copy at [`SERVICE_BINARY`] (`--check-config`: a release that refuses
//! the file, [`SystemdFake::set_refusal`], fails it; a node with no file is not modelled). A
//! command the fake does not know is a panic: the unit file changed, and so must this model.
//! The template has no `ConditionPathExists=`: a unit starts whether or not a marker is there.
//!
//! When the other instance serves, a hand-over (the configuration names `server.handoff_socket`
//! and both releases have the capabilities, and for a `[local_cache]` table the cache one too)
//! makes the new instance serve and the old one drain, which is running without serving for a
//! chosen number of `state` looks and then inactive (exit 0, not restarted); with no hand-over
//! the new instance cannot bind and fails. Two instances started one after the other (a boot)
//! end with the later one serving.

use std::path::Path;

use crate::server::update_hook::{
    CACHE_HANDOFF_CAPABILITY, HANDOFF_CAPABILITY, Instance, LOCAL_CACHE_TABLE, SERVICE_BINARY,
    UnitState,
};

use super::{Unit, World};

/// The unit file the package ships.
const TEMPLATE: &str =
    include_str!("../../../../../../packaging/hostkeeper/units/tierstore@.service");

/// The values of the `key=` lines of the unit file, a line that continues on the next (`\` at
/// its end) joined with it, in order. Comments are left out.
fn directives(key: &str) -> Vec<String> {
    let mut joined = Vec::new();
    let mut open: Option<String> = None;
    for line in TEMPLATE.lines() {
        let line = line.trim();
        let text = match open.take() {
            Some(mut head) => {
                head.push(' ');
                head.push_str(line);
                head
            }
            None if line.starts_with('#') => continue,
            None => line.to_owned(),
        };
        if let Some(head) = text.strip_suffix('\\') {
            open = Some(head.trim_end().to_owned());
            continue;
        }
        joined.push(text);
    }
    joined
        .into_iter()
        .filter_map(|line| {
            line.strip_prefix(key)
                .and_then(|v| v.strip_prefix('='))
                .map(str::to_owned)
        })
        .collect()
}

/// The program of the unit file's `ExecStart=`.
pub fn unit_program() -> String {
    directives("ExecStart")
        .first()
        .and_then(|command| command.split_whitespace().next())
        .expect("the unit file has an ExecStart")
        .to_owned()
}

/// The unit file's `ExecStartPre=` commands, in order, as the file spells them.
pub fn unit_pre() -> Vec<String> {
    directives("ExecStartPre")
}

/// The unit file's start conditions and assertions, which the template of this release has none
/// of.
pub fn unit_conditions() -> Vec<String> {
    [
        "ConditionPathExists",
        "ConditionPathExistsGlob",
        "AssertPathExists",
    ]
    .into_iter()
    .flat_map(directives)
    .collect()
}

impl World {
    /// Runs the `ExecStartPre=` commands of the unit; the reason of the first that fails.
    fn run_start_pre(&mut self) -> Result<(), String> {
        for command in unit_pre() {
            let (root, command) = match command.strip_prefix('+') {
                Some(rest) => (true, rest.to_owned()),
                None => (false, command),
            };
            let words: Vec<&str> = command.split_whitespace().collect();
            let program = words.first().copied().unwrap_or_default();
            if program.ends_with("/current/bin/tierstore")
                && words[1..].starts_with(&["update-hook", "install-binary"])
            {
                // The packages are closed to every user but root: only a command that runs as
                // root (`+`) reaches the binary inside one.
                if !root {
                    return Err(format!("{program} is not reachable as the service user"));
                }
                let current = self.current.clone().ok_or("current names no release")?;
                self.log
                    .push(format!("unit.pre install-binary {}", current.display()));
                self.installed = Some(current);
            } else if program == SERVICE_BINARY && words.contains(&"--check-config") {
                let release = self.installed.clone().ok_or("no binary is installed")?;
                if let Some(line) = self.refusals.get(&release) {
                    return Err(format!("{} refuses the file: {line}", release.display()));
                }
            } else {
                panic!("the fake does not model the ExecStartPre {command:?}");
            }
        }
        Ok(())
    }

    /// Whether the hand-over works between the releases of the two instances.
    fn can_hand_over(&self, old: Option<&Path>, new: &Path) -> bool {
        // A configuration with a `[local_cache]` table is a cache shape, which hands over only
        // between releases that list the cache word too.
        let with_cache = self
            .config
            .as_deref()
            .and_then(|text| text.parse::<toml::Table>().ok())
            .is_some_and(|table| table.contains_key(LOCAL_CACHE_TABLE));
        let capable = |release: &Path| {
            self.capabilities.get(release).is_some_and(|list| {
                let has = |need: &str| list.iter().any(|word| word == need);
                has(HANDOFF_CAPABILITY) && (!with_cache || has(CACHE_HANDOFF_CAPABILITY))
            })
        };
        // A node with no configuration cannot start a successor that takes the sockets. The
        // socket key may be left out: the process defaults it (`prepare` judged the releases).
        // Both releases, checked together: an instance serving is always one that was started
        // from a release.
        self.config.is_some() && [old, Some(new)].into_iter().all(|r| r.is_some_and(capable))
    }

    /// `old` gives its sockets away and drains.
    fn hand_over(&mut self, old: Instance) {
        let drain = self.drain_looks;
        let old_release = self.units[&old].release.clone();
        self.units.insert(
            old,
            Unit {
                state: UnitState::Deactivating,
                release: old_release,
                serving: false,
                left: drain,
            },
        );
    }

    /// One look at `/readyz` during a hand-over under way: the old instance answers the looks
    /// left, and the first look after them finds the new instance holding the sockets.
    pub(super) fn tick_takeover(&mut self) {
        let Some((new, old, left)) = self.taking else {
            return;
        };
        if left > 0 {
            self.taking = Some((new, old, left - 1));
            return;
        }
        self.taking = None;
        self.units.get_mut(&new).expect("both instances").serving = true;
        self.hand_over(old);
    }

    /// The unit of `instance` fails to start, for `why`.
    fn fail_start(&mut self, instance: Instance, why: &str) {
        self.log.push(format!("failed {instance}: {why}"));
        self.units.insert(
            instance,
            Unit {
                state: UnitState::Failed,
                ..Unit::off()
            },
        );
    }

    /// systemd starting `instance`: no condition holds it back; the commands of `ExecStartPre=`
    /// run, then the program of `ExecStart=` as the service account, which reaches only the copy
    /// at [`SERVICE_BINARY`].
    pub(super) fn start_unit(&mut self, instance: Instance) {
        if self.units[&instance].state == UnitState::Active {
            return;
        }
        if let Err(why) = self.run_start_pre() {
            self.fail_start(instance, &why);
            return;
        }
        let reached = (unit_program() == SERVICE_BINARY)
            .then(|| self.installed.clone())
            .flatten();
        let Some(release) = reached else {
            self.fail_start(instance, &format!("{} not run", unit_program()));
            return;
        };
        let serving = Instance::ALL.into_iter().find(|other| {
            *other != instance
                && self.units[other].serving
                && self.units[other].state == UnitState::Active
        });
        let started = Unit {
            state: UnitState::Active,
            release: Some(release.clone()),
            serving: true,
            left: 0,
        };
        let Some(old) = serving else {
            self.units.insert(instance, started);
            return;
        };
        let old_release = self.units[&old].release.clone();
        if self.can_hand_over(old_release.as_deref(), &release) {
            if self.takeover_looks > 0 {
                // Still opening its cache: running, not serving; the old instance answers.
                self.units.insert(
                    instance,
                    Unit {
                        serving: false,
                        ..started
                    },
                );
                self.taking = Some((instance, old, self.takeover_looks));
            } else {
                self.units.insert(instance, started);
                self.hand_over(old);
            }
        } else {
            self.fail_start(instance, "cannot bind: the other instance serves");
        }
    }
}
