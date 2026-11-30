//! The control socket over a real Unix socket and a core over the node's cache.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::UnixStream;
use std::path::Path;

use serde_json::{Value, json};

use super::{Control, handle};
use crate::server::treefs::testing::{Built, Rig, sample};

/// A connection to the control socket.
struct Client {
    read: BufReader<UnixStream>,
}

impl Client {
    fn connect(path: &Path) -> Self {
        Self {
            read: BufReader::new(UnixStream::connect(path).unwrap()),
        }
    }

    fn ask(&mut self, request: &str) -> Value {
        self.read
            .get_mut()
            .write_all(format!("{request}\n").as_bytes())
            .unwrap();
        let mut line = String::new();
        assert!(
            self.read.read_line(&mut line).unwrap() > 0,
            "no answer to {request}"
        );
        serde_json::from_str(&line).unwrap()
    }
}

/// A rig and the control socket served over its core.
fn served(name: &str) -> (Rig, Control) {
    served_over(name, sample())
}

/// A rig whose upstream holds `built`, and the control socket served over its core.
fn served_over(name: &str, built: Built) -> (Rig, Control) {
    let rig = Rig::new(name, built);
    let path = rig.dir.path().join("control.sock");
    let gid = std::fs::metadata(&rig.runtime).unwrap().gid();
    let control = Control::serve(rig.core.clone(), &path, gid).unwrap();
    (rig, control)
}

fn root(rig: &Rig) -> String {
    rig.upstream.built.lock().unwrap().root.clone()
}

/// The value of the sample of the node's cache's `/metricz` text that begins with `series`.
fn metric(rig: &Rig, series: &str) -> u64 {
    let prefix = format!("{series} ");
    let text = rig.node.metrics();
    let found = text
        .lines()
        .find_map(|line| line.strip_prefix(&prefix).map(|n| n.parse().unwrap()));
    found.unwrap_or_else(|| panic!("no sample {series} in the cache's metrics"))
}

/// The words an attach by digest is refused with.
const BY_DIGEST: &str =
    "trees attached by digest are not served by this release (jobscheduler retired its tree wire)";

/// Asserts that an attach by digest is refused, in every form the verb has (plain, with `prefetch
/// all`, of a digest that is not one, of a run that is not a name), with the words of
/// `BY_DIGEST` and nothing else, and attaches nothing: no tree is read or attached, the
/// upstream is asked for nothing, and the attachments file of a release before this one, which the
/// runtime directory holds, is left as it is. The verbs that end or list attachments go on
/// answering, with nothing attached: a detach of any run answers no failures and no stall, a
/// detach-all-except ends none, and the listing is empty. The attach is refused the same while a
/// successor takes over.
#[test]
fn an_attach_by_digest_is_refused_and_the_other_requests_answer_with_nothing_attached() {
    let (rig, _control) = served("tfs-control");
    let leftover = format!("{} run-1\n", root(&rig));
    std::fs::write(rig.runtime.join("attachments"), &leftover).unwrap();
    let mut client = Client::connect(&rig.dir.path().join("control.sock"));
    let root = root(&rig);
    let refused = json!({"ok": false, "error": BY_DIGEST});
    for request in [
        format!("attach {root} for run-1"),
        format!("attach {root} for run-2 prefetch all"),
        format!("attach {} for run-1", "ab".repeat(32)),
        "attach nope for run-1".to_owned(),
        format!("attach {root} for "),
    ] {
        assert_eq!(client.ask(&request), refused, "{request}");
    }
    assert!(rig.core.implicit().is_empty());
    assert_eq!(rig.core.trees_in_memory(), 0);
    assert!(rig.upstream.asked("fill").is_empty());
    assert_eq!(
        std::fs::read_to_string(rig.runtime.join("attachments")).unwrap(),
        leftover
    );
    assert_eq!(
        client.ask("attachments"),
        json!({"ok": true, "attachments": []})
    );
    assert_eq!(
        client.ask("detach run-1"),
        json!({"ok": true, "failures": [], "stall_ms": 0})
    );
    for request in ["detach-all-except run-3 run-9", "detach-all-except"] {
        assert_eq!(
            client.ask(request),
            json!({"ok": true, "detached": 0}),
            "{request}"
        );
    }
    rig.core.hold(true);
    assert_eq!(client.ask(&format!("attach {root} for run-1")), refused);
}

