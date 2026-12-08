//! A cache node of a Mac whose file has an `fs` interface, as a process: the one `tierstore`
//! serves the NFS front of the file system beside its S3 front, keeps it across SIGUSR2 (the
//! hand-over to the next image of its program, `docs/design/one-service.md` section 3.4), also
//! when the file changed before the signal (the config update of a Mac: the next image serves the
//! new file, and names its digest in `/metricz`), and ends with status 0 at SIGTERM. Once with the mount left to the operator (`params.nfs.mount =
//! false`), where the NFS front is asked over the protocol; once with the mount made by the
//! process with `mount_nfs`, as the user of the test, on a scratch directory it owns.
//!
//! An integration target of real OS adapters (`mount_nfs`, `umount`, the kernel's NFS client): it
//! runs where macOS is tested beside a release (`beta.yml`), never in a pull request. Everything it
//! makes is in a scratch directory; the mount has a dead timeout of seconds, so that a server that
//! is gone ends it soon (and a hand-over that leaves it unanswered longer ends it too); no
//! assertion is about time. The hand-over tests say on stderr how long the mount went unanswered,
//! a measurement for the reader of the log, which nothing asserts.

#![cfg(target_os = "macos")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};

use rustix::process::{Pid, Signal, kill_process};
use tierstore_testkit::dir::TestDir;

/// A server that holds the read of one file: answered JUKEBOX for longer than the mount's dead
/// timeout, or a look-up not answered at all. A module of a crate root is looked for beside the
/// root, so its path is given.
#[path = "fs_interface_macos_integration/nfs_jukebox.rs"]
mod nfs_jukebox;

const BIN: &str = env!("CARGO_BIN_EXE_tierstore");

/// The key file's lines: an access key id and its secret.
const KEY: &str = "ID1\nsecret-0123456789abcdef\n";

/// The words before the address in the line the NFS front says when it serves.
const SERVING: &str = "tierstore fs: serving NFS on ";

/// The line the NFS front says when the mount is there already and is not made again.
const KEPT: &str = "is mounted already: the clients' mount goes on";

/// The words of the line a start says once it has made the attachments of the file again.
const RESTORED: &str = "attachments of the file again";

/// The program number of NFS, and its procedure NULL.
const NFS: u32 = 100_003;
const NULL: u32 = 0;

/// A node's scratch directory, the control socket of its file system in it, and its file.
struct Node {
    dir: TestDir,
    config: PathBuf,
}

impl Node {
    /// The node `name`, whose NFS front mounts its export when `mount`.
    fn new(name: &str, mount: bool) -> Self {
        let roots = [
            Path::new(env!("CARGO_TARGET_TMPDIR")),
            &std::env::temp_dir(),
        ];
        let (dir, control) = TestDir::for_socket(&roots, name, "ctl.sock");
        let key = dir.path().join("key");
        std::fs::write(&key, KEY).unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let (cache, runtime, mountpoint) = (
            dir.path().join("cache"),
            dir.path().join("run"),
            dir.path().join("mnt"),
        );
        for path in [&cache, &runtime, &mountpoint] {
            std::fs::create_dir_all(path).unwrap();
        }
        let (uid, gid) = (
            rustix::process::geteuid().as_raw(),
            rustix::process::getegid().as_raw(),
        );
        let text = format!(
            "[[interface]]\ntype = \"s3\"\nparams = {{ addresses = [\"127.0.0.1:0\"] }}\n\n\
             [[interface]]\ntype = \"fs\"\n[interface.params]\nmountpoint = {mountpoint:?}\n\
             runtime_dir = {runtime:?}\ncontrol_socket = {control:?}\nclient_group = \"{gid}\"\n\
             owner = \"{uid}:{gid}\"\nfetch_timeout = \"2s\"\n\
             [interface.params.nfs]\nlisten = \"127.0.0.1:0\"\nmount = {mount}\n\
             drain_wait = \"1s\"\ndead_timeout = \"5s\"\nunmount_wait = \"10s\"\n\n\
             [server]\nproxy_id = \"fs-interface\"\nbucket = \"b\"\naccess_key_file = {key:?}\n\
             drain_lb_wait = \"50ms\"\n\n\
             [local_cache]\npath = {cache:?}\nbudget = \"64MiB\"\nfree_floor = 0\n\n\
             [cold_store]\nkind = \"memory\"\n\n[[policy]]\nprefix = \"cas/\"\ncache = true\n",
        );
        let config = dir.path().join("node.toml");
        std::fs::write(&config, text).unwrap();
        Self { dir, config }
    }

