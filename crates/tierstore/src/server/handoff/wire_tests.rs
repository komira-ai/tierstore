//! The frames of the control socket, over a pair of connected sockets.

use std::io::ErrorKind;
use std::net::TcpListener;
use std::os::fd::AsFd;

use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;

use super::{MAX_FRAME, of_frame, recv, send};
use crate::server::handoff::testing::{listening, within};

/// Asserts that a frame arrives with its lines in order and with its descriptors, and that a
/// descriptor that arrives is the same socket: the address of the listener made of it is the one
/// the sender's listener has.
#[tokio::test]
async fn a_frame_carries_its_lines_and_its_descriptors() {
    let (near, far) = UnixStream::pair().unwrap();
    let ((first, first_addr), (second, second_addr)) = (listening(), listening());
    let lines = vec!["offer".to_owned(), "s3 a".to_owned(), "oci b".to_owned()];
    send(&near, &lines, &[first.as_fd(), second.as_fd()])
        .await
        .unwrap();
    let frame = recv(&far).await.unwrap();
    assert_eq!(frame.lines, lines);
    let addrs: Vec<_> = frame
        .fds
        .into_iter()
        .map(|fd| TcpListener::from(fd).local_addr().unwrap())
        .collect();
    assert_eq!(addrs, vec![first_addr, second_addr]);
}

/// Asserts that a frame that arrives in pieces is read whole: its lines are joined across reads,
/// and the frame ends at the empty line, not before.
#[tokio::test]
async fn a_frame_is_read_whole_across_several_reads() {
    let (mut near, far) = UnixStream::pair().unwrap();
    near.write_all(b"one\nt").await.unwrap();
    let writing = async {
        near.write_all(b"wo\n\n").await.unwrap();
    };
    let (frame, ()) = tokio::join!(recv(&far), writing);
    assert_eq!(
        frame.unwrap().lines,
        vec!["one".to_owned(), "two".to_owned()]
    );
}

/// Asserts that a stream that ends inside a frame is an error of the kind `UnexpectedEof`, not a
/// shorter frame.
#[tokio::test]
async fn a_stream_that_ends_inside_a_frame_is_an_error() {
    let (mut near, far) = UnixStream::pair().unwrap();
    near.write_all(b"half a frame\n").await.unwrap();
    drop(near);
    let error = recv(&far).await.expect_err("an error");
    assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
}

/// Asserts that a peer that never ends its frame cannot make the reader hold more than the
/// protocol allows: the frame is refused as invalid data. The peer writes while the reader reads,
/// as two processes do: the bytes are more than a socket's buffer holds on macOS (8 KiB there),
/// so a writer that waited for all of them to be taken before anyone read would wait forever.
#[tokio::test]
async fn a_frame_longer_than_the_protocol_allows_is_refused() {
    let (mut near, far) = UnixStream::pair().unwrap();
    let too_long = vec![b'x'; MAX_FRAME + 1];
    let writing = async { near.write_all(&too_long).await.expect("written") };
    let reading = async { tokio::join!(recv(&far), writing).0 };
    let error = within("reading a frame that is too long", reading)
        .await
        .expect_err("an error");
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(error.to_string(), "a frame longer than the protocol allows");
}

/// Asserts that a frame that is not UTF-8 is refused as invalid data, with its message.
#[tokio::test]
async fn a_frame_that_is_not_text_is_refused() {
    let (mut near, far) = UnixStream::pair().unwrap();
    near.write_all(&[0xff, 0xfe, b'\n', b'\n']).await.unwrap();
    let error = recv(&far).await.expect_err("an error");
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(error.to_string(), "a frame that is not text");
}

