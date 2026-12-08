//! The Mac's kernel and the mount options of `tierstore`'s NFS front, with a server that holds a
//! request for as long as the test says: a read answered `NFS3ERR_JUKEBOX` for longer than the
//! mount's dead timeout, what a read that waits for a fill gets from the front
//! (`fs.nfs.jukebox_after`) while a load keeps the fills slow; or that holds the look-up of a name
//! unanswered, what a process gets from a server that stalled. The options are the ones the binary
//! says it mounts with (`tierstore fs: the mount command is ...`), the dead timeout the node file's;
//! the server is this test's, on loopback, so that it holds a request for as long as the test
//! says, which no node can be held to.
//!
//! macOS's client counts a mount as unresponsive from a read's second JUKEBOX until that read is
//! answered otherwise, whatever else the server answers meanwhile, unless the mount has
//! `mutejukebox` (`nfs_down`, `nfs_request_finish`, `kext/nfs_socket.c` of apple-oss-distributions/
//! NFS); once that lasts longer than `deadtimeout` the kernel marks the mount dead, and every call
//! on it fails. A Mac of the farm lost its mount so, and with it the jobs.
//!
//! A process whose request (a look-up, an attribute, an access check) is not answered waits in the
//! kernel for the reply (`nfs_wait_reply`). It takes a signal there only on a mount with `intr`
//! (`NFSMNT_INT`: the wait's sleep is `PCATCH`, and `nfs_sigintr` ends the request); without it,
//! SIGKILL leaves the process in the kernel until the server answers or the kernel marks the mount
//! dead. A read of a file's data waits below the requests, in the kernel's buffer cache, where no
//! option reaches it (`mount.rs`), so the test holds a look-up.
//!
//! A module of the integration target `fs_interface_macos_integration`, of real OS adapters
//! (`mount_nfs`, `umount`, the kernel's NFS client): it runs where macOS is tested beside a release
//! (`beta.yml`), never in a pull request. Everything
//! it makes is in a scratch directory. No assertion is about time: the tests wait for what the
//! server was asked (the fourth JUKEBOX, or the look-up it holds unanswered) and for what the
//! process got, in the order they come.

use std::io::{BufRead as _, BufReader};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use async_trait::async_trait;
use nfsserve::nfs::{
    fattr3, fileid3, filename3, ftype3, nfspath3, nfsstat3, nfstime3, sattr3, specdata3,
};
use nfsserve::tcp::{NFSTcp as _, NFSTcpListener};
use nfsserve::vfs::{NFSFileSystem, ReadDirResult, VFSCapabilities};
use rustix::process::{Pid, Signal, kill_process};
use tierstore_testkit::dir::TestDir;
use tokio::sync::watch;

const BIN: &str = env!("CARGO_BIN_EXE_tierstore");

/// The key file's lines: an access key id and its secret.
const KEY: &str = "ID1\nsecret-0123456789abcdef\n";

/// The words before the command in the line a start says.
const COMMAND: &str = "tierstore fs: the mount command is ";

/// The JUKEBOX after which the read is answered. The client sleeps 4, 8 and 16 s after the first
/// three; it counts the mount unresponsive from the second, so a mount that the kernel marks dead
/// for that (5 s of the node file's dead timeout after it) is dead before the fourth is asked.
const JUKEBOXES: u64 = 4;

/// The file whose read the server holds, the one it answers at once, and their bytes.
const SLOW: &str = "slow";

/// The name whose look-up a server that stalled holds, not answered; not in the export.
const STALL: &str = "stall";
const QUICK: &str = "quick";
const BYTES: &[u8] = b"answered once the server stops saying JUKEBOX\n";

/// The ids of the root and of the two files.
const ROOT: fileid3 = 1;
const SLOW_ID: fileid3 = 2;
const QUICK_ID: fileid3 = 3;

/// What the test waits for.
#[derive(Debug)]
enum Event {
    /// The server answered the read of the slow file JUKEBOX, for the n-th time.
    Jukebox(u64),
    /// The server was asked the look-up of the stalled name, and holds it unanswered.
    Held,
    /// The reader's read of the slow file ended, with its bytes or its error.
    Read(Result<Vec<u8>, String>),
}

/// What the server holds until the test opens the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hold {
    /// Every read of the slow file, answered `NFS3ERR_JUKEBOX`.
    Jukebox,
    /// The look-up of the stalled name, not answered: a server that stalled.
    Unanswered,
}