    fn mountpoint(&self) -> PathBuf {
        self.dir.path().join("mnt")
    }

    /// Whether a file system is mounted at the mount point: its device is not its parent's.
    fn mounted(&self) -> bool {
        let device = |path: &Path| std::fs::metadata(path).unwrap().dev();
        device(&self.mountpoint()) != device(self.dir.path())
    }
}

/// A running node: the process, its standard output (the start lines), and the lines of its
/// standard error, read on a thread of their own.
struct Running {
    child: Child,
    stdout: BufReader<ChildStdout>,
    stderr: Receiver<String>,
    said: Vec<String>,
}

impl Running {
    fn start(node: &Node) -> Self {
        let mut child = Command::new(BIN)
            .arg("--config")
            .arg(&node.config)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let stderr = BufReader::new(child.stderr.take().unwrap());
        let (lines, received) = channel();
        drop(std::thread::spawn(move || {
            for line in stderr.lines().map_while(Result::ok) {
                if lines.send(line).is_err() {
                    return;
                }
            }
        }));
        Self {
            child,
            stdout,
            stderr: received,
            said: Vec::new(),
        }
    }

    fn pid(&self) -> Pid {
        Pid::from_raw(i32::try_from(self.child.id()).unwrap()).unwrap()
    }

    /// The next start line on standard output: `tierstore <version> listen=<address> ...`.
    fn start_line(&mut self) -> String {
        let mut line = String::new();
        let read = self.stdout.read_line(&mut line).unwrap();
        assert!(read > 0, "the process ended: {:?}", self.said);
        line
    }

    /// The next line of standard error that contains `words`, the lines before it kept.
    fn said_with(&mut self, words: &str) -> String {
        loop {
            let Ok(line) = self.stderr.recv() else {
                panic!(
                    "the process ended before it said {words:?}: {:?}",
                    self.said
                );
            };
            self.said.push(line.clone());
            if line.contains(words) {
                return line;
            }
        }
    }

    /// Returns once standard error has said a line that contains `words` `times` times in all,
    /// counting the lines read before.
    fn said_times(&mut self, words: &str, times: usize) {
        while self.said.iter().filter(|line| line.contains(words)).count() < times {
            let _ = self.said_with(words);
        }
    }

    /// The address of the NFS front, from the next line that says it serves.
    fn nfs_address(&mut self) -> SocketAddr {
        let line = self.said_with(SERVING);
        let rest = &line[line.find(SERVING).unwrap() + SERVING.len()..];
        rest[..rest.find(',').unwrap()].parse().unwrap()
    }

    /// Sends `signal` to the process.
    fn signal(&self, signal: Signal) {
        kill_process(self.pid(), signal).unwrap();
    }

    /// Ends the process with SIGTERM and asserts that it ends with status 0.
    fn stop(mut self) {
        self.signal(Signal::TERM);
        let status = self.child.wait().unwrap();
        while let Ok(line) = self.stderr.recv() {
            self.said.push(line);
        }
        assert_eq!(status.code(), Some(0), "{status}: {:?}", self.said);
    }
}

impl Drop for Running {
    /// A test that failed before its stop ends the process the same way, so that it unmounts and
    /// leaves no process behind.
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = kill_process(self.pid(), Signal::TERM);
            let _ = self.child.wait();
        }
    }
}

