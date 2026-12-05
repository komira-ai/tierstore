//! The stand-in for hostkeeper: the steps of an update run as hostkeeper's daemon runs them on a
//! Mac, and the table of what follows each (`next.rs` of hostkeeper's `hostkeeper-hook`).
//!
//! Each step is one transient job of the system domain (`crates/hostkeeper-launchd` of
//! hostkeeper): a plist with the label `tierstore-mac-check.step.<step>.<n>`, the hook's command
//! with the step's name, the staged release (for `prepare`, whose artifact it is) and `--params
//! <file>`, run at load, with its standard output and error in files of the step's directory below
//! [`STEP_DIR`]. The command's program is the candidate's own copy of it in the candidate's staged
//! tree, `<release dir>/tree/<path>`, as hostkeeper's daemon maps it (`hook_command` of its
//! `target.rs`), for every step, the `rollback` included: so `prepare`, which runs before the
//! candidate's package is installed, is the candidate's own. The job is booted out of any earlier
//! job of its label, bootstrapped, and looked at
//! once a second with `launchctl print system/<label>` until it has no process and shows how it
//! ended: `last exit code = <n>`, or `last terminating signal = ...`, which is no exit code. A job
//! that is not loaded at a look ended with no code. A job still running past its step's bound (the
//! manifest's `timeoutSecs`; `prepare`'s 0 is the daemon's ceiling of an hour) is booted out and
//! has no code either. The last non-blank line of its standard output is the step's report, a JSON
//! object; a line that is missing or is no JSON reads as `{}`. Then the job is booted out and its
//! directory removed.
//!
//! The table: `prepare`, `cutover`, `verify`, `cleanup`, and the update has succeeded. The
//! package is activated (its `.pkg` through `installer`) between `prepare` and `cutover`, and
//! the previous one again before a `rollback` of an activated package. A `prepare` or `cutover` that
//! exits other than 0, and a `verify` that exits 1 or anything but 0 and 75, is followed by
//! `rollback`. A `verify` that exits 75 (a deferral) is run again after the `retry_after_secs`
//! of its report (60 s when it says none, at most an hour) until the manifest's
//! `verifyDeadlineSecs` after the cutover ended, and then rolled back. A `cleanup` that fails is run
//! again up to `cleanupRetries` times. The observer ([`super::watch`]) looks at every look of a
//! step and every second of the pause between two tries of a `verify`.
//!
//! What the stand-in leaves out of hostkeeper's table, because no case reaches it and what it does
//! instead fails the case: a `rollback` that exits 75 is not run again (hostkeeper does, within the
//! bound), and one that exits 76, or any step that does, is no halt: each is a failed step; a failed
//! `prepare` that exits 75 is followed by the `rollback` as a failure is, and not reported as
//! deferred; the bound of a `verify` is its manifest `timeoutSecs`, not the shorter of that and the
//! time left to `verifyDeadlineSecs`; a `verify` that says the volume could not be read, and a look
//! of the observer that fails, end the case at once with no `rollback`, and a look that fails boots
//! the step's job out (which ends a hook that is running its `cutover`), as hostkeeper's daemon does
//! neither; and the teardown resets the Mac whatever state that leaves.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use super::json::Json;
use super::launchctl::{self, LAUNCHCTL, Printed};
use super::manifest::Step;
use super::run::Run;
use super::watch::count;
use super::{Host, KILL, LABEL, LOOK_EVERY, STEP_DIR};

/// The part of every step's label before its name.
pub(super) const STEP_PREFIX: &str = "tierstore-mac-check.step.";

/// The bound of a step that has none: the daemon's ceiling of a `prepare`.
pub(crate) const CEILING_SECS: u64 = 3600;

/// The wait before a verify that defers is asked again, when its report names none, and the most.
pub(crate) const DEFAULT_RETRY_SECS: u64 = 60;
pub(crate) const MOST_RETRY_SECS: u64 = 3600;

/// The words of a report's detail that say the step could not read the volume for want of Full
/// Disk Access.
const NOT_PERMITTED: &str = "Operation not permitted";

/// The reason a step gives for a node whose layout the update does not serve.
const MODE_REASON: &str = "mode_unsupported";

/// What a step prints as its last line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Report {
    pub reason: Option<String>,
    pub retry_after_secs: Option<u64>,
    pub detail: Option<String>,
}