/// A read-only export of two files, `quick` and `slow`, read at once unless held: with
/// [`Hold::Jukebox`] every read of `slow` is answered `NFS3ERR_JUKEBOX`, and with
/// [`Hold::Unanswered`] the look-up of the name `stall` is not answered, until the test opens the
/// gate.
struct Jukebox {
    hold: Hold,
    gate: watch::Receiver<bool>,
    asked: AtomicU64,
    events: Mutex<Sender<Event>>,
    uid: u32,
    gid: u32,
}

impl Jukebox {
    fn attributes(&self, id: fileid3) -> fattr3 {
        let (ftype, mode, size) = if id == ROOT {
            (ftype3::NF3DIR, 0o755, 0)
        } else {
            (ftype3::NF3REG, 0o644, u64::try_from(BYTES.len()).unwrap())
        };
        let time = nfstime3 {
            seconds: 1_000_000_000,
            nseconds: 0,
        };
        fattr3 {
            ftype,
            mode,
            nlink: 1,
            uid: self.uid,
            gid: self.gid,
            size,
            used: size,
            rdev: specdata3::default(),
            fsid: 7,
            fileid: id,
            atime: time,
            mtime: time,
            ctime: time,
        }
    }
}

#[async_trait]
impl NFSFileSystem for Jukebox {
    fn capabilities(&self) -> VFSCapabilities {
        VFSCapabilities::ReadOnly
    }

    fn root_dir(&self) -> fileid3 {
        ROOT
    }

    async fn lookup(&self, dirid: fileid3, filename: &filename3) -> Result<fileid3, nfsstat3> {
        if self.hold == Hold::Unanswered
            && (dirid, filename.0.as_slice()) == (ROOT, STALL.as_bytes())
            && !*self.gate.borrow()
        {
            let _ = self.events.lock().unwrap().send(Event::Held);
            let _ = self.gate.clone().wait_for(|open| *open).await;
        }
        match (dirid, filename.0.as_slice()) {
            (ROOT, b".") => Ok(ROOT),
            (ROOT, name) if name == SLOW.as_bytes() => Ok(SLOW_ID),
            (ROOT, name) if name == QUICK.as_bytes() => Ok(QUICK_ID),
            _ => Err(nfsstat3::NFS3ERR_NOENT),
        }
    }

    async fn getattr(&self, id: fileid3) -> Result<fattr3, nfsstat3> {
        match id {
            ROOT | SLOW_ID | QUICK_ID => Ok(self.attributes(id)),
            _ => Err(nfsstat3::NFS3ERR_STALE),
        }
    }

    async fn setattr(&self, _id: fileid3, _setattr: sattr3) -> Result<fattr3, nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn read(
        &self,
        id: fileid3,
        offset: u64,
        count: u32,
    ) -> Result<(Vec<u8>, bool), nfsstat3> {
        if id == SLOW_ID && self.hold == Hold::Jukebox && !*self.gate.borrow() {
            let asked = self.asked.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = self.events.lock().unwrap().send(Event::Jukebox(asked));
            return Err(nfsstat3::NFS3ERR_JUKEBOX);
        }
        let start = usize::try_from(offset).unwrap().min(BYTES.len());
        let end = start
            .saturating_add(usize::try_from(count).unwrap())
            .min(BYTES.len());
        Ok((BYTES[start..end].to_vec(), end == BYTES.len()))
    }