/// A client that holds a directory of the mount: a process whose working directory it is, which
/// says on request whether the directory still answers as one. The directories of the namespace
/// (`trees/` among them) are owned by root with mode 0711, so that anyone may pass through and
/// nobody lists: a client cannot open one for reading (`open` is `EACCES`), and holds one as the
/// working directory of a process, which the kernel keeps by the file handle the server gave it.
struct Holder {
    child: Child,
    ask: ChildStdin,
    answers: BufReader<ChildStdout>,
}

impl Holder {
    /// Starts a shell whose working directory is `dir`, which answers `dir` or `gone` to each
    /// line it is sent, by testing `.`, the directory the process holds.
    fn start(dir: &Path) -> Self {
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg("while read -r line; do if [ -d . ]; then echo dir; else echo gone; fi; done")
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let ask = child.stdin.take().unwrap();
        let answers = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            ask,
            answers,
        }
    }

    /// Whether the directory the process holds still answers as a directory.
    fn is_dir(&mut self) -> bool {
        self.ask.write_all(b"?\n").unwrap();
        let mut line = String::new();
        let read = self.answers.read_line(&mut line).unwrap();
        assert!(read > 0, "the process that holds the directory ended");
        line == "dir\n"
    }
}

impl Drop for Holder {
    /// Ends the process, so that no client holds the mount when the node unmounts it.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The address of the start line `line`.
fn listen_of(line: &str) -> SocketAddr {
    let listen = line
        .split_whitespace()
        .find_map(|word| word.strip_prefix("listen="))
        .unwrap_or_else(|| panic!("a start line with listen=: {line}"));
    listen.parse().unwrap()
}

/// Whether the NFS front at `address` answers the procedure NULL, called as one record of the RPC
/// framing with no credential: a reply to the call's xid (7) that is accepted (`MSG_ACCEPTED`) and
/// succeeded (`SUCCESS`).
fn answers_null(address: SocketAddr) -> bool {
    let words = [7u32, 0, 2, NFS, 3, NULL, 0, 0, 0, 0];
    let body: Vec<u8> = words.iter().flat_map(|word| word.to_be_bytes()).collect();
    let header = (1u32 << 31) | u32::try_from(body.len()).unwrap();
    let mut stream = TcpStream::connect(address).unwrap();
    stream.write_all(&header.to_be_bytes()).unwrap();
    stream.write_all(&body).unwrap();
    let mut answer = [0u8; 28];
    if stream.read_exact(&mut answer).is_err() {
        return false;
    }
    // The record mark, then the xid, REPLY, MSG_ACCEPTED, the verifier (flavor and length) and
    // the accept status.
    let word = |at: usize| u32::from_be_bytes(answer[at..at + 4].try_into().unwrap());
    word(4) == 7 && word(8) == 1 && word(12) == 0 && word(24) == 0
}

/// Asserts that the one process with an `fs` interface serves its NFS front (the procedure NULL is
/// answered on the address it says), and that SIGUSR2 hands the front over to the next image of
/// the program in the same process: the process does not exit, the new image says its start line
/// on the same S3 address, serves NFS on the same address, which answers; SIGTERM then ends it
/// with status 0.
#[test]
fn the_nfs_front_of_the_one_process_is_served_and_handed_to_the_next_image() {
    let node = Node::new("fs-interface-exec", false);
    let mut running = Running::start(&node);
    let first = listen_of(&running.start_line());
    let nfs = running.nfs_address();
    assert!(answers_null(nfs));

    running.signal(Signal::USR2);
    let second = listen_of(&running.start_line());
    assert_eq!(second, first);
    assert!(
        running.child.try_wait().unwrap().is_none(),
        "the process did not exit"
    );
    assert_eq!(running.nfs_address(), nfs);
    assert!(answers_null(nfs));
    running.stop();
}

/// Asserts the mount of the one process on a real Mac: the start mounts the export at the mount
/// point (a file system is mounted there, and the `trees` directory is looked up in it), the
/// hand-over to the next image at SIGUSR2 leaves the mount up and the next image finds it and makes
/// none (it says so, and `trees` is still looked up through the mount), and SIGTERM unmounts it
/// before the process ends with status 0.
#[test]
fn the_one_process_mounts_keeps_the_mount_across_sigusr2_and_unmounts_at_sigterm() {
    let node = Node::new("fs-interface-mount", true);
    let mut running = Running::start(&node);
    let _ = running.start_line();
    let _ = running.said_with("mounted at");
    assert!(node.mounted(), "{:?}", running.said);
    // The root of the export is not listable (nobody lists the namespace), but `trees` in it is
    // looked up.
    let trees =
        |node: &Node| std::fs::metadata(node.mountpoint().join("trees")).map(|meta| meta.is_dir());
    assert!(trees(&node).unwrap(), "{:?}", running.said);

    running.signal(Signal::USR2);
    let _ = running.start_line();
    let _ = running.said_with(KEPT);
    assert!(
        running.child.try_wait().unwrap().is_none(),
        "the process did not exit"
    );
    assert!(node.mounted());
    assert!(trees(&node).unwrap(), "{:?}", running.said);

    running.stop();
    assert!(!node.mounted(), "the stop unmounts");
}

/// What `/usr/bin/id` says with `flag` of the user of this test, without the newline.
fn id(flag: &str) -> String {
    let out = Command::new("/usr/bin/id").arg(flag).output().unwrap();
    assert!(out.status.success(), "id {flag}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Runs `tierstore --check-config` over a node's file whose `fs` interface has `client_group` as
/// `group` and `owner` as `owner` and whose other keys are valid, and gives the process's output.
fn check(name: &str, group: &str, owner: &str) -> (std::process::Output, TestDir) {
    let dir = TestDir::under(std::env::temp_dir(), name);
    let (cache, runtime, mountpoint) = (
        dir.path().join("cache"),
        dir.path().join("run"),
        dir.path().join("mnt"),
    );
    let key = dir.path().join("key");
    std::fs::write(&key, KEY).unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let text = format!(
        "[[interface]]\ntype = \"s3\"\nparams = {{ port = 9300 }}\n\n\
         [[interface]]\ntype = \"fs\"\n[interface.params]\nmountpoint = {mountpoint:?}\n\
         runtime_dir = {runtime:?}\nclient_group = \"{group}\"\nowner = \"{owner}\"\n\n\
         [server]\nproxy_id = \"fs-interface\"\nbucket = \"b\"\naccess_key_file = {key:?}\n\n\
         [local_cache]\npath = {cache:?}\nbudget = \"64MiB\"\nfree_floor = 0\n\n\
         [cold_store]\nkind = \"memory\"\n\n[[policy]]\nprefix = \"cas/\"\ncache = true\n",
    );
    let file = dir.path().join("node.toml");
    std::fs::write(&file, text).unwrap();
    let output = Command::new(BIN)
        .arg("--config")
        .arg(&file)
        .arg("--check-config")
        .output()
        .expect("the binary runs");
    (output, dir)
}

/// Asserts that `client_group` of the `fs` interface given by name is looked up through the system
/// (Open Directory, by `dscacheutil`), not read from `/etc/group`: `--check-config` of a file that
/// names the primary group of the user of the test exits 0 and says nothing.
#[test]
fn the_fs_interface_takes_its_client_group_by_name_from_the_system() {
    let name = id("-gn");
    let gid = std::fs::metadata(std::env::temp_dir()).unwrap().gid();
    let owner = format!("{}:{gid}", id("-u"));
    let (output, _dir) = check("fs-interface-group", &name, &owner);
    assert_eq!(output.status.code(), Some(0), "{name}: {output:?}");
    assert!(
        output.stdout.is_empty() && output.stderr.is_empty(),
        "{output:?}"
    );
}

/// Asserts that `owner` of the `fs` interface given as `<user>:<group>` by the names of the user
/// of this test (their accounts of Open Directory, looked up by `dscacheutil`) is taken:
/// `--check-config` exits 0 and says nothing.
#[test]
fn the_fs_interface_takes_its_owner_by_names_from_the_system() {
    let owner = format!("{}:{}", id("-un"), id("-gn"));
    let (output, _dir) = check("fs-interface-owner", &id("-g"), &owner);
    assert_eq!(output.status.code(), Some(0), "{owner}: {output:?}");
    assert!(
        output.stdout.is_empty() && output.stderr.is_empty(),
        "{output:?}"
    );
}

/// Asserts that an `owner` whose user is a name the system does not have is refused: status 2 and
/// a line that names the `owner` param and the name.
#[test]
fn the_fs_interface_refuses_an_owner_whose_user_the_system_does_not_have() {
    let owner = format!("no-such-user-tierstore:{}", id("-gn"));
    let (output, _dir) = check("fs-interface-owner-absent", &id("-g"), &owner);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(
        said.contains("params.owner: \"no-such-user-tierstore\" is neither a user id"),
        "{said}"
    );
}

/// The `sha256` label of `tierstore_config_info` in `/metricz` of the S3 front at `addr`: the
/// digest of the file the process that answers read.
fn served_config(addr: SocketAddr) -> Option<String> {
    let mut stream = TcpStream::connect(addr).ok()?;
    let ask = b"GET /metricz HTTP/1.1\r\nhost: tier.test\r\nconnection: close\r\n\r\n";
    stream.write_all(ask).ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    let line = answer
        .lines()
        .find(|line| line.starts_with("tierstore_config_info{sha256=\""))?;
    let rest = &line["tierstore_config_info{sha256=\"".len()..];
    Some(rest[..rest.find('"')?].to_owned())
}

/// Asserts what the config update of a Mac relies on, on a real Mac with the real mount: the one
/// process names the digest of the file it read in `/metricz`; the file replaced and the process
/// sent SIGUSR2, twice in a row, the next image serves on the same S3 address, keeps the mount
/// (it says so, and makes none), names the digest of the new file, and a directory under the
/// mount that a client held from before the first update (a process whose working directory it
/// is: the namespace's directories cannot be opened for reading) still answers through it, as does
/// a look-up of `trees`; a file the binary refuses is refused by `--check-config` (the hook's
/// check before it signals), so the process that serves is never handed it. SIGTERM then
/// unmounts and ends the process with status 0. Catches a next image that serves the file the
/// process started with, and a hand-over that drops the mount under a client.
#[test]
fn the_next_image_serves_a_new_file_with_the_mount_and_an_open_handle_kept() {
    let node = Node::new("fs-interface-config", true);
    let mut running = Running::start(&node);
    let addr = listen_of(&running.start_line());
    let _ = running.said_with("mounted at");
    let first = std::fs::read_to_string(&node.config).unwrap();
    let digest = tierstore::server::build_info::config_sha256;
    assert_eq!(served_config(addr), Some(digest(&first)));
    let mut held = Holder::start(&node.mountpoint().join("trees"));
    assert!(held.is_dir());

    let refused = node.dir.path().join("refused.toml");
    std::fs::write(&refused, first.replace("kind = \"memory\"", "kind = 7")).unwrap();
    let check = Command::new(BIN)
        .arg("--config")
        .arg(&refused)
        .arg("--check-config")
        .output()
        .unwrap();
    assert_eq!(check.status.code(), Some(2), "{check:?}");

    for budget in ["96MiB", "128MiB"] {
        let text = first.replace("budget = \"64MiB\"", &format!("budget = \"{budget}\""));
        assert_ne!(text, first);
        std::fs::write(&node.config, &text).unwrap();
        running.signal(Signal::USR2);
        assert_eq!(listen_of(&running.start_line()), addr);
        let _ = running.said_with(KEPT);
        assert!(
            running.child.try_wait().unwrap().is_none(),
            "the process did not exit"
        );
        assert_eq!(served_config(addr), Some(digest(&text)), "{budget}");
        assert!(node.mounted(), "{budget}");
        assert!(held.is_dir(), "{budget}: the held handle");
        let trees = std::fs::metadata(node.mountpoint().join("trees")).unwrap();
        assert!(trees.is_dir(), "{budget}");
    }
    drop(held);
    running.stop();
    assert!(!node.mounted(), "the stop unmounts");
}

/// What a reader of the mount saw: the lookups it made, and the first that failed otherwise than
/// a name that is not there.
#[derive(Default)]
struct Reads {
    made: AtomicU64,
    stop: AtomicBool,
    failed: std::sync::Mutex<Option<String>>,
    /// The longest one lookup took, in milliseconds: said on stderr, never asserted.
    longest_ms: AtomicU64,
}

/// Looks up name after name in `trees/` of the mount at `mountpoint`, each a new one (so the
/// client asks the server every time: it keeps no answer for a name it never looked up), until
/// told to stop or a lookup fails otherwise than with `NotFound`, the answer for a name that is
/// not a tree.
fn read_until_stopped(mountpoint: PathBuf, reads: Arc<Reads>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let trees = mountpoint.join("trees");
        for n in 0u64.. {
            if reads.stop.load(Ordering::SeqCst) {
                return;
            }
            // Measured for the log alone.
            let asked = std::time::Instant::now();
            let looked = std::fs::metadata(trees.join(format!("not-a-tree-{n}")));
            let took = u64::try_from(asked.elapsed().as_millis()).unwrap_or(u64::MAX);
            let _ = reads.longest_ms.fetch_max(took, Ordering::SeqCst);
            match looked {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                other => {
                    *reads.failed.lock().unwrap() = Some(format!("lookup {n}: {other:?}"));
                    return;
                }
            }
            let _ = reads.made.fetch_add(1, Ordering::SeqCst);
        }
    })
}

/// Whether the `mount` listing has a file system mounted at `mountpoint`.
fn listed(mountpoint: &Path) -> bool {
    let out = Command::new("/sbin/mount").output().unwrap();
    let on = format!(" on {} (", mountpoint.display());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|line| line.contains(&on))
}

