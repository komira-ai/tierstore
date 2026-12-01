//! `NodeFs` over a real mount: what a process sees through `std::fs` of a placed tree, and what
//! reaches the core. The tree is placed at an fs location of the node's tree store and served
//! from the read path through the mount protocol, over the fake engine of the fetch crates, as the
//! node serves it: its files are read through the tree's session, and only through it. A mount
//! needs `/dev/fuse` and `fusermount3` (the mounting user is not root); where either is missing
//! the test says so on stderr and ends.

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use tierstore_list::TreeListL2;
use tsfuse::abi::InitFlags;

use crate::server::local_cache::served::Session;
use crate::server::local_cache::served::testing::Served;
use crate::server::local_cache::trees::testing::{fs_at, image_request_of};
use crate::server::provider::testing::sidecar_of;
use crate::server::treefs::core::FIXED_MTIME;
use crate::server::treefs::live_testing::Live;
use crate::server::treefs::serving::Serving;
use crate::server::treefs::testing::{sha, with_fuse};
use crate::{ListEntry, ListKind, Mode, TreeDigest, TreeList};

/// The fs location the tree of a [`Mounted`] is placed at: below a directory the mount passes
/// through.
const AT: &str = "jobs/one";

/// A live core with a tree placed and served, and its file system served on a mount of its mount
/// point.
struct Mounted {
    /// Ended first: the mount goes before the directories do.
    serving: Option<Serving>,
    live: Live,
    read_path: Served,
    /// The session of the placed tree, which the read path keeps for as long as the mount runs.
    _session: Arc<Session>,
    /// Last: the cache's work and the core's requests run on it.
    runtime: tokio::runtime::Runtime,
}

/// The user of the tests: the owner of every entry of a mount, so that the kernel's checks of the
/// modes pass for it.
fn me() -> (u32, u32) {
    (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    )
}

/// Places `list` at the fs location `at` of the node's tree store of `live`, and has the read path
/// know its tree at that location; the tree's digest.
fn place(live: &Live, served: &Served, list: &TreeList, at: &str) -> TreeDigest {
    let request = image_request_of(list, vec![fs_at(at)]);
    let digest = request.digest;
    live.bench.store.create_image(request).expect("placed");
    let v2 = Bytes::from(list.encode_v2().expect("an encoding"));
    let l2 = TreeListL2::open(sidecar_of(&live.bench.pack, &v2)).expect("a list");
    served.trees.known(digest, at, Arc::new(l2));
    digest
}

/// A file of no bytes, `path`.
fn empty_file(path: String) -> ListEntry {
    ListEntry {
        path,
        kind: ListKind::File {
            mode: Mode::new(0o644).expect("a mode"),
            size: 0,
            source: None,
            sha256: Some(TreeDigest::of(b"")),
        },
    }
}

/// The small tree of the bench with `extra` entries beside its own, placed at [`AT`], its trees
/// served by `make`, and the file system of the live core mounted.
fn mounted_over(name: &str, make: fn(&str, u64, u64) -> Served, extra: Vec<ListEntry>) -> Mounted {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (live, served, session) = runtime.block_on(async {
        let live = Live::owned(name, me()).await;
        let served = make(&format!("{name}-served"), 1 << 30, 1 << 40);
        assert!(live.cache.serve_trees(served.trees.clone()));
        let mut list = live.bench.list();
        list.entries.extend(extra);
        let digest = place(&live, &served, &list, AT);
        let session = served.trees.open(&digest).await.expect("a session");
        (live, served, session)
    });
    // A session that reads through the mount protocol finds the pack's one cell present: the
    // files are read at once.
    if let Some(tree) = session.tree() {
        served.publish_first(tree, live.bench.pack.bytes());
    }
    let serving = Serving::mount(&live.core, &live.settings()).unwrap();
    Mounted {
        serving: Some(serving),
        live,
        read_path: served,
        _session: session,
        runtime,
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        if let Some(serving) = self.serving.take() {
            let _ = serving.unmount();
        }
    }
}

/// Runs `test` over the mount of the bench's small tree where a mount can be made.
fn with_mount(name: &str, test: impl FnOnce(&Mounted)) {
    with_fuse(|| test(&mounted_over(name, Served::new, Vec::new())));
}

impl Mounted {
    /// The path of `name` in the tree.
    fn at(&self, name: &str) -> PathBuf {
        self.live.mountpoint.join(AT).join(name)
    }

