//! The units of the two instances of a template (`tierstore@` or `tierstore-fs@`), through
//! `systemctl`.
//!
//! A unit whose `ConditionPathExists=` fails (the template of an earlier release, or the second
//! unit's) is skipped by `systemctl start`: systemd.unit(5)
//! says a failing condition leaves the unit out of the `failed` state and the start "(mostly
//! silently) skipped". The manual does not state `systemctl`'s exit status for that case; it is
//! 0 on the systemd versions this was written against, and an exit that is not 0 is reported as
//! a failure here like any other.

use std::time::Duration;

use std::path::PathBuf;

use super::super::ports::{Family, Guard, Instance, PortError, PortKind, UnitState, Units};
use super::runner::{Call, RunError, Runner, checked, failed_run, run};

/// Where the Debian and Ubuntu package puts `systemctl`.
pub const DEFAULT_PROGRAM: &str = super::SYSTEMCTL_PROGRAM;
const KIND: PortKind = PortKind::Units;

/// `systemctl`, called through a [`Runner`], for the instances of one template.
pub struct SystemdUnits<'a> {
    runner: &'a dyn Runner,
    family: Family,
    start_timeout: Duration,
    stop_timeout: Duration,
    show_timeout: Duration,
    program: String,
}

impl<'a> SystemdUnits<'a> {
    /// Calls `systemctl` through `runner`, for the instances of `tierstore@.service`
    /// ([`SystemdUnits::of`] changes the template). A stop (which waits for the drain) past
    /// `stop_timeout` and a look at the state past `show_timeout` are killed and fail; a start
    /// past `start_timeout` is killed, and fails unless the unit is still starting or runs (see
    /// [`Units::start`] of it).
    #[must_use]
    pub fn new(
        runner: &'a dyn Runner,
        start_timeout: Duration,
        stop_timeout: Duration,
        show_timeout: Duration,
    ) -> SystemdUnits<'a> {
        SystemdUnits {
            runner,
            family: Family::Store,
            start_timeout,
            stop_timeout,
            show_timeout,
            program: DEFAULT_PROGRAM.to_owned(),
        }
    }

    /// The same, for the instances of the template of `family`.
    #[must_use]
    pub fn of(mut self, family: Family) -> SystemdUnits<'a> {
        self.family = family;
        self
    }

    /// The same, calling `program` (an absolute path) instead of the default.
    #[must_use]
    pub fn with_program(mut self, program: &str) -> SystemdUnits<'a> {
        program.clone_into(&mut self.program);
        self
    }
}

impl SystemdUnits<'_> {
    /// The main process of the instance's unit: `systemctl show --property=MainPID --value`,
    /// within the time limit of a look at the state. systemd prints `0` for a unit that has none,
    /// which is `None`.
    ///
    /// # Errors
    /// The program failed, or printed something that is not a number.
    pub fn main_pid(&self, instance: Instance) -> Result<Option<u32>, PortError> {
        let unit = self.family.unit(instance);
        let call = Call::new(
            &self.program,
            &["show", "--property=MainPID", "--value", "--", unit.as_str()],
            self.show_timeout,
        );
        let output = checked(run(self.runner, &call, KIND)?, &call, KIND)?;
        let text = String::from_utf8_lossy(&output.stdout);
        match text.trim().parse::<u32>() {
            Ok(0) => Ok(None),
            Ok(pid) => Ok(Some(pid)),
            Err(_) => Err(PortError::failed(
                KIND,
                format!("{}: not a MainPID: {:?}", call.describe(), text.trim()),
            )),
        }
    }
}

/// The sub-states of a service whose start is going on or done: its `ExecStartPre=` or
/// `ExecStart=` runs and the process has not said `READY=1` yet (`start-pre`, `start`,
/// `start-post`), or it has (`running`).
const STARTING: [&str; 4] = ["running", "start", "start-post", "start-pre"];

impl SystemdUnits<'_> {
    /// The unit's `SubState` (`systemctl show --property=SubState --value`), within the time
    /// limit of a look at the state.
    ///
    /// # Errors
    /// The program failed.
    fn sub_state(&self, instance: Instance) -> Result<String, PortError> {
        let unit = self.family.unit(instance);
        let call = Call::new(
            &self.program,
            &[
                "show",
                "--property=SubState",
                "--value",
                "--",
                unit.as_str(),
            ],
            self.show_timeout,
        );
        let output = checked(run(self.runner, &call, KIND)?, &call, KIND)?;
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }
}

