//! The descriptor store over a real notify socket, as a unit's process uses it (a datagram with
//! `SCM_RIGHTS`, then a `BARRIER=1` it waits on), and the command of a start.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{IoSlice, Read as _, Write as _};
use std::os::fd::{AsFd as _, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
use tierstore_testkit::dir::{SHORT_ROOT, TestDir};

use super::*;

fn scratch(name: &str) -> (TestDir, PathBuf) {
    let temp = std::env::temp_dir();
    TestDir::for_socket(&[temp.as_path(), Path::new(SHORT_ROOT)], name, "n.sock")
}

/// Sends `text` with `fds` to the notify socket at `to`, as a unit's process does.
fn send(to: &Path, text: &str, fds: &[BorrowedFd<'_>]) {
    let datagram = UnixDatagram::unbound().unwrap();
    datagram.connect(to).unwrap();
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !fds.is_empty() {
        assert!(control.push(SendAncillaryMessage::ScmRights(fds)));
    }
    let iov = [IoSlice::new(text.as_bytes())];
    sendmsg(&datagram, &iov, &mut control, SendFlags::empty()).unwrap();
}

/// Returns when the manager at `to` has handled every datagram sent before: it closes the
/// descriptor `BARRIER=1` carries, which ends the read.
fn barrier(to: &Path) {
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    send(to, "BARRIER=1", &[theirs.as_fd()]);
    drop(theirs);
    ours.read_to_end(&mut Vec::new()).unwrap();
}

/// Sends `text` with the descriptor `fd`, and waits until it is handled.
fn tell(to: &Path, text: &str, fd: &UnixStream) {
    send(to, text, &[fd.as_fd()]);
    barrier(to);
}

/// Asserts what a store of one descriptor does with the messages of a unit's process: keeps the
/// first descriptor stored under its name, refuses (closes and counts) a second while it is
/// full, leaves it when another name is removed, gives a duplicate of it for a start that reaches
/// the same socket, names a descriptor stored without a name `stored`, takes it out when its name
/// is removed, closes the descriptors of messages it does not store, and forgets everything when
/// the unit stops.
#[test]
fn the_store_keeps_one_descriptor_and_refuses_the_next() {
    let (_dir, socket) = scratch("manager-store");
    let manager = Manager::start(&socket).unwrap();
    assert_eq!(manager.socket(), socket);
    assert!(manager.names().is_empty());
    assert!(manager.stored().unwrap().is_none());

    let (mut first, first_kept) = UnixStream::pair().unwrap();
    tell(&socket, "FDSTORE=1\nFDNAME=fuse", &first_kept);
    drop(first_kept);
    assert_eq!(manager.names(), ["fuse"]);

    // The store is full: the second descriptor is closed (its peer reads the end) and counted.
    let (mut second, second_sent) = UnixStream::pair().unwrap();
    tell(&socket, "FDSTORE=1\nFDNAME=other", &second_sent);
    drop(second_sent);
    second.read_to_end(&mut Vec::new()).unwrap();
    assert_eq!(manager.names(), ["fuse"]);
    assert_eq!(manager.refused(), 1);

    // A start is given a duplicate of the one the store keeps: the same socket.
    let (name, duplicate) = manager.stored().unwrap().unwrap();
    assert_eq!(name, "fuse");
    UnixStream::from(duplicate).write_all(b"kept").unwrap();
    let mut said = [0u8; 4];
    first.read_exact(&mut said).unwrap();
    assert_eq!(&said, b"kept");

    // Removing another name leaves it; removing its own takes it out.
    send(&socket, "FDSTOREREMOVE=1\nFDNAME=other", &[]);
    barrier(&socket);
    assert_eq!(manager.names(), ["fuse"]);
    send(&socket, "FDSTOREREMOVE=1\nFDNAME=fuse", &[]);
    barrier(&socket);
    assert!(manager.names().is_empty());
    first.read_to_end(&mut Vec::new()).unwrap();

    // No name: systemd's `stored`. READY=1 with a descriptor stores nothing and closes it.
    let (_third, third_sent) = UnixStream::pair().unwrap();
    tell(&socket, "FDSTORE=1", &third_sent);
    assert_eq!(manager.names(), ["stored"]);
    let (mut ready, ready_sent) = UnixStream::pair().unwrap();
    tell(&socket, "READY=1", &ready_sent);
    drop(ready_sent);
    ready.read_to_end(&mut Vec::new()).unwrap();
    assert_eq!(manager.names(), ["stored"]);
    assert_eq!(manager.refused(), 1);

    manager.clear();
    assert!(manager.names().is_empty());
    assert!(manager.stored().unwrap().is_none());
}

/// Asserts that a store message with no descriptor stores nothing, and that a notify socket that
/// exists or whose path is too long for a Unix socket is refused with the system's error.
#[test]
fn a_manager_that_cannot_bind_says_why() {
    let (_dir, socket) = scratch("manager-bind");
    let manager = Manager::start(&socket).unwrap();
    send(&socket, "FDSTORE=1\nFDNAME=fuse", &[]);
    barrier(&socket);
    assert!(manager.names().is_empty());
    assert_eq!(
        Manager::start(&socket).unwrap_err().kind(),
        std::io::ErrorKind::AddrInUse
    );
    let long = PathBuf::from(format!("/{}", "n".repeat(120)));
    assert!(Manager::start(&long).is_err());
    drop(manager);
}

fn envs(command: &Command) -> BTreeMap<OsString, Option<OsString>> {
    command
        .get_envs()
        .map(|(key, value)| (key.to_owned(), value.map(OsString::from)))
        .collect()
}

fn tierstore() -> Command {
    let mut command = Command::new("/p/tierstore");
    command.arg("--config").arg("/n/node.toml");
    command.env("A_VARIABLE", "kept").env_remove("ANOTHER");
    command.current_dir("/n");
    command
}

/// Asserts that a start with an empty store is the command itself with the null device as its
/// input, the variables of the manager taken away, and the notify socket set; and that a start with
/// a stored descriptor runs the same program and arguments under `/bin/sh`, with `LISTEN_FDS=1`,
/// `LISTEN_FDNAMES` the name, no `LISTEN_PID` (the shell sets it), and the notify socket; both
/// keep the command's own variables and working directory.
#[test]
fn a_start_is_the_command_with_the_managers_variables() {
    let notify = Path::new("/n/notify-a.sock");
    let kept: BTreeMap<OsString, Option<OsString>> = [
        ("A_VARIABLE".into(), Some("kept".into())),
        ("ANOTHER".into(), None),
        ("NOTIFY_SOCKET".into(), Some("/n/notify-a.sock".into())),
    ]
    .into();

    let (plain, _) = for_unit(&tierstore(), notify, None);
    assert_eq!(plain.get_program(), "/p/tierstore");
    assert_eq!(
        plain.get_args().collect::<Vec<_>>(),
        ["--config", "/n/node.toml"]
    );
    let mut want = kept.clone();
    for variable in LISTEN_VARIABLES {
        want.insert(variable.into(), None);
    }
    assert_eq!(envs(&plain), want);
    assert_eq!(plain.get_current_dir(), Some(Path::new("/n")));

    let (_ours, theirs) = UnixStream::pair().unwrap();
    let stored = Some(("fuse".to_owned(), OwnedFd::from(theirs)));
    let (shell, _) = for_unit(&tierstore(), notify, stored);
    assert_eq!(shell.get_program(), "/bin/sh");
    assert_eq!(
        shell.get_args().collect::<Vec<_>>(),
        ["-c", SCRIPT, "/p/tierstore", "--config", "/n/node.toml"]
    );
    let mut want = kept;
    want.insert("LISTEN_PID".into(), None);
    want.insert("LISTEN_FDS".into(), Some("1".into()));
    want.insert("LISTEN_FDNAMES".into(), Some("fuse".into()));
    assert_eq!(envs(&shell), want);
    assert_eq!(shell.get_current_dir(), Some(Path::new("/n")));
}

/// A program that prints what a unit's process is given and the bytes of its descriptor 3, when
/// it has one.
fn show() -> Command {
    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg(
        "echo pid=$$ listen_pid=${LISTEN_PID-none} fds=${LISTEN_FDS-none} names=${LISTEN_FDNAMES-none} notify=$NOTIFY_SOCKET; \
         if [ -n \"$LISTEN_FDS\" ]; then cat <&3; fi",
    );
    command
}

/// What `command` prints, with the standard input `stdin`.
fn printed(mut command: Command, stdin: Stdio) -> String {
    let output = command.stdin(stdin).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// Asserts, running the commands, that a start with a stored descriptor gives the program
/// `LISTEN_PID` equal to its own process id, `LISTEN_FDS=1`, the name, and the stored socket as
/// its descriptor 3 (the bytes written to it are read there); and that a start with none gives
/// it no variable of the manager but the notify socket.
#[test]
fn a_started_program_has_its_stored_descriptor_at_3_and_its_own_pid_in_listen_pid() {
    let notify = Path::new("/n/notify-b.sock");
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    ours.write_all(b"the stored bytes").unwrap();
    drop(ours);
    let stored = Some(("fuse".to_owned(), OwnedFd::from(theirs)));
    let (command, stdin) = for_unit(&show(), notify, stored);
    let said = printed(command, stdin);
    let (line, rest) = said.split_once('\n').unwrap();
    let words: Vec<&str> = line.split(' ').collect();
    let pid = words[0].strip_prefix("pid=").unwrap();
    assert_eq!(words[1], format!("listen_pid={pid}"));
    assert_eq!(
        &words[2..],
        ["fds=1", "names=fuse", "notify=/n/notify-b.sock"]
    );
    assert_eq!(rest, "the stored bytes");

    let (command, stdin) = for_unit(&show(), notify, None);
    let said = printed(command, stdin);
    let words: Vec<&str> = said.trim_end().split(' ').collect();
    assert_eq!(
        &words[1..],
        [
            "listen_pid=none",
            "fds=none",
            "names=none",
            "notify=/n/notify-b.sock"
        ]
    );
}
