//! What `launchctl` says of the jobs of the system domain: `launchctl print system/<label>` (the
//! process a job runs, how it last ended), `launchctl print-disabled system` and `launchctl list`
//! (the labels loaded).

use super::Host;

/// The program.
pub(crate) const LAUNCHCTL: &str = "/bin/launchctl";

/// The status `launchctl print` exits with for a label that is not loaded.
const NOT_LOADED: i32 = 113;

/// A loaded job as `launchctl print` shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Job {
    /// The process it runs, if it has one.
    pub pid: Option<u32>,
    /// The status its process last exited with.
    pub exit: Option<i32>,
    /// The signal that last ended its process, as launchctl names it.
    pub signal: Option<String>,
}

impl Job {
    /// Whether the job's process has ended and launchd shows how.
    pub(crate) fn done(&self) -> bool {
        self.pid.is_none() && (self.exit.is_some() || self.signal.is_some())
    }
}

/// What `launchctl print` answered for a label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Printed {
    NotLoaded,
    Loaded(Job),
}

/// The job `text`, the standard output of `launchctl print`, shows: the lines `pid = <n>`,
/// `last exit code = <n>` (or `(never exited)`) and `last terminating signal = <name>`.
pub(crate) fn job(text: &str) -> Job {
    let mut job = Job::default();
    for line in text.lines().map(str::trim) {
        if let Some(pid) = line.strip_prefix("pid = ") {
            job.pid = pid.trim().parse().ok();
        } else if let Some(exit) = line.strip_prefix("last exit code = ") {
            // `launchctl print` may follow the number with its name: `78: EX_CONFIG`.
            job.exit = exit
                .split([':', ' ', '\t'])
                .next()
                .and_then(|number| number.parse().ok());
        } else if let Some(signal) = line.strip_prefix("last terminating signal = ") {
            job.signal = Some(signal.trim().to_owned());
        }
    }
    job
}

/// `launchctl print system/<label>`.
///
/// # Errors
/// `launchctl` could not be run, or exited with a status that is neither 0 nor 113 (not loaded).
pub(crate) fn print(host: &mut impl Host, label: &str) -> Result<Printed, String> {
    let domain = format!("system/{label}");
    let ran = host.run(LAUNCHCTL, &["print", &domain])?;
    if ran.code == Some(NOT_LOADED) || ran.stderr.contains("Could not find service") {
        Ok(Printed::NotLoaded)
    } else if ran.ok() {
        Ok(Printed::Loaded(job(&ran.stdout)))
    } else {
        Err(format!(
            "{LAUNCHCTL} print {domain} exited {:?}: {}",
            ran.code,
            ran.stderr.trim_end()
        ))
    }
}

/// Whether the job `label` is loaded with no process and `last exit code = 2`: a job that was
/// started and exited with the status tierstore gives a file it refuses.
///
/// # Errors
/// As [`print`].
pub(crate) fn exited_2(host: &mut impl Host, label: &str) -> Result<bool, String> {
    Ok(matches!(
        print(host, label)?,
        Printed::Loaded(Job {
            pid: None,
            exit: Some(2),
            ..
        })
    ))
}

/// The labels of the jobs `launchctl list` shows as loaded: the third column of each line after
/// its header (`PID Status Label`).
///
/// # Errors
/// `launchctl` could not be run or exited with a status other than 0.
pub(crate) fn labels(host: &mut impl Host) -> Result<Vec<String>, String> {
    let ran = host.run(LAUNCHCTL, &["list"])?;
    if !ran.ok() {
        return Err(format!(
            "{LAUNCHCTL} list exited {:?}: {}",
            ran.code,
            ran.stderr.trim_end()
        ));
    }
    Ok(ran
        .stdout
        .lines()
        .skip(1)
        .filter_map(|line| line.split_whitespace().nth(2))
        .map(str::to_owned)
        .collect())
}

/// Whether `launchctl print-disabled system` lists `label` as disabled: its line is `"<label>"
/// => disabled` (`=> true` before macOS 14).
///
/// # Errors
/// `launchctl` could not be run or exited with a status other than 0.
pub(crate) fn disabled(host: &mut impl Host, label: &str) -> Result<bool, String> {
    let ran = host.run(LAUNCHCTL, &["print-disabled", "system"])?;
    if !ran.ok() {
        return Err(format!(
            "{LAUNCHCTL} print-disabled system exited {:?}: {}",
            ran.code,
            ran.stderr.trim_end()
        ));
    }
    let named = format!("\"{label}\" =>");
    Ok(ran.stdout.lines().any(|line| {
        line.trim()
            .strip_prefix(named.as_str())
            .is_some_and(|state| matches!(state.trim(), "disabled" | "true"))
    }))
}

#[cfg(test)]
#[path = "launchctl_tests.rs"]
mod tests;
