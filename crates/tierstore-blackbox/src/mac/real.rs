//! The Mac the check runs on: its programs, its files, the check's loopback upstream (the S3
//! service of `objstore_s3::s3::fake`, on a runtime of its own for as long as the check runs),
//! the node's process, S3 front and provider socket, and the clock.

use std::fs::File;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use hyper::Method;
use objstore_s3::s3::fake::FakeS3;
use rustix::io::fcntl_dupfd_cloexec;
use rustix::process::{Pid, Resource, Rlimit, getrlimit, kill_process, setrlimit};

use super::{Asked, Exit, Mac, Ran, Reads, Signal, Started};
use crate::clock::Stopwatch;
use crate::provider::{Bounds, Provider, Refusal};
use crate::start_line::copy;
use crate::tree::Tree;
use tierstore_trees_api::provider::v1::Source;

/// The real Mac.
pub(crate) struct RealMac {
    /// The runtime of the upstream and of the calls of the check ([`crate::mac::update`] makes
    /// its own GETs on it).
    pub(super) runtime: tokio::runtime::Runtime,
    upstream: FakeS3,
    began: Stopwatch,
    /// The client of the provider's socket, kept across calls as the agent keeps its connection.
    provider: Option<(PathBuf, Provider)>,
    /// The node's process, once started.
    node: Option<Child>,
    /// The readers of the trees, while they read.
    readers: Option<Readers>,
    /// The connections [`Mac::hold_connections`] holds.
    held: Vec<OwnedFd>,
}

/// The soft limit of descriptors the check raises its own to, as far as its hard limit lets it,
/// before it starts the node, which takes it over (the launchd job of the package gives the node
/// a million, `NumberOfFiles`): room for the connections the check holds, at numbers of
/// [`HELD_FROM`] and above, and for the node's descriptors of them.
pub(super) const FILES: u64 = 32768;

/// The lowest number of a descriptor of a held connection: macOS's `OPEN_MAX`, from which it
/// refuses a program's descriptors (`posix_spawn_file_actions_adddup2`), so that the check's own
/// programs are started with the low numbers the held connections leave free.
pub(super) const HELD_FROM: i32 = 10240;

/// The bound on the connect of one held connection.
const CONNECT_WITHIN: Duration = Duration::from_secs(10);

/// The descriptor limit `was` raised to [`FILES`], as far as its hard limit lets it; a soft
/// limit above that, or none, is kept.
pub(super) fn raised(was: Rlimit) -> Rlimit {
    let want = was.maximum.map_or(FILES, |most| most.min(FILES));
    Rlimit {
        current: was.current.map(|now| now.max(want)),
        maximum: was.maximum,
    }
}

/// The pause of a reader after a pass that failed, so that a reader of a mount that is gone does
/// not spin: the passes are counted, never timed.
const AFTER_A_FAILED_PASS: Duration = Duration::from_millis(100);

/// Readers that read on threads of their own: what stops them, and what they read.
struct Readers {
    stop: Arc<AtomicBool>,
    reads: Arc<Mutex<Reads>>,
}

