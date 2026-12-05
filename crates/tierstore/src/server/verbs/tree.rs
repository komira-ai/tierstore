//! The verb `tierstore tree`: the trees of the node's store (`docs/design/trees-for-users.md`).
//!
//! ```text
//! tierstore tree put [--config <node file>] [--key-file <key file>] [--ttl <duration>] <dir>
//! ```
//!
//! `tree put` makes a tree of the folder `<dir>` ([`tree_from_folder`]) and writes it to the
//! node's store through the node's own S3 front ([`tree_put`](super::tree_put)): the first
//! address of the node file's `s3` interface (a wildcard address is reached on loopback), the
//! bucket `server.bucket`, signed for `server.region` with the key of `--key-file`, by default the
//! node's own key, `server.access_key_file`. Its keys are under the folder of the file's
//! `[content_addressed]` table. The node file is `--config`, by default the package's:
//! `/etc/tierstore/config.toml` on Linux, `/usr/local/tierstore/etc/tierstore.toml` on macOS. A
//! front that serves HTTPS is refused: the put sends plain HTTP to the local node.
//!
//! On standard output it prints the tree's id alone. On standard error it says, when the tree
//! passes a default of the `[trees]` limits a node holds a tree to at its mount (`max_entries`,
//! `max_depth`, `max_dir_entries`, `max_bytes`), which one, and then one line: the files, the
//! folders below the root and the bytes of the files, the packs and whole objects of the tree,
//! what this run uploaded (packs, whole files, the list and the manifest; not the root), and until
//! when the tree is kept (`kept until deleted`, or `kept until <UTC time>` with `--ttl`).
//!
//! The exit status is 0 when the tree is in the store, 2 for a command line the verb cannot read,
//! and 1 for every other failure, with one line on standard error naming the path or the key and
//! the cause.

use std::ffi::OsString;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use objstore_s3::Capabilities;
use objstore_s3::s3::{Addressing, Credentials, S3Config, S3Store, S3Tuning};

use super::parsed;
use super::tree_put::{Done, Expiry, Sender};
use crate::server::config::{Host, PerRun, Settings};
use crate::server::config_load::content::content_addressed_of;
use crate::server::config_load::load;
use crate::server::front::FrontSettings;
use crate::server::keys::read_credentials;
use crate::server::local_cache::trees::TreesConfig;
use crate::server::scoped::ScopedKey;
use crate::server::time::utc_seconds;
use crate::{
    Clock, ContentAddressed, FolderTree, ObjectKind, Sleeper, SystemClock, TokioSleeper,
    TreeLimits, TreeListV2, TreeListV2Error, tree_from_folder,
};

/// The name of the verb.
pub(super) const VERB: &str = "tree";

/// The node file of the package, which `--config` names by default.
#[cfg(not(target_os = "macos"))]
const DEFAULT_CONFIG: &str = "/etc/tierstore/config.toml";
/// The node file of the package, which `--config` names by default.
#[cfg(target_os = "macos")]
const DEFAULT_CONFIG: &str = "/usr/local/tierstore/etc/tierstore.toml";

/// How long the put waits for a connection to the front.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a request to the front may take, besides the time its body may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// The slowest rate, in bytes a second, at which a body may reach the front.
const MIN_BODY_RATE: u64 = 1 << 20;

/// The limits a check of the list with one limit leaves out: none.
const UNBOUNDED: TreeLimits = TreeLimits {
    max_entries: u64::MAX,
    max_depth: usize::MAX,
    max_dir_entries: usize::MAX,
};

/// The arguments of the verb.
#[derive(Debug, Parser)]
#[command(about = "The trees of the node's store: a folder put as a tree, named by its id")]
pub(super) struct Args {
    #[command(subcommand)]
    command: Command,
}

/// What is done with trees.
#[derive(Debug, Subcommand)]
enum Command {
    /// Put the folder into the node's store as a tree, through the node's S3 front, and print the tree's id.
    Put(PutArgs),
}

