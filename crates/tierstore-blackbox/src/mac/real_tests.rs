//! The real Mac's parts that are no Mac's: programs, files, the loopback upstream, HTTP, the
//! provider's socket, the tree read and the clock, on whatever system the tests run on.

use std::os::unix::fs::PermissionsExt as _;

use tierstore_testkit::dir::TestDir;
use tierstore_testkit::port::dead_addr;

use super::*;
use crate::provider::{Code, source};

fn mac() -> RealMac {
    RealMac::start().unwrap()
}

/// Asserts that a program's status, output and errors are what it gave, that a signal's end has
/// no status, and that a program that cannot be started is named.
#[test]
fn a_program_says_its_status_output_and_errors() {
    let mut mac = mac();
    let ran = mac
        .run("/bin/sh", &["-c", "echo out; echo err >&2; exit 3"])
        .unwrap();
    assert_eq!(
        ran,
        Ran {
            code: Some(3),
            stdout: "out\n".to_owned(),
            stderr: "err\n".to_owned(),
        }
    );
    assert!(!ran.ok());
    assert!(mac.run("/bin/sh", &["-c", "exit 0"]).unwrap().ok());
    assert_eq!(
        mac.run("/bin/sh", &["-c", "kill -9 $$"]).unwrap().code,
        None
    );
    let said = mac.run("/no/such/program", &[]).unwrap_err();
    assert!(
        said.starts_with("/no/such/program could not be started: "),
        "{said}"
    );
}

/// Asserts that a file is written with its parents and its mode, that a file written again gets
/// the new bytes and the new mode, and that a file below a file, a directory and the empty path are refused naming the path.
#[test]
fn a_file_is_written_with_its_mode() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-write");
    let mut mac = mac();
    let path = dir.path().join("a/b/key");
    mac.write(&path, b"one", 0o600).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"one");
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    mac.write(&path, b"two", 0o640).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"two");
    assert_eq!(mode(&path), 0o640);
    let below = path.join("x");
    let said = mac.write(&below, b"", 0o600).unwrap_err();
    assert!(
        said.starts_with(&format!("{}: ", below.display())),
        "{said}"
    );
    // A path with no parent (the empty path) makes no directory and cannot be opened.
    let said = mac.write(Path::new(""), b"", 0o600).unwrap_err();
    assert!(said.starts_with(": "), "{said}");
    let said = mac.write(dir.path(), b"", 0o600).unwrap_err();
    assert!(
        said.starts_with(&format!("{}: ", dir.path().display())),
        "{said}"
    );
}

/// Asserts the names of a directory, sorted, a directory that is not there, whether a path is a
/// directory, and a path resolved through a link or left as it is when it is not there.
#[test]
fn a_directory_is_listed_and_a_path_resolved() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-list");
    let mut mac = mac();
    for name in ["b.pkg", "Distribution", "a.pkg"] {
        std::fs::write(dir.path().join(name), b"").unwrap();
    }
    assert_eq!(
        mac.list(dir.path()).unwrap(),
        ["Distribution", "a.pkg", "b.pkg"]
    );
    let none = dir.path().join("none");
    assert!(
        mac.list(&none)
            .unwrap_err()
            .starts_with(&format!("{}: ", none.display()))
    );
    assert!(mac.is_dir(dir.path()));
    assert!(!mac.is_dir(&dir.path().join("a.pkg")));
    std::os::unix::fs::symlink(dir.path(), dir.path().join("link")).unwrap();
    let real = std::fs::canonicalize(dir.path()).unwrap();
    assert_eq!(mac.resolve(&dir.path().join("link")), real);
    assert_eq!(mac.resolve(&none), none);
}

/// Asserts that the upstream is a loopback address with no scheme, that a PUT into it is read
/// back by a GET, that an upstream that refuses the PUT is named with its status, and that an
/// address where nothing answers fails the GET.
#[test]
fn the_upstream_takes_the_trees_objects() {
    let mut mac = mac();
    let upstream = mac.upstream();
    assert!(upstream.starts_with("127.0.0.1:"), "{upstream}");
    mac.put("build-cas", "cas/k", b"bytes").unwrap();
    assert_eq!(
        mac.get(&upstream, "/build-cas/cas/k").unwrap(),
        (200, "bytes".to_owned())
    );
    mac.upstream.require_credentials("id", "secret");
    let said = mac.put("build-cas", "cas/j", b"bytes").unwrap_err();
    assert!(
        said.starts_with("PUT /build-cas/cas/j to the upstream answered 4"),
        "{said}"
    );
    let dead = dead_addr().to_string();
    assert!(mac.get(&dead, "/readyz").is_err());
}

/// Asserts that a socket where nothing listens is "not now" for each of the three calls, as the
/// agent takes no answer, on a client made again for another socket.
#[test]
fn a_provider_that_does_not_answer_is_asked_again() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-prov");
    let mut mac = mac();
    let one = source("tierstore-mac-check", "js.x", 0);
    for socket in [dir.path().join("a.sock"), dir.path().join("b.sock")] {
        assert!(matches!(
            mac.prepare(&socket, &one, "cas/l/x"),
            Err(Asked::Again(_))
        ));
        assert!(matches!(mac.mount(&socket, &one), Err(Asked::Again(_))));
        assert!(matches!(mac.release(&socket, &one), Err(Asked::Again(_))));
    }
}

/// Asserts that a refusal that fails a job's start is refused and any other is "not now", with
/// the refusal's words.
#[test]
fn a_refusal_is_taken_as_the_agent_takes_it() {
    let refusal = |code| Refusal {
        code,
        message: "why".to_owned(),
    };
    assert_eq!(
        asked(&refusal(Code::FailedPrecondition)),
        Asked::Refused("FailedPrecondition: why".to_owned())
    );
    assert_eq!(
        asked(&refusal(Code::InvalidArgument)),
        Asked::Refused("InvalidArgument: why".to_owned())
    );
    assert_eq!(
        asked(&refusal(Code::Unavailable)),
        Asked::Again("Unavailable: why".to_owned())
    );
    assert_eq!(Asked::Again("x".to_owned()).to_string(), "not now (x)");
    assert_eq!(Asked::Refused("x".to_owned()).to_string(), "refused (x)");
}

/// Asserts that a tree laid out at a directory is listed and read as the tree, and that a
/// directory that is not the tree is named with what is wrong.
#[test]
fn a_tree_is_listed_and_read() {
    let dir = TestDir::under(std::env::temp_dir(), "mac-check-tree");
    let mut mac = mac();
    let tree = Tree::new("mac-check", 4, 64).unwrap();
    tree.lay_out(dir.path());
    assert_eq!(mac.read_tree(&tree, dir.path()), Ok(()));
    std::fs::write(dir.path().join("d0000/f0000001"), [0u8; 64]).unwrap();
    assert_eq!(
        mac.read_tree(&tree, dir.path()).unwrap_err(),
        format!(
            "the tree at {}: d0000/f0000001: 64 bytes that are not the tree's 64",
            dir.path().display()
        )
    );
}

/// Asserts that the user is root exactly when the process's effective user is, and that the
/// clock moves forward and a pause of nothing returns.
#[test]
fn the_user_and_the_clock_are_the_processes() {
    let mut mac = mac();
    assert_eq!(mac.is_root(), rustix::process::geteuid().is_root());
    let before = mac.now();
    mac.pause(Duration::ZERO);
    assert!(mac.now() >= before);
}