/// Hands the mount of a node whose attachments file holds `unreadable` attachments (of trees no
/// store has) over to the next image while a reader looks up names through the mount, one after
/// the other, and asserts that no lookup failed, that lookups were answered after the next image
/// had made its attachments again, and that the mount is still listed and served. Says on stderr
/// how long the hand-over took from SIGUSR2 to the next image serving and how long the slowest
/// lookup waited: the measurement of the gap, for the log.
fn reader_sees_no_error_across_the_hand_over(name: &str, unreadable: usize) {
    let node = Node::new(name, true);
    // One tree read at a time, so that the restore takes as long as all its reads together.
    let text = std::fs::read_to_string(&node.config).unwrap();
    let text = text.replace(
        "fetch_timeout = \"2s\"\n",
        "fetch_timeout = \"2s\"\nreattach_concurrency = 1\n",
    );
    std::fs::write(&node.config, text).unwrap();
    let mut running = Running::start(&node);
    let _ = running.start_line();
    let _ = running.said_with("mounted at");
    running.said_times(RESTORED, 1);
    // The next image reads this file: trees no store has, each read through the cache, which
    // waits for its write role, then finds nothing.
    let saved: String = (1..=unreadable)
        .map(|n| format!("{n:064x} run-{n}\n"))
        .collect();
    std::fs::write(node.dir.path().join("run/attachments"), saved).unwrap();
    let reads = Arc::new(Reads::default());
    let reader = read_until_stopped(node.mountpoint(), Arc::clone(&reads));
    while reads.made.load(Ordering::SeqCst) < 10 && reader_alive(&reader) {
        std::thread::yield_now();
    }

    let signalled = std::time::Instant::now();
    running.signal(Signal::USR2);
    let _ = running.start_line();
    let _ = running.nfs_address();
    let serving_ms = signalled.elapsed().as_millis();
    let _ = running.said_with(KEPT);
    running.said_times(RESTORED, 2);
    let restored_ms = signalled.elapsed().as_millis();
    let after = reads.made.load(Ordering::SeqCst);
    while reads.made.load(Ordering::SeqCst) < after + 10 && reader_alive(&reader) {
        std::thread::yield_now();
    }
    reads.stop.store(true, Ordering::SeqCst);
    reader.join().unwrap();
    eprintln!(
        "measured ({name}, {unreadable} unreadable attachments): SIGUSR2 to the next image \
         serving NFS {serving_ms} ms, to its attachments made again {restored_ms} ms; the \
         slowest lookup of the reader waited {} ms",
        reads.longest_ms.load(Ordering::SeqCst)
    );
    assert_eq!(*reads.failed.lock().unwrap(), None, "{:?}", running.said);
    assert!(
        reads.made.load(Ordering::SeqCst) >= after + 10,
        "lookups were answered after the restore"
    );
    assert!(listed(&node.mountpoint()), "the mount is listed");
    assert!(node.mounted());
    running.stop();
}

