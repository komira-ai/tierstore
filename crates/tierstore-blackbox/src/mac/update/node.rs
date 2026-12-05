//! The node file of the update check: the farm's Mac node file (`FARM` of [`crate::mac`]) kept at
//! the paths a Mac has, this being a whole Mac and no job's directory, with only what names the
//! farm or needs root made the check's: the cold store's endpoint (the check's upstream), a fixed
//! `proxy_id` in place of the one hostkeeper's facts give, and a cache budget a Mac's disk has.
//! The mount provider's socket, the mount point, the fs interface's runtime directory and every
//! key file are the farm's own paths, the paths the package's job and the update hook use.
//!
//! A node whose file has no `fs` interface is the two-process layout's ([`Shape::TwoProcess`]),
//! which no release since 0.3.196 serves: the file is the farm's with that interface left out. No
//! release since 0.3.210 starts on it either (it refuses a mount provider with no `fs` interface at
//! load), so a node is never started on this file: [`super::setup`] puts it in place of the farm's
//! once the node serves.

use std::path::PathBuf;

use toml::{Table, Value};

use super::NODE_FILE;
use crate::mac::node::{BUDGET, PROXY_ID, params, table, text};

/// The shape of the node file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// The farm's file: one process serves the mount through its `fs` interface.
    WithFs,
    /// The farm's file without its `fs` interface: a mount provider and nothing that mounts.
    TwoProcess,
}

/// What the check reads of the file it writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    /// The node file itself, the job's `--config`.
    pub config: PathBuf,
    /// Every key file the file names: the S3 front's access key, its read-only keys, and the key
    /// the node signs its upstream requests with.
    pub keys: Vec<PathBuf>,
    /// The mount provider's socket.
    pub socket: PathBuf,
    /// The mount provider's mount point, which is the `fs` interface's when there is one.
    pub mountpoint: PathBuf,
    /// The upstream's bucket.
    pub bucket: String,
    /// The cache's directory.
    pub cache: PathBuf,
    /// Whether the file has an `fs` interface.
    pub fs: bool,
}

/// The farm's file `farm` as the check starts the node with it, its upstream at `upstream`
/// (`127.0.0.1:<port>`), and its [`Layout`].
///
/// # Errors
/// A file that is not TOML or lacks a key the check reads or changes: a sentence naming it.
pub(crate) fn derive(farm: &str, upstream: &str, shape: Shape) -> Result<(String, Layout), String> {
    let mut file: Table = farm.parse().map_err(|why: toml::de::Error| {
        format!("the farm's node file is not TOML: {}", why.message())
    })?;
    table(&mut file, "cold_store")?.insert(
        "endpoints".to_owned(),
        Value::Array(vec![Value::String(format!("http://{upstream}"))]),
    );
    let server = table(&mut file, "server")?;
    server.remove("proxy_id_from_facts");
    server.insert("proxy_id".to_owned(), Value::String(PROXY_ID.to_owned()));
    table(&mut file, "local_cache")?.insert("budget".to_owned(), Value::String(BUDGET.to_owned()));
    if shape == Shape::TwoProcess {
        file.get_mut("interface")
            .and_then(Value::as_array_mut)
            .into_iter()
            .for_each(|interfaces| {
                interfaces.retain(|interface| {
                    interface.get("type").and_then(Value::as_str) != Some("fs")
                });
            });
    }
    let root = Value::Table(file.clone());
    let provider = params(&file, "mount-provider")?;
    let read_only = root
        .get("server")
        .and_then(|server| server.get("read_only_key_files"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    let mut keys = vec![PathBuf::from(text(&root, &["server", "access_key_file"])?)];
    keys.extend(read_only.map(PathBuf::from));
    keys.push(PathBuf::from(text(
        &root,
        &["cold_store", "credentials_file"],
    )?));
    let layout = Layout {
        config: PathBuf::from(NODE_FILE),
        keys,
        socket: PathBuf::from(text(provider, &["socket"])?),
        mountpoint: PathBuf::from(text(provider, &["mountpoint"])?),
        bucket: text(&root, &["cold_store", "bucket"])?.to_owned(),
        cache: PathBuf::from(text(&root, &["local_cache", "path"])?),
        fs: params(&file, "fs").is_ok(),
    };
    Ok((file.to_string(), layout))
}

#[cfg(test)]
#[path = "node_tests.rs"]
mod tests;