    /// The mount's own path `name`.
    fn mount(&self, name: &str) -> PathBuf {
        self.live.mountpoint.join(name)
    }

    /// What was served, by kind.
    fn served(&self, what: &str) -> usize {
        self.live
            .core
            .served
            .lock()
            .unwrap()
            .iter()
            .filter(|got| **got == what)
            .count()
    }

    /// The bytes of the pack's blob `blob`: the file of the small tree that is a member of it.
    fn blob(&self, blob: usize) -> Vec<u8> {
        let (_, offset, size) = self.live.bench.pack.blobs[blob].clone();
        let (offset, size) = (offset as usize, size as usize);
        self.live.bench.pack.bytes()[offset..offset + size].to_vec()
    }
}

fn errno_of(error: &std::io::Error) -> i32 {
    error.raw_os_error().unwrap()
}

/// The names in the directory `path`, sorted.
fn names(path: &Path) -> Vec<String> {
    let mut listed: Vec<String> = std::fs::read_dir(path)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    listed.sort();
    listed
}

const EACCES: i32 = 13;
const EIO: i32 = 5;
const ENOENT: i32 = 2;

/// Asserts that a placed tree reads as its manifest says through a real mount: the names, the
/// contents of the files that are members of the pack (through the tree's session), an empty
/// file, a link, the modes, sizes, owner, link counts and the fixed modification time.
#[test]
fn a_placed_tree_reads_through_the_mount_as_its_manifest_says() {
    with_mount("tfs-fuse-read", |m| {
        assert_eq!(
            names(&m.at("")),
            ["bin", "empty", "lib", "link", "zero"].map(str::to_owned)
        );
        assert_eq!(names(&m.at("bin")), ["other", "tool"].map(str::to_owned));
        assert_eq!(std::fs::read(m.at("bin/tool")).unwrap(), m.blob(0));
        assert_eq!(std::fs::read(m.at("bin/other")).unwrap(), m.blob(1));
        assert_eq!(std::fs::read(m.at("lib/deep/data")).unwrap(), m.blob(2));
        assert!(std::fs::read(m.at("zero")).unwrap().is_empty());
        assert_eq!(
            std::fs::read_link(m.at("link")).unwrap(),
            Path::new("bin/tool")
        );
        assert_eq!(std::fs::read(m.at("link")).unwrap(), m.blob(0));
        let tool = std::fs::metadata(m.at("bin/tool")).unwrap();
        assert_eq!(
            (tool.mode() & 0o777, tool.size(), tool.nlink()),
            (0o755, 1000, 1)
        );
        assert_eq!((tool.uid(), tool.gid()), me());
        assert_eq!(tool.mtime(), FIXED_MTIME as i64);
        let other = std::fs::metadata(m.at("bin/other")).unwrap();
        assert_eq!((other.mode() & 0o7777, other.size()), (0o644, 2000));
        let zero = std::fs::metadata(m.at("zero")).unwrap();
        assert_eq!((zero.mode() & 0o7777, zero.size()), (0o644, 0));
        let bin = std::fs::metadata(m.at("bin")).unwrap();
        assert!(bin.is_dir());
        assert_eq!((bin.mode() & 0o7777, bin.nlink()), (0o755, 2));
        let empty = std::fs::metadata(m.at("empty")).unwrap();
        assert!(empty.is_dir());
        assert!(names(&m.at("empty")).is_empty());
        assert_eq!(std::fs::metadata(m.at("")).unwrap().nlink(), 5);
        let link = std::fs::symlink_metadata(m.at("link")).unwrap();
        assert!(link.file_type().is_symlink());
        assert_eq!((link.mode() & 0o777, link.size()), (0o777, 8));
    });
}

