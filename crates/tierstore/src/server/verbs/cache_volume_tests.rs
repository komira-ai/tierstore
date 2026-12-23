//! `tierstore cache-volume` over a scratch root: the host's files (`etc/passwd`,
//! `proc/self/mountinfo`, the programs, the image, the mount point and the cache directory) are
//! files under it, and the programs are a fake runner that does to the scratch root what
//! `mkfs.xfs`, `losetup` and `mount` would do to the host: nothing is formatted, attached or
//! mounted for real.

use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use tierstore_testkit::dir::TestDir;

use super::{Machine, run, run_on};
use crate::server::update_hook::machine::{Call, Output, RunError, Runner};
use crate::server::verbs::testing::{args, status};

/// The volume's mount, as the file names it.
pub(super) const MOUNT: &str = "/var/lib/tierstore-cache";
/// The cache directory, below it.
pub(super) const CACHE: &str = "/var/lib/tierstore-cache/cas";
/// The image.
pub(super) const IMAGE: &str = "/var/lib/tierstore-cache.img";
/// The size of the image: 1 MiB.
const SIZE: u64 = 1 << 20;

/// A cache node's file whose `[local_cache.volume]` is `volume`, with the cache directory `cache`.
pub(super) fn file_text(cache: &str, volume: &str) -> String {
    format!(
        "[server]\nproxy_id = \"c1\"\n\n[local_cache]\npath = \"{cache}\"\nbudget = \"1GiB\"\n\n\
         [local_cache.volume]\n{volume}\n[cold_store]\nkind = \"memory\"\n"
    )
}

/// The volume of an image of [`SIZE`].
pub(super) fn image_volume() -> String {
    format!("mount = \"{MOUNT}\"\nimage = \"{IMAGE}\"\nsize = \"1MiB\"\n")
}

/// The volume of a mount the host makes itself.
pub(super) fn own_mount() -> String {
    format!("mount = \"{MOUNT}\"\n")
}

/// A loop device of the fake: its name, the file it is attached to, and whether it has direct
/// I/O.
#[derive(Clone, Debug)]
struct Loop {
    name: String,
    file: PathBuf,
    direct: bool,
}

/// What the fake programs do and have done.
#[derive(Default)]
struct State {
    /// Every call: the program's file name and its arguments.
    calls: Vec<String>,
    /// The loop devices.
    loops: Vec<Loop>,
    /// Whether an attach gives the device direct I/O (`--direct-io=on` takes effect).
    attach_direct: bool,
    /// Whether `--direct-io=on` on a device turns its direct I/O on.
    switch_direct: bool,
    /// Whether an attach attaches anything.
    attach_works: bool,
    /// A program that exits 1 with a line on standard error.
    failing: Option<&'static str>,
    /// A program that cannot be started.
    unstartable: Option<&'static str>,
}

/// The fake programs, over the mount list of the scratch root `root`.
pub(super) struct Programs {
    root: PathBuf,
    state: RefCell<State>,
}

impl Programs {
    fn new(root: &Path) -> Programs {
        Programs {
            root: root.to_path_buf(),
            state: RefCell::new(State {
                attach_direct: true,
                switch_direct: true,
                attach_works: true,
                ..State::default()
            }),
        }
    }

    /// Every call so far.
    pub(super) fn calls(&self) -> Vec<String> {
        self.state.borrow().calls.clone()
    }

    /// The calls of the program `name` so far.
    fn calls_of(&self, name: &str) -> usize {
        self.calls()
            .iter()
            .filter(|call| call.split(' ').next() == Some(name))
            .count()
    }

    /// A reboot: no loop device is attached, and the volume is not mounted.
    fn reboot(&self) {
        self.state.borrow_mut().loops.clear();
        fs::write(self.root.join("proc/self/mountinfo"), ROOT_LINE).unwrap();
    }

    fn answer(&self, name: &str, args: &[String]) -> Output {
        let mut state = self.state.borrow_mut();
        let ok = |stdout: String| Output {
            code: Some(0),
            stdout: stdout.into_bytes(),
            stderr: Vec::new(),
        };
        let words: Vec<&str> = args.iter().map(String::as_str).collect();
        match (name, words.as_slice()) {
            ("mkfs.xfs", ["-q", "-s", "size=4096", file]) => {
                assert!(Path::new(file).is_file(), "{file}");
                ok(String::new())
            }
            ("losetup", ["--noheadings", "--output", "NAME,DIO", "--associated", file]) => {
                let listed: String = state
                    .loops
                    .iter()
                    .filter(|l| l.file == Path::new(file))
                    .map(|l| format!("{} {}\n", l.name, u8::from(l.direct)))
                    .collect();
                ok(listed)
            }
            ("losetup", ["--find", "--show", "--direct-io=on", file]) => {
                let name = format!("/dev/loop{}", state.loops.len());
                if state.attach_works {
                    let direct = state.attach_direct;
                    state.loops.push(Loop {
                        name: name.clone(),
                        file: PathBuf::from(file),
                        direct,
                    });
                }
                ok(format!("{name}\n"))
            }
            ("losetup", ["--direct-io=on", device]) => {
                let switch = state.switch_direct;
                for l in state.loops.iter_mut().filter(|l| l.name == *device) {
                    l.direct |= switch;
                }
                ok(String::new())
            }
            ("mount", ["-t", "xfs", "-o", "noatime", device, point]) => {
                assert!(state.loops.iter().any(|l| l.name == *device), "{device}");
                mount_line(&self.root, Path::new(point), "xfs");
                ok(String::new())
            }
            other => panic!("a call the fake does not know: {other:?}"),
        }
    }
}