impl Report {
    /// The report of a step whose standard output is `stdout`: its last non-blank line as JSON,
    /// and nothing at all when there is none or it is not JSON.
    pub(crate) fn parse(stdout: &str) -> Self {
        let Some(line) = stdout.lines().rev().find(|line| !line.trim().is_empty()) else {
            return Self::default();
        };
        let Ok(json) = Json::parse(line) else {
            return Self::default();
        };
        Self {
            reason: json.get("reason").and_then(Json::text).map(str::to_owned),
            retry_after_secs: json.get("retry_after_secs").and_then(Json::whole),
            detail: json.get("detail").and_then(Json::text).map(str::to_owned),
        }
    }
}

/// How a step's job ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    /// With this exit code.
    Code(i32),
    /// By this signal: no code.
    Signal(String),
    /// It was not loaded at a look: no code.
    NotLoaded,
    /// It was running past its bound of this many seconds, and was booted out: no code.
    Overran(u64),
}

/// How far an update goes, and what is done to the node on the way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    /// Every step to the cleanup.
    Whole,
    /// Every step to the cleanup, the node's process stopped with `SIGSTOP` just before the
    /// cutover's job is bootstrapped.
    StoppedBeforeCutover,
    /// The steps to the verify, which ends it.
    UntilVerified,
}

/// A step that ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Done {
    pub ended: Ended,
    /// The looks at its job.
    pub looks: u32,
    pub report: Report,
    /// What the observer found at those looks.
    pub seen: String,
}

impl Done {
    /// Whether it exited 0.
    pub(crate) fn ok(&self) -> bool {
        self.ended == Ended::Code(0)
    }

    /// Whether it exited 75, a deferral.
    pub(crate) fn deferred(&self) -> bool {
        self.ended == Ended::Code(75)
    }

    /// Whether it refused the node's layout: exit 1, reason `mode_unsupported`.
    pub(crate) fn refused(&self) -> bool {
        self.ended == Ended::Code(1) && self.report.reason.as_deref() == Some(MODE_REASON)
    }

    /// The line's text: how it ended, its reason, its looks and detail, and what the observer
    /// found.
    pub(crate) fn describe(&self) -> String {
        let mut text = match &self.ended {
            Ended::Code(code) => format!("exit {code}"),
            Ended::Signal(signal) => format!("ended by signal {signal} with no exit code"),
            Ended::NotLoaded => {
                "ended with no exit code (its job was not loaded at a look)".to_owned()
            }
            Ended::Overran(secs) => format!("ran past its {secs}s bound and was booted out"),
        };
        if let Some(reason) = &self.report.reason {
            text = format!("{text} {reason}");
        }
        text = format!("{text} after {}", count(self.looks, "look"));
        if let Some(detail) = &self.report.detail {
            text = format!("{text}: {detail}");
        }
        format!("{text}; {}", self.seen)
    }
}