// The arguments of `tree put` (a plain comment: the variant's doc is the subcommand's help).
#[derive(Debug, clap::Args)]
struct PutArgs {
    /// The node's configuration file, whose `s3` interface, `[server]` bucket, region and key and `[content_addressed]` folder the put uses; by default /etc/tierstore/config.toml on Linux and /usr/local/tierstore/etc/tierstore.toml on macOS.
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    /// The key file the requests are signed with, in place of the node's own key (`server.access_key_file`): a scoped key needs to read and write the folder.
    #[arg(long, value_name = "PATH")]
    key_file: Option<PathBuf>,
    /// How long the tree is kept: a number and s, m, h or d, as in 7d; without it the tree is kept until it is deleted.
    #[arg(long, value_name = "DURATION", value_parser = parse_ttl)]
    ttl: Option<Duration>,
    /// The folder to put; links in it are kept as links and not followed.
    #[arg(value_name = "DIR")]
    dir: PathBuf,
}

/// A time to live: a whole number above 0 of `s`, `m`, `h` or `d`, such as `30m` or `7d`.
pub(super) fn parse_ttl(text: &str) -> Result<Duration, String> {
    let bad = || {
        format!("{text:?} is not a time to live; use a number above 0 and s, m, h or d, as in 7d")
    };
    let unit_at = text.find(|c: char| !c.is_ascii_digit()).ok_or_else(bad)?;
    let (digits, unit) = text.split_at(unit_at);
    let count: u64 = digits.parse().map_err(|_| bad())?;
    let secs = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => return Err(bad()),
    };
    match count.checked_mul(secs) {
        Some(total) if total > 0 => Ok(Duration::from_secs(total)),
        _ => Err(bad()),
    }
}

/// The limits of `[trees]` a node holds a tree to at its mount, which a put warns of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Limits {
    /// `trees.max_entries`.
    pub max_entries: u64,
    /// `trees.max_depth`.
    pub max_depth: usize,
    /// `trees.max_dir_entries`.
    pub max_dir_entries: usize,
    /// `trees.max_bytes`.
    pub max_bytes: u64,
}

impl Default for Limits {
    /// The defaults of `[trees]`.
    fn default() -> Self {
        let trees = TreesConfig::default();
        Self {
            max_entries: trees.max_entries,
            max_depth: trees.max_depth,
            max_dir_entries: trees.max_dir_entries,
            max_bytes: trees.max_bytes,
        }
    }
}

/// What a tree holds: its files, its folders below the root, and the bytes of its files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Shape {
    /// The files, an empty one included.
    pub files: usize,
    /// The folders below the root.
    pub folders: usize,
    /// The bytes of the files, a copy counted again.
    pub bytes: u64,
}

/// The shape of the tree whose version 2 list is `list`.
///
/// # Errors
/// A list the reader refuses.
pub(super) fn shape(list: &[u8]) -> Result<Shape, TreeListV2Error> {
    let built = TreeListV2::open(list)?.build(&UNBOUNDED, |_| {})?;
    Ok(Shape {
        files: built.files.len(),
        folders: built.records.len().saturating_sub(1),
        bytes: built.files.iter().map(|file| file.size).sum(),
    })
}

/// What the tree whose version 2 list is `list` and whose shape is `shape` passes of `limits`:
/// one line each, naming the key of the limit.
pub(super) fn passed(list: &[u8], shape: &Shape, limits: &Limits) -> Vec<String> {
    let checks = [
        (
            "trees.max_entries",
            limits.max_entries.to_string(),
            TreeLimits {
                max_entries: limits.max_entries,
                ..UNBOUNDED
            },
        ),
        (
            "trees.max_depth",
            limits.max_depth.to_string(),
            TreeLimits {
                max_depth: limits.max_depth,
                ..UNBOUNDED
            },
        ),
        (
            "trees.max_dir_entries",
            limits.max_dir_entries.to_string(),
            TreeLimits {
                max_dir_entries: limits.max_dir_entries,
                ..UNBOUNDED
            },
        ),
    ];
    let mut over = Vec::new();
    for (key, value, one) in checks {
        let checked = TreeListV2::open(list).and_then(|tree| tree.check(&one, |_| {}).map(drop));
        if let Err(why) = checked {
            over.push(format!(
                "the tree passes the [trees] limit {key} = {value}: {why}; a node that keeps that limit refuses to mount it"
            ));
        }
    }
    if shape.bytes > limits.max_bytes {
        over.push(format!(
            "the tree passes the [trees] limit trees.max_bytes = {}: its files are {} bytes; a node that keeps that limit refuses to mount it",
            limits.max_bytes, shape.bytes
        ));
    }
    over
}

