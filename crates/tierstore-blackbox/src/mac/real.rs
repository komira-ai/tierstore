//! The Mac the check runs on: its programs, its files, the check's loopback upstream (the S3
//! service of `objstore_s3::s3::fake`, on a runtime of its own for as long as the check runs),
//! the node's S3 front and provider socket, and the clock.

use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use hyper::Method;
use objstore_s3::s3::fake::FakeS3;

use super::{Asked, Mac, Ran};
use crate::clock::Stopwatch;
use crate::provider::{Bounds, Provider, Refusal};
use crate::tree::Tree;
use tierstore_trees_api::provider::v1::Source;

/// The real Mac.
pub(crate) struct RealMac {
    runtime: tokio::runtime::Runtime,
    upstream: FakeS3,
    began: Stopwatch,
    /// The client of the provider's socket, kept across calls as the agent keeps its connection.
    provider: Option<(PathBuf, Provider)>,
}

impl RealMac {
    /// The runtime and the upstream, started.
    ///
    /// # Errors
    /// The runtime could not be built.
    pub(crate) fn start() -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|why| format!("the runtime: {why}"))?;
        let upstream = runtime.block_on(FakeS3::start());
        Ok(Self {
            runtime,
            upstream,
            began: Stopwatch::start(),
            provider: None,
        })
    }

    /// The client of `socket`, made at its first use.
    fn provider(&mut self, socket: &Path) -> &mut Provider {
        let (path, provider) = self
            .provider
            .get_or_insert_with(|| (socket.to_owned(), Provider::new(socket, Bounds::default())));
        if path != socket {
            socket.clone_into(path);
            *provider = Provider::new(socket, Bounds::default());
        }
        provider
    }
}

/// A refusal as the agent takes it.
fn asked(refusal: &Refusal) -> Asked {
    if refusal.fails_the_start() {
        Asked::Refused(refusal.to_string())
    } else {
        Asked::Again(refusal.to_string())
    }
}

impl Mac for RealMac {
    fn is_root(&self) -> bool {
        rustix::process::geteuid().is_root()
    }

    fn run(&mut self, program: &str, args: &[&str]) -> Result<Ran, String> {
        let out = Command::new(program)
            .args(args)
            .output()
            .map_err(|why| format!("{program} could not be started: {why}"))?;
        Ok(Ran {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    fn write(&mut self, path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
        let failed = |why: std::io::Error| format!("{}: {why}", path.display());
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(failed)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(path)
            .map_err(failed)?;
        file.write_all(bytes).map_err(failed)?;
        // A file that was there keeps its mode through the open: set it.
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(failed)
    }

    fn list(&mut self, dir: &Path) -> Result<Vec<String>, String> {
        let failed = |why: std::io::Error| format!("{}: {why}", dir.display());
        let mut names = std::fs::read_dir(dir)
            .map_err(failed)?
            .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(failed)?;
        names.sort();
        Ok(names)
    }

    fn is_dir(&mut self, path: &Path) -> bool {
        path.is_dir()
    }

    fn resolve(&mut self, path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
    }

    fn upstream(&self) -> String {
        let endpoint = self.upstream.endpoint();
        endpoint
            .strip_prefix("http://")
            .unwrap_or(endpoint)
            .to_owned()
    }

    fn put(&mut self, bucket: &str, key: &str, bytes: &[u8]) -> Result<(), String> {
        let address = self.upstream();
        let path = format!("/{bucket}/{key}");
        let (status, _) = self.runtime.block_on(crate::http::call(
            &address,
            Method::PUT,
            &path,
            bytes.to_vec(),
        ))?;
        if status == 200 {
            Ok(())
        } else {
            Err(format!("PUT {path} to the upstream answered {status}"))
        }
    }

    fn get(&mut self, address: &str, path: &str) -> Result<(u16, String), String> {
        let (status, body) =
            self.runtime
                .block_on(crate::http::call(address, Method::GET, path, Vec::new()))?;
        Ok((status, String::from_utf8_lossy(&body).into_owned()))
    }

    fn prepare(&mut self, socket: &Path, source: &Source, tree: &str) -> Result<(), Asked> {
        let runtime = self.runtime.handle().clone();
        let provider = self.provider(socket);
        runtime
            .block_on(provider.prepare(source, tree))
            .map_err(|refusal| asked(&refusal))
    }

    fn mount(&mut self, socket: &Path, source: &Source) -> Result<PathBuf, Asked> {
        let runtime = self.runtime.handle().clone();
        let provider = self.provider(socket);
        runtime
            .block_on(provider.mount(source))
            .map_err(|refusal| asked(&refusal))
    }

    fn release(&mut self, socket: &Path, source: &Source) -> Result<(), Asked> {
        let runtime = self.runtime.handle().clone();
        let provider = self.provider(socket);
        runtime
            .block_on(provider.release(source))
            .map_err(|refusal| asked(&refusal))
    }

    fn read_tree(&mut self, tree: &Tree, dir: &Path) -> Result<(), String> {
        tree.check_listing(dir)
            .and_then(|()| tree.check(dir))
            .map_err(|fault| format!("the tree at {}: {fault}", dir.display()))
    }

    fn now(&self) -> Duration {
        self.began.elapsed()
    }

    fn pause(&mut self, span: Duration) {
        std::thread::sleep(span);
    }
}

#[cfg(test)]
#[path = "real_tests.rs"]
mod tests;