impl<H: Host, W: Write> Run<'_, H, W> {
    /// One run of `step`, as the daemon runs it: nothing is printed of it.
    ///
    /// # Errors
    /// What failed the case: the sentence after `FAIL <case>/`.
    pub(super) fn step(&mut self, step: Step) -> Result<Done, String> {
        self.launch(step)
            .map_err(|why| format!("{}: {why}", step.name()))
    }

    fn launch(&mut self, step: Step) -> Result<Done, String> {
        let inputs = self.inputs;
        let staged = self.staged()?;
        self.generation += 1;
        let label = format!("{STEP_PREFIX}{}.{}", step.name(), self.generation);
        let domain = format!("system/{label}");
        let dir = Path::new(STEP_DIR).join(&label);
        let plist = dir.join(format!("{label}.plist"));
        let (out, err) = (dir.join("stdout"), dir.join("stderr"));
        let mut arguments: Vec<String> = inputs
            .manifest
            .command
            .iter()
            .enumerate()
            .map(|(n, word)| {
                if n == 0 {
                    staged.candidate.program(word)
                } else {
                    word.clone()
                }
            })
            .collect();
        arguments.push(step.name().to_owned());
        if step == Step::Prepare {
            arguments.push(staged.candidate.dir.display().to_string());
        }
        arguments.push("--params".to_owned());
        arguments.push(staged.params.display().to_string());
        let secs = match inputs.manifest.timeout_secs(step) {
            0 => CEILING_SECS,
            secs => secs,
        };
        // A job of the label that an earlier run left is booted out; one that is not there is not
        // an error. The plist's directory is made with the plist, and launchd makes the two files.
        let _ = self.host.run(LAUNCHCTL, &["bootout", &domain]);
        let text = super::plist::step_plist(&label, &arguments, &out, &err);
        self.host.write(&plist, text.as_bytes(), 0o644)?;
        let looked = self.look_until_done(step, &label, &plist, secs);
        // Whatever the looks found, the job is booted out and its directory removed.
        let stdout = self
            .host
            .read(&out)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default();
        let _ = self.host.run(LAUNCHCTL, &["bootout", &domain]);
        // A directory that is left is removed with the step directory at the end of the case.
        let _ = self.host.remove(&dir);
        let (ended, looks) = looked?;
        Ok(Done {
            ended,
            looks,
            report: Report::parse(&stdout),
            seen: self.watch.summary(),
        })
    }

    /// The job `label` bootstrapped from `plist` and looked at once a second until it has ended or
    /// `secs` seconds have passed: how it ended and the looks.
    fn look_until_done(
        &mut self,
        step: Step,
        label: &str,
        plist: &Path,
        secs: u64,
    ) -> Result<(Ended, u32), String> {
        self.must(
            LAUNCHCTL,
            &["bootstrap", "system", &plist.display().to_string()],
        )?;
        let began = self.host.now();
        let mut looks = 0;
        loop {
            looks += 1;
            let printed = launchctl::print(self.host, label)?;
            self.watch.look(self.host, step.name())?;
            let Printed::Loaded(job) = printed else {
                return Ok((Ended::NotLoaded, looks));
            };
            if job.done() {
                let ended = job.exit.map_or_else(
                    || Ended::Signal(job.signal.unwrap_or_default()),
                    Ended::Code,
                );
                return Ok((ended, looks));
            }
            if self.host.now() - began >= Duration::from_secs(secs) {
                // A step is no state the check waits for: past its bound it is ended.
                let _ = self
                    .host
                    .run(LAUNCHCTL, &["bootout", &format!("system/{label}")]);
                return Ok((Ended::Overran(secs), looks));
            }
            self.host.pause(LOOK_EVERY);
        }
    }

    /// One run of `step`, its line printed: `PASS` when it exited 0, or when a `verify` deferred,
    /// and `FAIL` when it did not. A `verify` whose report says the volume could not be read for
    /// want of Full Disk Access (even one that defers) fails the case at once.
    ///
    /// # Errors
    /// As [`Run::step`], and that failure of the `verify`.
    pub(super) fn run_step(&mut self, step: Step) -> Result<Done, String> {
        let done = self.step(step)?;
        let said = done.describe();
        let unreadable = done
            .report
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains(NOT_PERMITTED));
        if step == Step::Verify && unreadable {
            return Err(format!(
                "verify: could not read the volume, the step has no Full Disk Access: {said}"
            ));
        }
        let passed = done.ok() || (step == Step::Verify && done.deferred());
        self.say(if passed { "PASS" } else { "FAIL" }, step.name(), &said);
        Ok(done)
    }

    /// The previous release's package (`previous`) or the candidate's through `installer`, its
    /// line printed as `name`.
    fn activate(&mut self, name: &str, previous: bool) -> Result<(), String> {
        let inputs = self.inputs;
        let staged = self.staged()?;
        let (pkg, release) = if previous {
            (&inputs.previous, staged.previous)
        } else {
            (&inputs.candidate, staged.candidate)
        };
        self.install(pkg).map_err(|why| format!("{name}: {why}"))?;
        self.activated = !previous;
        self.pass(
            name,
            &format!(
                "installer -pkg {} -target / laid down {}",
                pkg.display(),
                release.version
            ),
        );
        Ok(())
    }

    /// The candidate's package activated.
    pub(super) fn activate_candidate(&mut self) -> Result<(), String> {
        self.activate("activate", false)
    }

    /// The previous release's package activated again, as before a rollback.
    pub(super) fn reactivate_previous(&mut self) -> Result<(), String> {
        self.activate("reactivate", true)
    }

    /// The update of `plan`, as the table says: `true` when it ran as far as the plan goes and
    /// every step passed. `first` is the `prepare` when the case ran it (and printed its line)
    /// already. A `prepare`, `cutover` or `verify` that fails is followed by the rollback, and the
    /// update has not succeeded.
    ///
    /// # Errors
    /// What failed the case: the sentence after `FAIL <case>/`.
    pub(super) fn update(&mut self, first: Option<Done>, plan: Plan) -> Result<bool, String> {
        let inputs = self.inputs;
        let prepared = match first {
            Some(done) => done,
            None => self.run_step(Step::Prepare)?,
        };
        if !prepared.ok() {
            return self.rolled_back();
        }
        self.activate_candidate()?;
        if plan == Plan::StoppedBeforeCutover {
            let said = self.stop_node()?;
            self.pass("stop", &said);
        }
        let cutover = self.run_step(Step::Cutover)?;
        if !cutover.ok() {
            return self.rolled_back();
        }
        // A stopped process holds the mount until the cutover is over, and the tree placed through
        // it goes with it when the cutover replaces it: the observer reads a tree placed through
        // the process that serves now, and from here on reads count.
        if self.stopped.is_some() {
            let said = self
                .place_again()
                .map_err(|why| format!("tree again: {why}"))?;
            self.pass("tree again", &said);
        }
        self.watch.required = true;
        let cutover_ended = self.host.now();
        let deadline = Duration::from_secs(inputs.manifest.verify_deadline_secs);
        loop {
            let done = self.run_step(Step::Verify)?;
            if done.ok() {
                break;
            }
            if !done.deferred() {
                return self.rolled_back();
            }
            let wait = done
                .report
                .retry_after_secs
                .unwrap_or(DEFAULT_RETRY_SECS)
                .min(MOST_RETRY_SECS);
            let waited = self.host.now() - cutover_ended;
            if waited + Duration::from_secs(wait) > deadline {
                self.fail(
                    "verify",
                    &format!(
                        "still deferring {}s after the cutover, with the next try past the {}s deadline: {}",
                        waited.as_secs(),
                        deadline.as_secs(),
                        done.describe()
                    ),
                );
                return self.rolled_back();
            }
            self.pause_looking(wait)?;
        }
        if plan == Plan::UntilVerified {
            return Ok(true);
        }
        for _ in 0..=inputs.manifest.cleanup_retries {
            if self.run_step(Step::Cleanup)?.ok() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The rollback of a step that failed: `false`, the update has not succeeded.
    pub(super) fn rolled_back(&mut self) -> Result<bool, String> {
        self.fall_back().map(|_| false)
    }

    /// The `rollback` that follows a step that failed, after the previous package is activated
    /// again when the candidate's was: the rollback's own run. No look follows it.
    pub(super) fn fall_back(&mut self) -> Result<Done, String> {
        if self.activated {
            self.reactivate_previous()?;
        }
        self.run_step(Step::Rollback)
    }

    /// The tree the observer holds, placed again through the process that serves now (a source of
    /// its own, read once) and held in place of the one placed through the process that was
    /// replaced: what is said of it.
    fn place_again(&mut self) -> Result<String, String> {
        let (tree, _) = self.held()?;
        let dir = self.hold_tree(&tree)?;
        Ok(format!(
            "the tree placed again through the process that replaced the stopped one, and read at {}",
            dir.display()
        ))
    }

    /// Waits `secs` seconds, with a look of the observer at each second.
    fn pause_looking(&mut self, secs: u64) -> Result<(), String> {
        for _ in 0..secs {
            self.host.pause(LOOK_EVERY);
            self.watch
                .look(self.host, Step::Verify.name())
                .map_err(|why| format!("verify: {why}"))?;
        }
        Ok(())
    }

    /// The process of the node's job.
    pub(super) fn node_pid(&mut self) -> Result<u32, String> {
        match launchctl::print(self.host, LABEL)? {
            Printed::NotLoaded => Err(format!("system/{LABEL} is not loaded")),
            Printed::Loaded(job) => job
                .pid
                .ok_or_else(|| format!("system/{LABEL} has no process")),
        }
    }

    /// The node's process stopped with `SIGSTOP`: a process that hangs and holds the mount. Reads
    /// of the mount are not required until the case says so again.
    pub(super) fn stop_node(&mut self) -> Result<String, String> {
        let pid = self.node_pid()?;
        self.must(KILL, &["-STOP", &pid.to_string()])?;
        self.stopped = Some(pid);
        self.watch.required = false;
        Ok(format!(
            "system/{LABEL}'s process {pid} stopped with SIGSTOP: it holds the mount until it is ended"
        ))
    }
}

#[cfg(test)]
#[path = "steps_tests.rs"]
mod tests;