/// Whether the reader thread still runs: one that stopped has failed a lookup.
fn reader_alive(reader: &std::thread::JoinHandle<()>) -> bool {
    !reader.is_finished()
}

/// Asserts that a reader looping through the mount sees no error across a hand-over to the next
/// image of a node with no attachment to make again (warm: the next image's start reads nothing
/// through the cache), and that the mount stays listed.
#[test]
fn a_reader_sees_no_error_across_a_warm_hand_over() {
    reader_sees_no_error_across_the_hand_over("fs-gap-warm", 0);
}

/// Asserts that a reader looping through the mount sees no error across a hand-over to the next
/// image of a node whose attachments file holds trees that must be read through the cache, which
/// takes the write role only once the next image's start is done (cold: each read waits for it up
/// to the fetch timeout, and the ten of them, one at a time, take far longer than the mount's dead
/// timeout), and that the mount stays listed. Catches a next image that makes its attachments
/// again before it serves: the mount goes unanswered past its dead timeout, the kernel marks it
/// dead, and the reader's lookup fails.
#[test]
fn a_reader_sees_no_error_across_a_cold_hand_over() {
    reader_sees_no_error_across_the_hand_over("fs-gap-cold", 10);
}

/// The status `/readyz` of the S3 front at `addr` answers with.
fn readyz(addr: SocketAddr) -> u16 {
    let mut stream = TcpStream::connect(addr).unwrap();
    let ask = b"GET /readyz HTTP/1.1\r\nhost: tier.test\r\nconnection: close\r\n\r\n";
    stream.write_all(ask).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
        .split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or_else(|| panic!("an HTTP answer: {answer:?}"))
}

