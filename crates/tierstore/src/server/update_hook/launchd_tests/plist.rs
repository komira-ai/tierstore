//! The plist the package ships, as the fake job runs it, and hostkeeper's link `current`.
//!
//! The plist's `ProgramArguments` begin with the root install step (`<package>/current/bin/tierstore
//! update-hook install-binary --release <package>/current --run-as _tierstore --`), which puts the
//! binary of the release `current` names at [`SERVICE_BINARY`] and then executes the program that
//! follows the separator as `_tierstore`; that program is the copy at [`SERVICE_BINARY`], the one
//! file the account reaches. A start of the job that launchd makes (a bootstrap, a crash, a boot)
//! runs the install step first, so the job runs the release `current` names; the hand-over to the
//! next image executes the copy that is there and runs no install step. A plist with no install
//! step runs its first argument as it is.
//!
//! [`Fake::run_with`] moves `current` as hostkeeper does around each step; [`Fake::set_current`]
//! moves it with no step of the hook, as a force does.

use std::path::PathBuf;

use crate::server::update_hook::{Params, SERVICE_BINARY, Step};

use super::{Fake, World};

/// The plist the package ships.
const PLIST: &str = include_str!("../../../../../../packaging/hostkeeper/units/tierstore.plist");

/// The strings of the plist's `ProgramArguments`, in order.
pub fn plist_arguments() -> Vec<&'static str> {
    let rest = PLIST
        .split("<key>ProgramArguments</key>")
        .nth(1)
        .expect("the plist has program arguments");
    let array = rest.split("</array>").next().expect("an array");
    array
        .split("<string>")
        .skip(1)
        .filter_map(|piece| piece.split("</string>").next())
        .collect()
}

/// Whether the program arguments begin with the root install step.
fn install_step() -> bool {
    plist_arguments().get(1..3) == Some(&["update-hook", "install-binary"][..])
}

/// The program of the plist that serves: what follows the separator of the install step, or the
/// first argument of a plist with none.
pub fn plist_program() -> &'static str {
    let arguments = plist_arguments();
    if !install_step() {
        return arguments[0];
    }
    let separator = arguments
        .iter()
        .position(|argument| *argument == "--")
        .expect("the install step has a separator");
    arguments[separator + 1]
}

impl World {
    /// launchd starts the job's process: the install step first, when the plist has one, then the
    /// program as `_tierstore`, which reaches only the copy at [`SERVICE_BINARY`]. The release
    /// that runs; `None` when the install has no release to copy or the program is not the copy,
    /// or the copy is not there.
    pub(super) fn start_job_process(&mut self) -> Option<PathBuf> {
        if install_step() {
            self.installed = Some(self.current.clone()?);
        }
        (plist_program() == SERVICE_BINARY)
            .then(|| self.installed.clone())
            .flatten()
    }
}

impl Fake {
    /// Moves the link `current` as hostkeeper does around `step`: `prepare` finds it on the
    /// previous release (a first install has none yet), `cutover`, `verify` and `cleanup` on the
    /// staged one, `rollback` on the previous one (none for a first install), and the boot step on
    /// the release the params name as the one in use.
    pub(super) fn move_current(&self, step: Step, params: &Params) {
        let previous = params.previous.as_ref().map(|p| p.release.clone());
        let mut w = self.w.borrow_mut();
        match step {
            Step::Prepare => w.current = previous.or_else(|| w.current.take()),
            Step::Cutover | Step::Verify | Step::Cleanup | Step::Restore => {
                w.current = Some(params.staged_release.clone());
            }
            Step::Rollback => w.current = previous,
            Step::Uninstall => w.current = None,
        }
    }

    /// The link `current` names `release` (`None`: no release), with no step of the hook: what
    /// hostkeeper's force does.
    pub fn set_current(&self, release: Option<&str>) {
        self.w.borrow_mut().current = release.map(PathBuf::from);
    }
}
