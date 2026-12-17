//! `tierstore mount` and `tierstore unmount` with the real bind mount: a cache node of this
//! commit's binary over an S3 upstream (the loopback service of `objstore-s3`, in the test), with
//! its `s3`, `fs` and `mount-provider` interfaces; a folder put into it with `tierstore tree put`;
//! that tree mounted at a scratch directory with `tierstore mount`, in the mount table and read
//! back byte for byte, written to (refused), then unmounted with `tierstore unmount` (out of the
//! mount table, the directory empty again, the mount's command ended with success); and mounted
//! again and ended with SIGTERM (the same). And the mount commands of the page of trees
//! (`docs/trees.md`), run as the page writes them on the folder the page puts
//! (`examples/trees/model`), each printing what the page shows.
//!
//! An integration target of real OS adapters (`/dev/fuse`, the node's FUSE mount and the bind
//! mount, which need root), so it is ignored in a plain run. CI's `test` job runs it, and it alone,
//! as root on its hosted runner (`.github/workflows/ci.yml`, the step after every other test:
//! `--run-ignored only` of this binary, with sudo as Cargo's runner of the test binary). By hand:
//! `cargo test -p tierstore --test mount_verb_integration --config "target.'cfg(unix)'.runner =
//! 'sudo'" -- --ignored`. Run without root or without `/dev/fuse` it fails and says which, since a
//! run that asks for it is a run that needs its answer.
//!
//! Everything it makes is in a scratch directory. No assertion is about time: each wait is on the
//! event it waits for (the node's start line once its fronts listen, the provider's socket named
//! in the scratch directory, the mount's answer once its bind is in place, a command's end), and
//! [`DEADLINE`] only bounds a wait that a hung program never ends. The waits use rustix's `event`,
//! `fs` and `process` features, which this crate's `server` feature turns on for its tests.

#![cfg(target_os = "linux")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::io::{BufRead as _, BufReader, Read};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};

use objstore_s3::s3::fake::FakeS3;
use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::fs::inotify;
use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags};
use tierstore_testkit::dir::TestDir;
use tierstore_testkit::port::Lent;
use tierstore_testkit::reaped::{Reaped, spawn};

/// The bound on each wait for an event: five minutes, which only a hung program reaches. It fails
/// the test; it measures nothing (nextest's hang guard, `.config/nextest.toml`, is longer).
const DEADLINE: Timespec = Timespec {
    tv_sec: 300,
    tv_nsec: 0,
};

/// Why this machine cannot run the test, if it cannot.
fn missing() -> Option<&'static str> {
    if !Path::new("/dev/fuse").exists() {
        return Some("there is no /dev/fuse");
    }
    (!rustix::process::geteuid().is_root()).then_some("the node's mount and a bind mount need root")
}

/// Waits until `fd` can be read (a pipe has a line or has ended, a pidfd's process has ended, an
/// inotify descriptor has an event), at most [`DEADLINE`]; `what` names it in the failure.
fn readable(fd: impl AsFd, what: &str) {
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    loop {
        match rustix::event::poll(&mut fds, Some(&DEADLINE)) {
            Ok(0) => panic!("{what} did not happen"),
            Ok(_) => return,
            Err(Errno::INTR) => {}
            Err(fault) => panic!("the wait for {what} failed: {fault}"),
        }
    }
}

/// The lines a child writes to a pipe of its standard output or error.
struct Lines<R>(BufReader<R>);

impl<R: Read + AsFd> Lines<R> {
    /// The next line, without its newline, once it is written; `what` names it in the failure.
    fn next(&mut self, what: &str) -> String {
        if !self.0.buffer().contains(&b'\n') {
            readable(self.0.get_ref(), what);
        }
        let mut line = String::new();
        self.0.read_line(&mut line).unwrap();
        assert!(
            line.ends_with('\n'),
            "{what}: the pipe ended after {line:?}"
        );
        line.pop();
        line
    }