/// Asserts each refusal in words, and that the connection goes on after one.
#[test]
fn a_request_that_is_refused_is_answered_in_words_and_the_connection_goes_on() {
    let (rig, _control) = served("tfs-control-refused");
    let mut client = Client::connect(&rig.dir.path().join("control.sock"));
    let root = root(&rig);
    let refused = |why: &str| json!({"ok": false, "error": why});
    assert_eq!(
        client.ask(&format!("attach {root} to run-1")),
        refused("unknown request")
    );
    assert_eq!(client.ask("attach"), refused("unknown request"));
    assert_eq!(client.ask("detach"), refused("unknown request"));
    assert_eq!(client.ask("detach a b"), refused("unknown request"));
    assert_eq!(client.ask("attachments now"), refused("unknown request"));
    assert_eq!(client.ask("frob"), refused("unknown request"));
    assert_eq!(
        client.ask(&format!(
            "attach {} for run-1 prefetch some",
            "ab".repeat(32)
        )),
        refused("unknown request")
    );
    assert_eq!(client.ask(""), refused("unknown request"));
    assert_eq!(
        client.ask("set tree_list_ram_bytes 4095"),
        refused("tree_list_ram_bytes 4095 is less than 4096")
    );
    for (bytes, said) in [
        ("lots", "\"lots\""),
        ("-1", "\"-1\""),
        ("", "\"\""),
        ("18446744073709551616", "\"18446744073709551616\""),
    ] {
        assert_eq!(
            client.ask(&format!("set tree_list_ram_bytes {bytes}")),
            refused(&format!(
                "tree_list_ram_bytes {said} is not a whole number of bytes"
            ))
        );
    }
    for request in [
        "set",
        "set tree_list_ram_bytes",
        "set tree_list_ram_bytes 4096 now",
        "set tree_idle_secs 60",
    ] {
        assert_eq!(client.ask(request), refused("unknown request"), "{request}");
    }
    assert_eq!(client.ask("attachments")["ok"], json!(true));
}

/// Asserts that a line longer than a request may be is refused and the connection closed, that a
/// line that ends the stream is not answered, and that a request that is not text is refused.
#[test]
fn a_line_that_is_too_long_or_unfinished_ends_the_connection() {
    let (rig, _control) = served("tfs-control-long");
    let path = rig.dir.path().join("control.sock");
    let mut client = Client::connect(&path);
    let long = "x".repeat(super::MAX_LINE + 10);
    client.read.get_mut().write_all(long.as_bytes()).unwrap();
    let mut line = String::new();
    let _ = client.read.read_line(&mut line).unwrap();
    assert!(line.contains("the request is too long"), "{line}");
    line.clear();
    assert_eq!(client.read.read_line(&mut line).unwrap(), 0);
    let mut client = Client::connect(&path);
    client.read.get_mut().write_all(b"attachments").unwrap();
    client
        .read
        .get_mut()
        .shutdown(std::net::Shutdown::Write)
        .unwrap();
    line.clear();
    assert_eq!(client.read.read_line(&mut line).unwrap(), 0);
    let mut client = Client::connect(&path);
    client.read.get_mut().write_all(b"\xff\xfe\n").unwrap();
    line.clear();
    let _ = client.read.read_line(&mut line).unwrap();
    assert!(line.contains("unknown request"));
}

/// Asserts that a client that goes away before the answer is written does not stop the socket.
#[test]
fn a_client_that_hangs_up_does_not_stop_the_socket() {
    let (rig, _control) = served("tfs-control-hangup");
    let path = rig.dir.path().join("control.sock");
    let mut gone = UnixStream::connect(&path).unwrap();
    gone.write_all(b"attachments\n").unwrap();
    gone.shutdown(std::net::Shutdown::Both).unwrap();
    drop(gone);
    let mut client = Client::connect(&path);
    assert_eq!(client.ask("attachments")["ok"], json!(true));
}

/// Asserts that the socket is mode 0660 and has the group given, that a socket file left by a
/// process that is gone is replaced, and that the file is removed when the control is dropped.
#[test]
fn the_socket_has_mode_0660_replaces_a_stale_file_and_is_removed_on_drop() {
    let rig = Rig::new("tfs-control-file", sample());
    let path = rig.dir.path().join("control.sock");
    std::fs::write(&path, "left behind").unwrap();
    let gid = std::fs::metadata(&rig.runtime).unwrap().gid();
    let control = Control::serve(rig.core.clone(), &path, gid).unwrap();
    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!(meta.permissions().mode() & 0o7777, 0o660);
    assert_eq!(meta.gid(), gid);
    let mut client = Client::connect(&path);
    assert_eq!(client.ask("attachments")["ok"], json!(true));
    drop(control);
    assert!(!path.exists());
}