/// Asserts that ancillary data that is not descriptors is ignored: a frame that arrives with the
/// sender's credentials (which the receiver asked the kernel for) is read as the frame it is,
/// with no descriptor.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn ancillary_data_that_is_not_descriptors_is_ignored() {
    use std::io::IoSlice;
    use std::mem::MaybeUninit;

    use rustix::net::sockopt::set_socket_passcred;
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, UCred, sendmsg};
    use rustix::process::{getgid, getpid, getuid};

    let (near, far) = UnixStream::pair().unwrap();
    set_socket_passcred(&far, true).unwrap();
    let credentials = UCred {
        pid: getpid(),
        uid: getuid(),
        gid: getgid(),
    };
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmCredentials(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    assert!(control.push(SendAncillaryMessage::ScmCredentials(credentials)));
    near.writable().await.unwrap();
    let iov = [IoSlice::new(b"hello\n\n")];
    sendmsg(&near, &iov, &mut control, SendFlags::empty()).unwrap();
    let frame = recv(&far).await.unwrap();
    assert_eq!(frame.lines, vec!["hello".to_owned()]);
    assert!(frame.fds.is_empty());
}

/// Asserts that frames sent one after the other, before the other side reads, are read one at a
/// time, each with its own descriptors (`bye` then `written`, or a frame and an offer), and that a
/// frame that ends in what arrives with the next is cut at its end. It would catch a reader that
/// takes two frames as one, which the successor would refuse as something other than `bye`.
#[tokio::test]
async fn frames_sent_together_are_read_one_at_a_time() {
    let (near, far) = UnixStream::pair().unwrap();
    let (listener, addr) = listening();
    send(&near, &["bye".to_owned()], &[]).await.unwrap();
    send(&near, &["written".to_owned()], &[]).await.unwrap();
    send(
        &near,
        &["offer".to_owned(), format!("s3 {addr}")],
        &[listener.as_fd()],
    )
    .await
    .unwrap();
    assert_eq!(recv(&far).await.unwrap().lines, ["bye"]);
    assert_eq!(recv(&far).await.unwrap().lines, ["written"]);
    let offer = recv(&far).await.unwrap();
    assert_eq!(offer.lines, ["offer".to_owned(), format!("s3 {addr}")]);
    let fd = offer.fds.into_iter().next().unwrap();
    assert_eq!(TcpListener::from(fd).local_addr().unwrap(), addr);
}

/// Asserts where a read stops in what it looked at: at the end of the first empty line, one that
/// begins in what was read already, or nowhere (it takes all) when the frame goes on.
#[test]
fn a_read_stops_at_the_end_of_its_frame() {
    assert_eq!(of_frame(b"", b"bye\n\nwritten\n\n"), 5);
    assert_eq!(of_frame(b"bye\n", b"\nwritten\n\n"), 1);
    assert_eq!(of_frame(b"by", b"e\n\n"), 3);
    assert_eq!(of_frame(b"", b"one\ntw"), 6);
}

/// Asserts that a frame longer than what the socket takes in one write is sent in several writes
/// and arrives whole, its descriptor with it: the writes after the first carry no descriptor, and
/// the reader gets it once.
#[tokio::test]
async fn a_frame_longer_than_one_write_arrives_whole_with_its_descriptors() {
    let (near, far) = UnixStream::pair().unwrap();
    rustix::net::sockopt::set_socket_send_buffer_size(&near, 4096).unwrap();
    let (listener, addr) = listening();
    let lines: Vec<String> = (0..200).map(|n| format!("line {n:0>100}")).collect();
    let fds = [listener.as_fd()];
    let (sent, frame) = tokio::join!(send(&near, &lines, &fds), recv(&far));
    sent.unwrap();
    let frame = frame.unwrap();
    assert_eq!(frame.lines, lines);
    let addrs: Vec<_> = frame
        .fds
        .into_iter()
        .map(|fd| TcpListener::from(fd).local_addr().unwrap())
        .collect();
    assert_eq!(addrs, vec![addr]);
}

