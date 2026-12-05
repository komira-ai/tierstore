//! The real Mac of the update check: what it takes from the first check's Mac, the files it reads,
//! measures and removes, and the GET, the stat and the reads of a mount that it gives up after a
//! bound, on whatever system the tests run on.

use std::os::unix::fs::symlink;

use tierstore_testkit::dir::TestDir;
use tierstore_testkit::port::{Reserved, dead_addr};

use super::*;

fn mac() -> RealMac {
    RealMac::start().unwrap()
}

/// Makes a pipe at `path`; a read of it waits for a writer that never comes, so it cannot finish
/// within any bound. rustix makes a FIFO only on Linux (it has no `mknodat` on macOS), so the parts
/// of the tests that need one run on Linux, where the PR check measures coverage.
#[cfg(target_os = "linux")]
fn fifo(path: &std::path::Path) {
    rustix::fs::mknodat(
        rustix::fs::CWD,
        path,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
}

/// Asserts that the ids, the programs, the files, the directories, the upstream, the clock and the
/// pause are the first check's Mac's own: the process's effective user and group, a program's
/// status and output, a file written with its parents, a directory made, an object put into the
/// upstream and got back.
#[test]
fn what_the_update_check_asks_of_the_mac_is_the_macs_own() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-update-delegates");
    let mut mac = mac();
    assert_eq!(
        mac.ids(),
        (
            rustix::process::geteuid().as_raw(),
            rustix::process::getegid().as_raw()
        )
    );
    let ran = mac.run("/bin/sh", &["-c", "echo out; exit 3"]).unwrap();
    assert_eq!(
        ran,
        Ran {
            code: Some(3),
            stdout: "out\n".to_owned(),
            stderr: String::new(),
        }
    );
    let made = dir.path().join("a/b");
    mac.make_dir(&made).unwrap();
    assert!(mac.is_dir(&made, Duration::from_secs(60)));
    let file = made.join("f");
    mac.write(&file, b"bytes", 0o600).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"bytes");
    assert!(!mac.is_dir(&file, Duration::from_secs(60)));
    assert!(!mac.is_dir(&made.join("none"), Duration::from_secs(60)));
    let upstream = mac.upstream();
    assert!(upstream.starts_with("127.0.0.1:"), "{upstream}");
    mac.put("build-cas", "cas/k", b"bytes").unwrap();
    assert_eq!(
        mac.get(&upstream, "/build-cas/cas/k", Duration::from_secs(60))
            .unwrap(),
        (200, "bytes".to_owned())
    );
    let before = mac.now();
    mac.pause(Duration::ZERO);
    assert!(mac.now() >= before);
}

/// Asserts that a file's bytes and size are what it holds, and that a file that is not there is
/// named, with the system's words, by each.
#[test]
fn a_file_is_read_and_measured_or_named_when_it_is_not_there() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-update-read");
    let mut mac = mac();
    let file = dir.path().join("f");
    std::fs::write(&file, b"twelve bytes").unwrap();
    assert_eq!(mac.read(&file).unwrap(), b"twelve bytes");
    assert_eq!(mac.size(&file).unwrap(), 12);
    let none = dir.path().join("none");
    let missing = format!("{}: No such file or directory (os error 2)", none.display());
    assert_eq!(mac.read(&none).unwrap_err(), missing);
    assert_eq!(mac.size(&none).unwrap_err(), missing);
}

/// Asserts that a directory with what is in it, a file, and a link (the link alone, not what it
/// points at) are removed, that a path that is not there is removed too, and that a path below a
/// file is named.
#[test]
fn a_path_is_removed_whatever_it_is() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-update-remove");
    let mut mac = mac();
    let many = dir.path().join("d");
    std::fs::create_dir_all(many.join("sub")).unwrap();
    std::fs::write(many.join("sub/f"), b"x").unwrap();
    mac.remove(&many).unwrap();
    assert!(!many.exists());
    let file = dir.path().join("file");
    std::fs::write(&file, b"x").unwrap();
    mac.remove(&file).unwrap();
    assert!(!file.exists());
    let target = dir.path().join("target");
    std::fs::create_dir(&target).unwrap();
    let link = dir.path().join("link");
    symlink(&target, &link).unwrap();
    mac.remove(&link).unwrap();
    assert!(link.symlink_metadata().is_err());
    assert!(target.is_dir());
    mac.remove(&dir.path().join("none")).unwrap();
    std::fs::write(dir.path().join("plain"), b"").unwrap();
    let below = dir.path().join("plain/x");
    let said = mac.remove(&below).unwrap_err();
    assert!(
        said.starts_with(&format!("{}: ", below.display())),
        "{said}"
    );
}