    async fn write(&self, _id: fileid3, _offset: u64, _data: &[u8]) -> Result<fattr3, nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn create(
        &self,
        _dirid: fileid3,
        _filename: &filename3,
        _attr: sattr3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn create_exclusive(
        &self,
        _dirid: fileid3,
        _filename: &filename3,
    ) -> Result<fileid3, nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn mkdir(
        &self,
        _dirid: fileid3,
        _dirname: &filename3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn remove(&self, _dirid: fileid3, _filename: &filename3) -> Result<(), nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn rename(
        &self,
        _from_dirid: fileid3,
        _from_filename: &filename3,
        _to_dirid: fileid3,
        _to_filename: &filename3,
    ) -> Result<(), nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn readdir(
        &self,
        _dirid: fileid3,
        _start_after: fileid3,
        _max_entries: usize,
    ) -> Result<ReadDirResult, nfsstat3> {
        Ok(ReadDirResult {
            entries: Vec::new(),
            end: true,
        })
    }

    async fn symlink(
        &self,
        _dirid: fileid3,
        _linkname: &filename3,
        _symlink: &nfspath3,
        _attr: &sattr3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn readlink(&self, _id: fileid3) -> Result<nfspath3, nfsstat3> {
        Err(nfsstat3::NFS3ERR_INVAL)
    }
}

/// The options `tierstore` mounts its export with, from the line its start says (with
/// `fs.nfs.mount = false` it mounts nothing and still says it), less the port: the node file of
/// this test gives a dead timeout of 5 s, as `fs_interface_macos_integration.rs` does.
fn options_of_the_binary(dir: &Path, control: &Path) -> Vec<String> {
    let key = dir.join("key");
    std::fs::write(&key, KEY).unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let (cache, runtime, mountpoint) = (dir.join("cache"), dir.join("run"), dir.join("node"));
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
         [interface.params.nfs]\nlisten = \"127.0.0.1:0\"\nmount = false\n\
         drain_wait = \"1s\"\ndead_timeout = \"5s\"\nunmount_wait = \"10s\"\n\n\
         [server]\nproxy_id = \"nfs-jukebox\"\nbucket = \"b\"\naccess_key_file = {key:?}\n\
         drain_lb_wait = \"50ms\"\n\n\
         [local_cache]\npath = {cache:?}\nbudget = \"64MiB\"\nfree_floor = 0\n\n\
         [cold_store]\nkind = \"memory\"\n\n[[policy]]\nprefix = \"cas/\"\ncache = true\n",
    );
    let config = dir.join("node.toml");
    std::fs::write(&config, text).unwrap();
    let mut child = Command::new(BIN)
        .arg("--config")
        .arg(&config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = Vec::new();
    let line = BufReader::new(child.stderr.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find(|line| {
            said.push(line.clone());
            line.contains(COMMAND)
        });
    let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
    let _ = kill_process(pid, Signal::TERM);
    let _ = child.wait();
    let line = line.unwrap_or_else(|| panic!("the start said no mount command: {said:?}"));
    let words: Vec<&str> = line[line.find(COMMAND).unwrap() + COMMAND.len()..]
        .split_whitespace()
        .collect();
    assert_eq!(words[..2], ["/sbin/mount_nfs", "-o"], "{line}");
    words[2]
        .split(',')
        .filter(|option| !option.starts_with("port=") && !option.starts_with("mountport="))
        .map(str::to_owned)
        .collect()
}

/// The export of a server mounted at a scratch directory: unmounted (forced, so that a mount the
/// kernel marked dead goes too) when dropped.
struct Mounted {
    point: PathBuf,
}

impl Mounted {
    fn new(options: &[String], port: u16, point: &Path) -> Self {
        let mut options = options.to_vec();
        options.push(format!("port={port}"));
        options.push(format!("mountport={port}"));
        let out = Command::new("/sbin/mount_nfs")
            .arg("-o")
            .arg(options.join(","))
            .arg("127.0.0.1:/")
            .arg(point)
            .output()
            .unwrap();
        assert!(out.status.success(), "mount_nfs: {out:?}");
        Self {
            point: point.to_owned(),
        }
    }

    /// Whether the listing of the mounts has an NFS mount at the mount point.
    fn listed(&self) -> bool {
        let real = std::fs::canonicalize(&self.point).unwrap_or_else(|_| self.point.clone());
        let out = Command::new("/sbin/mount").output().unwrap();
        String::from_utf8_lossy(&out.stdout).lines().any(|line| {
            [&self.point, &real]
                .iter()
                .any(|path| line.contains(&format!(" on {} (nfs", path.display())))
        })
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        let _ = Command::new("/sbin/umount")
            .arg("-f")
            .arg(&self.point)
            .status();
    }
}

/// A server of this test holding a request as `hold` says, on a thread of its own for the rest of
/// the test binary's life, its export mounted with the options of `tierstore`.
/// Its fields drop in their order: the mount goes before the scratch directory it is in.
struct Served {
    mounted: Mounted,
    point: PathBuf,
    gate: watch::Sender<bool>,
    events: Receiver<Event>,
    sender: Sender<Event>,
    /// The scratch directory: the node file, the control socket and the mount point.
    _dir: TestDir,
}

impl Served {
    fn new(name: &str, hold: Hold) -> Self {
        let roots = [
            Path::new(env!("CARGO_TARGET_TMPDIR")),
            &std::env::temp_dir(),
        ];
        let (dir, control) = TestDir::for_socket(&roots, name, "ctl.sock");
        let options = options_of_the_binary(dir.path(), &control);
        assert!(
            options.iter().any(|option| option == "deadtimeout=5"),
            "{options:?}"
        );
        let (sender, events) = channel();
        let (gate, closed) = watch::channel(false);
        let server = Jukebox {
            hold,
            gate: closed,
            asked: AtomicU64::new(0),
            events: Mutex::new(sender.clone()),
            uid: rustix::process::geteuid().as_raw(),
            gid: rustix::process::getegid().as_raw(),
        };
        let (ports, bound) = channel();
        drop(std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let listener = NFSTcpListener::bind("127.0.0.1:0", server).await.unwrap();
                ports.send(listener.get_listen_port()).unwrap();
                let _ = listener.handle_forever().await;
            });
        }));
        let port = bound.recv().unwrap();
        let point = dir.path().join("mnt");
        std::fs::create_dir(&point).unwrap();
        let mounted = Mounted::new(&options, port, &point);
        Self {
            mounted,
            point,
            gate,
            events,
            sender,
            _dir: dir,
        }
    }
}

