//! The farm's own node files, as `crates/tierstore/tests/live_configs` keeps them (its README says
//! how each copy is made from the farm's file), and the Linux build node's file moved onto a case's
//! directory, so that a case runs the released binary on the file a farm host runs it on.
//!
//! Its tests say of every file there what runs it: the Linux build node's file is run by the
//! cases of this driver that start a node on it ([`linux_build_node`]); the Mac's file by the Mac
//! check on a farm Mac (`src/mac`); the Mac's file before its switch is refused by every release
//! since that switch, which `crates/tierstore/tests/live_configs.rs` holds; and `mac-fs.toml` is
//! no node's file. They hold that list to the files `sources.sha256` names, so a node file the
//! farm adds is run, or said to be run elsewhere, before it can be committed there.
//!
//! The move ([`linux_build_node`]) changes the file only where a case must: every path below the
//! case's directory (the provider's and the hand-over's sockets and the mount point at the rig's
//! own paths, [`crate::config::Paths`]), the S3 front on a free loopback port, the cold store at
//! the rig's `fake-s3`, the accounts the rig's own ids, the cache's budget the case's, and the put
//! directory's floor of free bytes one the case's small disk has. Each edit replaces a literal that
//! the file has a stated number of times, so a farm file that gains or loses one fails the case
//! that reads it rather than starting a node on a file that is not the farm's. Every other key, its
//! policies, layout, watermarks, put directory and hand-over socket, is the farm's.

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use crate::config::{MOST_SOCKET_PATH, Paths};

/// The Linux build node's file (`config.toml` of the farm's Linux build nodes).
pub(crate) const LINUX_BUILD_NODE: &str =
    include_str!("../../tierstore/tests/live_configs/linux-build-node.toml");

/// The directory of the cache below a case's directory, where the moved file puts it.
pub(crate) const CACHE: &str = "cache/build-cas";

/// The bucket of the cold store the file names, which the rig writes the trees into.
pub(crate) const BUCKET: &str = "build-cas";

/// The free bytes the put directory keeps on its stage's volume, in place of the farm's 20 GiB.
const MIN_FREE_BYTES: u64 = 1 << 20;

/// The key files the file names below `/etc/tierstore/`, which the move puts below `<dir>/etc/`.
const KEYS: [&str; 4] = [
    "access.key",
    "mac-build-upstream-1.key",
    "build-cold.key",
    "swfs.credentials",
];

/// The key file of them that is a scoped key, a JSON object.
const SCOPED: &str = "build-cold.key";

/// What the move puts in place of the farm's: the case's directory, the upstream, the ids and the
/// cache's budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    /// The case's directory.
    pub dir: PathBuf,
    /// The loopback address of the cold store, `127.0.0.1:<port>`.
    pub upstream: String,
    /// The user and group the jobs' trees and put directory are owned by, and the group of the
    /// mount's control socket: the rig's own.
    pub uid: u32,
    pub gid: u32,
    /// The cache's budget, in MiB.
    pub budget_mib: u64,
}

/// `text` with each `from` replaced by `to`, where `from` occurs exactly `count` times.
///
/// # Errors
/// `from` occurs another number of times: the farm's file is not the one this move was made for.
fn swap(text: &str, from: &str, to: &str, count: usize) -> Result<String, String> {
    let found = text.matches(from).count();
    if found == count {
        Ok(text.replace(from, to))
    } else {
        Err(format!(
            "the farm's linux-build-node.toml names {from:?} {found} times, not {count}: move it again"
        ))
    }
}

