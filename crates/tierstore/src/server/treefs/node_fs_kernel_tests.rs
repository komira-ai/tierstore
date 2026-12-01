//! `NodeFs` over a real mount: what a process sees through `std::fs`, and what reaches the core.
//! A mount needs `/dev/fuse` and `fusermount3` (the mounting user is not root); where either is
//! missing the test says so on stderr and ends.

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

use tsfuse::abi::InitFlags;

use crate::server::treefs::serving::Serving;
use crate::server::treefs::testing::{Built, Rig, file, sample, sha, with_fuse};

/// A rig, and its core served on a mount of its mountpoint.
struct Mounted {
    /// Ended first: the mount goes before the directories do.
    serving: Option<Serving>,
    rig: Rig,
    root: String,
}

/// The mount of `built`, attached for one run, with the owner of the entries the test's user.
fn mounted(name: &str, built: Built) -> Mounted {
    let me = (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    );
    let rig = Rig::owned(name, built, me);
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = rig.attach(&root);
    let serving = Serving::mount(&rig.core, &rig.settings()).unwrap();
    Mounted {
        serving: Some(serving),
        rig,
        root,
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        if let Some(serving) = self.serving.take() {
            let _ = serving.unmount();
        }
    }
}

/// Runs `test` over the mount of the sample tree where a mount can be made.
fn with_mount(name: &str, test: impl FnOnce(&Mounted)) {
    with_fuse(|| test(&mounted(name, sample())));
}

impl Mounted {
    /// The path of `name` in the tree.
    fn at(&self, name: &str) -> std::path::PathBuf {
        self.rig
            .mountpoint
            .join("trees")
            .join(&self.root)
            .join(name)
    }

    /// What was served, by kind.
    fn served(&self, what: &str) -> usize {
        self.rig
            .core
            .served
            .lock()
            .unwrap()
            .iter()
            .filter(|got| **got == what)
            .count()
    }
}

fn errno_of(error: &std::io::Error) -> i32 {
    error.raw_os_error().unwrap()
}

const EACCES: i32 = 13;
const ENOENT: i32 = 2;

/// Asserts the namespace through the mount: the root and `trees` can be passed through and not
/// listed (`EACCES`), `views` and a digest the upstream has no tree of are not there, the answers
/// about the namespace are not kept by the kernel (a second miss is a second request), and a tree
/// the upstream gains after a miss is found by the next lookup, which attaches it with no run.
#[test]
fn the_namespace_can_be_passed_through_and_not_listed_and_a_tree_resolves_at_the_next_lookup() {
    with_mount("tfs-fuse-namespace", |m| {
        let mount = &m.rig.mountpoint;
        assert_eq!(errno_of(&std::fs::read_dir(mount).unwrap_err()), EACCES);
        assert_eq!(
            errno_of(&std::fs::read_dir(mount.join("trees")).unwrap_err()),
            EACCES
        );
        assert_eq!(
            std::fs::metadata(mount.join("trees")).unwrap().mode() & 0o7777,
            0o711
        );
        assert_eq!(std::fs::metadata(mount).unwrap().mode() & 0o7777, 0o711);
        assert_eq!(
            errno_of(&std::fs::metadata(mount.join("views")).unwrap_err()),
            ENOENT
        );
        let other = sha(b"a tree nobody has attached yet");
        let later = mount.join("trees").join(&other);
        let before = m.served("namespace");
        assert_eq!(errno_of(&std::fs::metadata(&later).unwrap_err()), ENOENT);
        let one = m.served("namespace") - before;
        assert!(one >= 1);
        assert_eq!(errno_of(&std::fs::metadata(&later).unwrap_err()), ENOENT);
        assert_eq!(m.served("namespace") - before, 2 * one);
        let digest = m
            .rig
            .upstream
            .built
            .lock()
            .unwrap()
            .add_tree(vec![("only", file(b"later"))]);
        let there = mount.join("trees").join(&digest);
        assert_eq!(std::fs::read(there.join("only")).unwrap(), b"later");
        assert_eq!(m.rig.core.implicit().len(), 1);
    });
}

/// Asserts that what is below a tree's root is kept by the kernel: a name that is there, a name
/// that is not (a negative entry) and a link's target cost the core one request each.
#[test]
fn what_is_below_a_tree_root_is_asked_of_the_core_once() {
    with_mount("tfs-fuse-cache", |m| {
        let _ = std::fs::metadata(m.at("bin/cc")).unwrap();
        let _ = std::fs::metadata(m.at("bin/nothing.h")).unwrap_err();
        let _ = std::fs::read_link(m.at("lib")).unwrap();
        let (lookups, links) = (m.served("lookup"), m.served("readlink"));
        assert_eq!(links, 1);
        for _ in 0..5 {
            let _ = std::fs::metadata(m.at("bin/cc")).unwrap();
            assert_eq!(
                errno_of(&std::fs::metadata(m.at("bin/nothing.h")).unwrap_err()),
                ENOENT
            );
            let _ = std::fs::read_link(m.at("lib")).unwrap();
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
            .find(|line| line.contains(m.rig.mountpoint.to_str().unwrap()))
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
        let file = m.at("include/a.h");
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
        let created = std::fs::File::create_new(m.at("include/new.h")).unwrap_err();
        assert_eq!(errno_of(&created), rofs);
        assert_eq!(
            errno_of(&std::fs::create_dir(m.at("include/d")).unwrap_err()),
            rofs
        );
        assert_eq!(errno_of(&std::fs::remove_file(&file).unwrap_err()), rofs);
        assert_eq!(
            errno_of(&std::fs::remove_dir(m.at("include")).unwrap_err()),
            rofs
        );
        assert_eq!(
            errno_of(&std::fs::rename(&file, m.at("include/b.h")).unwrap_err()),
            rofs
        );
        assert_eq!(
            errno_of(&std::fs::hard_link(&file, m.at("include/c.h")).unwrap_err()),
            rofs
        );
        let linked = std::os::unix::fs::symlink("x", m.at("include/l")).unwrap_err();
        assert_eq!(errno_of(&linked), rofs);
        let chmod = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
        assert_eq!(errno_of(&chmod.unwrap_err()), rofs);
        let node = rustix::fs::mknodat(
            rustix::fs::CWD,
            m.at("include/n"),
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
        assert_eq!(std::fs::metadata(&file).unwrap().len(), 6);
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
        let names: Vec<String> = (0..3000).map(|i| format!("f{i:05}")).collect();
        let built = Built::of(
            names
                .iter()
                .map(|name| (name.as_str(), file(b"")))
                .collect(),
        );
        let m = mounted("tfs-fuse-large", built);
        let mut listed: Vec<String> = std::fs::read_dir(m.at(""))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        listed.sort();
        assert_eq!(listed.len(), 3000);
        assert_eq!(listed[2999], "f02999");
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
