//! The programs and files a first install looks for, under a root (`/` on a host) so that a test
//! can give the host a root of its own. A program is looked for in [`PROGRAM_DIRS`], the `PATH`
//! every program the hook runs is given, and never in the environment's.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::super::ports::{Lookup, PortError, PortKind};
use super::host::under;

const KIND: PortKind = PortKind::Host;

/// The directories a program is looked for in, in order: the `PATH` of every program the hook and
/// `tierstore cache-volume` run.
pub const PROGRAM_DIRS: [&str; 4] = ["/usr/sbin", "/usr/bin", "/sbin", "/bin"];

/// The programs and files of the host whose files are under `root`.
pub struct HostLookup {
    root: PathBuf,
}

impl HostLookup {
    /// The host whose files are under `root` (`/` for the machine itself).
    #[must_use]
    pub fn new(root: PathBuf) -> HostLookup {
        HostLookup { root }
    }
}

impl Lookup for HostLookup {
    fn program(&self, name: &str) -> Result<Option<PathBuf>, PortError> {
        for dir in PROGRAM_DIRS {
            let path = Path::new(dir).join(name);
            match fs::metadata(under(&self.root, &path)) {
                Ok(meta) if meta.is_file() => return Ok(Some(path)),
                Ok(_) => {}
                Err(error) if matches!(error.kind(), ErrorKind::NotFound) => {}
                Err(error) => {
                    return Err(PortError::failed(
                        KIND,
                        format!("{}: {error}", path.display()),
                    ));
                }
            }
        }
        Ok(None)
    }

    fn exists(&self, path: &Path) -> Result<bool, PortError> {
        match fs::symlink_metadata(under(&self.root, path)) {
            Ok(_) => Ok(true),
            Err(error) if matches!(error.kind(), ErrorKind::NotFound) => Ok(false),
            Err(error) => Err(PortError::failed(
                KIND,
                format!("{}: {error}", path.display()),
            )),
        }
    }
}