/// Asserts that a GET of a node that holds the connection and answers nothing is given up after
/// its bound, naming the request and the bound, and that an address where nothing listens fails
/// the GET with the request named.
#[test]
fn a_get_is_given_up_after_its_bound() {
    let mut mac = mac();
    let held = Reserved::new();
    let silent = held.addr();
    let _listener = held.listen();
    assert_eq!(
        mac.get(&silent.to_string(), "/readyz", Duration::ZERO)
            .unwrap_err(),
        format!("GET http://{silent}/readyz: no answer within 0ns")
    );
    let dead = dead_addr().to_string();
    let said = mac
        .get(&dead, "/readyz", Duration::from_secs(60))
        .unwrap_err();
    assert!(
        said.starts_with(&format!("GET http://{dead}/readyz: ")),
        "{said}"
    );
}

/// Asserts that file `n` of a tree laid out at a directory is read, counted round and round, that
/// a file that is not the tree's is named with what is wrong, and that a file that cannot be read
/// within the bound (a pipe nobody writes) is given up, naming the file and the bound.
#[test]
fn a_file_of_a_tree_is_read_by_its_number_within_a_bound() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-update-one");
    let mut mac = mac();
    let tree = Arc::new(Tree::new("mac-update", 4, 64).unwrap());
    tree.lay_out(dir.path());
    for n in [0, 1, 5] {
        assert_eq!(
            mac.read_one(&tree, n, dir.path(), Duration::from_secs(60)),
            Ok(())
        );
    }
    std::fs::write(dir.path().join("d0000/f0000001"), [0u8; 64]).unwrap();
    assert_eq!(
        mac.read_one(&tree, 1, dir.path(), Duration::from_secs(60))
            .unwrap_err(),
        "d0000/f0000001: 64 bytes that are not the tree's 64"
    );

    #[cfg(target_os = "linux")]
    {
        let path = tree.nth_path(0).to_owned();
        let pipe = dir.path().join(&path);
        std::fs::remove_file(&pipe).unwrap();
        fifo(&pipe);
        assert_eq!(
            mac.read_one(&tree, 0, dir.path(), Duration::ZERO)
                .unwrap_err(),
            format!("{}/{path} was not read within 0ns", dir.path().display())
        );
        // The reader that is left is let go: it reads nothing and ends.
        drop(std::fs::OpenOptions::new().write(true).open(&pipe).unwrap());
    }
}

/// Asserts that a whole tree laid out at a directory is listed and read, that one with a file that
/// is not the tree's is named with the directory and what is wrong, and that a read that cannot
/// finish within the bound (a file that is a pipe nobody writes) is given up, naming the directory
/// and the bound.
#[test]
fn a_whole_tree_is_read_within_a_bound() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-update-whole");
    let mut mac = mac();
    let tree = Arc::new(Tree::new("mac-update-whole", 4, 64).unwrap());
    tree.lay_out(dir.path());
    assert_eq!(
        mac.read_tree(&tree, dir.path(), Duration::from_secs(60)),
        Ok(())
    );
    std::fs::write(dir.path().join("d0000/f0000001"), [0u8; 64]).unwrap();
    assert_eq!(
        mac.read_tree(&tree, dir.path(), Duration::from_secs(60))
            .unwrap_err(),
        format!(
            "the tree at {}: d0000/f0000001: 64 bytes that are not the tree's 64",
            dir.path().display()
        )
    );

    #[cfg(target_os = "linux")]
    {
        let pipe = dir.path().join(tree.nth_path(0));
        std::fs::remove_file(&pipe).unwrap();
        fifo(&pipe);
        assert_eq!(
            mac.read_tree(&tree, dir.path(), Duration::ZERO)
                .unwrap_err(),
            format!(
                "the tree at {} was not read within 0ns",
                dir.path().display()
            )
        );
        // The reader that is left is let go: it reads nothing and ends.
        drop(std::fs::OpenOptions::new().write(true).open(&pipe).unwrap());
    }
}
