//! The node file the rig starts the node with: the farm's shape, a cache node (a local cache over
//! an S3 upstream) that serves the mount provider and, but in the case of a node without it, the
//! `fs` mount, with the rig's own paths, its
//! own user and group, and none of the farm's names, addresses or keys. The upstream is
//! `fake-s3`, by its loopback address; the S3 front listens on a free loopback port, which the
//! node's start line names, unless the case gives a port (the two instances of a switch listen on
//! the one port, and take each other's sockets over `server.handoff_socket`).
//!
//! Every file of a node is in its case's directory: the node file, its two key files (mode 0600,
//! the rig's user's, as tierstore asks), the provider's socket, the mount point and the mount's
//! runtime directory. The cache may be elsewhere (a small disk of its own).

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The most bytes of a Unix socket's path that every system tierstore runs on binds.
pub(crate) const MOST_SOCKET_PATH: usize = 103;

/// The access key the node's S3 front takes, and the key it signs its upstream requests with:
/// loopback keys of a test, which `fake-s3` does not check.
const ACCESS_KEY: &str = "blackbox\nblackbox-front-secret-of-the-test\n";

/// The id and the secret of [`ACCESS_KEY`], for a client of the node's S3 front.
pub(crate) const FRONT_KEY: (&str, &str) = ("blackbox", "blackbox-front-secret-of-the-test");
const UPSTREAM_KEY: &str = "blackbox-upstream\nblackbox-upstream-secret-of-the-test\n";

/// The id and the secret of [`UPSTREAM_KEY`], for a request to an upstream that checks its keys
/// (SeaweedFS in the case `claims-upstream`).
pub(crate) const UPSTREAM: (&str, &str) =
    ("blackbox-upstream", "blackbox-upstream-secret-of-the-test");

/// The id and the secret of the peer key every node of a case of write-behind ownership signs
/// the peer channel with.
pub(crate) const PEER_KEY: (&str, &str) = ("blackbox-peer", "blackbox-peer-secret-of-the-test");

/// The prefix of the keys the write-behind cases open to write-behind: the policy's prefix; a
/// claimable prefix is it and one more segment (`claim_segments = 1`).
pub(crate) const WRITE_BEHIND_PREFIX: &str = "wb/";

/// The prefix of the keys of the upstream the node keeps its claims and its report under.
pub(crate) const STATE_PREFIX: &str = "state/";

/// The bucket of the server and of the cold store of every node file.
pub(crate) const BUCKET: &str = "cas";

/// The files of a node in its case's directory.
#[derive(Clone, Debug)]
pub(crate) struct Paths {
    pub dir: PathBuf,
    pub file: PathBuf,
    pub socket: PathBuf,
    /// `server.handoff_socket`, where a node of a switch hands its sockets over.
    pub handoff: PathBuf,
    pub mountpoint: PathBuf,
    pub logs: PathBuf,
    /// `local_cache.outbox.path`, of a node that writes behind.
    pub outbox: PathBuf,
    /// `local_cache.outbox.peer_key_file`, the peer key's file.
    pub peer_key_file: PathBuf,
}

impl Paths {
    /// The files of a node whose case's directory is `dir`.
    pub(crate) fn of(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            file: dir.join("node.toml"),
            socket: dir.join("provider.sock"),
            handoff: dir.join("handoff.sock"),
            mountpoint: dir.join("fs"),
            logs: dir.join("logs"),
            outbox: dir.join("outbox"),
            peer_key_file: dir.join("peer.key"),
        }
    }
}

/// The keys of a node file that the cases of the mount during an update set (`crate::during`); each
/// the node's default when it is none or false.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tuning {
    /// `fs.threads`: the node's threads that serve the mount's parked requests.
    pub fs_threads: Option<u32>,
    /// `fs.fetch_timeout`: how long a parked request waits for its fill; a READ of a served tree
    /// waits the fetch engine's wait for a store that does not answer, and then this.
    pub fetch_timeout: Option<Duration>,
    /// The `fs` interface's put directory (`[interface.params.put]`), under the prefix `cas/b/`,
    /// its stage in the case's directory.
    pub put: bool,
    /// `trees.prepare_prefetch = "none"`: a Prepare reads none of the tree's files.
    pub lazy_trees: bool,
}