/// Asserts that an instance that is handed over from ends without removing the socket of the one
/// that took over: the successor binds the same path while this one is alive, this one's drop
/// returns (its thread is woken without a connection to the path) and leaves the successor's
/// socket answering.
#[test]
fn a_control_that_was_replaced_leaves_the_successors_socket_when_dropped() {
    let rig = Rig::new("tfs-control-replaced", sample());
    let path = rig.dir.path().join("control.sock");
    let gid = std::fs::metadata(&rig.runtime).unwrap().gid();
    let old = Control::serve(rig.core.clone(), &path, gid).unwrap();
    let new = Control::serve(rig.core.clone(), &path, gid).unwrap();
    drop(old);
    assert!(path.exists());
    let mut client = Client::connect(&path);
    assert_eq!(client.ask("attachments")["ok"], json!(true));
    drop(new);
    assert!(!path.exists());
}

/// Asserts that a socket that cannot be bound is an error: in a directory that is not there, over a
/// file that cannot be replaced.
#[test]
fn a_socket_that_cannot_be_bound_is_an_error() {
    let rig = Rig::new("tfs-control-bind", sample());
    let gid = std::fs::metadata(&rig.runtime).unwrap().gid();
    let nowhere = rig.dir.path().join("no/such/dir/control.sock");
    assert!(Control::serve(rig.core.clone(), &nowhere, gid).is_err());
    let busy = rig.dir.path().join("busy");
    std::fs::create_dir(&busy).unwrap();
    std::fs::write(busy.join("keep"), "x").unwrap();
    assert!(Control::serve(rig.core.clone(), &busy, gid).is_err());
}

/// Asserts that a group the process does not belong to cannot be given to the socket by a process
/// that is not root, and can by one that is.
#[test]
fn a_group_the_process_is_not_in_is_an_error_unless_it_is_root() {
    let rig = Rig::new("tfs-control-group", sample());
    let path = rig.dir.path().join("control.sock");
    let own = std::fs::metadata(&rig.runtime).unwrap().gid();
    let served = Control::serve(rig.core.clone(), &path, own.wrapping_add(7));
    assert_eq!(served.is_ok(), rustix::process::geteuid().is_root());
}

/// Asserts that `set tree_list_ram_bytes` makes the cap of the lists mapped what it names, from
/// the least the file allows (4096) to the most a number of bytes holds, answers it with the id
/// of the mount, and has the node's cache told each cap at once, with no look for idle trees: its
/// gauge for the mount shows the cap, with nothing mapped and nothing released. Catches a set that
/// the node's gauge `tierstore_fs_tree_list_ram_bytes` never shows.
#[test]
fn a_set_of_the_tree_list_cap_is_answered_with_the_mount_and_told_to_the_node() {
    let (rig, _control) = served("tfs-control-set");
    let mut client = Client::connect(&rig.dir.path().join("control.sock"));
    for bytes in [4096, 1 << 30, u64::MAX] {
        assert_eq!(
            client.ask(&format!("set tree_list_ram_bytes {bytes}")),
            json!({"ok": true, "tree_list_ram_bytes": bytes, "mount": "mount-1"})
        );
        let gauge = |name: &str| {
            let series = format!("tierstore_fs_{name}{{mount=\"mount-1\"}}");
            metric(&rig, &series)
        };
        assert_eq!(gauge("tree_list_ram_bytes"), bytes);
        assert_eq!(gauge("tree_lists_mapped"), 0);
        assert_eq!(gauge("tree_list_mapped_bytes"), 0);
        let counter = |name: &str, why: &str| {
            let labels = format!("mount=\"mount-1\"{why}");
            let series = format!("tierstore_fs_{name}{{{labels}}}");
            metric(&rig, &series)
        };
        assert_eq!(counter("tree_list_releases_total", ",why=\"cap\""), 0);
        assert_eq!(counter("tree_list_releases_total", ",why=\"idle\""), 0);
        assert_eq!(counter("tree_list_over_cap_total", ""), 0);
    }
}

/// Asserts the pure handler, which the socket calls: an unknown request is refused.
#[test]
fn the_handler_refuses_what_it_does_not_know() {
    let rig = Rig::new("tfs-control-handle", sample());
    assert_eq!(
        handle(&rig.core, "x"),
        json!({"ok": false, "error": "unknown request"})
    );
}

