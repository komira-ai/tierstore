//! Where the identity of the machine's boot is read from: the file Linux keeps it in, or, where
//! there is no such file (macOS), what `sysctl -n kern.bootsessionuuid` prints. The NFS front
//! hashes it into the epoch of its table of tree numbers (`treefs/nfs/boot.rs`); the read path
//! of a build node reads it as the [`BootId`] its journals carry (section 8 of
//! `docs/design/fetch-cache-serve.md`), so that a restart in the same boot trusts the cells its
//! journals say were committed, on a Mac as on Linux.

use std::path::{Path, PathBuf};
use std::process::Command;

use tierstore_journal::BootId;

/// Where the boot's identity is read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::server) struct BootSource {
    /// A file that holds it, where the system has one (Linux: [`BootId::LINUX_PATH`]).
    file: PathBuf,
    /// The command that prints it otherwise (macOS: `sysctl -n kern.bootsessionuuid`).
    program: String,
    args: Vec<String>,
}

impl BootSource {
    /// The sources of this machine.
    pub(in crate::server) fn system() -> Self {
        Self::of(
            Path::new(BootId::LINUX_PATH),
            "sysctl",
            &["-n", "kern.bootsessionuuid"],
        )
    }

    /// A source whose command prints a fixed identity: for the tests of the process.
    #[cfg(test)]
    pub(in crate::server) fn fixed() -> Self {
        Self::of(Path::new("/nonexistent/boot_id"), "echo", &["boot-1"])
    }

    /// The identity read from `file`, or, when there is none, from what `program` prints.
    pub(in crate::server) fn of(file: &Path, program: &str, args: &[&str]) -> Self {
        Self {
            file: file.to_owned(),
            program: program.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        }
    }

    /// The identity of this boot, without the white space around it.
    ///
    /// # Errors
    /// Why it could not be read: the command could not be run or failed (with what it said), or
    /// the identity is empty.
    pub(in crate::server) fn identity(&self) -> Result<String, String> {
        let text = match std::fs::read_to_string(&self.file) {
            Ok(text) => text,
            Err(_) => self.printed()?,
        };
        let id = text.trim();
        if id.is_empty() {
            return Err("the boot's identity is empty".to_owned());
        }
        Ok(id.to_owned())
    }

    /// The boot id of this boot, if its identity can be read and is a UUID; none makes every cell
    /// the read path restores `recheck`.
    #[must_use]
    pub(in crate::server) fn boot_id(&self) -> Option<BootId> {
        BootId::parse(&self.identity().ok()?).ok()
    }

    /// What the command prints.
    fn printed(&self) -> Result<String, String> {
        let out = Command::new(&self.program)
            .args(&self.args)
            .output()
            .map_err(|why| format!("{}: {why}", self.program))?;
        if !out.status.success() {
            return Err(format!(
                "{} {}",
                self.program,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

#[cfg(test)]
#[path = "boot_source_tests.rs"]
mod tests;