/// Reads the slow file through the mount, on a thread of its own, and says what it got.
fn read_slow(path: PathBuf, events: Sender<Event>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let read = std::fs::read(&path).map_err(|error| error.to_string());
        let _ = events.send(Event::Read(read));
    })
}

/// The next event, which must come: the server and the reader both outlive the wait.
fn next(events: &Receiver<Event>) -> Event {
    events.recv().unwrap()
}

/// Asserts that a mount made with the options of `tierstore` outlives a read that its server
/// answers `NFS3ERR_JUKEBOX` for longer than the mount's dead timeout: the server is asked the
/// read a fourth time (from the second JUKEBOX on, the client sleeps 8 s and 16 s, longer than the
/// dead timeout of 5 s), and the reader has not ended with an error meanwhile; a file looked up
/// for the first time during that spell is answered; and once the server answers the read, the
/// reader gets the file's bytes and the mount is still listed and answers. Catches a mount without
/// `mutejukebox`, which the kernel marks dead about 5 s after the second JUKEBOX while its server
/// answers everything: the reader's read then fails (`ENXIO`) before the fourth JUKEBOX, and so
/// does every call on the mount after it, the look-up among them.
#[test]
fn a_mount_outlives_a_read_answered_jukebox_for_longer_than_its_dead_timeout() {
    let served = Served::new("nfs-jukebox", Hold::Jukebox);
    let (point, events) = (&served.point, &served.events);
    let reader = read_slow(point.join(SLOW), served.sender.clone());

    loop {
        match next(events) {
            Event::Jukebox(asked) if asked >= JUKEBOXES => break,
            Event::Jukebox(_) => {}
            Event::Held => panic!("a server that answers JUKEBOX holds no read unanswered"),
            Event::Read(read) => {
                panic!("the read ended before the server was asked it {JUKEBOXES} times: {read:?}")
            }
        }
    }
    let quick = std::fs::metadata(point.join(QUICK));
    assert!(
        quick.as_ref().is_ok_and(std::fs::Metadata::is_file),
        "a look-up during the JUKEBOX spell: {quick:?}"
    );

    served.gate.send_replace(true);
    let read = loop {
        match next(events) {
            Event::Jukebox(_) => {}
            Event::Held => panic!("a server that answers JUKEBOX holds no read unanswered"),
            Event::Read(read) => break read,
        }
    };
    assert_eq!(read, Ok(BYTES.to_vec()));
    reader.join().unwrap();
    assert!(served.mounted.listed(), "the mount is still listed");
    assert_eq!(std::fs::read(point.join(QUICK)).unwrap(), BYTES);
}

/// Asserts that on a mount made with the options of `tierstore`, a process waiting on a request
/// its server never answers is ended by SIGKILL while the request stays unanswered: the server is
/// asked the look-up of a name by the process (`stat`), and holds it; the process is killed, and
/// ends with the signal; and the mount is not dead: it is still listed, and a file looked up and
/// read through it for the first time is answered, all while the server still holds the look-up.
/// Catches a mount without `intr`: the killed process stays in the kernel until the kernel marks
/// the mount dead (the node file's dead timeout of 5 s after the request went unanswered), and
/// the read of the other file then fails.
#[test]
fn a_process_waiting_on_a_request_never_answered_is_ended_by_sigkill() {
    let served = Served::new("nfs-stalled", Hold::Unanswered);
    let point = &served.point;
    let mut waiting = Command::new("/usr/bin/stat")
        .arg(point.join(STALL))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    match next(&served.events) {
        Event::Held => {}
        other => panic!("the server was to be asked the look-up and hold it: {other:?}"),
    }
    waiting.kill().unwrap();
    let ended = waiting.wait().unwrap();
    assert_eq!(
        ended.signal(),
        Some(9),
        "the process ended by the signal: {ended:?}"
    );
    assert!(!*served.gate.borrow(), "the look-up was never answered");
    assert!(served.mounted.listed(), "the mount is still listed");
    let quick = std::fs::read(point.join(QUICK)).map_err(|error| error.to_string());
    assert_eq!(
        quick,
        Ok(BYTES.to_vec()),
        "a file read through the mount after the kill"
    );
    served.gate.send_replace(true);
}