    /// Reads the rest on a thread of its own, so the child never blocks on its pipe.
    fn drain(self)
    where
        R: Send + 'static,
    {
        std::thread::spawn(move || self.0.lines().for_each(drop));
    }
}

/// Waits for `child` to end (its pidfd readable): its status.
fn ended(child: &mut Child, what: &str) -> ExitStatus {
    let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
    let pidfd = rustix::process::pidfd_open(pid, PidfdFlags::empty()).unwrap();
    readable(&pidfd, what);
    child.wait().unwrap()
}

/// An inotify watch of the names made in `dir`, made or renamed there.
struct Names {
    fd: OwnedFd,
    dir: PathBuf,
}

impl Names {
    /// Watches `dir`.
    fn of(dir: &Path) -> Self {
        let fd =
            inotify::init(inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK).unwrap();
        let flags = inotify::WatchFlags::CREATE | inotify::WatchFlags::MOVED_TO;
        inotify::add_watch(&fd, dir, flags).unwrap();
        Self {
            fd,
            dir: dir.to_path_buf(),
        }
    }

    /// Waits until `name` is in the directory. It is looked for once the watch is set and again
    /// after each event, so an event before the first look is not missed.
    fn until_there(&self, name: &str) {
        let what = format!("{name} in {}", self.dir.display());
        let mut buffer = [MaybeUninit::uninit(); 4096];
        let mut events = inotify::Reader::new(&self.fd, &mut buffer);
        while !self.dir.join(name).exists() {
            readable(&self.fd, &what);
            loop {
                match events.next() {
                    Ok(_) => {}
                    Err(Errno::AGAIN) => break,
                    Err(fault) => panic!("the watch for {what} failed: {fault}"),
                }
            }
        }
    }
}

/// The mount points of this process's mount table, the fifth field of `/proc/self/mountinfo` (the
/// test's paths have no character the table escapes).
fn mount_points() -> Vec<PathBuf> {
    std::fs::read_to_string("/proc/self/mountinfo")
        .unwrap()
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(PathBuf::from)
        .collect()
}

/// Writes `text` to `path`, which only its owner can read.
fn secret(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// The node's paths in its scratch directory.
struct Paths {
    file: PathBuf,
    socket: PathBuf,
    mountpoint: PathBuf,
}

/// Writes the file of a cache node in `dir` whose S3 front listens at `front` and whose upstream
/// is `upstream`.
fn node_file(dir: &Path, front: &Lent, upstream: &str) -> Paths {
    let paths = Paths {
        file: dir.join("node.toml"),
        socket: dir.join("provider.sock"),
        mountpoint: dir.join("fs"),
    };
    secret(
        &dir.join("access.key"),
        "AKIDMOUNT\nmount-secret-of-the-test\n",
    );
    secret(
        &dir.join("upstream.key"),
        "upstream\nupstream-secret-of-the-test\n",
    );
    let text = format!(
        r#"[[interface]]
type   = "s3"
params = {{ addresses = ["{front}"] }}

[[interface]]
type   = "mount-provider"
params = {{ socket = "{socket}" }}

[[interface]]
type = "fs"
[interface.params]
mountpoint   = "{mountpoint}"
runtime_dir  = "{dir}/fsrun"
client_group = "0"
owner        = "0:0"

[server]
proxy_id        = "mount-integration"
bucket          = "trees"
access_key_file = "{dir}/access.key"

[local_cache]
path          = "{dir}/cache"
budget        = "256MiB"
free_floor    = 0
write_through = true

[cold_store]
kind             = "s3"
bucket           = "trees"
endpoint         = "{upstream}"
credentials_file = "{dir}/upstream.key"

# The folder of the package's node file: a tree's list names the keys of its packs, so its id
# depends on the folder, and the page of trees shows the ids of that folder.
[content_addressed]
prefix = ".tierstore/"
hash   = "sha256"

[[policy]]
prefix = ".tierstore/"
cache  = true
"#,
        front = front.addr(),
        socket = paths.socket.display(),
        mountpoint = paths.mountpoint.display(),
        dir = dir.display(),
    );
    std::fs::write(&paths.file, text).unwrap();
    paths
}

/// The folder the test puts: a small file, a file of 5 MiB (an object of its own), an empty file,
/// an empty folder and a link.
fn folder(at: &Path) {
    std::fs::create_dir_all(at.join("dir/empty")).unwrap();
    std::fs::write(at.join("small.txt"), b"a small file\n").unwrap();
    let large: Vec<u8> = (0..5 << 20).map(|i: u32| (i % 251) as u8).collect();
    std::fs::write(at.join("dir/large.bin"), large).unwrap();
    std::fs::write(at.join("dir/zero"), b"").unwrap();
    std::os::unix::fs::symlink("small.txt", at.join("link")).unwrap();
}

/// Every path below `root`, with the bytes of a file, the target of a link, or nothing for a
/// folder, sorted by path.
fn walk(root: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
    let mut found = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            let name = path.strip_prefix(root).unwrap().to_path_buf();
            if kind.is_dir() {
                dirs.push(path);
                found.push((name, None));
            } else if kind.is_symlink() {
                let target = std::fs::read_link(&path).unwrap();
                found.push((name, Some(target.into_os_string().into_encoded_bytes())));
            } else {
                found.push((name, Some(std::fs::read(&path).unwrap())));
            }
        }
    }
    found.sort();
    found
}