/// The part of a node file of the cases of write-behind ownership: an outbox with a
/// `state_prefix`, and a policy of the prefix [`WRITE_BEHIND_PREFIX`] with `writers = "node"`, one
/// claim segment and `ack = "disk"`, over a cold store that does the conditional delete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ownership {
    /// Whether the node serves the peer channel on a loopback port of the system's choosing and
    /// asks the claimants of a key it misses (it has the peer key); otherwise it has no key and
    /// does neither.
    pub peers: bool,
}

impl Ownership {
    /// The `[local_cache.outbox]` table of the node file at `paths`, with its blank line before.
    fn outbox_table(self, paths: &Paths) -> String {
        let peers = if self.peers {
            format!(
                "peer_listen  = \"127.0.0.1:0\"\npeer_key_file = \"{}\"\n",
                paths.peer_key_file.display()
            )
        } else {
            String::new()
        };
        format!(
            "\n[local_cache.outbox]\npath         = \"{}\"\nbudget       = \"16MiB\"\nstate_prefix = \"{STATE_PREFIX}\"\n{peers}",
            paths.outbox.display()
        )
    }

    /// The policy that opens [`WRITE_BEHIND_PREFIX`] to write-behind, with its blank line before.
    fn policy() -> String {
        format!(
            "\n[[policy]]\nprefix         = \"{WRITE_BEHIND_PREFIX}\"\nwriters        = \"node\"\nclaim_segments = 1\nack            = \"disk\"\n"
        )
    }
}

/// What a node file says beyond its paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Node {
    /// The local cache's directory.
    pub cache: PathBuf,
    /// The cache's budget, in MiB.
    pub budget_mib: u64,
    /// The upstream's loopback address, `127.0.0.1:<port>`.
    pub upstream: String,
    /// `trees.max_placements`, when the case sets it; the node's default otherwise.
    pub max_placements: Option<u32>,
    /// `local_cache.write_through = true`: the node takes PUTs and sends them upstream; a bench's,
    /// a fuse case's, and a test's that writes through the node's S3 front.
    pub write_through: bool,
    /// `local_cache.max_concurrent_fills`, when the case sets it; the node's default otherwise.
    pub max_concurrent_fills: Option<u32>,
    /// Whether the node has its `fs` interface, the FUSE mount, which needs `/dev/fuse` and root,
    /// and the mount provider that answers directories under it; a node without them is its S3
    /// front over its cache, since a node file with a provider and no `fs` interface is refused.
    pub fs: bool,
    /// The port of the S3 front on the loopback; 0: a free one, which the start line names.
    pub s3_port: u16,
    /// Whether the node file names `server.handoff_socket`, so that a second instance on the same
    /// file takes the first one's sockets and mount over.
    pub handoff: bool,
    /// The user and group the mount is owned by and served to: the rig's own.
    pub uid: u32,
    pub gid: u32,
    /// The keys the cases of the mount during an update set.
    pub tuning: Tuning,
    /// The part of the cases of write-behind ownership; none for every other case.
    pub ownership: Option<Ownership>,
}

impl Node {
    /// The mount provider and the `fs` interface of the node file at `paths`, with the blank line
    /// after them; nothing for a node without them.
    fn mount_interfaces(&self, paths: &Paths) -> String {
        if !self.fs {
            return String::new();
        }
        format!(
            r#"
[[interface]]
type   = "mount-provider"
params = {{ socket = "{socket}" }}

[[interface]]
type = "fs"
[interface.params]
mountpoint   = "{mountpoint}"
runtime_dir  = "{dir}/fsrun"
client_group = "{gid}"
owner        = "{uid}:{gid}"
{fs_tuning}"#,
            socket = paths.socket.display(),
            mountpoint = paths.mountpoint.display(),
            dir = paths.dir.display(),
            uid = self.uid,
            gid = self.gid,
            fs_tuning = self.fs_tuning(paths),
        )
    }

    /// The keys of the `fs` interface the tuning sets, each line with its newline, and the put
    /// directory's table when it has one.
    fn fs_tuning(&self, paths: &Paths) -> String {
        let tuning = &self.tuning;
        let lines = [
            tuning.fs_threads.map(|n| format!("threads      = {n}")),
            (tuning.fetch_timeout).map(|t| format!("fetch_timeout = \"{}ms\"", t.as_millis())),
            tuning.put.then(|| {
                format!(
                    "[interface.params.put]\nenabled   = true\nprefixes  = [\"cas/b/\"]\nstage_dir = \"{}/put-stage\"",
                    paths.dir.display()
                )
            }),
        ];
        lines
            .into_iter()
            .flatten()
            .map(|l| format!("{l}\n"))
            .collect()
    }