/// Asserts that a descriptor that arrives with a frame is close-on-exec from the read that takes
/// it, though the kernel hands descriptors over open on exec. Catches a read that leaves the flag
/// as it came, so that every program this process starts before the taker marks the descriptor
/// holds it.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_descriptor_that_arrives_is_close_on_exec() {
    use rustix::io::{FdFlags, fcntl_getfd};

    let (near, far) = UnixStream::pair().unwrap();
    let (listener, _) = listening();
    send(&near, &["offer".to_owned()], &[listener.as_fd()])
        .await
        .unwrap();
    let frame = recv(&far).await.unwrap();
    assert_eq!(frame.fds.len(), 1);
    let flags = fcntl_getfd(&frame.fds[0]).unwrap();
    assert!(flags.contains(FdFlags::CLOEXEC), "{flags:?}");
}

/// The marker [`a_program_started_after_a_frame_does_not_hold_the_lock_it_carried`] sets for the
/// program it starts.
#[cfg(target_os = "linux")]
const PROGRAM_MARKER: &str = "TIERSTORE_TEST_WIRE_PROGRAM";

/// Asserts that a program this process starts after a frame brought a descriptor of a lock (as the
/// `mount-lock` line of the hand-over of a mount does) does not hold the lock: once this process
/// has closed every descriptor of it, a fresh take finds it free while the program still runs.
/// Catches a read that leaves the descriptors open on exec, in which a program the taker starts
/// before it marks the lock (the NFS helper of the mount, say) keeps the lock of the mount for as
/// long as it runs, after the instance that held it has ended. Run alone in a child process
/// ([`the_lock_a_frame_carried_after_a_program_starts`]): a process that another test of this
/// binary starts holds a copy of every descriptor of the process between its fork and its exec.
#[cfg(target_os = "linux")]
#[test]
fn a_program_started_after_a_frame_does_not_hold_the_lock_it_carried() {
    crate::server::allocations_testing::alone(
        module_path!(),
        "the_lock_a_frame_carried_after_a_program_starts",
    );
}

/// The body of [`a_program_started_after_a_frame_does_not_hold_the_lock_it_carried`].
#[cfg(target_os = "linux")]
#[test]
#[ignore = "it asserts a lock free once its descriptors are closed, so it runs alone in a process of its own, started by a_program_started_after_a_frame_does_not_hold_the_lock_it_carried"]
fn the_lock_a_frame_carried_after_a_program_starts() {
    use std::process::{Command, Stdio};

    use tierstore_testkit::dir::TestDir;

    use crate::server::lock::try_take;

    let dir = TestDir::under(std::env::temp_dir(), "tierstore-wire-lock");
    let path = dir.path().join("mount.lock");
    let mut held = try_take(&path).unwrap().expect("free");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let frame = runtime.block_on(async {
        let (near, far) = UnixStream::pair().unwrap();
        let copy = held.share().unwrap();
        send(&near, &["mount-lock".to_owned()], &[copy.as_fd()])
            .await
            .unwrap();
        recv(&far).await.unwrap()
    });
    // From here the frame's descriptor alone holds the lock.
    held.disarm();
    drop(held);
    let here = module_path!().split_once("::").unwrap().1;
    let mut program = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("{here}::waits_for_its_input_to_end"),
            "--ignored",
            "--test-threads=1",
        ])
        .env(PROGRAM_MARKER, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    drop(frame);
    let free = try_take(&path).unwrap().is_some();
    drop(program.stdin.take());
    assert!(program.wait().unwrap().success());
    assert!(free, "the program started after the frame holds the lock");
}

/// The program that [`the_lock_a_frame_carried_after_a_program_starts`] starts: it runs until its
/// input ends. It runs only as that program, which the marker says; it refuses to run otherwise.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "the program the_lock_a_frame_carried_after_a_program_starts starts, which ends when its input does"]
#[expect(
    clippy::disallowed_methods,
    reason = "the marker the parent test sets for the program it starts: a test's own plumbing, not configuration"
)]
fn waits_for_its_input_to_end() {
    assert!(
        std::env::var_os(PROGRAM_MARKER).is_some(),
        "this test runs only as the program of the_lock_a_frame_carried_after_a_program_starts"
    );
    std::io::copy(&mut std::io::stdin(), &mut std::io::sink()).unwrap();
}