/// Asserts the namespace through the mount: the root, `trees` and the directory above a location
/// can be passed through and not listed (`EACCES`), `views` is not there, no tree is attached by
/// its digest (`trees/<digest>` is not there, the digest of a placed tree included), the answers
/// about the namespace are not kept by the kernel (a second miss is a second request), and a tree
/// placed after a miss is found by the next lookup, which attaches it with no run.
#[test]
fn the_namespace_can_be_passed_through_and_not_listed_and_a_tree_resolves_at_the_next_lookup() {
    with_mount("tfs-fuse-namespace", |m| {
        for dir in [m.mount(""), m.mount("trees"), m.mount("jobs")] {
            assert_eq!(errno_of(&std::fs::read_dir(&dir).unwrap_err()), EACCES);
            assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o7777, 0o711);
        }
        assert_eq!(
            errno_of(&std::fs::metadata(m.mount("views")).unwrap_err()),
            ENOENT
        );
        let placed = TreeDigest::of(&m.live.bench.image_bytes());
        for digest in [placed.to_string(), sha(b"a tree nobody has placed")] {
            let named = m.mount("trees").join(digest);
            assert_eq!(errno_of(&std::fs::metadata(named).unwrap_err()), ENOENT);
        }
        let later = m.mount("jobs/two");
        let before = m.served("namespace");
        assert_eq!(errno_of(&std::fs::metadata(&later).unwrap_err()), ENOENT);
        let one = m.served("namespace") - before;
        assert!(one >= 1);
        assert_eq!(errno_of(&std::fs::metadata(&later).unwrap_err()), ENOENT);
        assert_eq!(m.served("namespace") - before, 2 * one);
        assert!(m.live.core.implicit().is_empty());
        let mut list = m.live.bench.list();
        list.entries
            .retain(|entry| entry.path == "bin/other" || entry.path == "empty");
        {
            let _entered = m.runtime.enter();
            let _ = place(&m.live, &m.read_path, &list, "jobs/two");
        }
        assert_eq!(names(&later), ["bin", "empty"].map(str::to_owned));
        assert_eq!(m.live.core.implicit().len(), 1);
    });
}

/// Asserts that what is below a tree's root is kept by the kernel: a name that is there, a name
/// that is not (a negative entry) and a link's target cost the core one request each.
#[test]
fn what_is_below_a_tree_root_is_asked_of_the_core_once() {
    with_mount("tfs-fuse-cache", |m| {
        let _ = std::fs::metadata(m.at("bin/tool")).unwrap();
        let _ = std::fs::metadata(m.at("bin/nothing.h")).unwrap_err();
        let _ = std::fs::read_link(m.at("link")).unwrap();
        let (lookups, links) = (m.served("lookup"), m.served("readlink"));
        assert_eq!(links, 1);
        for _ in 0..5 {
            let _ = std::fs::metadata(m.at("bin/tool")).unwrap();
            assert_eq!(
                errno_of(&std::fs::metadata(m.at("bin/nothing.h")).unwrap_err()),
                ENOENT
            );
            let _ = std::fs::read_link(m.at("link")).unwrap();
        }
        assert_eq!(m.served("lookup"), lookups);
        assert_eq!(m.served("readlink"), links);
    });
}

/// Asserts that a listing is made with entries (`READDIRPLUS`): the core counts a lookup for each
/// entry the kernel was sent, and the listing needs no lookup of the names after it.
#[test]
fn a_listing_is_made_with_entries() {
    with_mount("tfs-fuse-plus", |m| {
        let before = m.served("lookup");
        let count = std::fs::read_dir(m.at("")).unwrap().count();
        assert_eq!(count, 5);
        assert_eq!(m.served("count"), 5);
        assert_eq!(m.served("lookup"), before);
        let _ = std::fs::metadata(m.at("bin")).unwrap();
        assert_eq!(m.served("lookup"), before);
    });
}

/// Asserts that the mount is a FUSE file system named for tierstore with the kernel checking the
/// modes.
#[test]
fn the_mount_is_named_and_checked_by_the_kernel() {
    with_mount("tfs-fuse-info", |m| {
        let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        let line = info
            .lines()
            .find(|line| line.contains(m.live.mountpoint.to_str().unwrap()))
            .unwrap();
        assert!(line.contains("fuse.tierstore-fs"), "{line}");
        assert!(line.contains("default_permissions"), "{line}");
        assert!(!line.contains("allow_other"), "{line}");
    });
}