/// The Linux build node's file `text` moved onto `at` (module docs).
///
/// # Errors
/// A literal the move replaces is not in the file the number of times the move expects.
pub(crate) fn linux_build_node(text: &str, at: &Place) -> Result<String, String> {
    let dir = at.dir.display();
    let edits = [
        (
            "params = { port = 9300 }".to_owned(),
            "params = { addresses = [\"127.0.0.1:0\"] }".to_owned(),
            1,
        ),
        ("\"/var/lib/tierstore/".to_owned(), format!("\"{dir}/"), 2),
        (
            "\"/run/tierstore/fs\"".to_owned(),
            format!("\"{dir}/fs\""),
            2,
        ),
        (
            "tree_list_ram_bytes = 2147483648\n".to_owned(),
            format!("tree_list_ram_bytes = 2147483648\nruntime_dir = \"{dir}/fsrun\"\n"),
            1,
        ),
        (
            "\"/var/lib/tierstore-cache/".to_owned(),
            format!("\"{dir}/cache/"),
            2,
        ),
        ("\"/etc/tierstore/".to_owned(), format!("\"{dir}/etc/"), 4),
        (
            "\"/var/lib/hostkeeper/facts.json\"".to_owned(),
            format!("\"{dir}/facts.json\""),
            1,
        ),
        (
            "endpoint = \"http://127.0.0.1:8333\"".to_owned(),
            format!("endpoint = \"http://{}\"", at.upstream),
            1,
        ),
        (
            "client_group = \"tierstore\"".to_owned(),
            format!("client_group = \"{}\"", at.gid),
            1,
        ),
        (
            "owner        = { subids_of = \"jsjob\", id = 1000 }".to_owned(),
            format!("owner        = \"{}:{}\"", at.uid, at.gid),
            1,
        ),
        (
            "budget = \"185GiB\"".to_owned(),
            format!("budget = \"{}MiB\"", at.budget_mib),
            1,
        ),
        (
            "min_free_bytes       = 21474836480".to_owned(),
            format!("min_free_bytes       = {MIN_FREE_BYTES}"),
            1,
        ),
    ];
    let mut text = text.to_owned();
    for (from, to, count) in edits {
        text = swap(&text, &from, &to, count)?;
    }
    Ok(text)
}

/// Writes the Linux build node's file moved onto `at` at `paths.file`, its four key files (mode
/// 0600, each a key of its own; the scoped key a JSON object that may read `cas/`) below
/// `<dir>/etc/` and hostkeeper's facts file, and makes the case's log and cache directories: the
/// node file's path.
///
/// # Errors
/// A provider's socket whose path is too long to bind, a file the move does not fit (see
/// [`linux_build_node`]), or a file that cannot be written.
pub(crate) fn write(paths: &Paths, at: &Place) -> Result<PathBuf, String> {
    let long = paths.socket.as_os_str().len();
    if long > MOST_SOCKET_PATH {
        return Err(format!(
            "the provider's socket {} is {long} bytes, over {MOST_SOCKET_PATH}: give a shorter scratch directory",
            paths.socket.display()
        ));
    }
    let text = linux_build_node(LINUX_BUILD_NODE, at)?;
    for dir in [paths.logs.clone(), at.dir.join("etc"), at.dir.join("cache")] {
        std::fs::create_dir_all(&dir).map_err(|why| format!("{}: {why}", dir.display()))?;
    }
    for (n, key) in KEYS.iter().enumerate() {
        let text = if *key == SCOPED {
            format!(
                "{{\"access_key_id\": \"BLACKBOX{n}\", \"secret_access_key\": \"blackbox-farm-file-secret-{n:04}\", \"read_prefixes\": [\"cas/\"], \"write_prefixes\": [], \"delete_prefixes\": []}}\n"
            )
        } else {
            format!("BLACKBOX{n}\nblackbox-farm-file-secret-{n:04}\n")
        };
        secret(&at.dir.join("etc").join(key), &text)?;
    }
    let facts = at.dir.join("facts.json");
    std::fs::write(&facts, "{\"schema\":1,\"host_id\":\"blackbox\"}\n")
        .map_err(|why| format!("{}: {why}", facts.display()))?;
    std::fs::write(&paths.file, text).map_err(|why| format!("{}: {why}", paths.file.display()))?;
    Ok(paths.file.clone())
}

/// Writes `text` to a new file at `path` that only its owner reads.
fn secret(path: &Path, text: &str) -> Result<(), String> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|why| format!("{}: {why}", path.display()))
}

#[cfg(test)]
#[path = "farm_tests.rs"]
mod tests;