impl Runner for Programs {
    fn run(&self, call: &Call) -> Result<Output, RunError> {
        let name = Path::new(&call.program)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(
            call.program.starts_with('/'),
            "run by path: {}",
            call.program
        );
        {
            let mut state = self.state.borrow_mut();
            state.calls.push(
                format!("{name} {}", call.args.join(" "))
                    .trim_end()
                    .to_owned(),
            );
            if state.unstartable == Some(name.as_str()) {
                return Err(RunError::Spawn("no such file".to_owned()));
            }
            if state.failing == Some(name.as_str()) {
                return Ok(Output {
                    code: Some(1),
                    stdout: Vec::new(),
                    stderr: b"it broke\n".to_vec(),
                });
            }
        }
        Ok(self.answer(&name, &call.args))
    }
}

/// The first line of every mount list: the root file system.
const ROOT_LINE: &str = "21 0 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw,errors=remount-ro\n";

/// Adds a mount of `fstype` at `point` to the mount list of `root`, its spaces escaped as the
/// kernel writes them.
pub(super) fn mount_line(root: &Path, point: &Path, fstype: &str) {
    let list = root.join("proc/self/mountinfo");
    let mut text = fs::read_to_string(&list).unwrap();
    let id = text.lines().count() + 30;
    let point = point.display().to_string().replace(' ', "\\040");
    text.push_str(&format!(
        "{id} 21 7:{id} / {point} rw,noatime shared:{id} - {fstype} /dev/loop{id} rw\n"
    ));
    fs::write(list, text).unwrap();
}

/// The user and group the tests run as.
fn me() -> (u32, u32) {
    (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    )
}

/// A host under a scratch root: `etc/passwd` names the user the test runs as `tierstore` (so the
/// directory the verb gives the account is the test's to read and write), the mount list holds
/// the root file system alone, `/var/lib` is there, and so are the three programs.
pub(super) struct Host {
    _dir: TestDir,
    pub(super) root: PathBuf,
    pub(super) programs: Programs,
    config: PathBuf,
}

impl Host {
    pub(super) fn new(name: &str, text: &str) -> Host {
        let dir = TestDir::under(std::env::temp_dir(), name);
        let root = dir.path().to_path_buf();
        let (uid, gid) = me();
        for sub in ["etc", "proc/self", "run", "usr/sbin", "var/lib"] {
            fs::create_dir_all(root.join(sub)).unwrap();
        }
        fs::write(
            root.join("etc/passwd"),
            format!(
                "root:x:0:0:root:/root:/bin/sh\ntierstore:x:{uid}:{gid}::/:/usr/sbin/nologin\n"
            ),
        )
        .unwrap();
        fs::write(root.join("proc/self/mountinfo"), ROOT_LINE).unwrap();
        for program in ["mkfs.xfs", "losetup", "mount"] {
            fs::write(root.join("usr/sbin").join(program), b"").unwrap();
        }
        let config = root.join("config.toml");
        fs::write(&config, text).unwrap();
        Host {
            _dir: dir,
            programs: Programs::new(&root),
            root,
            config,
        }
    }

    /// `path`, absolute on the host, under the root.
    pub(super) fn at(&self, path: &str) -> PathBuf {
        self.root.join(path.trim_start_matches('/'))
    }

