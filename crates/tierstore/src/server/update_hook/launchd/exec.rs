//! The hand-over of the launchd arm: the way of an update, and what it needs of the releases.
//!
//! There is one job, so an update cannot start a second instance beside the first. When both
//! releases list [`HANDOFF_EXEC_CAPABILITY`], the process of the job executes the next image of
//! its program on `SIGUSR2` (`launchctl kill`), keeping its pid, its sockets and its mount. Any
//! other update is a restart, which boots the job out and unmounts. A node whose file has an `fs`
//! interface holds a mount, and a restart would drop it under running jobs: `prepare` refuses
//! such an update unless the params say `mode = "restart"`.
//!
//! For a release the way is decided from the params and the releases' capabilities alone, in
//! `prepare` and `cutover` alike; the record holds no mode. For a config package
//! (`Package::Config`) `prepare` decides it the same way, with the binary that serves as both
//! releases, and records a hand-over (`mode = "handover"`), which `cutover` reads. `rollback`
//! decides no way: it boots the job out and in whatever the update was, since the process a failed
//! hand-over leaves may hang where no `SIGUSR2` reaches it. `cutover` hands over only to a process
//! that answers `/readyz` when it looks, and restarts one that does not.

use std::path::Path;

use super::super::HANDOFF_EXEC_CAPABILITY;
use super::super::params::Params;
use super::super::record::{Mode, Record};
use super::super::report::{Class, Done, Reason};
use super::super::shape::fs_interface;
use super::{Ctx, Package};

/// The way of an update.
#[derive(Debug, PartialEq, Eq)]
enum Way {
    /// The job's process executes the next image of its program.
    HandOver,
    /// The job is booted out and in. The releases that lack the word, as the detail of a
    /// refusal names them; none when the params decided.
    Restart(Vec<String>),
}

impl Ctx<'_, '_> {
    /// Whether the update the params describe, whose record is `record`, is a hand-over. A first
    /// install, an update whose params name the fs job (a Mac of the old layout, whose fs job runs
    /// the same binary) or say `mode = "restart"`, and an update between releases of which one
    /// lacks the word, are restarts; the releases are asked only when the params do not decide.
    /// A config package's update is the hand-over its `prepare` recorded.
    pub(super) fn hands_over(&self, params: &Params, record: &Record) -> Result<bool, Done> {
        if let Package::Config { .. } = self.package {
            return Ok(record.mode == Some(Mode::Handover));
        }
        Ok(self.way(params)? == Way::HandOver)
    }

    fn way(&self, params: &Params) -> Result<Way, Done> {
        let Some(previous) = &params.previous else {
            return Ok(Way::Restart(Vec::new()));
        };
        if self.fs.is_some() || params.declared_restart {
            return Ok(Way::Restart(Vec::new()));
        }
        // A config package's releases are both the binary that serves, which is asked once.
        let asked = match self.package {
            Package::Release => vec![
                (
                    format!("the staged release {}", params.staged_release.display()),
                    &params.staged_release,
                ),
                (
                    format!("the previous release {}", previous.release.display()),
                    &previous.release,
                ),
            ],
            Package::Config { .. } => {
                vec![("the binary that serves".to_owned(), &params.staged_release)]
            }
        };
        let mut lacking = Vec::new();
        for (which, release) in asked {
            let words = self.ports.host.capabilities(release)?;
            if !words.iter().any(|word| word == HANDOFF_EXEC_CAPABILITY) {
                lacking.push(which);
            }
        }
        Ok(if lacking.is_empty() {
            Way::HandOver
        } else {
            Way::Restart(lacking)
        })
    }

    /// Decides the way in `prepare`, over the text of the node's file: a restart of a node that
    /// holds a mount is refused, and the staged release checks the file before a hand-over.
    /// Returns whether the update is a hand-over.
    pub(super) fn plan(&self, params: &Params, config: &Path, text: &str) -> Result<bool, Done> {
        let lacking = match self.way(params)? {
            Way::HandOver => {
                self.check_staged(params, config)?;
                return Ok(true);
            }
            Way::Restart(lacking) => lacking,
        };
        // A restart that the params ask for, or that the old layout makes (the file service is a
        // job of its own there, and its stop is the unmount), is as it was.
        let decided = lacking.is_empty();
        if !decided && fs_interface(text).is_some() {
            return Err(Done::fail(
                Reason::ModeUnsupported,
                format!(
                    "the node holds a mount (its file has an fs interface) and this update would \
                     be a restart: {} lacks {HANDOFF_EXEC_CAPABILITY}. A restart would drop the \
                     mount under running jobs; mode = \"restart\" in the params overrides this \
                     for a node whose jobs are drained",
                    lacking.join(" and ")
                ),
            ));
        }
        Ok(false)
    }

    /// Has the staged release check `config`: a hand-over must not meet a file the new image
    /// refuses, which would make it exit and be started again by launchd.
    fn check_staged(&self, params: &Params, config: &Path) -> Result<(), Done> {
        match self
            .ports
            .host
            .check_config(&params.staged_release, config)?
        {
            None => Ok(()),
            Some(line) => {
                let mut done = Done::fail(
                    Reason::ConfigRefused,
                    format!(
                        "the staged release {} refuses {}: {line}",
                        params.staged_release.display(),
                        config.display()
                    ),
                );
                // A config package's file is the package's own: the release is at fault.
                if !self.releases() {
                    done.report.class = Class::Release;
                }
                Err(done)
            }
        }
    }
}