/// Asserts the watch of the mount on a real Mac: the mount of a serving node taken away by a
/// forced unmount (`umount -f`) is noted gone, made again by the process itself from the address
/// it serves on (it says `mounted at <mount point> again`), and then `/readyz` answers 200 and
/// `trees` is looked up through the mount, with the process never restarted (the same child, still
/// running). SIGTERM then unmounts it. Catches a node that answers `/readyz` with no mount, or
/// that needs a restart to have its trees back.
#[test]
fn a_mount_forced_away_is_made_again_by_the_watch_and_readyz_answers_200() {
    let node = Node::new("fs-interface-forced", true);
    let mut running = Running::start(&node);
    let s3 = listen_of(&running.start_line());
    let _ = running.said_with("mounted at");
    assert!(node.mounted(), "{:?}", running.said);
    assert_eq!(readyz(s3), 200);

    let forced = Command::new("/sbin/umount")
        .arg("-f")
        .arg(node.mountpoint())
        .output()
        .unwrap();
    assert!(forced.status.success(), "umount -f: {forced:?}");
    let _ = running.said_with("is not mounted any more");
    let _ = running.said_with(&format!("mounted at {} again", node.mountpoint().display()));
    assert!(node.mounted(), "{:?}", running.said);
    assert!(listed(&node.mountpoint()));
    assert_eq!(readyz(s3), 200);
    let trees = std::fs::metadata(node.mountpoint().join("trees")).unwrap();
    assert!(trees.is_dir());
    assert!(
        running.child.try_wait().unwrap().is_none(),
        "the process did not exit"
    );
    running.stop();
    assert!(!node.mounted(), "the stop unmounts");
}

