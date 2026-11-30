//! The node file the check installs: the farm's Mac node file (`tests/live_configs/
//! mac-build-node.toml` of the `tierstore` crate, the farm's file as it commits it) with only what
//! names the farm made the check's, so that every interface, path, account and setting the farm's
//! Macs run with is the one the release is started with:
//!
//! - `[cold_store] endpoints`: the check's upstream, one loopback address, in place of the farm's
//!   storage network;
//! - `[server] proxy_id_from_facts` (hostkeeper's facts of a farm host): a fixed `proxy_id`;
//! - `[local_cache] budget`: [`BUDGET`] in place of the farm's 200 GiB, which a runner's disk does
//!   not have; the config update sets [`UPDATED_BUDGET`], a change the node takes by the hand-over
//!   to the next image, as the farm's config packages are;
//! - the key files it names are written by the check, with keys of its own.
//!
//! What the check needs to know of the file ([`Layout`]) is read from it, so a farm file that
//! moves its mount point, its socket or its S3 front moves the check with it; a file that lacks
//! one of them is refused, naming the key.

use std::path::PathBuf;

use toml::{Table, Value};

/// The cache budget of the installed file.
pub(crate) const BUDGET: &str = "2GiB";

/// The cache budget of the file of the config update.
pub(crate) const UPDATED_BUDGET: &str = "3GiB";

/// The proxy id of the node.
pub(crate) const PROXY_ID: &str = "tierstore-cache-mac-check";

/// What the check reads from the farm's file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    /// The S3 front's address (`/readyz`, `/metricz`).
    pub front: String,
    /// The mount provider's socket.
    pub socket: PathBuf,
    /// The `fs` interface's mount point, which is the provider's root too.
    pub mountpoint: PathBuf,
    /// The key files of the S3 front: its access key and its read-only keys.
    pub keys: Vec<PathBuf>,
    /// The key file the node signs its upstream requests with.
    pub upstream_key: PathBuf,
    /// The upstream's bucket.
    pub bucket: String,
    /// The directories the node writes that the package does not make: the cache's, and the put
    /// ingest's when the file has one.
    pub dirs: Vec<PathBuf>,
}

/// The farm's file `farm` as the check installs it, with the upstream at `upstream`
/// (`127.0.0.1:<port>`) and the cache budget `budget`, and its [`Layout`].
///
/// # Errors
/// A file that is not TOML, or lacks a key the check reads or changes, naming it.
pub(crate) fn derive(farm: &str, upstream: &str, budget: &str) -> Result<(String, Layout), String> {
    let mut file: Table = farm
        .parse()
        .map_err(|why| format!("the farm's node file is not TOML: {why}"))?;
    let cold = table(&mut file, "cold_store")?;
    cold.insert(
        "endpoints".to_owned(),
        Value::Array(vec![Value::String(format!("http://{upstream}"))]),
    );
    let server = table(&mut file, "server")?;
    server.remove("proxy_id_from_facts");
    server.insert("proxy_id".to_owned(), Value::String(PROXY_ID.to_owned()));
    let cache = table(&mut file, "local_cache")?;
    cache.insert("budget".to_owned(), Value::String(budget.to_owned()));
    let layout = layout(&file)?;
    Ok((file.to_string(), layout))
}

/// The table `name` of `file`.
fn table<'a>(file: &'a mut Table, name: &str) -> Result<&'a mut Table, String> {
    file.get_mut(name)
        .and_then(Value::as_table_mut)
        .ok_or_else(|| format!("the farm's node file has no [{name}] table"))
}

/// The string at `path` (table names, then the key) of `value`.
fn text<'a>(value: &'a Value, path: &[&str]) -> Result<&'a str, String> {
    path.iter()
        .try_fold(value, |value, key| value.get(key))
        .and_then(Value::as_str)
        .ok_or_else(|| format!("the farm's node file has no {}", path.join(".")))
}

/// The `params` of the one `[[interface]]` of type `kind`.
fn params<'a>(file: &'a Table, kind: &str) -> Result<&'a Value, String> {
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

fn layout(file: &Table) -> Result<Layout, String> {
    let root = Value::Table(file.clone());
    let front = params(file, "s3")?
        .get("addresses")
        .and_then(Value::as_array)
        .and_then(|addresses| addresses.first())
        .and_then(Value::as_str)
        .ok_or("the farm's node file has no address of its s3 interface")?
        .to_owned();
    let socket = PathBuf::from(text(params(file, "mount-provider")?, &["socket"])?);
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
    let mut dirs = vec![PathBuf::from(text(&root, &["local_cache", "path"])?)];
    if let Ok(put) = text(&root, &["local_cache", "put_ingest"]) {
        dirs.push(PathBuf::from(put));
    }
    Ok(Layout {
        front,
        socket,
        mountpoint,
        keys,
        upstream_key: PathBuf::from(text(&root, &["cold_store", "credentials_file"])?),
        bucket: text(&root, &["cold_store", "bucket"])?.to_owned(),
        dirs,
    })
}

#[cfg(test)]
#[path = "node_tests.rs"]
mod tests;