    /// The lines of `[local_cache]` a bench or a test adds, each with its newline: none for a case's
    /// node.
    fn cache_tuning(&self) -> String {
        let lines = [
            (self.write_through || self.ownership.is_some())
                .then(|| "write_through = true".to_owned()),
            self.max_concurrent_fills
                .map(|n| format!("max_concurrent_fills = {n}")),
        ];
        lines
            .into_iter()
            .flatten()
            .map(|l| format!("{l}\n"))
            .collect()
    }

    /// The `handoff_socket` line of `[server]` at `paths`, with its newline; nothing for a node
    /// that does not hand over.
    fn handoff_line(&self, paths: &Paths) -> String {
        if !self.handoff {
            return String::new();
        }
        format!("handoff_socket  = \"{}\"\n", paths.handoff.display())
    }

    /// The text of the node file at `paths`.
    pub(crate) fn text(&self, paths: &Paths) -> String {
        let dir = paths.dir.display();
        let mut text = format!(
            r#"# The node file of tierstore's black-box test: a cache node of the farm's shape.
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:{port}"] }}
{mounts}
[server]
proxy_id        = "blackbox"
bucket          = "cas"
access_key_file = "{dir}/access.key"
drain_lb_wait   = "1s"
drain_deadline  = "10s"
{handoff}
[local_cache]
path   = "{cache}"
budget = "{budget}MiB"
{tuning}{outbox}
[cold_store]
kind             = "s3"
bucket           = "cas"
endpoint         = "http://{upstream}"
credentials_file = "{dir}/upstream.key"
{cold_extra}
[[policy]]
prefix = "cas/"
cache  = true
{policy}"#,
            port = self.s3_port,
            handoff = self.handoff_line(paths),
            mounts = self.mount_interfaces(paths),
            cache = self.cache.display(),
            budget = self.budget_mib,
            upstream = self.upstream,
            tuning = self.cache_tuning(),
            outbox = self
                .ownership
                .map_or_else(String::new, |own| own.outbox_table(paths)),
            cold_extra = if self.ownership.is_some() {
                "conditional_delete = true\n"
            } else {
                ""
            },
            policy = self
                .ownership
                .map_or_else(String::new, |_| Ownership::policy()),
        );
        let trees = [
            self.max_placements
                .map(|most| format!("max_placements = {most}")),
            (self.tuning.lazy_trees).then(|| "prepare_prefetch = \"none\"".to_owned()),
        ];
        let trees: Vec<String> = trees.into_iter().flatten().collect();
        if !trees.is_empty() {
            text.push_str(&format!("\n[trees]\n{}\n", trees.join("\n")));
        }
        text
    }

    /// Writes the node file and its key files at `paths`, making the case's directory and its
    /// log directory; the node file's path.
    ///
    /// # Errors
    /// A provider's socket whose path is too long to bind, or a file that cannot be written.
    pub(crate) fn write(&self, paths: &Paths) -> Result<PathBuf, String> {
        let long = paths.socket.as_os_str().len();
        if long > MOST_SOCKET_PATH {
            return Err(format!(
                "the provider's socket {} is {long} bytes, over {MOST_SOCKET_PATH}: give a shorter scratch directory",
                paths.socket.display()
            ));
        }
        std::fs::create_dir_all(&paths.logs)
            .map_err(|why| format!("{}: {why}", paths.logs.display()))?;
        secret(&paths.dir.join("access.key"), ACCESS_KEY)?;
        secret(&paths.dir.join("upstream.key"), UPSTREAM_KEY)?;
        if self.ownership.is_some_and(|own| own.peers) {
            secret(
                &paths.peer_key_file,
                &format!("{}\n{}\n", PEER_KEY.0, PEER_KEY.1),
            )?;
        }
        std::fs::write(&paths.file, self.text(paths))
            .map_err(|why| format!("{}: {why}", paths.file.display()))?;
        Ok(paths.file.clone())
    }
}

/// A free loopback port: the one a bind of port 0 was given, released. Another program may take
/// it before the node does; a port picked once for a case is the case's.
///
/// # Errors
/// The bind or the read of its address failed.
pub(crate) fn free_port() -> Result<u16, String> {
    let said = |why: std::io::Error| format!("a free loopback port: {why}");
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(said)?;
    Ok(listener.local_addr().map_err(said)?.port())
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
#[path = "config_tests.rs"]
mod tests;
