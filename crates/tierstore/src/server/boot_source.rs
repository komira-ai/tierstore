//! Where the identity of the machine's boot is read from: the file Linux keeps it in, or, where
//! there is no such file (macOS), the kernel's `kern.bootsessionuuid`, read in this process with
//! `sysctlbyname(3)` (through the `sysctl` crate), so that no program is started and nothing
//! depends on PATH. The NFS front hashes it into the epoch of its table of tree numbers
//! (`treefs/nfs/boot.rs`); the read path of a cache node reads it as the [`BootId`] its journals
//! carry (section 8 of `docs/design/fetch-cache-serve.md`), so that a restart in the same boot
//! trusts the cells its journals say were committed, on a Mac as on Linux.

#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;

use tierstore_journal::BootId;

/// The kernel's name for the boot session UUID of macOS.
const BOOT_SESSION: &str = "kern.bootsessionuuid";

/// Where the boot's identity is read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::server) struct BootSource {
    /// A file that holds it, where the system has one (Linux: [`BootId::LINUX_PATH`]).
    file: PathBuf,
    /// Where it is read from otherwise.
    otherwise: Otherwise,
}

/// Where the boot's identity is read from when the file cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Otherwise {
    /// The kernel's value of this name, read in this process (macOS: [`BOOT_SESSION`]).
    Kernel(&'static str),
    /// What this program prints with these arguments: the fixed identities of the tests.
    #[cfg(test)]
    Printed { program: String, args: Vec<String> },
}

impl BootSource {
    /// The sources of this machine.
    pub(in crate::server) fn system() -> Self {
        Self {
            file: PathBuf::from(BootId::LINUX_PATH),
            otherwise: Otherwise::Kernel(BOOT_SESSION),
        }
    }

    /// A source whose command prints a fixed identity: for the tests of the process.
    #[cfg(test)]
    pub(in crate::server) fn fixed() -> Self {
        Self::of(Path::new("/nonexistent/boot_id"), "echo", &["boot-1"])
    }

    /// The identity read from `file`, or, when there is none, from what `program` prints: for
    /// the tests.
    #[cfg(test)]
    pub(in crate::server) fn of(file: &Path, program: &str, args: &[&str]) -> Self {
        Self {
            file: file.to_owned(),
            otherwise: Otherwise::Printed {
                program: program.to_owned(),
                args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            },
        }
    }

    /// The identity of this boot, without the white space around it.
    ///
    /// # Errors
    /// Why it could not be read: the kernel has no such value or would not give it (with what
    /// it said), or the identity is empty.
    pub(in crate::server) fn identity(&self) -> Result<String, String> {
        let text = match std::fs::read_to_string(&self.file) {
            Ok(text) => text,
            Err(_) => self.otherwise.read()?,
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
}

impl Otherwise {
    /// The identity this source gives.
    fn read(&self) -> Result<String, String> {
        match self {
            Self::Kernel(name) => kernel_value(name),
            #[cfg(test)]
            Self::Printed { program, args } => printed(program, args),
        }
    }
}

/// The kernel's string value of `name`, read in this process.
#[cfg(target_os = "macos")]
fn kernel_value(name: &str) -> Result<String, String> {
    use sysctl::Sysctl as _;
    sysctl::Ctl::new(name)
        .and_then(|ctl| ctl.value_string())
        .map_err(|why| format!("sysctl {name}: {why}"))
}

/// Only macOS has a value of the kernel that is the boot's identity; elsewhere it is the file.
#[cfg(not(target_os = "macos"))]
fn kernel_value(name: &str) -> Result<String, String> {
    Err(format!("sysctl {name}: read on macOS alone"))
}

/// What `program` prints with `args`.
#[cfg(test)]
fn printed(program: &str, args: &[String]) -> Result<String, String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|why| format!("{program}: {why}"))?;
    if !out.status.success() {
        return Err(format!(
            "{program} {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
#[path = "boot_source_tests.rs"]
mod tests;