    /// Runs the verb: its status, what it wrote on standard output and on standard error.
    fn run(&self) -> (String, String, String) {
        let machine = Machine {
            root: self.root.clone(),
            runner: &self.programs,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_on(&machine, &self.config, &mut out, &mut err);
        (
            format!("{code:?}"),
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    /// Runs the verb, which must succeed: what it wrote on standard output.
    fn ok(&self) -> String {
        let (code, out, err) = self.run();
        assert_eq!(code, status(0), "{out}{err}");
        assert_eq!(err, "");
        out
    }

    /// Runs the verb, which must fail with status 1: the one line it wrote on standard error,
    /// without the verb's name and the newline.
    pub(super) fn fails(&self) -> String {
        let (code, out, err) = self.run();
        assert_eq!(code, status(1), "{out}{err}");
        err.strip_prefix("tierstore cache-volume: ")
            .and_then(|line| line.strip_suffix('\n'))
            .unwrap_or_else(|| panic!("not one line: {err:?}"))
            .to_owned()
    }

    /// Mounts a file system of `fstype` at `path` of the host.
    fn mounted(&self, path: &str, fstype: &str) {
        fs::create_dir_all(self.at(path)).unwrap();
        mount_line(&self.root, &self.at(path), fstype);
    }

    /// Names `owner` the user the test runs as, and `tierstore` another user.
    fn owned_by_another(&self, owner: &str) {
        let (uid, gid) = me();
        fs::write(
            self.at("/etc/passwd"),
            format!(
                "{owner}:x:{uid}:{gid}::/:/bin/sh\ntierstore:x:{}:{gid}::/:/usr/sbin/nologin\n",
                uid + 1
            ),
        )
        .unwrap();
    }
}

/// The mode bits of `path`.
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

/// Asserts that a mount already at the volume's mount, of `xfs` or of `ext4`, is taken as it is:
/// no image is made, no program runs (no `mkfs.xfs`, no `losetup`, no `mount`), and the cache
/// directory is made on it. Catches a run that formats, attaches or mounts over a file system
/// the host has mounted (the network install's partition).
#[test]
fn an_existing_mount_of_an_accepted_file_system_is_taken_as_it_is() {
    for fstype in ["xfs", "ext4"] {
        let host = Host::new("tcv-taken", &file_text(CACHE, &image_volume()));
        host.mounted(MOUNT, fstype);
        let out = host.ok();
        assert_eq!(
            out,
            format!(
                "{MOUNT} is mounted ({fstype}): taken as it is\n\
                 made the cache directory {CACHE}, owned by tierstore, mode 0750\n"
            )
        );
        assert_eq!(host.programs.calls(), Vec::<String>::new());
        assert!(!host.at(IMAGE).exists());
        assert!(host.at(CACHE).is_dir());
    }
}

/// Asserts that an image that is not there is made once: a sparse file of the size the file
/// says (its blocks hold less than its length), formatted by one `mkfs.xfs` of the file under its
/// own name (`.making`) before it is renamed to the image, attached by `losetup` with
/// `--direct-io=on`, and mounted at the mount with `-o noatime`, the mount point made mode 0755;
/// and that nothing named `.making` is left. Catches an image that is not sparse, a format of a
/// file another run may already have attached, a loop without direct I/O and a mount without
/// `noatime`.
#[test]
fn an_absent_image_is_made_once_sparse_formatted_attached_and_mounted_noatime() {
    let host = Host::new("tcv-make", &file_text(CACHE, &image_volume()));
    let out = host.ok();
    let image = host.at(IMAGE);
    let file = image.display().to_string();
    let point = host.at(MOUNT).display().to_string();
    assert_eq!(
        host.programs.calls(),
        [
            format!("mkfs.xfs -q -s size=4096 {file}.making"),
            format!("losetup --noheadings --output NAME,DIO --associated {file}"),
            format!("losetup --find --show --direct-io=on {file}"),
            format!("losetup --noheadings --output NAME,DIO --associated {file}"),
            format!("mount -t xfs -o noatime /dev/loop0 {point}"),
        ]
    );
    assert_eq!(
        out,
        format!(
            "made the mount point {MOUNT}\n\
             made the image {IMAGE} ({SIZE} bytes, sparse) and formatted it with mkfs.xfs\n\
             {file} is attached to /dev/loop0 with direct I/O\n\
             mounted /dev/loop0 at {MOUNT} (xfs, noatime)\n\
             made the cache directory {CACHE}, owned by tierstore, mode 0750\n"
        )
    );
    let meta = fs::metadata(&image).unwrap();
    assert_eq!(meta.len(), SIZE);
    assert!(meta.blocks() * 512 < SIZE, "{} blocks", meta.blocks());
    assert_eq!(mode(&image), 0o600);
    assert_eq!(mode(&host.at(MOUNT)), 0o755);
    assert!(!PathBuf::from(format!("{file}.making")).exists());
}

/// Asserts that a second start changes nothing (the volume is mounted: no program runs, the
/// image and the cache directory are as they were), and that a start after a reboot (nothing
/// attached or mounted) attaches and mounts the image that is there without formatting it again
/// or changing its size. Catches a unit that formats its image at every boot, which would empty
/// the cache.
#[test]
fn a_second_start_changes_nothing_and_a_reboot_formats_nothing() {
    let host = Host::new("tcv-again", &file_text(CACHE, &image_volume()));
    host.ok();
    fs::write(host.at(CACHE).join("entry"), b"kept").unwrap();
    let image = fs::metadata(host.at(IMAGE)).unwrap();
    let cache = fs::metadata(host.at(CACHE)).unwrap();
    let calls = host.programs.calls().len();

    let out = host.ok();
    assert_eq!(host.programs.calls().len(), calls);
    assert_eq!(
        out,
        format!(
            "{MOUNT} is mounted (xfs): taken as it is\n\
             the cache directory {CACHE} is tierstore's: taken as it is\n"
        )
    );
    let again = fs::metadata(host.at(IMAGE)).unwrap();
    assert_eq!(
        (again.len(), again.ino(), again.mtime()),
        (image.len(), image.ino(), image.mtime())
    );
    let again = fs::metadata(host.at(CACHE)).unwrap();
    assert_eq!((again.uid(), again.mode()), (cache.uid(), cache.mode()));

    host.programs.reboot();
    let out = host.ok();
    assert_eq!(host.programs.calls_of("mkfs.xfs"), 1);
    assert_eq!(host.programs.calls_of("mount"), 2);
    assert!(out.starts_with(&format!(
        "the image {IMAGE} is there ({SIZE} bytes): taken as it is\n"
    )));
    assert_eq!(fs::metadata(host.at(IMAGE)).unwrap().len(), SIZE);
    assert_eq!(fs::read(host.at(CACHE).join("entry")).unwrap(), b"kept");
}

/// Asserts that a fresh cache directory, made below the mount with a directory between, belongs
/// to the account `tierstore` (its user and group, mode 0750) and can be written by it: the
/// test's user, which the host's `etc/passwd` names `tierstore`, makes a file in it. The
/// directory between is made mode 0755 and the mount's root keeps its owner and mode. Catches the
/// start that fails with `EACCES` at the cache's lock under a directory of root's.
#[test]
fn a_fresh_cache_directory_is_the_accounts_and_writable_by_it() {
    let deep = "/var/lib/tierstore-cache/nodes/cas";
    let host = Host::new("tcv-fresh", &file_text(deep, &own_mount()));
    host.mounted(MOUNT, "xfs");
    fs::set_permissions(host.at(MOUNT), fs::Permissions::from_mode(0o711)).unwrap();
    let root_before = fs::metadata(host.at(MOUNT)).unwrap();
    let out = host.ok();
    assert_eq!(
        out,
        format!(
            "{MOUNT} is mounted (xfs): taken as it is\n\
             made /var/lib/tierstore-cache/nodes\n\
             made the cache directory {deep}, owned by tierstore, mode 0750\n"
        )
    );
    let (uid, gid) = me();
    let made = fs::metadata(host.at(deep)).unwrap();
    assert_eq!(
        (made.uid(), made.gid(), made.mode() & 0o7777),
        (uid, gid, 0o750)
    );
    assert_eq!(mode(&host.at("/var/lib/tierstore-cache/nodes")), 0o755);
    let root_after = fs::metadata(host.at(MOUNT)).unwrap();
    assert_eq!(
        (root_after.uid(), root_after.gid(), root_after.mode()),
        (root_before.uid(), root_before.gid(), root_before.mode())
    );
    fs::write(host.at(deep).join(".lock"), b"").unwrap();
    assert!(!PathBuf::from(format!("{}.making", host.at(deep).display())).exists());
}

/// Asserts that a cache directory that is there and is owned by `tierstore` is left as it is:
/// its mode and what it holds are unchanged.
#[test]
fn an_existing_cache_directory_of_the_account_is_left_with_what_it_holds() {
    let host = Host::new("tcv-kept", &file_text(CACHE, &own_mount()));
    host.mounted(MOUNT, "xfs");
    fs::create_dir(host.at(CACHE)).unwrap();
    fs::set_permissions(host.at(CACHE), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(host.at(CACHE).join("packs"), b"held").unwrap();
    host.ok();
    assert_eq!(mode(&host.at(CACHE)), 0o700);
    assert_eq!(fs::read(host.at(CACHE).join("packs")).unwrap(), b"held");

    // A directory between the mount and the cache directory that is there is kept as it is.
    let deep = "/var/lib/tierstore-cache/nodes/cas";
    let host = Host::new("tcv-kept-between", &file_text(deep, &own_mount()));
    host.mounted(MOUNT, "xfs");
    fs::create_dir(host.at("/var/lib/tierstore-cache/nodes")).unwrap();
    fs::set_permissions(
        host.at("/var/lib/tierstore-cache/nodes"),
        fs::Permissions::from_mode(0o711),
    )
    .unwrap();
    assert_eq!(
        host.ok(),
        format!(
            "{MOUNT} is mounted (xfs): taken as it is\n\
             made the cache directory {deep}, owned by tierstore, mode 0750\n"
        )
    );
    assert_eq!(mode(&host.at("/var/lib/tierstore-cache/nodes")), 0o711);
}

/// Asserts that a cache directory owned by another account (here the host's `etc/passwd` names
/// the owner `root`) with files in it fails the run, naming the path and the owner by name and
/// id, and is left as it is: its owner, mode and files. An owner no account names is named by its
/// id. Catches a unit that gives away a directory of another account with its files, or that
/// lets the instance start and fail at its lock forever.
#[test]
fn a_cache_directory_owned_by_another_account_fails_naming_it_and_its_owner() {
    let host = Host::new("tcv-other", &file_text(CACHE, &own_mount()));
    host.mounted(MOUNT, "xfs");
    fs::create_dir(host.at(CACHE)).unwrap();
    fs::write(host.at(CACHE).join("packs"), b"held").unwrap();
    let before = fs::metadata(host.at(CACHE)).unwrap();
    host.owned_by_another("root");
    let (uid, _) = me();
    assert_eq!(
        host.fails(),
        format!(
            "the cache directory {CACHE} is owned by root (user {uid}), not tierstore: the owner \
             of a directory that is there is never changed; give it to tierstore with what it \
             holds, or move it away"
        )
    );
    let after = fs::metadata(host.at(CACHE)).unwrap();
    assert_eq!((after.uid(), after.mode()), (before.uid(), before.mode()));
    assert_eq!(fs::read(host.at(CACHE).join("packs")).unwrap(), b"held");

    let (_, gid) = me();
    fs::write(
        host.at("/etc/passwd"),
        format!("tierstore:x:{}:{gid}::/:/usr/sbin/nologin\n", uid + 1),
    )
    .unwrap();
    assert!(
        host.fails()
            .contains(&format!("is owned by user {uid}, not tierstore"))
    );
}

/// Asserts that an image of another size than the file says fails the run before anything is
/// attached, and is left as it is (not resized, not formatted).
#[test]
fn an_image_of_another_size_fails_and_is_left_as_it_is() {
    let host = Host::new("tcv-size", &file_text(CACHE, &image_volume()));
    fs::write(host.at(IMAGE), vec![7_u8; 4096]).unwrap();
    assert_eq!(
        host.fails(),
        format!(
            "the image {IMAGE} is 4096 bytes and [local_cache.volume] says {SIZE}: an image is \
             never resized; give its size, or move it away for a new one"
        )
    );
    assert_eq!(host.programs.calls(), Vec::<String>::new());
    assert_eq!(fs::read(host.at(IMAGE)).unwrap(), vec![7_u8; 4096]);
}

/// Asserts that the run fails, and runs no program, on a mount of another file system at the
/// volume's mount, on two file systems stacked there, and on a file system mounted between the
/// mount and the cache directory or at the cache directory: in each case the cache would not be
/// on the volume.
#[test]
fn another_or_a_stacked_file_system_at_the_mount_fails() {
    let host = Host::new("tcv-tmpfs", &file_text(CACHE, &image_volume()));
    host.mounted(MOUNT, "tmpfs");
    assert_eq!(
        host.fails(),
        format!(
            "{MOUNT} is a mount of tmpfs, which is not xfs or ext4: the cache is not put on it"
        )
    );

    let host = Host::new("tcv-stacked", &file_text(CACHE, &image_volume()));
    host.mounted(MOUNT, "xfs");
    host.mounted(MOUNT, "overlay");
    assert_eq!(
        host.fails(),
        format!(
            "{MOUNT} has 2 file systems mounted on it, one on another (xfs, overlay): unmount all \
             but the volume's"
        )
    );

    let deep = "/var/lib/tierstore-cache/nodes/cas";
    for (cache, inner) in [(CACHE, CACHE), (deep, "/var/lib/tierstore-cache/nodes")] {
        let host = Host::new("tcv-inner", &file_text(cache, &own_mount()));
        host.mounted(MOUNT, "xfs");
        host.mounted(inner, "tmpfs");
        assert_eq!(
            host.fails(),
            format!(
                "a file system (tmpfs) is mounted at {}, between the volume's mount and the cache \
                 directory {cache}, which would be on it instead",
                host.at(inner).display()
            )
        );
        assert_eq!(host.programs.calls(), Vec::<String>::new());
    }
}

/// Asserts that the loop device gets direct I/O: an attach asks for it, a device the image is
/// attached to already without it has it turned on (and is the one mounted), and one whose
/// direct I/O stays off fails the run before anything is mounted. Catches a loop whose buffered
/// writes turn the cache's direct I/O into page-cache writes.
#[test]
fn the_loop_gets_direct_io() {
    let host = Host::new("tcv-dio-off", &file_text(CACHE, &image_volume()));
    fs::write(host.at(IMAGE), b"").unwrap();
    fs::File::options()
        .write(true)
        .open(host.at(IMAGE))
        .unwrap()
        .set_len(SIZE)
        .unwrap();
    host.programs.state.borrow_mut().loops.push(Loop {
        name: "/dev/loop7".to_owned(),
        file: host.at(IMAGE),
        direct: false,
    });
    host.ok();
    let file = host.at(IMAGE).display().to_string();
    let point = host.at(MOUNT).display().to_string();
    assert_eq!(
        host.programs.calls(),
        [
            format!("losetup --noheadings --output NAME,DIO --associated {file}"),
            "losetup --direct-io=on /dev/loop7".to_owned(),
            format!("losetup --noheadings --output NAME,DIO --associated {file}"),
            format!("mount -t xfs -o noatime /dev/loop7 {point}"),
        ]
    );

    let host = Host::new("tcv-dio-stuck", &file_text(CACHE, &image_volume()));
    {
        let mut state = host.programs.state.borrow_mut();
        state.attach_direct = false;
        state.switch_direct = false;
    }
    let file = host.at(IMAGE).display().to_string();
    assert_eq!(
        host.fails(),
        format!(
            "/dev/loop0, the loop device of {file}, has no direct I/O after losetup \
             --direct-io=on: the cache's writes would be buffered twice"
        )
    );
    assert_eq!(host.programs.calls_of("mount"), 0);
}

/// Asserts that an image attached to two loop devices, and an attach that attaches nothing,
/// fail the run before anything is mounted.
#[test]
fn an_image_on_two_loops_or_on_none_fails() {
    let host = Host::new("tcv-two-loops", &file_text(CACHE, &image_volume()));
    host.ok();
    host.programs.reboot();
    for name in ["/dev/loop3", "/dev/loop4"] {
        host.programs.state.borrow_mut().loops.push(Loop {
            name: name.to_owned(),
            file: host.at(IMAGE),
            direct: true,
        });
    }
    let file = host.at(IMAGE).display().to_string();
    assert_eq!(
        host.fails(),
        format!(
            "{file} is attached to 2 loop devices (/dev/loop3, /dev/loop4): detach all but one"
        )
    );

    let host = Host::new("tcv-no-loop", &file_text(CACHE, &image_volume()));
    host.programs.state.borrow_mut().attach_works = false;
    let file = host.at(IMAGE).display().to_string();
    assert_eq!(
        host.fails(),
        format!("losetup attached {file} to no loop device")
    );
    assert_eq!(host.programs.calls_of("mount"), 0);
}

/// Asserts that a volume of the host's own mount (no image) with nothing mounted fails the run:
/// the cache is never put on the root file system under the mount point.
#[test]
fn a_missing_mount_of_the_hosts_own_fails() {
    let host = Host::new("tcv-no-mount", &file_text(CACHE, &own_mount()));
    assert_eq!(
        host.fails(),
        format!(
            "nothing is mounted at {MOUNT} and [local_cache.volume] names no image: the host's own \
             mount of it (its partition, in the host's fstab) is missing"
        )
    );
    assert!(!host.at(CACHE).exists());
}

/// Asserts that a file with no volume has nothing to do (status 0, no program, nothing made), and
/// that a file that does not load or cannot be read, and a command line without `--config`, are
/// status 2.
#[test]
fn a_file_without_a_volume_has_nothing_to_do_and_a_bad_one_is_status_2() {
    let host = Host::new("tcv-none", "[server]\nproxy_id = \"c1\"\n");
    assert_eq!(
        host.ok(),
        format!(
            "{} has no [local_cache.volume]: nothing to do\n",
            host.config.display()
        )
    );
    assert_eq!(host.programs.calls(), Vec::<String>::new());

    let no_size = file_text(
        CACHE,
        &format!("mount = \"{MOUNT}\"\nimage = \"{IMAGE}\"\n"),
    );
    let host = Host::new("tcv-no-size", &no_size);
    let (code, out, err) = host.run();
    assert_eq!((code, out.as_str()), (status(2), ""));
    assert_eq!(
        err,
        format!(
            "tierstore cache-volume: {}: local_cache.volume.size: it is needed\n",
            host.config.display()
        )
    );
    fs::remove_file(&host.config).unwrap();
    let (code, _, err) = host.run();
    assert_eq!(code, status(2));
    assert!(
        err.starts_with(&format!(
            "tierstore cache-volume: reading {}: ",
            host.config.display()
        )),
        "{err}"
    );

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&args(&["cache-volume"]), &mut out, &mut err);
    assert_eq!(format!("{code:?}"), status(2));
    assert!(String::from_utf8(err).unwrap().contains("--config"));
}

/// Asserts that a program that is not on the host fails the run naming it and where it was looked
/// for, one that exits non-zero fails it with its status and what it said, and one that cannot be
/// started fails it naming the call; and that an image a failed format left under its own name
/// is not taken as the image, and is made again by the next run.
#[test]
fn a_missing_or_failing_program_fails_and_a_half_made_image_is_made_again() {
    let host = Host::new("tcv-programs", &file_text(CACHE, &image_volume()));
    fs::remove_file(host.at("/usr/sbin/mkfs.xfs")).unwrap();
    assert_eq!(
        host.fails(),
        "mkfs.xfs is in none of /usr/sbin, /usr/bin, /sbin, /bin"
    );
    // A directory of programs that cannot be looked in fails the run naming the path.
    fs::remove_dir_all(host.at("/usr/sbin")).unwrap();
    fs::write(host.at("/usr/sbin"), b"").unwrap();
    let why = host.fails();
    assert!(why.contains("/usr/sbin/mkfs.xfs: "), "{why}");
    fs::remove_file(host.at("/usr/sbin")).unwrap();
    fs::create_dir(host.at("/usr/sbin")).unwrap();
    for program in ["losetup", "mount"] {
        fs::write(host.at("/usr/sbin").join(program), b"").unwrap();
    }
    fs::create_dir_all(host.at("/sbin")).unwrap();
    fs::write(host.at("/sbin/mkfs.xfs"), b"").unwrap();

    host.programs.state.borrow_mut().failing = Some("mkfs.xfs");
    let file = host.at(IMAGE).display().to_string();
    assert_eq!(
        host.fails(),
        format!("/sbin/mkfs.xfs -q -s size=4096 {file}.making failed (exit 1): it broke")
    );
    assert!(!host.at(IMAGE).exists());
    assert!(PathBuf::from(format!("{file}.making")).exists());

    host.programs.state.borrow_mut().failing = None;
    host.ok();
    assert_eq!(host.programs.calls_of("mkfs.xfs"), 2);
    assert_eq!(fs::metadata(host.at(IMAGE)).unwrap().len(), SIZE);
    assert!(!PathBuf::from(format!("{file}.making")).exists());

    let host = Host::new("tcv-unstartable", &file_text(CACHE, &image_volume()));
    host.programs.state.borrow_mut().unstartable = Some("mount");
    let point = host.at(MOUNT).display().to_string();
    assert_eq!(
        host.fails(),
        format!("/usr/sbin/mount -t xfs -o noatime /dev/loop0 {point}: cannot run: no such file")
    );
}

/// Asserts the refusals of what is in the way: a mount point, an image or a cache directory that
/// is not a directory or a file of its kind, a link between the mount and the cache directory, a
/// directory a run left halfway made that holds something, a host without the account, and paths
/// that cannot be looked at.
#[test]
fn what_is_in_the_way_fails_the_run_naming_it() {
    let host = Host::new("tcv-point-file", &file_text(CACHE, &image_volume()));
    fs::write(host.at(MOUNT), b"").unwrap();
    assert_eq!(
        host.fails(),
        format!("{MOUNT} is not a directory: nothing is mounted on it")
    );

    let host = Host::new("tcv-image-dir", &file_text(CACHE, &image_volume()));
    fs::create_dir(host.at(IMAGE)).unwrap();
    assert_eq!(
        host.fails(),
        format!("{IMAGE} is not a regular file: it is not taken as the image")
    );

    let deep = "/var/lib/tierstore-cache/nodes/cas";
    let host = Host::new("tcv-link", &file_text(deep, &own_mount()));
    host.mounted(MOUNT, "xfs");
    symlink(
        host.at("/var/lib"),
        host.at("/var/lib/tierstore-cache/nodes"),
    )
    .unwrap();
    assert_eq!(
        host.fails(),
        "/var/lib/tierstore-cache/nodes is not a directory (a link or a file): the cache \
         directory is not made through it"
    );

    let host = Host::new("tcv-cache-file", &file_text(CACHE, &own_mount()));
    host.mounted(MOUNT, "xfs");
    fs::write(host.at(CACHE), b"").unwrap();
    assert_eq!(
        host.fails(),
        format!("the cache directory {CACHE} is not a directory (a link or a file)")
    );

    let host = Host::new("tcv-half-dir", &file_text(CACHE, &own_mount()));
    host.mounted(MOUNT, "xfs");
    let making = format!("{}.making", host.at(CACHE).display());
    fs::create_dir(&making).unwrap();
    host.ok();
    assert!(!Path::new(&making).exists());
    fs::remove_dir(host.at(CACHE)).unwrap();
    fs::create_dir(&making).unwrap();
    fs::write(Path::new(&making).join("x"), b"").unwrap();
    let why = host.fails();
    assert!(
        why.starts_with(&format!(
            "removing the directory a run left halfway made, {making}: "
        )),
        "{why}"
    );

    let host = Host::new("tcv-no-account", &file_text(CACHE, &own_mount()));
    host.mounted(MOUNT, "xfs");
    fs::write(host.at("/etc/passwd"), "root:x:0:0::/:/bin/sh\n").unwrap();
    assert_eq!(
        host.fails(),
        "/etc/passwd has no account tierstore, which the cache directory is made for: the \
         package's postinst makes it with systemd-sysusers"
    );
    fs::remove_file(host.at("/etc/passwd")).unwrap();
    assert!(host.fails().starts_with("reading "));
    fs::remove_file(host.at("/proc/self/mountinfo")).unwrap();
    assert!(host.fails().starts_with("reading the mounts, "));
}

/// Asserts the faults of a look at a path whose parent is a file (`ENOTDIR`, not "nothing
/// there"): of the image, of the mount point, of a directory between and of the cache directory.
#[test]
fn a_path_that_cannot_be_looked_at_fails_the_run() {
    let volume = format!("mount = \"{MOUNT}\"\nimage = \"/images/cache.img\"\nsize = \"1MiB\"\n");
    let host = Host::new("tcv-enotdir-image", &file_text(CACHE, &volume));
    fs::write(host.at("/images"), b"").unwrap();
    assert!(host.fails().starts_with("/images/cache.img: "));

    let volume = format!("mount = \"{MOUNT}\"\nimage = \"/images/cache.img\"\nsize = \"1MiB\"\n");
    let host = Host::new("tcv-enotdir-point", &file_text(CACHE, &volume));
    fs::create_dir(host.at("/images")).unwrap();
    fs::remove_dir(host.at("/var/lib")).unwrap();
    fs::write(host.at("/var/lib"), b"").unwrap();
    assert!(host.fails().starts_with(&format!("{MOUNT}: ")));

    let deep = "/var/lib/tierstore-cache/nodes/cas";
    let host = Host::new("tcv-enotdir-between", &file_text(deep, &own_mount()));
    mount_line(&host.root, &host.at(MOUNT), "xfs");
    fs::write(host.at(MOUNT), b"").unwrap();
    assert!(host.fails().starts_with("/var/lib/tierstore-cache/nodes: "));

    let host = Host::new("tcv-enotdir-cache", &file_text(CACHE, &own_mount()));
    mount_line(&host.root, &host.at(MOUNT), "xfs");
    fs::write(host.at(MOUNT), b"").unwrap();
    assert!(host.fails().starts_with(&format!("{CACHE}: ")));
}

/// Asserts that a run fails at once, doing nothing, while another run holds the lock
/// (`/run/tierstore-cache-volume.lock`), and goes on once it is let go; and that a run that cannot
/// open the lock fails naming it. Catches two runs (the unit and one by hand) that would both
/// make the image, one renaming the other's half-formatted file into place.
#[test]
fn a_run_while_another_holds_the_lock_does_nothing() {
    let host = Host::new("tcv-lock", &file_text(CACHE, &image_volume()));
    let held = fs::File::create(host.at("/run/tierstore-cache-volume.lock")).unwrap();
    held.lock().unwrap();
    assert_eq!(
        host.fails(),
        "another run of tierstore cache-volume holds /run/tierstore-cache-volume.lock: it makes \
         the volume, and this run does nothing"
    );
    assert_eq!(host.programs.calls(), Vec::<String>::new());
    assert!(!host.at(IMAGE).exists());
    drop(held);
    host.ok();

    fs::remove_file(host.at("/run/tierstore-cache-volume.lock")).unwrap();
    fs::remove_dir(host.at("/run")).unwrap();
    assert!(
        host.fails()
            .starts_with("opening the lock /run/tierstore-cache-volume.lock: ")
    );
}

/// Asserts that a mount whose path has a link on it fails, naming the link, before anything is
/// looked at or made: the host's list of mounts names the path the link leads to, so a mount
/// that is there would not be seen and an image would be mounted over it.
#[test]
fn a_mount_with_a_link_on_its_path_fails() {
    let host = Host::new("tcv-mount-link", &file_text(CACHE, &image_volume()));
    fs::create_dir(host.at("/srv")).unwrap();
    symlink(host.at("/srv"), host.at(MOUNT)).unwrap();
    assert_eq!(
        host.fails(),
        format!(
            "{MOUNT} is a link: [local_cache.volume] mount must be the path the host mounts at, \
             with no link on it"
        )
    );
    assert_eq!(host.programs.calls(), Vec::<String>::new());
    assert!(!host.at(IMAGE).exists());
}

/// Asserts the verb's command line as the unit gives it (`--config <file>`), on the host's own
/// root and runner: a file without `[local_cache.volume]` is status 0 and touches nothing of the
/// host; and that the dispatch of the verbs answers it by name.
#[test]
fn the_command_line_of_the_unit_runs_the_verb() {
    let host = Host::new("tcv-command-line", "[server]\nproxy_id = \"c1\"\n");
    let config = host.config.display().to_string();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(
        &args(&["cache-volume", "--config", config.as_str()]),
        &mut out,
        &mut err,
    );
    assert_eq!(format!("{code:?}"), status(0));
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!("{config} has no [local_cache.volume]: nothing to do\n")
    );
    assert_eq!(err, b"");
    let answered =
        crate::server::verbs::answer(&args(&["cache-volume", "--config", config.as_str()]));
    assert_eq!(answered.map(|code| format!("{code:?}")), Some(status(0)));
}