/// Asserts that a control socket of a held core (its successor is taking over) refuses a detach
/// and a detach-all-except by saying so, not as an answer for nothing attached, and answers a
/// listing, and that the requests work again once the hold is released.
#[test]
fn a_held_core_refuses_changes_in_words_and_still_lists() {
    let (rig, _control) = served("tfs-control-held");
    let mut client = Client::connect(&rig.dir.path().join("control.sock"));
    rig.core.hold(true);
    let replaced = json!({
        "ok": false,
        "error": "this instance is being replaced by its successor: ask its control socket"
    });
    assert_eq!(client.ask("detach run-1"), replaced);
    assert_eq!(client.ask("detach-all-except"), replaced);
    assert_eq!(
        client.ask("attachments"),
        json!({"ok": true, "attachments": []})
    );
    rig.core.hold(false);
    assert_eq!(client.ask("detach run-1")["ok"], true);
    assert_eq!(client.ask("detach-all-except")["ok"], true);
}

/// Asserts the pause of a hand-over: a request on an open connection is refused as handed over and
/// the connection ends; a client that connects meanwhile waits in the backlog and is answered when
/// the socket answers again; and the socket's file stays.
#[test]
fn a_paused_socket_refuses_open_connections_and_a_resumed_one_answers_the_waiting() {
    let (rig, mut control) = served("tfs-control-pause");
    let path = rig.dir.path().join("control.sock");
    let mut open = Client::connect(&path);
    assert_eq!(open.ask("attachments")["ok"], json!(true));
    control.pause();
    assert_eq!(
        open.ask("attachments"),
        json!({"ok": false, "error": "handed over"})
    );
    let mut line = String::new();
    assert_eq!(
        open.read.read_line(&mut line).unwrap(),
        0,
        "the connection ends"
    );
    let mut waiting = UnixStream::connect(&path).unwrap();
    waiting.write_all(b"attachments\n").unwrap();
    control.resume().unwrap();
    let mut answered = String::new();
    BufReader::new(&mut waiting)
        .read_line(&mut answered)
        .unwrap();
    assert!(answered.contains("\"ok\":true"), "{answered}");
    assert!(path.exists());
    // Paused twice or resumed twice is the same.
    control.pause();
    control.pause();
    control.resume().unwrap();
    assert_eq!(Client::connect(&path).ask("attachments")["ok"], json!(true));
}

/// Asserts that a listening socket given by an earlier instance is served with its file, that a copy
/// of the descriptor accepts the same connections, and that an instance that gave up the file does
/// not remove it.
#[test]
fn a_socket_given_over_is_served_copied_and_left_in_place() {
    let rig = Rig::new("tfs-control-given", sample());
    let path = rig.dir.path().join("given.sock");
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let mut control = Control::serve_on(rig.core.clone(), listener, &path).unwrap();
    assert_eq!(Client::connect(&path).ask("attachments")["ok"], json!(true));
    let copy = control.listener_fd().unwrap();
    control.pause();
    let copy = std::os::unix::net::UnixListener::from(copy);
    // The descriptor is the same socket, so it is as non-blocking as the instance made it.
    copy.set_nonblocking(false).unwrap();
    let _client = UnixStream::connect(&path).unwrap();
    let (stream, _) = copy.accept().unwrap();
    drop(stream);
    control.leave_path();
    drop(control);
    assert!(path.exists());
}

/// Asserts the gate: it passes requests while open, counts them, refuses when closed, and a close
/// returns only when the requests that passed have ended.
#[test]
fn a_closed_gate_waits_for_the_requests_that_passed_it() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let gate = Arc::new(super::Gate::default());
    let first = gate.enter().unwrap();
    let ended = Arc::new(AtomicBool::new(false));
    let closer = std::thread::spawn({
        let (gate, ended) = (Arc::clone(&gate), Arc::clone(&ended));
        move || {
            gate.close_and_drain();
            ended.load(Ordering::Acquire)
        }
    });
    crate::server::treefs::testing::until(|| gate.enter().is_none());
    ended.store(true, Ordering::Release);
    drop(first);
    assert!(
        closer.join().unwrap(),
        "the close returned before the request ended"
    );
    gate.open();
    assert!(gate.enter().is_some());
}

/// Asserts that the gate counts each request that passed it: with two passed, the end of one
/// leaves the other counted, and only the end of the last leaves none, so that a close then
/// returns at once.
#[test]
fn a_gate_counts_each_request_until_the_last_ends() {
    let gate = super::Gate::default();
    let first = gate.enter().unwrap();
    let second = gate.enter().unwrap();
    drop(second);
    assert_eq!(*gate.state.lock().unwrap(), (false, 1));
    drop(first);
    assert_eq!(*gate.state.lock().unwrap(), (false, 0));
    gate.close_and_drain();
    assert!(gate.enter().is_none());
}