/// The line a put says on standard error when it is done.
pub(super) fn report(shape: &Shape, tree: &FolderTree, done: &Done) -> String {
    let packs = tree
        .objects
        .iter()
        .filter(|object| object.kind == ObjectKind::Pack)
        .count();
    let whole = tree.objects.len() - packs;
    let kept = match done.expiry {
        Expiry::Never => "deleted".to_owned(),
        Expiry::At(millis) => utc_seconds(millis),
    };
    format!(
        "files {}, folders {}, bytes {}, packs {packs}, whole objects {whole}, uploaded {} bytes in {} objects, kept until {kept}",
        shape.files, shape.folders, shape.bytes, done.bytes, done.objects
    )
}

/// The node file `--config` names, by default the package's.
pub(super) fn config_path(flag: Option<PathBuf>) -> PathBuf {
    flag.unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG))
}

/// The S3 front of a node file's settings.
pub(super) fn front_settings(settings: Settings) -> FrontSettings {
    match settings {
        Settings::Storage(cli) => cli.front(),
        Settings::Cache(cache) => cache.front,
        Settings::Combined(combined) => combined.node.front(),
        Settings::Cold(cold) => cold.front,
    }
}

/// `addr`, or the loopback address of its family when it is a wildcard.
pub(super) fn loopback(addr: SocketAddr) -> SocketAddr {
    if !addr.ip().is_unspecified() {
        return addr;
    }
    let ip: IpAddr = if addr.is_ipv4() {
        Ipv4Addr::LOCALHOST.into()
    } else {
        Ipv6Addr::LOCALHOST.into()
    };
    SocketAddr::new(ip, addr.port())
}

/// The id and secret of the key file `path`, which `flag` names: a key file of the front (two
/// lines, or JSON with the id and the secret alone), or a scoped key file.
///
/// # Errors
/// The file is neither; the refusal is that of a key file of the front.
fn credentials(flag: &str, path: &Path) -> Result<(String, String), String> {
    read_credentials(flag, path).or_else(|plain| {
        ScopedKey::from_file(flag, path)
            .map(|key| (key.id().to_owned(), key.secret().to_owned()))
            .map_err(|_| plain)
    })
}

/// What a put reads of the node file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Node {
    /// The address of the S3 front.
    pub at: SocketAddr,
    /// `server.bucket`.
    pub bucket: String,
    /// `server.region`.
    pub region: String,
    /// `server.access_key_file`.
    pub key_file: PathBuf,
    /// The private folder, `[content_addressed]`.
    pub folder: ContentAddressed,
}

