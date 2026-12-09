//! The node file the check starts the release with: the farm's Mac node file (`tests/live_configs/
//! mac-build-node.toml` of the `tierstore` crate, the farm's file as it commits it) moved below the
//! check's directory, with only what names the farm or needs root made the check's, so that every
//! interface, setting and the shape of every path the farm's Macs run with is the one the release
//! is started with:
//!
//! - every path below `/usr/local/tierstore/` moves below the check's directory (`<dir>/etc/...`,
//!   `<dir>/cache/...`), and the mount point (`/private/var/tierstore/fs`, of the `fs` interface
//!   and of the mount provider) to `<dir>/mnt`: a black-box job mounts and binds Unix sockets only
//!   below its own directory;
//! - the two Unix sockets' places are shortened, the provider's socket to `<dir>/p.sock` and the
//!   `fs` interface's runtime directory (whose `control.sock` is the other) to `<dir>/f`: the path
//!   of a Unix socket is at most [`MOST_SOCKET_PATH`] bytes, and the job's directory is the farm's;
//! - the S3 front and the NFS front listen on loopback ports of the system's choosing
//!   (`127.0.0.1:0`), since every job of a Mac shares its loopback, and the farm's own node there
//!   holds the farm's ports; the node's start line names the front's;
//! - `[cold_store] endpoints`: the check's upstream, one loopback address, in place of the farm's
//!   storage network;
//! - `[server] proxy_id_from_facts` (hostkeeper's facts of a farm host): a fixed `proxy_id`;
//! - `[server] max_connections` and `header_timeout`: [`MAX_CONNECTIONS`] and [`HEADER_TIMEOUT`],
//!   so that the S3 front takes, and keeps open while they are idle, the connections the check
//!   holds to make the node hold more descriptors than macOS starts a program with
//!   (`descriptors.rs`); the farm's file has the defaults, 8192 and 60 s;
//! - the `fs` interface's `owner` and `client_group`, the farm's account `_tierstore`: the job's
//!   own account, by its ids;
//! - `[local_cache] budget`: [`BUDGET`] in place of the farm's 200 GiB, which a job's disk does not
//!   have; the config update sets [`UPDATED_BUDGET`], a change the node takes by the hand-over to
//!   the next image, as the farm's config packages are.
//!
//! A path the file names that the check does not move below its directory is refused, naming it,
//! so that a farm file that grows a path fails the check rather than send the node outside the
//! job's directory. What the check needs to know of the file ([`Layout`]) is read from it.

use std::path::{Path, PathBuf};

use toml::{Table, Value};

/// The cache budget of the file the node starts with.
pub(crate) const BUDGET: &str = "2GiB";

/// The cache budget of the file of the config update.
pub(crate) const UPDATED_BUDGET: &str = "3GiB";

/// The cache budget of the file of the config update under load.
pub(crate) const LOADED_BUDGET: &str = "4GiB";

/// The proxy id of the node.
pub(crate) const PROXY_ID: &str = "tierstore-cache-mac-check";

/// The most connections of the node's S3 front open at once: more than the check holds.
pub(crate) const MAX_CONNECTIONS: i64 = 16384;

/// How long a connection of the node's S3 front may stay idle: longer than the step that holds
/// them takes (the most `server.header_timeout` takes).
pub(crate) const HEADER_TIMEOUT: &str = "1h";

/// Where the farm's file puts the node's own files.
const FARM_FILES: &str = "/usr/local/tierstore/";

/// The farm's mount point.
const FARM_MOUNT: &str = "/private/var/tierstore/fs";

/// The longest path of a Unix socket tierstore takes (`config_handoff.rs` of the `tierstore`
/// crate: macOS's `sun_path` less its terminating zero).
pub(crate) const MOST_SOCKET_PATH: usize = 103;

/// The name of the `fs` interface's control socket in its runtime directory.
const CONTROL_SOCKET: &str = "control.sock";

/// What the check reads from the file it writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    /// The node file itself, the node's `--config`.
    pub config: PathBuf,
    /// The directory of the node's standard output and error.
    pub logs: PathBuf,
    /// The mount provider's socket.
    pub socket: PathBuf,
    /// The `fs` interface's mount point, which is the provider's root too.
    pub mountpoint: PathBuf,
    /// The `fs` interface's runtime directory.
    pub runtime: PathBuf,
    /// Every key file the file names: the S3 front's access key, its read-only keys, and the key
    /// the node signs its upstream requests with.
    pub keys: Vec<PathBuf>,
    /// The upstream's bucket.
    pub bucket: String,
    /// The directories the node needs before it starts, in the order they are made: the mount
    /// point, the runtime directory, the cache's, and the put ingest's when the file has one.
    pub dirs: Vec<PathBuf>,
}