/// `tierstore` with `args`.
fn tierstore(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tierstore"));
    command.args(args);
    command
}

/// A cache node of this commit's binary over the loopback S3 service, started on the file of
/// [`node_file`] in a scratch directory, once its fronts listen and its provider's socket is there.
struct Rig {
    // First, so that a rig dropped by a failed assertion ends the node before its upstream and its
    // directory go (fields drop in this order).
    node: Reaped,
    // The runtime the upstream serves on, and the upstream: they stop when the rig is dropped.
    _runtime: tokio::runtime::Runtime,
    _upstream: FakeS3,
    dir: TestDir,
    _front: Lent,
    paths: Paths,
}

impl Rig {
    /// Starts the node in a scratch directory called `name`, and waits for its start line and its
    /// provider's socket.
    fn start(name: &str) -> Rig {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let upstream = runtime.block_on(FakeS3::start());
        let temp = std::env::temp_dir();
        let (dir, _) = TestDir::for_socket(&[temp.as_path()], name, "provider.sock");
        let front = Lent::new();
        let paths = node_file(dir.path(), &front, upstream.endpoint());
        let config = paths.file.to_str().unwrap();
        let names = Names::of(dir.path());
        let mut node: Reaped =
            spawn(tierstore(&["--config", config]).stdout(Stdio::piped()), 3).unwrap();
        // The node says its start line once every front listens: `tierstore <version> listen=...`.
        let mut out = Lines(BufReader::new(node.stdout.take().unwrap()));
        let start = out.next("the node's start line");
        assert!(
            start.starts_with("tierstore ") && start.contains(" listen="),
            "{start}"
        );
        out.drain();
        // The provider binds its socket at a name of its own and renames it over `provider.sock`,
        // so the name is there only once the socket listens.
        names.until_there("provider.sock");
        Rig {
            node,
            _runtime: runtime,
            _upstream: upstream,
            dir,
            _front: front,
            paths,
        }
    }

    /// The node file.
    fn config(&self) -> &str {
        self.paths.file.to_str().unwrap()
    }

    /// Ends the node with SIGTERM and asserts that it ended with success.
    fn stop(mut self) {
        let pid = Pid::from_raw(i32::try_from(self.node.id()).unwrap()).unwrap();
        rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
        assert!(ended(&mut self.node, "the node's end after SIGTERM").success());
    }
}

/// A `tierstore mount` that is killed and waited for if the test leaves it running (an assertion
/// that failed), so no mount command outlives the test.
struct Mounting(Child);

