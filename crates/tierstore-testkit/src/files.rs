//! The open-file limit of a test process: a test that holds many descriptors at once (the
//! thousands of entries of a store, each with its files open) raises its soft limit to the hard
//! limit first. Linux only: there the hard limit is a number `setrlimit` takes as the soft one.

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

/// Raises the soft limit of this process's open files to its hard limit, and says what the soft
/// limit is then (`None`: unlimited). The limit is the process's, which every test of it shares:
/// raising it only gives the others room.
///
/// # Errors
/// The kernel refuses the new limit.
pub fn raise_open_files() -> rustix::io::Result<Option<u64>> {
    let limit = getrlimit(Resource::Nofile);
    setrlimit(
        Resource::Nofile,
        Rlimit {
            current: limit.maximum,
            maximum: limit.maximum,
        },
    )
    .map(|()| getrlimit(Resource::Nofile).current)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Catches a raise that leaves the soft limit below the hard one, or says another number than
    /// the kernel's: after it the soft limit is the hard limit, and it says so.
    #[test]
    fn raising_the_open_files_makes_the_soft_limit_the_hard_one() {
        let raised = raise_open_files().unwrap();
        let now = getrlimit(Resource::Nofile);
        assert_eq!((raised, now.current), (now.maximum, now.maximum));
    }
}