/// Asserts that every request that would change a tree is `EROFS`, whether the file is opened for
/// writing, created, made, removed, renamed, linked, changed or given an attribute, and that the
/// extended attributes are not there (`EOPNOTSUPP`).
#[test]
fn every_request_that_would_change_a_tree_is_read_only() {
    with_mount("tfs-fuse-erofs", |m| {
        let rofs = rustix::io::Errno::ROFS.raw_os_error();
        let file = m.at("bin/other");
        let opened = std::fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap_err();
        assert_eq!(errno_of(&opened), rofs);
        let appended = std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap_err();
        assert_eq!(errno_of(&appended), rofs);
        let created = std::fs::File::create_new(m.at("bin/new.h")).unwrap_err();
        assert_eq!(errno_of(&created), rofs);
        assert_eq!(
            errno_of(&std::fs::create_dir(m.at("bin/d")).unwrap_err()),
            rofs
        );
        assert_eq!(errno_of(&std::fs::remove_file(&file).unwrap_err()), rofs);
        assert_eq!(
            errno_of(&std::fs::remove_dir(m.at("bin")).unwrap_err()),
            rofs
        );
        assert_eq!(
            errno_of(&std::fs::rename(&file, m.at("bin/b.h")).unwrap_err()),
            rofs
        );
        assert_eq!(
            errno_of(&std::fs::hard_link(&file, m.at("bin/c.h")).unwrap_err()),
            rofs
        );
        let linked = std::os::unix::fs::symlink("x", m.at("bin/l")).unwrap_err();
        assert_eq!(errno_of(&linked), rofs);
        let chmod = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
        assert_eq!(errno_of(&chmod.unwrap_err()), rofs);
        let node = rustix::fs::mknodat(
            rustix::fs::CWD,
            m.at("bin/n"),
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        );
        assert_eq!(node.unwrap_err().raw_os_error(), rofs);
        let flags = rustix::fs::XattrFlags::empty();
        let set = rustix::fs::setxattr(&file, "user.x", b"v", flags);
        assert_eq!(set.unwrap_err().raw_os_error(), rofs);
        let remove = rustix::fs::removexattr(&file, "user.x");
        assert_eq!(remove.unwrap_err().raw_os_error(), rofs);
        let unsupported = rustix::io::Errno::OPNOTSUPP.raw_os_error();
        let get = rustix::fs::getxattr(&file, "user.x", &mut [0u8; 8]);
        assert_eq!(get.unwrap_err().raw_os_error(), unsupported);
        let list = rustix::fs::listxattr(&file, &mut [0u8; 8]);
        assert_eq!(list.unwrap_err().raw_os_error(), unsupported);
        assert_eq!(std::fs::read(&file).unwrap(), m.blob(1));
    });
}

/// Asserts that a name that is not text is not there.
#[test]
fn a_name_that_is_not_text_is_not_there() {
    use std::os::unix::ffi::OsStrExt as _;
    with_mount("tfs-fuse-bytes", |m| {
        let odd = m.at("").join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
        assert_eq!(errno_of(&std::fs::metadata(odd).unwrap_err()), ENOENT);
    });
}

/// Asserts that a directory too large for one reply is listed whole: the first reply is made with
/// entries and the next ones are plain listings.
#[test]
fn a_directory_too_large_for_one_reply_is_listed_whole() {
    with_fuse(|| {
        let extra = (0..3000).map(|i| empty_file(format!("f{i:05}"))).collect();
        let m = mounted_over("tfs-fuse-large", Served::new, extra);
        let mut wanted: Vec<String> = (0..3000).map(|i| format!("f{i:05}")).collect();
        wanted.extend(["bin", "empty", "lib", "link", "zero"].map(str::to_owned));
        wanted.sort();
        assert_eq!(names(&m.at("")), wanted);
        assert!(m.served("readdir") > 1);
    });
}

/// Asserts that a mount never asks the kernel for passthrough, whatever the kernel offers, and so
/// leaves the stack depth 0, on which the job's overlay stacks.
#[test]
fn a_mount_does_not_ask_for_passthrough() {
    with_mount("tfs-fuse-no-passthrough", |m| {
        let outcome = m.serving.as_ref().unwrap().outcome();
        assert!(!outcome.flags.contains(InitFlags::PASSTHROUGH));
        assert_eq!(outcome.max_stack_depth, 0);
    });
}

/// Asserts that a file of a tree whose session reads in this process (the NFS front's) is `EIO`
/// through the FUSE mount, as any file with bytes that has no session of the mount protocol is,
/// and that the names, the sizes and the files of no bytes of the same tree are served as before.
#[test]
fn a_file_of_a_tree_read_in_this_process_is_eio_through_the_mount() {
    with_fuse(|| {
        let m = mounted_over("tfs-fuse-in-process", Served::in_process, Vec::new());
        assert_eq!(
            names(&m.at("")),
            ["bin", "empty", "lib", "link", "zero"].map(str::to_owned)
        );
        assert_eq!(std::fs::metadata(m.at("bin/tool")).unwrap().len(), 1000);
        assert!(std::fs::read(m.at("zero")).unwrap().is_empty());
        let read = std::fs::read(m.at("bin/tool")).unwrap_err();
        assert_eq!(errno_of(&read), EIO);
    });
}