impl Readers {
    /// What they read so far.
    fn reads(&self) -> Reads {
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// The reader `n`: passes over `trees`, from its `n`th on, until `stop`, each counted in `reads`.
fn read_until(n: usize, trees: &[(Tree, PathBuf)], stop: &AtomicBool, reads: &Mutex<Reads>) {
    while !stop.load(Ordering::SeqCst) {
        let fault = (0..trees.len()).find_map(|k| {
            let (tree, dir) = &trees[(n + k) % trees.len()];
            tree.check_listing(dir)
                .and_then(|()| tree.check(dir))
                .err()
                .map(|fault| format!("the tree at {}: {fault}", dir.display()))
        });
        let failed = fault.is_some();
        {
            let mut reads = reads.lock().unwrap_or_else(PoisonError::into_inner);
            reads.passes[n] += 1;
            match fault {
                None => reads.clean[n] += 1,
                Some(why) => {
                    reads.clean[n] = 0;
                    reads.failed += 1;
                    reads.first_failure.get_or_insert(why);
                }
            }
        }
        if failed {
            std::thread::sleep(AFTER_A_FAILED_PASS);
        }
    }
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
        // A limit that cannot be raised is said by the step that needs it: its connections fail.
        let _ = setrlimit(Resource::Nofile, raised(getrlimit(Resource::Nofile)));
        Ok(Self {
            runtime,
            upstream,
            began: Stopwatch::start(),
            provider: None,
            node: None,
            readers: None,
            held: Vec::new(),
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

impl Drop for RealMac {
    /// A node still running when the check ends is killed: the job ends with no process of it.
    /// Readers still reading are stopped.
    fn drop(&mut self) {
        let _ = self.stop_readers();
        if let Some(child) = &mut self.node
            && matches!(child.try_wait(), Ok(None))
        {
            let _ = child.kill();
            let _ = child.wait();
        }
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

/// How a process ended, from its status.
fn exit_of(status: ExitStatus) -> Exit {
    // Unix gives a status or a signal, never neither.
    status
        .code()
        .map_or_else(|| Exit::Signal(status.signal().unwrap_or(0)), Exit::Code)
}

/// The first line of the file `path`, for a message: `: <line>`, or nothing.
fn first_line(path: &Path) -> String {
    File::open(path)
        .ok()
        .and_then(|file| BufReader::new(file).lines().next())
        .and_then(Result::ok)
        .map_or_else(String::new, |line| format!(": {line}"))
}

impl Mac for RealMac {
    fn ids(&self) -> (u32, u32) {
        (
            rustix::process::geteuid().as_raw(),
            rustix::process::getegid().as_raw(),
        )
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

    fn make_dir(&mut self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|why| format!("{}: {why}", dir.display()))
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

    fn start(
        &mut self,
        program: &Path,
        args: &[&str],
        logs: &Path,
        within: Duration,
    ) -> Result<Started, String> {
        let name = program.display();
        let log = |end: &str| {
            let path = logs.join(format!("tierstore.{end}"));
            std::fs::create_dir_all(logs)
                .and_then(|()| File::options().create(true).append(true).open(&path))
                .map_err(|why| format!("{}: {why}", path.display()))
        };
        let (out, err) = (log("out")?, log("err")?);
        let mut child = Command::new(program)
            .args(args)
            // An empty PATH, so that the node starts only where it runs every program by its
            // absolute path: a job's PATH, unlike launchd's, may lack /usr/sbin.
            .env("PATH", "")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(err)
            .spawn()
            .map_err(|why| format!("{name} could not be started: {why}"))?;
        let (sent, lines) = mpsc::channel();
        let stdout = child.stdout.take();
        std::thread::spawn(move || copy(stdout, out, &sent));
        match lines.recv_timeout(within) {
            Ok((line, front)) => {
                let pid = child.id();
                self.node = Some(child);
                Ok(Started { line, front, pid })
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(format!(
                    "{name} printed no start line within {}s, and was killed",
                    within.as_secs()
                ))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                // Its standard output closed: it ended, or it closed that and runs on, and then
                // it is killed, so the wait has a bound. (Killing one that ended changes nothing
                // of the status it ended with.)
                let _ = child.kill();
                let status = child
                    .wait()
                    .map_or_else(|why| why.to_string(), |status| exit_of(status).to_string());
                Err(format!(
                    "{name} {status} before its start line{}",
                    first_line(&logs.join("tierstore.err"))
                ))
            }
        }
    }

    fn signal(&mut self, signal: Signal) -> Result<(), String> {
        let child = self.node.as_ref().ok_or("the node was not started")?;
        let sent = match signal {
            Signal::Usr2 => rustix::process::Signal::USR2,
            Signal::Term => rustix::process::Signal::TERM,
            Signal::Kill => rustix::process::Signal::KILL,
        };
        kill_process(Pid::from_child(child), sent)
            .map_err(|why| format!("{signal:?} to the node: {why}"))
    }

    fn ended(&mut self) -> Option<Exit> {
        let child = self.node.as_mut()?;
        child.try_wait().ok().flatten().map(exit_of)
    }

    fn tail(&mut self, path: &Path, lines: usize) -> Vec<String> {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Vec::new();
        };
        let all: Vec<&str> = text.lines().collect();
        all[all.len().saturating_sub(lines)..]
            .iter()
            .map(|line| (*line).to_owned())
            .collect()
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
        read_whole(tree, dir)
    }

    fn slow_upstream(&mut self, delay: Duration) {
        self.upstream.delay_answers(delay);
    }

    fn start_readers(&mut self, trees: &[(Tree, PathBuf)], readers: usize) {
        let _ = self.stop_readers();
        let stop = Arc::new(AtomicBool::new(false));
        let reads = Arc::new(Mutex::new(Reads {
            passes: vec![0; readers],
            clean: vec![0; readers],
            ..Reads::default()
        }));
        let trees: Arc<[(Tree, PathBuf)]> = trees.into();
        for n in 0..readers {
            let (stop, reads, trees) = (Arc::clone(&stop), Arc::clone(&reads), Arc::clone(&trees));
            // Never joined: a reader blocked in a read of a mount whose server does not answer
            // ends with the process.
            std::thread::spawn(move || read_until(n, &trees, &stop, &reads));
        }
        self.readers = Some(Readers { stop, reads });
    }

    fn reads(&mut self) -> Reads {
        self.readers
            .as_ref()
            .map(Readers::reads)
            .unwrap_or_default()
    }

    fn stop_readers(&mut self) -> Reads {
        let Some(readers) = self.readers.take() else {
            return Reads::default();
        };
        readers.stop.store(true, Ordering::SeqCst);
        readers.reads()
    }

    fn hold_connections(&mut self, address: &str, count: usize) -> Result<(), String> {
        self.held.clear();
        let to: SocketAddr = address
            .parse()
            .map_err(|why| format!("the address {address}: {why}"))?;
        let mut held = Vec::with_capacity(count);
        for n in 1..=count {
            let fault = |why: &dyn std::fmt::Display| {
                format!(
                    "connection {n} of {count} to {address}: {why} (the soft limit of the check's descriptors is {:?})",
                    getrlimit(Resource::Nofile).current
                )
            };
            let stream =
                TcpStream::connect_timeout(&to, CONNECT_WITHIN).map_err(|why| fault(&why))?;
            held.push(fcntl_dupfd_cloexec(&stream, HELD_FROM).map_err(|why| fault(&why))?);
        }
        self.held = held;
        Ok(())
    }

    fn let_go_connections(&mut self) {
        self.held.clear();
    }

    fn descriptors(&self) -> Option<u64> {
        getrlimit(Resource::Nofile).current
    }

    fn now(&self) -> Duration {
        self.began.elapsed()
    }

    fn pause(&mut self, span: Duration) {
        std::thread::sleep(span);
    }
}

/// Lists every directory of `tree` at `dir`, a mount of it, and reads every file of it.
pub(super) fn read_whole(tree: &Tree, dir: &Path) -> Result<(), String> {
    tree.check_listing(dir)
        .and_then(|()| tree.check(dir))
        .map_err(|fault| format!("the tree at {}: {fault}", dir.display()))
}

#[cfg(test)]
#[path = "real_tests.rs"]
mod tests;