/// The node's files in `dir`.
pub(crate) struct Place<'a> {
    /// The check's directory, below which every path goes.
    pub dir: &'a Path,
    /// The upstream's address, `127.0.0.1:<port>`.
    pub upstream: &'a str,
    /// The job's account: its user and group ids.
    pub ids: (u32, u32),
}

/// The farm's file `farm` as the check starts the node with it at `place`, with the cache budget
/// `budget`, and its [`Layout`].
///
/// # Errors
/// A file that is not TOML, lacks a key the check reads or changes, names a path the check does
/// not move, or whose sockets would be longer than [`MOST_SOCKET_PATH`]: a sentence naming it.
pub(crate) fn derive(
    farm: &str,
    place: &Place<'_>,
    budget: &str,
) -> Result<(String, Layout), String> {
    let dir = place.dir;
    let mut file: Table = farm.parse().map_err(|why: toml::de::Error| {
        format!("the farm's node file is not TOML: {}", why.message())
    })?;
    let cold = table(&mut file, "cold_store")?;
    cold.insert(
        "endpoints".to_owned(),
        Value::Array(vec![Value::String(format!("http://{}", place.upstream))]),
    );
    let server = table(&mut file, "server")?;
    server.remove("proxy_id_from_facts");
    server.insert("proxy_id".to_owned(), Value::String(PROXY_ID.to_owned()));
    server.insert(
        "max_connections".to_owned(),
        Value::Integer(MAX_CONNECTIONS),
    );
    server.insert(
        "header_timeout".to_owned(),
        Value::String(HEADER_TIMEOUT.to_owned()),
    );
    let cache = table(&mut file, "local_cache")?;
    cache.insert("budget".to_owned(), Value::String(budget.to_owned()));
    for (_, value) in file.iter_mut() {
        move_paths(value, dir);
    }
    let socket = dir.join("p.sock");
    let runtime = dir.join("f");
    let (uid, gid) = place.ids;
    for interface in interfaces(&mut file) {
        let kind = interface
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let Some(params) = interface.get_mut("params").and_then(Value::as_table_mut) else {
            continue;
        };
        match kind.as_deref() {
            Some("s3") => {
                params.insert("addresses".to_owned(), strings(&["127.0.0.1:0"]));
            }
            Some("mount-provider") => {
                params.insert("socket".to_owned(), path_value(&socket));
            }
            Some("fs") => {
                params.insert("runtime_dir".to_owned(), path_value(&runtime));
                params.insert("owner".to_owned(), Value::String(format!("{uid}:{gid}")));
                params.insert("client_group".to_owned(), Value::String(gid.to_string()));
                if let Some(nfs) = params.get_mut("nfs").and_then(Value::as_table_mut) {
                    nfs.insert("listen".to_owned(), Value::String("127.0.0.1:0".to_owned()));
                }
            }
            _ => {}
        }
    }
    let layout = layout(&file, dir, socket, runtime.clone())?;
    if let Some((key, path)) = outside(&Value::Table(file.clone()), dir, "") {
        return Err(format!(
            "the farm's node file names {path} at {key}, which the check does not move below {}",
            dir.display()
        ));
    }
    for socket in [&layout.socket, &runtime.join(CONTROL_SOCKET)] {
        let length = socket.as_os_str().len();
        if length > MOST_SOCKET_PATH {
            return Err(format!(
                "the socket {} is {length} bytes, more than the {MOST_SOCKET_PATH} of a Unix socket's path: the job's directory is too long",
                socket.display()
            ));
        }
    }
    Ok((file.to_string(), layout))
}

/// The node file `text` (as [`derive`] made it) with the mount point of its `fs` interface and of
/// its mount provider set to `point`, a directory outside the check's directory that the node
/// does not write below (it makes the mount point only where it is not a directory yet), and
/// its [`Layout`] `layout` with that mount point, and without it among the directories the check
/// makes.
///
/// # Errors
/// A file that is not TOML or has no such interface: a sentence naming it.
pub(crate) fn with_mount_point(
    text: &str,
    layout: &Layout,
    point: &Path,
) -> Result<(String, Layout), String> {
    let mut file: Table = text
        .parse()
        .map_err(|why: toml::de::Error| format!("the node file is not TOML: {}", why.message()))?;
    let mut moved = 0;
    for interface in interfaces(&mut file) {
        let kind = interface.get("type").and_then(Value::as_str);
        if !matches!(kind, Some("fs" | "mount-provider")) {
            continue;
        }
        if let Some(params) = interface.get_mut("params").and_then(Value::as_table_mut) {
            params.insert("mountpoint".to_owned(), path_value(point));
            moved += 1;
        }
    }
    if moved != 2 {
        return Err(
            "the node file has no [[interface]] of type \"fs\" and \"mount-provider\" with params"
                .to_owned(),
        );
    }
    let mut layout = layout.clone();
    let was = std::mem::replace(&mut layout.mountpoint, point.to_owned());
    layout.dirs.retain(|dir| *dir != was);
    Ok((file.to_string(), layout))
}