/// The state `systemctl show --property=ActiveState --value` printed, or `None` for a word that
/// is none of the states.
fn state_of(text: &str) -> Option<UnitState> {
    match text.trim() {
        "active" | "reloading" => Some(UnitState::Active),
        "activating" => Some(UnitState::Activating),
        "deactivating" => Some(UnitState::Deactivating),
        "inactive" => Some(UnitState::Inactive),
        "failed" => Some(UnitState::Failed),
        _ => None,
    }
}

impl Units for SystemdUnits<'_> {
    /// `systemctl start`, which returns once the unit's start is done: for the `Type=notify`
    /// instances of `tierstore@.service`, once the process said `READY=1`, after its cache is open
    /// and its mount and fronts serve, which may take longer than `start_timeout`. A start whose
    /// `systemctl` is still waiting then, with the unit still starting (its `SubState` one of
    /// `STARTING`), goes on in systemd (the killed client does not cancel the job) and is a
    /// start begun, as it was when the unit was `Type=simple`: the steps that wait for the instance
    /// to serve look at it within their own bound. A unit `running` by then has said it. Any other
    /// state past the time is a failure: one waiting to be started again after a failed start
    /// (`auto-restart`, which is `activating` too) among them.
    fn start(&self, instance: Instance) -> Result<(), PortError> {
        let unit = self.family.unit(instance);
        let call = Call::new(
            &self.program,
            &["start", "--", unit.as_str()],
            self.start_timeout,
        );
        let ran = self.runner.run(&call);
        if matches!(ran, Err(RunError::Timeout(_)))
            && STARTING.contains(&self.sub_state(instance)?.as_str())
        {
            return Ok(());
        }
        let output = ran.map_err(|error| failed_run(&call, &error, KIND))?;
        checked(output, &call, KIND).map(|_| ())
    }

    fn stop(&self, instance: Instance) -> Result<(), PortError> {
        let unit = self.family.unit(instance);
        let call = Call::new(
            &self.program,
            &["stop", "--", unit.as_str()],
            self.stop_timeout,
        );
        checked(run(self.runner, &call, KIND)?, &call, KIND).map(|_| ())
    }

    fn state(&self, instance: Instance) -> Result<UnitState, PortError> {
        let unit = self.family.unit(instance);
        let call = Call::new(
            &self.program,
            &[
                "show",
                "--property=ActiveState",
                "--value",
                "--",
                unit.as_str(),
            ],
            self.show_timeout,
        );
        let output = checked(run(self.runner, &call, KIND)?, &call, KIND)?;
        let text = String::from_utf8_lossy(&output.stdout);
        state_of(&text).ok_or_else(|| {
            PortError::failed(
                KIND,
                format!("{}: unknown ActiveState {:?}", call.describe(), text.trim()),
            )
        })
    }
}

/// The guard unit of a Linux node, reloaded through `systemctl` when its file is there.
pub struct GuardUnit<'a> {
    units: &'a SystemdUnits<'a>,
    unit: &'static str,
    file: PathBuf,
}

impl<'a> GuardUnit<'a> {
    /// The unit `unit`, whose file is `file` (the path on this machine), through the `systemctl`
    /// of `units`, bounded by its start timeout.
    #[must_use]
    pub fn new(units: &'a SystemdUnits<'a>, unit: &'static str, file: PathBuf) -> GuardUnit<'a> {
        GuardUnit { units, unit, file }
    }
}

impl Guard for GuardUnit<'_> {
    fn reload(&self) -> Result<(), PortError> {
        if let Err(error) = std::fs::symlink_metadata(&self.file)
            && error.kind() == std::io::ErrorKind::NotFound
        {
            return Ok(());
        }
        let call = Call::new(
            &self.units.program,
            &["reload-or-restart", "--", self.unit],
            self.units.start_timeout,
        );
        checked(run(self.units.runner, &call, KIND)?, &call, KIND).map(|_| ())
    }
}
