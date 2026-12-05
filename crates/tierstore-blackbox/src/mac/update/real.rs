//! The real Mac of the update check: [`RealMac`] (the Mac of the first check: programs, files, the
//! loopback upstream, the provider's socket, the tree read and the clock) with the few things the
//! update check does besides. Each of those is bounded where the Mac it runs on may not answer: a
//! GET of the node's front, and a stat or a read of the mount, are given up after `within`, since
//! a process that is stopped accepts connections and answers none, and a read through the mount of
//! a node that hangs blocks for as long as it hangs.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use hyper::Method;
use tierstore_trees_api::provider::v1::Source;

use super::Host;
use crate::mac::real::{RealMac, read_whole};
use crate::mac::{Asked, Ran};
use crate::tree::Tree;

impl Host for RealMac {
    fn ids(&self) -> (u32, u32) {
        crate::mac::Mac::ids(self)
    }

    fn run(&mut self, program: &str, args: &[&str]) -> Result<Ran, String> {
        crate::mac::Mac::run(self, program, args)
    }

    fn write(&mut self, path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
        crate::mac::Mac::write(self, path, bytes, mode)
    }

    fn read(&mut self, path: &Path) -> Result<Vec<u8>, String> {
        std::fs::read(path).map_err(|why| format!("{}: {why}", path.display()))
    }

    fn size(&mut self, path: &Path) -> Result<u64, String> {
        std::fs::metadata(path)
            .map(|meta| meta.len())
            .map_err(|why| format!("{}: {why}", path.display()))
    }

    fn remove(&mut self, path: &Path) -> Result<(), String> {
        // One naming of a failure, for the look and for the removal alike.
        let named = |why: std::io::Error| format!("{}: {why}", path.display());
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(why) if why.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(why) => return Err(named(why)),
        };
        let removed = if meta.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        removed.map_err(named)
    }

    fn make_dir(&mut self, dir: &Path) -> Result<(), String> {
        crate::mac::Mac::make_dir(self, dir)
    }

    fn is_dir(&mut self, path: &Path, within: Duration) -> bool {
        let path = path.to_owned();
        bounded(within, move || path.is_dir()).unwrap_or(false)
    }

    fn upstream(&self) -> String {
        crate::mac::Mac::upstream(self)
    }

    fn put(&mut self, bucket: &str, key: &str, bytes: &[u8]) -> Result<(), String> {
        crate::mac::Mac::put(self, bucket, key, bytes)
    }

    fn get(
        &mut self,
        address: &str,
        path: &str,
        within: Duration,
    ) -> Result<(u16, String), String> {
        let call = crate::http::call(address, Method::GET, path, Vec::new());
        // The timer is made inside the runtime: `timeout` needs the runtime's context at the call,
        // which `block_on` gives only to the future it is handed.
        match self
            .runtime
            .block_on(async { tokio::time::timeout(within, call).await })
        {
            Ok(answered) => {
                let (status, body) = answered?;
                Ok((status, String::from_utf8_lossy(&body).into_owned()))
            }
            Err(_) => Err(format!(
                "GET http://{address}{path}: no answer within {within:?}"
            )),
        }
    }

    fn prepare(&mut self, socket: &Path, source: &Source, tree: &str) -> Result<(), Asked> {
        crate::mac::Mac::prepare(self, socket, source, tree)
    }

    fn mount(&mut self, socket: &Path, source: &Source) -> Result<PathBuf, Asked> {
        crate::mac::Mac::mount(self, socket, source)
    }

    fn release(&mut self, socket: &Path, source: &Source) -> Result<(), Asked> {
        crate::mac::Mac::release(self, socket, source)
    }

    fn read_tree(&mut self, tree: &Arc<Tree>, dir: &Path, within: Duration) -> Result<(), String> {
        let named = dir.display().to_string();
        let (tree, dir) = (Arc::clone(tree), dir.to_owned());
        bounded(within, move || read_whole(&tree, &dir)).unwrap_or_else(|| {
            Err(format!(
                "the tree at {named} was not read within {within:?}"
            ))
        })
    }

    fn read_one(
        &mut self,
        tree: &Arc<Tree>,
        n: usize,
        dir: &Path,
        within: Duration,
    ) -> Result<(), String> {
        let named = format!("{}/{}", dir.display(), tree.nth_path(n));
        let (tree, dir) = (Arc::clone(tree), dir.to_owned());
        match bounded(within, move || tree.check_nth(&dir, n)) {
            Some(read) => read.map_err(|fault| fault.to_string()),
            None => Err(format!("{named} was not read within {within:?}")),
        }
    }

    fn now(&self) -> Duration {
        crate::mac::Mac::now(self)
    }

    fn pause(&mut self, span: Duration) {
        crate::mac::Mac::pause(self, span);
    }
}

/// What `work` answers when it is run on a thread of its own, or `None` when it has not answered
/// within `within`. A call on a mount that hangs does not return: the thread is left to it, and the
/// answer of the check is the bound.
fn bounded<T: Send + 'static>(
    within: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (sent, answer) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sent.send(work());
    });
    answer.recv_timeout(within).ok()
}

#[cfg(test)]
#[path = "real_tests.rs"]
mod tests;