impl Node {
    /// What the node file at `path` says.
    ///
    /// # Errors
    /// The file cannot be read, does not load, or its S3 front serves HTTPS.
    pub(super) fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|why| format!("{}: cannot read: {why}", path.display()))?;
        let folder =
            content_addressed_of(&text).map_err(|why| format!("{}: {why}", path.display()))?;
        let per_run = PerRun {
            drain_lb_wait: None,
            drain_deadline: None,
            state_dir: None,
            host: Host::SYSTEM,
        };
        let front = front_settings(load(path, per_run).map_err(|why| why.to_string())?);
        if front.tls.tls_cert.is_some() {
            return Err(format!(
                "{}: the s3 interface serves HTTPS (server.tls_cert_file), and tree put sends plain HTTP to the local node",
                path.display()
            ));
        }
        let at = front
            .listen
            .first()
            .copied()
            .map(loopback)
            .ok_or_else(|| format!("{}: the file has no s3 interface", path.display()))?;
        Ok(Self {
            at,
            bucket: front.bucket,
            region: front.region,
            key_file: front.access_key_file,
            folder,
        })
    }

    /// A client of the front, signing with the key of `key_file` (none: the node's own), and
    /// cutting its writes as `tuning` says.
    ///
    /// # Errors
    /// The key file cannot be read or is not a key, or the client cannot be made.
    pub(super) fn store(
        &self,
        key_file: Option<&Path>,
        tuning: S3Tuning,
    ) -> Result<S3Store, String> {
        let (flag, path) = match key_file {
            Some(path) => ("--key-file", path),
            None => ("server.access_key_file", self.key_file.as_path()),
        };
        let (id, secret) = credentials(flag, path)?;
        let config = S3Config {
            endpoint: format!("http://{}", self.at),
            region: self.region.clone(),
            bucket: self.bucket.clone(),
            addressing: Addressing::Auto,
            ca_pem: None,
            credentials: Credentials::new(id, secret),
            capabilities: Capabilities {
                conditional_put: true,
                object_lock: false,
            },
            connect_timeout: CONNECT_TIMEOUT,
            request_timeout: REQUEST_TIMEOUT,
            min_body_rate: NonZeroU64::new(MIN_BODY_RATE),
        };
        S3Store::new_tuned(config, tuning).map_err(|why| format!("the S3 client: {why}"))
    }
}

/// What the put is run with besides its arguments: its clock, its waits, the limits it warns of
/// and how its client cuts a write.
pub(super) struct Knobs<'k> {
    /// The clock of the tries and of the root's time.
    pub clock: &'k dyn Clock,
    /// The waits between tries.
    pub sleeper: &'k dyn Sleeper,
    /// The limits the put warns of.
    pub limits: Limits,
    /// How the client cuts a write into requests.
    pub tuning: S3Tuning,
}

/// The put the arguments ask for: what it says on `out` and `err`, or why it failed.
fn put(
    args: &PutArgs,
    out: &mut dyn Write,
    err: &mut dyn Write,
    knobs: &Knobs<'_>,
) -> Result<(), String> {
    let node = Node::read(&config_path(args.config.clone()))?;
    let tree = tree_from_folder(&args.dir, &node.folder).map_err(|why| why.to_string())?;
    let shape = shape(&tree.list).map_err(|why| format!("the tree's list: {why}"))?;
    let output = |why: std::io::Error| format!("writing the output: {why}");
    for warning in passed(&tree.list, &shape, &knobs.limits) {
        writeln!(err, "tierstore tree put: warning: {warning}").map_err(output)?;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|why| format!("starting the runtime: {why}"))?;
    let done = runtime.block_on(async {
        let store = node.store(args.key_file.as_deref(), knobs.tuning)?;
        let sender = Sender {
            store: &store,
            clock: knobs.clock,
            sleeper: knobs.sleeper,
            folder: &node.folder,
        };
        sender
            .put(&args.dir, &tree, args.ttl)
            .await
            .map_err(|why| why.to_string())
    })?;
    writeln!(out, "{}", tree.id).map_err(output)?;
    writeln!(err, "{}", report(&shape, &tree, &done)).map_err(output)?;
    Ok(())
}

/// The exit status of `tierstore tree <args>`, run with `knobs`.
pub(super) fn run_with(
    args: &[OsString],
    out: &mut dyn Write,
    err: &mut dyn Write,
    knobs: &Knobs<'_>,
) -> ExitCode {
    let args = match parsed::<Args>(VERB, args, out, err) {
        Ok(args) => args,
        Err(status) => return status,
    };
    let Command::Put(put_args) = args.command;
    match put(&put_args, out, err, knobs) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            let _ = writeln!(err, "tierstore tree put: {why}");
            ExitCode::from(1)
        }
    }
}

/// The exit status of `tierstore tree <args>`: the machine's clock and waits, the default limits
/// and the client's default cuts.
pub(super) fn run(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> ExitCode {
    let knobs = Knobs {
        clock: &SystemClock,
        sleeper: &TokioSleeper,
        limits: Limits::default(),
        tuning: S3Tuning::default(),
    };
    run_with(args, out, err, &knobs)
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;
