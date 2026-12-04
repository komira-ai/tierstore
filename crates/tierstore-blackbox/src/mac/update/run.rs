//! One run of a case: the Mac, the lines the case prints, and what the case knows as it goes (the
//! node file's layout, the staged releases). The steps of the stand-in for hostkeeper
//! are in [`super::steps`], the case's setup and teardown in [`super::setup`], the cases in
//! [`super::cases`]; all of them are methods of [`Run`].

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use super::cases::{Case, Sizes};
use super::node::Layout;
use super::setup::Staged;
use super::watch::Watch;
use super::{Host, Inputs};
use crate::tree::Tree;

/// Why a case ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    /// Its line was printed already: a step that failed, with the lines of its rollback.
    Said,
    /// The sentence after `FAIL <case>/`.
    Because(String),
}

impl From<String> for Stop {
    fn from(why: String) -> Self {
        Self::Because(why)
    }
}

/// One run of a case (module docs).
pub(crate) struct Run<'a, H: Host, W: Write> {
    pub(super) host: &'a mut H,
    pub(super) out: &'a mut W,
    pub(super) case: Case,
    pub(super) inputs: &'a Inputs,
    /// The files and bytes of the trees the case reads.
    pub(super) sizes: Sizes,
    pub(super) watch: Watch,
    /// The node file's layout, once the case wrote the file.
    pub(super) layout: Option<Layout>,
    /// The two releases staged and the params file.
    pub(super) staged: Option<Staged>,
    /// The process the case stopped with `SIGSTOP`, until the teardown lets it go on.
    pub(super) stopped: Option<u32>,
    /// Whether the candidate's package is the one installed (the previous one is not).
    pub(super) activated: bool,
    /// The sources asked for so far: each read is of a source of its own.
    pub(super) asked: u32,
    /// The steps run so far: each step's job has a label of its own.
    pub(super) generation: u32,
}

impl<'a, H: Host, W: Write> Run<'a, H, W> {
    /// A run of `case` on `host`, its lines to `out`.
    pub(crate) fn new(case: Case, inputs: &'a Inputs, host: &'a mut H, out: &'a mut W) -> Self {
        Self {
            host,
            out,
            case,
            inputs,
            sizes: Sizes::default(),
            watch: Watch::new(),
            layout: None,
            staged: None,
            stopped: None,
            activated: false,
            asked: 0,
            generation: 0,
        }
    }

    /// Prints the line `<verdict> <case>/<step>: <text>`.
    pub(super) fn say(&mut self, verdict: &str, step: &str, text: &str) {
        let _ = writeln!(self.out, "{verdict} {}/{step}: {text}", self.case.name());
    }

    pub(super) fn pass(&mut self, step: &str, text: &str) {
        self.say("PASS", step, text);
    }

    pub(super) fn fail(&mut self, step: &str, text: &str) {
        self.say("FAIL", step, text);
    }

    /// Runs `program` with `args`; its standard output, or why it failed.
    pub(super) fn must(&mut self, program: &str, args: &[&str]) -> Result<String, String> {
        let ran = self.host.run(program, args)?;
        if ran.ok() {
            Ok(ran.stdout)
        } else {
            Err(format!(
                "{program} {} exited {:?}: {}",
                args.join(" "),
                ran.code,
                ran.stderr.trim_end()
            ))
        }
    }

    /// Runs `what`, printing its line `PASS <case>/<name>: ...`; its failure ends the case.
    pub(super) fn phase(
        &mut self,
        name: &str,
        what: impl FnOnce(&mut Self) -> Result<String, String>,
    ) -> Result<(), Stop> {
        match what(self) {
            Ok(said) => {
                self.pass(name, &said);
                Ok(())
            }
            Err(why) => Err(Stop::Because(format!("{name}: {why}"))),
        }
    }

    /// The two releases staged and the params file.
    pub(super) fn staged(&self) -> Result<Staged, String> {
        self.staged
            .clone()
            .ok_or_else(|| "nothing is staged".to_owned())
    }

    /// The tree the observer holds and where it is mounted.
    pub(super) fn held(&self) -> Result<(Arc<Tree>, PathBuf), String> {
        self.watch
            .held()
            .ok_or_else(|| "no tree is held".to_owned())
    }

    /// The node file's layout.
    pub(super) fn layout(&self) -> Result<Layout, String> {
        self.layout
            .clone()
            .ok_or_else(|| "the node has no file".to_owned())
    }
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
