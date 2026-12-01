//! The opens of the NFS front (`core/opens.rs`): NFS has no open, and a READ is no open of the core:
//! a read of a file of a tree with no session, which the front answers `NFS3ERR_IO`, is counted as
//! no open.

use nfsserve::nfs::nfsstat3;
use nfsserve::vfs::NFSFileSystem as _;

use crate::server::treefs::ino;
use crate::server::treefs::nfs::fixtures::{attached, endless, failed, fs_of};

/// The entries of the sample tree (`testing::sample`), numbered 1.
const CC: u32 = 3;
const TOOL: u32 = 4;

/// How many opens of each kind the core counted: ok and cached, ok and filled, error and cached,
/// error and filled.
fn counts(fs: &super::TreeNfs) -> [u64; 4] {
    fs.core
        .opens_report()
        .spans
        .map(|spans| spans.buckets.iter().sum::<u64>())
}

/// Asserts that reads of files with bytes of a tree that has no session are `NFS3ERR_IO` and count
/// no open of the core, `ok` or `error`, and that none waits.
#[tokio::test]
async fn a_read_is_no_open_of_the_core() {
    let (rig, _) = attached("nfs-opens");
    let fs = fs_of(&rig, endless());
    for index in [TOOL, CC, TOOL] {
        assert_eq!(
            failed(fs.read(ino::of(1, index), 0, 10).await),
            nfsstat3::NFS3ERR_IO as u32
        );
    }
    assert_eq!(fs.core.opens_report().waiting, 0);
    assert_eq!(counts(&fs), [0; 4]);
}