impl Drop for Mounting {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// Starts `tierstore mount` of `id` at `at` and waits for its answer, which it says once the bind
/// is in place, then asserts that `at` is in the mount table.
fn mounted(config: &str, id: &str, at: &Path) -> Mounting {
    let mut child = tierstore(&["mount", "--config", config, id, at.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let child = Mounting(child);
    let mut lines = Lines(BufReader::new(stderr));
    let first = lines.next("the mount's answer");
    assert!(
        first.starts_with(&format!("tierstore mount: mounted {id} at ")),
        "{first}"
    );
    lines.drain();
    assert!(
        mount_points().contains(&at.to_path_buf()),
        "{}",
        at.display()
    );
    child
}

/// Asserts that a put folder mounted at a scratch directory is in the mount table and reads back
/// byte for byte, that a write there is refused as on a read-only file system, and that after
/// `tierstore unmount` the directory is out of the mount table and empty and the mount's command
/// ended with success; and the same after SIGTERM to a mount of the same tree.
#[test]
#[ignore = "real OS adapters (/dev/fuse, a FUSE mount and a bind mount, as root): CI's test job runs it as root with --run-ignored only"]
fn a_put_folder_mounted_reads_back_refuses_writes_and_unmounts_empty() {
    if let Some(why) = missing() {
        panic!("this test cannot run here: {why}");
    }
    let rig = Rig::start("mount-verb");
    let (dir, config) = (&rig.dir, rig.config());

    let put = dir.path().join("put");
    folder(&put);
    let output = tierstore(&["tree", "put", "--config", config, put.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let id = String::from_utf8(output.stdout).unwrap().trim().to_owned();

    let at = dir.path().join("mnt");
    std::fs::create_dir(&at).unwrap();
    let mut mount = mounted(config, &id, &at);
    assert_eq!(walk(&at), walk(&put));
    let written = std::fs::write(at.join("new"), b"refused");
    assert_eq!(written.unwrap_err().raw_os_error(), Some(30), "EROFS");
    let unmount = tierstore(&["unmount", "--config", config, at.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        unmount.status.success(),
        "{}",
        String::from_utf8_lossy(&unmount.stderr)
    );
    assert!(ended(&mut mount.0, "the mount's end after the unmount").success());
    assert!(!mount_points().contains(&at), "{}", at.display());
    assert_eq!(std::fs::read_dir(&at).unwrap().count(), 0);

    let mut mount = mounted(config, &id, &at);
    assert_eq!(walk(&at), walk(&put));
    let pid = Pid::from_raw(i32::try_from(mount.0.id()).unwrap()).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
    assert!(ended(&mut mount.0, "the mount's end after SIGTERM").success());
    assert!(!mount_points().contains(&at), "{}", at.display());
    assert_eq!(std::fs::read_dir(&at).unwrap().count(), 0);

    rig.stop();
}

/// The path the page of trees mounts at, which the test replaces with a directory of its scratch
/// directory.
const PAGE_PATH: &str = "/mnt/model";

/// The commands of the transcripts of the mount on the page `page` (its ```` ```text ```` blocks
/// whose commands start with `sudo tierstore `), each with what the page shows it prints, in page
/// order: as `tierstore-docs-trees` reads a transcript, a line that starts with `$ ` is a command,
/// and the lines after it in its block are what it prints.
fn mount_steps(page: &str) -> Vec<(String, String)> {
    let mut steps: Vec<(String, String)> = Vec::new();
    let (mut in_text, mut current) = (false, None);
    for line in page.lines() {
        if line.starts_with("```") {
            in_text = !in_text && line == "```text";
            current = None;
        } else if let (true, Some(command)) = (in_text, line.strip_prefix("$ ")) {
            steps.push((command.to_owned(), String::new()));
            current = Some(steps.len() - 1);
        } else if let (true, Some(at)) = (in_text, current) {
            steps[at].1.push_str(&format!("{line}\n"));
        }
    }
    steps.retain(|(command, _)| command.starts_with("sudo tierstore "));
    steps
}

/// Asserts that the mount commands of the page of trees, run as root as the page writes them on
/// the node of [`node_file`] (whose folder is the page's, `.tierstore/`), print what the page
/// shows, with a scratch directory in place of `/mnt/model`: the id the page mounts is the id
/// `tierstore tree put ./model` prints for the page's folder; `tierstore mount` of it says the
/// page's line once the tree is bound, and the path is in the mount table; `tierstore unmount`
/// says the page's line and exits 0, and the mount's command then ends with success;
/// `tierstore mount` of an id the store has no tree of prints the page's line and exits 1; and the
/// page leaves no mount running and the directory empty. Catches a change of what the mount
/// commands print that the page does not show.
#[test]
#[ignore = "real OS adapters (/dev/fuse, a FUSE mount and a bind mount, as root): CI's test job runs it as root with --run-ignored only"]
fn the_mount_commands_of_the_trees_page_print_what_it_shows() {
    if let Some(why) = missing() {
        panic!("this test cannot run here: {why}");
    }
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let page = std::fs::read_to_string(crate_dir.join("docs/trees.md")).unwrap();
    let steps = mount_steps(&page);
    assert!(
        steps.iter().any(|(_, shown)| shown.contains(": mounted ")),
        "the page shows no mount: {steps:?}"
    );
    let rig = Rig::start("mount-page");
    let config = rig.config();
    let put = tierstore(&["tree", "put", "--config", config, "./model"])
        .current_dir(crate_dir.join("examples/trees"))
        .output()
        .unwrap();
    assert!(
        put.status.success(),
        "{}",
        String::from_utf8_lossy(&put.stderr)
    );
    let id = String::from_utf8(put.stdout).unwrap().trim().to_owned();

    let at = rig.dir.path().join("mnt");
    std::fs::create_dir(&at).unwrap();
    let path = at.to_str().unwrap();
    let mut mounts = Vec::new();
    for (command, shown) in &steps {
        let command = command.replacen("sudo ", "", 1).replace(PAGE_PATH, path);
        let shown = shown.replace(PAGE_PATH, path);
        let words: Vec<&str> = command.split_whitespace().collect();
        let (verb, rest) = words[1..].split_first().unwrap();
        let mut args = vec![*verb, "--config", config];
        args.extend(rest);
        if shown.contains(": mounted ") {
            assert!(
                command.contains(&id),
                "the page mounts another id than {id}: {command}"
            );
            mounts.push(mounted_saying(&args, &shown));
            assert!(mount_points().contains(&at), "{}", at.display());
            continue;
        }
        let output = tierstore(&args).output().unwrap();
        let said =
            String::from_utf8(output.stdout).unwrap() + &String::from_utf8(output.stderr).unwrap();
        assert_eq!(said, shown, "{command}");
        let unmount = *verb == "unmount";
        assert_eq!(output.status.code(), Some(i32::from(!unmount)), "{command}");
        // The mount of the path ends once it sees the path unmounted, before the page's next
        // command at the same path, whose source is the same.
        let ending = if unmount { mounts.len() } else { 0 };
        for mut mount in mounts.drain(..ending) {
            assert!(
                ended(&mut mount.0, "the mount's end after the unmount").success(),
                "{command}"
            );
        }
    }
    assert!(mounts.is_empty(), "the page leaves a mount running");
    assert!(!mount_points().contains(&at), "{}", at.display());
    assert_eq!(std::fs::read_dir(&at).unwrap().count(), 0);
    rig.stop();
}

/// Starts `tierstore` with `args`, a mount, and asserts that its answer, which it says once the
/// bind is in place, is `shown`.
fn mounted_saying(args: &[&str], shown: &str) -> Mounting {
    let mut child = tierstore(args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let child = Mounting(child);
    let mut lines = Lines(BufReader::new(stderr));
    let first = lines.next("the mount's answer");
    assert_eq!(format!("{first}\n"), shown);
    lines.drain();
    child
}