/// `path` as a TOML string.
fn path_value(path: &Path) -> Value {
    Value::String(path.display().to_string())
}

/// `texts` as a TOML array of strings.
pub(crate) fn strings(texts: &[&str]) -> Value {
    Value::Array(
        texts
            .iter()
            .map(|text| Value::String((*text).to_owned()))
            .collect(),
    )
}

/// The `[[interface]]` tables of `file`.
fn interfaces(file: &mut Table) -> impl Iterator<Item = &mut Table> {
    file.get_mut("interface")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(Value::as_table_mut)
}

/// Every string of `value` that is a path of the farm's moved below `dir`.
fn move_paths(value: &mut Value, dir: &Path) {
    match value {
        Value::String(text) => {
            if text == FARM_MOUNT {
                *text = dir.join("mnt").display().to_string();
            } else if let Some(rest) = text.strip_prefix(FARM_FILES) {
                *text = dir.join(rest).display().to_string();
            }
        }
        Value::Array(values) => values.iter_mut().for_each(|value| move_paths(value, dir)),
        Value::Table(table) => table
            .iter_mut()
            .for_each(|(_, value)| move_paths(value, dir)),
        _ => {}
    }
}

/// The first absolute path of `value` that is not below `dir`, with the key it is at.
fn outside(value: &Value, dir: &Path, key: &str) -> Option<(String, String)> {
    match value {
        Value::String(text) if text.starts_with('/') && !Path::new(text).starts_with(dir) => {
            Some((key.to_owned(), text.clone()))
        }
        Value::Array(values) => values
            .iter()
            .enumerate()
            .find_map(|(n, value)| outside(value, dir, &format!("{key}[{n}]"))),
        Value::Table(table) => table.iter().find_map(|(name, value)| {
            let key = if key.is_empty() {
                name.clone()
            } else {
                format!("{key}.{name}")
            };
            outside(value, dir, &key)
        }),
        _ => None,
    }
}

/// The table `name` of `file`.
pub(crate) fn table<'a>(file: &'a mut Table, name: &str) -> Result<&'a mut Table, String> {
    file.get_mut(name)
        .and_then(Value::as_table_mut)
        .ok_or_else(|| format!("the farm's node file has no [{name}] table"))
}

/// The string at `path` (table names, then the key) of `value`.
pub(crate) fn text<'a>(value: &'a Value, path: &[&str]) -> Result<&'a str, String> {
    path.iter()
        .try_fold(value, |value, key| value.get(key))
        .and_then(Value::as_str)
        .ok_or_else(|| format!("the farm's node file has no {}", path.join(".")))
}

/// The `params` of the one `[[interface]]` of type `kind`.
pub(crate) fn params<'a>(file: &'a Table, kind: &str) -> Result<&'a Value, String> {
    file.get("interface")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|interface| interface.get("type").and_then(Value::as_str) == Some(kind))
        .and_then(|interface| interface.get("params"))
        .ok_or_else(|| {
            format!("the farm's node file has no [[interface]] of type {kind:?} with params")
        })
}

/// The layout of `file`, moved below `dir`, whose provider socket is `socket` and whose `fs`
/// interface's runtime directory is `runtime`.
fn layout(file: &Table, dir: &Path, socket: PathBuf, runtime: PathBuf) -> Result<Layout, String> {
    let root = Value::Table(file.clone());
    params(file, "s3")?;
    params(file, "mount-provider")?;
    let mountpoint = PathBuf::from(text(params(file, "fs")?, &["mountpoint"])?);
    let mut keys = vec![PathBuf::from(text(&root, &["server", "access_key_file"])?)];
    for key in root
        .get("server")
        .and_then(|server| server.get("read_only_key_files"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let key = key.as_str().ok_or(
            "the farm's node file has a server.read_only_key_files entry that is not a path",
        )?;
        keys.push(PathBuf::from(key));
    }
    keys.push(PathBuf::from(text(
        &root,
        &["cold_store", "credentials_file"],
    )?));
    let mut dirs = vec![
        mountpoint.clone(),
        runtime.clone(),
        PathBuf::from(text(&root, &["local_cache", "path"])?),
    ];
    if let Ok(put) = text(&root, &["local_cache", "put_ingest"]) {
        dirs.push(PathBuf::from(put));
    }
    Ok(Layout {
        config: dir.join("etc").join("tierstore.toml"),
        logs: dir.join("log"),
        socket,
        mountpoint,
        runtime,
        keys,
        bucket: text(&root, &["cold_store", "bucket"])?.to_owned(),
        dirs,
    })
}

#[cfg(test)]
#[path = "node_tests.rs"]
mod tests;
