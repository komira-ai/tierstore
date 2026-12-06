//! The observer: what the check looks at while a step runs. At each look of each step, and at
//! each second of the pause between two tries of a verify, [`Watch::look`] asks `/readyz`, asks
//! launchd whether the node's job has ended with the status 2 a node gives a file it refuses, and,
//! while a tree is held and reads are required, reads one file of it through the mount, a different
//! file at each look. A read that fails, that times out, or that returns other bytes fails the
//! case at once: it is what a job that reads through the mount sees of the update. The bound on a
//! read ([`READ_WITHIN`]) is a bound on a failure, never a state the check waits for.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::{FRONT, Host, LABEL, launchctl};
use crate::tree::Tree;

/// The bound on the read of one file through the mount.
pub(crate) const READ_WITHIN: Duration = Duration::from_secs(60);

/// The bound on a GET of the node's front: a stopped process accepts the connection and answers
/// nothing.
pub(crate) const GET_WITHIN: Duration = Duration::from_secs(10);

/// The tree the observer reads, and where it is mounted.
struct Reader {
    tree: Arc<Tree>,
    dir: PathBuf,
    /// The file to read at the next look.
    next: usize,
}

/// The observer (module docs).
pub(crate) struct Watch {
    reader: Option<Reader>,
    /// Whether a read that fails fails the case: not while a stopped process holds the mount.
    pub(crate) required: bool,
    /// The reads that passed since the last [`Watch::summary`].
    reads: u32,
    /// The answers of `/readyz` since the last [`Watch::summary`]: its status, or `no answer`.
    answers: BTreeMap<String, u32>,
}

/// `n` and its noun, `1 read`, `2 reads`.
pub(crate) fn count(n: u32, noun: &str) -> String {
    if n == 1 {
        format!("{n} {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

impl Watch {
    /// An observer that holds no tree and requires reads.
    pub(crate) fn new() -> Self {
        Self {
            reader: None,
            required: true,
            reads: 0,
            answers: BTreeMap::new(),
        }
    }

    /// Holds `tree` mounted at `dir`: from now on each look reads a file of it.
    pub(crate) fn hold(&mut self, tree: Arc<Tree>, dir: PathBuf) {
        self.reader = Some(Reader { tree, dir, next: 0 });
    }

    /// The tree held and where it is mounted.
    pub(crate) fn held(&self) -> Option<(Arc<Tree>, PathBuf)> {
        self.reader
            .as_ref()
            .map(|reader| (Arc::clone(&reader.tree), reader.dir.clone()))
    }

    /// One look during `step`.
    ///
    /// # Errors
    /// What failed the case: the sentence after `FAIL <case>/<step>: `.
    pub(crate) fn look(&mut self, host: &mut impl Host, step: &str) -> Result<(), String> {
        let ready = match host.get(FRONT, "/readyz", GET_WITHIN) {
            Ok((status, _)) => status.to_string(),
            Err(_) => "no answer".to_owned(),
        };
        *self.answers.entry(ready.clone()).or_insert(0) += 1;
        if launchctl::exited_2(host, LABEL)? {
            return Err(format!(
                "a started job exits 2: system/{LABEL} has no process and its last exit code is 2, at a look during {step} (/readyz {ready})"
            ));
        }
        let Some(reader) = self.reader.as_mut().filter(|_| self.required) else {
            return Ok(());
        };
        let n = reader.next;
        reader.next += 1;
        host.read_one(&reader.tree, n, &reader.dir, READ_WITHIN)
            .map_err(|why| {
                let also = if ready == "200" {
                    ": a dead mount behind a ready node"
                } else {
                    ""
                };
                format!(
                    "a read of {}/{} through the mount failed during {step} (/readyz {ready}{also}): {why}",
                    reader.dir.display(),
                    reader.tree.nth_path(n)
                )
            })?;
        self.reads += 1;
        Ok(())
    }

    /// What the looks since the last summary found, for the line of the step they were made
    /// during: the reads that passed and the answers of `/readyz`; the counts begin again.
    pub(crate) fn summary(&mut self) -> String {
        let reads = std::mem::take(&mut self.reads);
        let answers = std::mem::take(&mut self.answers);
        let read = if reads == 0 {
            "no reads through the mount".to_owned()
        } else {
            format!("{} through the mount", count(reads, "read"))
        };
        let answered: Vec<String> = answers
            .iter()
            .map(|(status, times)| format!("{status} {}", times_of(*times)))
            .collect();
        if answered.is_empty() {
            format!("{read}, no /readyz asked")
        } else {
            format!("{read}, /readyz {}", answered.join(", "))
        }
    }
}

/// `once` or `n times`.
fn times_of(n: u32) -> String {
    if n == 1 {
        "once".to_owned()
    } else {
        format!("{n} times")
    }
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