/// The objects of the put-ingest burst, and the bytes of each.
const PUTS: usize = 200;
const PUT_BYTES: usize = 256 * 1024;

/// Asserts that the NFS front of a node answers lookups through the mount while the node ingests
/// a burst of objects the jobs commit into its put directory (`local_cache.put_ingest`), the load
/// under which a farm Mac's mount was lost: a reader looks names up in `trees/` one after another,
/// each a new one so that the client asks the server, while 200 objects of 256 KiB are committed
/// at once; every object is stored (the node says so for each), no lookup failed (a mount the
/// kernel marked dead, after the 5 s dead timeout of the node file, fails them), lookups were
/// answered after the last object was stored, and the mount is still listed and the node's.
#[test]
fn lookups_through_the_mount_are_answered_while_the_put_ingest_takes_a_burst() {
    use sha2::Digest as _;
    let node = Node::new("fs-interface-ingest", true);
    let put = node.dir.path().join("put");
    std::fs::create_dir(&put).unwrap();
    let text = std::fs::read_to_string(&node.config).unwrap().replace(
        "budget = \"64MiB\"\n",
        &format!("budget = \"64MiB\"\nwrite_through = true\nput_ingest = {put:?}\n"),
    );
    std::fs::write(&node.config, text).unwrap();
    let mut running = Running::start(&node);
    let _ = running.start_line();
    let _ = running.said_with("mounted at");
    let _ = running.said_with("the put ingest watches");
    let reads = Arc::new(Reads::default());
    let reader = read_until_stopped(node.mountpoint(), Arc::clone(&reads));
    while reads.made.load(Ordering::SeqCst) < 10 && reader_alive(&reader) {
        std::thread::yield_now();
    }

    for n in 0..PUTS {
        let job = put.join(format!("cas/b/burst/{n:04}"));
        std::fs::create_dir_all(&job).unwrap();
        let bytes: Vec<u8> = (0..PUT_BYTES)
            .map(|at| u8::try_from((at + n) % 251).unwrap())
            .collect();
        let declared = hex::encode(sha2::Sha256::digest(&bytes));
        let part = job.join("pack.part");
        std::fs::write(&part, &bytes).unwrap();
        let staged = job.join(format!("pack.sha256-{declared}.part"));
        std::fs::rename(&part, &staged).unwrap();
        std::fs::rename(&staged, job.join("pack")).unwrap();
    }
    running.said_times("the put ingest stored cas/b/burst/", PUTS);
    let after = reads.made.load(Ordering::SeqCst);
    while reads.made.load(Ordering::SeqCst) < after + 10 && reader_alive(&reader) {
        std::thread::yield_now();
    }
    reads.stop.store(true, Ordering::SeqCst);
    reader.join().unwrap();
    assert_eq!(*reads.failed.lock().unwrap(), None, "{:?}", running.said);
    assert!(
        reads.made.load(Ordering::SeqCst) >= after + 10,
        "lookups were answered after the burst"
    );
    assert!(listed(&node.mountpoint()), "the mount is listed");
    assert!(node.mounted());
    running.stop();
}
