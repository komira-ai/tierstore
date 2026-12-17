//! The control socket: how a client attaches a tree for a run, and ends the attachments of a run;
//! and how the config hook sets the cap of the tree lists mapped while the mount serves.
//! A Unix socket in the runtime directory, mode 0660, group `fs.client_group`; one line out, one
//! line of JSON back, in the order of the requests of a connection.
//!
//! ```text
//! attach <sha256> for <run>        {"ok":true,"path":"<mountpoint>/trees/<sha256>"}
//! attach <sha256> for <run> prefetch all   the same: a prefetch is still accepted, and does what
//!                                  an attach without it does
//! detach <run>                     {"ok":true,"failures":[{"path":..,"digest":..,"reason":..}],
//!                                  "stall_ms":<ms>}
//! detach-all-except [<run> ...]    {"ok":true,"detached":<number of runs>}
//! attachments                      {"ok":true,"attachments":[{"tree":..,"run":..}]}
//! holders                          {"ok":true,"in_use":<bytes>,"holders":[{"holder":..,"kind":..,
//!                                  "tree":..,"sources":[..],"sources_omitted":..,
//!                                  "held_bytes":..,"shared_bytes":..,"groups":..,"age_ms":..}],
//!                                  "omitted":..,"omitted_bytes":..}
//! set tree_list_ram_bytes <bytes>  {"ok":true,"tree_list_ram_bytes":<bytes>,"mount":"<id>"}
//! ```
//!
//! With [`MOST_CONNECTIONS`] connections open the socket accepts no more until one closes: the next
//! client waits in the socket's backlog (its connect succeeds, its answer comes once a place is
//! free) and none is refused.
//!
//! A request that is refused is answered `{"ok":false,"error":"<why>"}`. `attach` is answered when
//! the tree is read. `detach` of a run that attached nothing is
//! answered `not attached`. `stall_ms` is the time, in milliseconds, the opens under the run's
//! attachments waited on fills (`attach.rs`): 0 for a run whose opens the cache answered. These
//! are the attachments of runs: a tree a lookup attached with no run (`core/implicit.rs`) is not
//! listed, and no request here ends it.
//!
//! `holders` lists who holds the groups of the cache's read path (`local_cache/served/holders.rs`):
//! each holder, its kind (`session`: a tree's session; `other`: a holder no session registered),
//! its tree's digest, the sources of the tree (each its `path`, and the `agent`, `run`, `index` and
//! `attempt` the path names, when it is a path the mount provider places a tree at), the bytes
//! counted to it (each held group once, to the holder of the lowest id), the bytes it shares with a
//! holder counted for them, the groups it holds, and the milliseconds since its holds were taken.
//! `tree` and `age_ms` are null for a holder of the kind `other`. The holders holding the most bytes
//! come first; past [`MOST_HOLDERS`] holders, and past [`MOST_SOURCES`] sources of all of them
//! (given one to each holder in turn), the rest are counted (`omitted`, `omitted_bytes`,
//! `sources_omitted`), so `in_use`, what the cache charges for its holds, is the bytes listed plus
//! `omitted_bytes`. A cache with no read path lists none.
//!
//! An answer is one line of at most [`MAX_ANSWER`] bytes, its newline included, as a request is:
//! the longest answer a client of the socket reads (the config hook's,
//! `update_hook/machine/control.rs`, takes a longer one for none). The bounds of `holders` are
//! the rows that fit in it at their largest encoded size (`local_cache/served/holders_answer.rs`):
//! 27 holders and 28 sources. A source whose row would be longer than a source of the mount
//! provider's can be is counted with those left out.
//!
//! `set tree_list_ram_bytes` makes `<bytes>`, a whole number of at least 4096 as in the file, the
//! cap `fs.tree_list_ram_bytes` from now on (`core/lists.rs`), once the lists over it that nothing
//! holds are released, and names the mount whose `tierstore_fs_tree_list_ram_bytes` gauge shows
//! it; the file is not read.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use rustix::event::{PollFd, PollFlags, poll};

use super::attach::Failure;
use super::config::LEAST_TREE_LIST_RAM_BYTES;
use super::core::{AttachError, Core};
use crate::server::local_cache::fs_holders::Holder;
use crate::server::local_cache::served::{Most, answer_most};

/// The longest request, in bytes: a `detach-all-except` of about a thousand runs.
const MAX_LINE: usize = 64 * 1024;

/// The longest answer, in bytes, its newline included: the longest line of the socket, as for a
/// request, and what its client in the config hook reads of an answer
/// (`update_hook/machine/control.rs`). Below the send buffer a Unix socket has by default on Linux
/// (`net.core.wmem_default`, 212,992 bytes), so an answer is written in one call.
pub(in crate::server) const MAX_ANSWER: usize = MAX_LINE;

/// The bounds `holders` lists with: the rows that fit in [`MAX_ANSWER`] at their largest encoded
/// size ([`Most::within`]).
const LISTED: Most = Most::within(MAX_ANSWER);

/// The most holders `holders` names; the others are counted (`omitted`).
pub(super) const MOST_HOLDERS: usize = LISTED.holders;

/// The most sources `holders` names, all holders together; the others are counted
/// (`sources_omitted` of each holder).
pub(super) const MOST_SOURCES: usize = LISTED.sources;

// The longest answer at the bounds, its newline included, fits: the build fails otherwise.
const _: () = assert!(answer_most(MOST_HOLDERS, MOST_SOURCES) < MAX_ANSWER);

/// The most connections served at once, a thread each. A node has about 150 runs at a time and a
/// run holds a connection only while it attaches or detaches; 256 is those and the connections of
/// a hand-over and of `detach-all-except` with room to spare, and 256 threads of about 80 KB
/// resident each are about 20 MB. At the limit the accepting thread waits for a place to free
/// before it accepts the next connection, which waits in the backlog.
pub(super) const MOST_CONNECTIONS: usize = 256;

/// The connections served now, and whether the accepting thread is being stopped.
#[derive(Debug)]
struct Sessions {
    /// (connections served, the accepting thread is to stop).
    state: Mutex<(usize, bool)>,
    freed: Condvar,
    limit: usize,
    /// The most connections served at once since the start.
    #[cfg(test)]
    most: std::sync::atomic::AtomicUsize,
}

/// A connection's place among the served ones, given back when it is dropped.
struct Place(Arc<Sessions>);

impl Sessions {
    fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new((0, false)),
            freed: Condvar::new(),
            limit,
            #[cfg(test)]
            most: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    /// Waits until fewer than `limit` connections are served, and says whether the accepting
    /// thread goes on: it does not when it is being stopped.
    fn wait_for_room(&self) -> bool {
        let state = self
            .freed
            .wait_while(super::locked(&self.state), |(live, stopped)| {
                *live >= self.limit && !*stopped
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !state.1
    }

    /// The place of a connection that was accepted after [`Sessions::wait_for_room`] said there
    /// was room; only the accepting thread takes places, so the limit holds.
    fn take(self: &Arc<Self>) -> Place {
        let live = {
            let mut state = super::locked(&self.state);
            state.0 += 1;
            state.0
        };
        #[cfg(test)]
        let _ = self
            .most
            .fetch_max(live, std::sync::atomic::Ordering::AcqRel);
        #[cfg(not(test))]
        let _ = live;
        Place(Arc::clone(self))
    }

    /// Makes the wait for room end with a stop, or, with `false`, lets the thread that is made
    /// next wait again.
    fn stopping(&self, stopped: bool) {
        super::locked(&self.state).1 = stopped;
        self.freed.notify_all();
    }

    /// Tells the node the connections served now; none is refused.
    fn report(&self, core: &Core) {
        let live = super::locked(&self.state).0;
        core.report_holder(Holder::ControlConnections, (live, self.limit), 0);
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut state = super::locked(&self.0.state);
        state.0 = state.0.saturating_sub(1);
        self.0.freed.notify_all();
    }
}

/// The answer to a request, as a line.
fn answer(value: &serde_json::Value) -> String {
    format!("{value}\n")
}

/// The answer that refuses with `why`.
fn refused(why: &str) -> serde_json::Value {
    serde_json::json!({"ok": false, "error": why})
}

/// The answer to the request `line`.
pub(super) fn handle(core: &Arc<Core>, line: &str) -> serde_json::Value {
    let mut words = line.split(' ');
    match (words.next(), words.collect::<Vec<_>>().as_slice()) {
        (Some("attach"), [digest, "for", run] | [digest, "for", run, "prefetch", "all"]) => {
            attached(core.attach(digest, run))
        }
        (Some("detach"), [run]) => match core.detach(run) {
            Some(detached) => serde_json::json!({
                "ok": true,
                "failures": failures_of(&detached.failures),
                "stall_ms": detached.stall_ms,
            }),
            None if core.is_held() => refused(&AttachError::Replaced.to_string()),
            None => refused("not attached"),
        },
        (Some("detach-all-except"), runs) => {
            let keep: Vec<String> = runs.iter().map(|run| (*run).to_owned()).collect();
            let detached = core.detach_all_except(&keep);
            if core.is_held() {
                return refused(&AttachError::Replaced.to_string());
            }
            serde_json::json!({"ok": true, "detached": detached})
        }
        (Some("attachments"), []) => {
            let listed: Vec<_> = core
                .attachments()
                .iter()
                .map(|(tree, run)| serde_json::json!({"tree": tree.to_string(), "run": run}))
                .collect();
            serde_json::json!({"ok": true, "attachments": listed})
        }
        (Some("holders"), []) => core.holders(LISTED).answer(),
        (Some("set"), ["tree_list_ram_bytes", bytes]) => set_tree_list_ram_bytes(core, bytes),
        _ => refused("unknown request"),
    }
}

/// The answer to `set tree_list_ram_bytes <bytes>`.
fn set_tree_list_ram_bytes(core: &Core, bytes: &str) -> serde_json::Value {
    match bytes.parse::<u64>() {
        Ok(bytes) if bytes >= LEAST_TREE_LIST_RAM_BYTES => {
            core.set_tree_list_ram_bytes(bytes);
            serde_json::json!({"ok": true, "tree_list_ram_bytes": bytes, "mount": core.mount_id()})
        }
        Ok(bytes) => refused(&format!(
            "tree_list_ram_bytes {bytes} is less than {LEAST_TREE_LIST_RAM_BYTES}"
        )),
        Err(_) => refused(&format!(
            "tree_list_ram_bytes {bytes:?} is not a whole number of bytes"
        )),
    }
}

/// The answer to an attach that ended in `result`.
fn attached(result: Result<PathBuf, AttachError>) -> serde_json::Value {
    match result {
        Ok(path) => serde_json::json!({"ok": true, "path": path}),
        Err(why) => refused(&why.to_string()),
    }
}

/// The failures as JSON.
fn failures_of(failures: &[Failure]) -> serde_json::Value {
    serde_json::json!(failures)
}

/// Whether requests are being answered, and how many are being answered now: a hand-over closes
/// the gate and waits for the requests that passed it.
#[derive(Default)]
struct Gate {
    /// (closed, requests being answered).
    state: Mutex<(bool, usize)>,
    idle: Condvar,
}

/// A request that passed the gate; the gate's count falls when it is dropped.
struct Passed<'a>(&'a Gate);

impl Gate {
    /// Passes a request, or none if the gate is closed.
    fn enter(&self) -> Option<Passed<'_>> {
        let mut state = super::locked(&self.state);
        if state.0 {
            return None;
        }
        state.1 += 1;
        Some(Passed(self))
    }

    /// Whether the gate is closed.
    fn is_closed(&self) -> bool {
        super::locked(&self.state).0
    }

    /// Closes the gate and returns when no request is being answered.
    fn close_and_drain(&self) {
        let mut state = super::locked(&self.state);
        state.0 = true;
        while state.1 > 0 {
            state = self
                .idle
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Opens the gate again.
    #[cfg(any(target_os = "linux", test))]
    fn open(&self) {
        super::locked(&self.state).0 = false;
    }
}

impl Drop for Passed<'_> {
    fn drop(&mut self) {
        let mut state = super::locked(&self.0.state);
        state.1 -= 1;
        if state.1 == 0 {
            self.0.idle.notify_all();
        }
    }
}

/// One connection: the requests it sends, answered in order, until it closes or the socket is
/// handed over.
fn session(core: &Arc<Core>, gate: &Gate, stream: UnixStream) {
    let (mut read, mut write) = (BufReader::new(&stream), &stream);
    let mut line = Vec::new();
    loop {
        line.clear();
        let mut limited = (&mut read).take(MAX_LINE as u64 + 1);
        if !matches!(limited.read_until(b'\n', &mut line), Ok(got) if got > 0) {
            return;
        }
        let text = if line.last() == Some(&b'\n') {
            line.pop();
            String::from_utf8_lossy(&line).into_owned()
        } else {
            // A line longer than a request may be, or the end of the stream inside a line.
            if line.len() > MAX_LINE {
                let _ = write.write_all(answer(&refused("the request is too long")).as_bytes());
            }
            return;
        };
        // A request waits for a restore behind the serving (`core/restore.rs`) before the gate,
        // not after it: a hand-over closes the gate and waits for the requests that passed it,
        // and one that waited for the restore there would hold the hand-over for the rest of
        // the restore. A request that finds the gate closed meanwhile is answered as handed over.
        while core.is_restoring() && !gate.is_closed() {
            core.wait_restored_for(RESTORE_LOOK);
        }
        let Some(_passed) = gate.enter() else {
            let _ = write.write_all(answer(&refused(HANDED_OVER)).as_bytes());
            return;
        };
        if write
            .write_all(answer(&handle(core, &text)).as_bytes())
            .is_err()
        {
            return;
        }
    }
}

/// How long a request that waits for a restore behind the serving waits before it looks at the
/// gate again.
const RESTORE_LOOK: std::time::Duration = std::time::Duration::from_millis(50);

/// What a request is answered while the socket is being handed over.
const HANDED_OVER: &str = "handed over";

/// The thread that accepts, and the socket that stops it.
struct Acceptor {
    stop: UnixStream,
    thread: std::thread::JoinHandle<()>,
}

/// The socket and the thread that serves it.
pub(in crate::server) struct Control {
    path: PathBuf,
    /// The device and inode of the socket's file as this bound it: a file at the path of another
    /// is the successor's (`nfs/run.rs`), and is not removed.
    file: (u64, u64),
    listener: Arc<UnixListener>,
    core: Arc<Core>,
    gate: Arc<Gate>,
    /// The connections served.
    sessions: Arc<Sessions>,
    acceptor: Option<Acceptor>,
    /// Whether the file at `path` is this instance's to remove.
    owns_path: bool,
}

impl Control {
    /// Binds the control socket at `path`, replacing the file a process that is gone left, with
    /// mode 0660 and the group `gid`, and serves it on a thread of its own.
    ///
    /// # Errors
    /// What the system said when the socket cannot be bound or given its mode and group.
    pub(in crate::server) fn serve(
        core: Arc<Core>,
        path: &Path,
        gid: u32,
    ) -> std::io::Result<Self> {
        // A file that stays is found by the bind.
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
        rustix::fs::chown(path, None, Some(rustix::fs::Gid::from_raw(gid)))?;
        Self::serve_on(core, listener, path)
    }

    /// Serves the listening socket `listener`, which is bound at `path`: one an earlier instance
    /// gave this one in a hand-over, with the mode and group it made it with.
    ///
    /// # Errors
    /// What the system said when the thread or its pipe cannot be made.
    pub(in crate::server) fn serve_on(
        core: Arc<Core>,
        listener: UnixListener,
        path: &Path,
    ) -> std::io::Result<Self> {
        Self::serve_bounded(core, listener, path, MOST_CONNECTIONS)
    }

    /// [`Control::serve_on`] serving at most `limit` connections at once.
    fn serve_bounded(
        core: Arc<Core>,
        listener: UnixListener,
        path: &Path,
        limit: usize,
    ) -> std::io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        let mut control = Self {
            path: path.to_owned(),
            file: (meta.dev(), meta.ino()),
            listener: Arc::new(listener),
            core,
            gate: Arc::new(Gate::default()),
            sessions: Sessions::new(limit),
            acceptor: None,
            owns_path: true,
        };
        control.accept()?;
        Ok(control)
    }

    /// Starts the thread that accepts.
    fn accept(&mut self) -> std::io::Result<()> {
        self.listener.set_nonblocking(true)?;
        let (stopped, stop) = UnixStream::pair()?;
        let listener = Arc::clone(&self.listener);
        let (core, gate) = (Arc::clone(&self.core), Arc::clone(&self.gate));
        let sessions = Arc::clone(&self.sessions);
        sessions.stopping(false);
        let thread = std::thread::Builder::new()
            .name("fs-control".to_owned())
            .spawn(move || {
                loop {
                    // At the limit no connection is accepted: it waits in the backlog.
                    if !sessions.wait_for_room() {
                        return;
                    }
                    let mut fds = [
                        PollFd::new(&*listener, PollFlags::IN),
                        PollFd::new(&stopped, PollFlags::IN),
                    ];
                    // A wait that fails (a signal) is a wait that ends with nothing to read: the
                    // accept below then finds no connection.
                    let _ = poll(&mut fds, None);
                    if !fds[1].revents().is_empty() {
                        return;
                    }
                    // A connection that went away between the wait and the accept is not one.
                    listener.accept().into_iter().for_each(|(stream, _)| {
                        let place = sessions.take();
                        sessions.report(&core);
                        // The listener does not block; on BSD and macOS a connection accepted from
                        // it does not either, and the session reads and waits.
                        let _ = stream.set_nonblocking(false);
                        let (core, gate) = (Arc::clone(&core), Arc::clone(&gate));
                        let sessions = Arc::clone(&sessions);
                        // A thread that cannot be made drops the connection and its place.
                        let _ = std::thread::Builder::new()
                            .name("fs-control-session".to_owned())
                            .spawn(move || {
                                session(&core, &gate, stream);
                                drop(place);
                                sessions.report(&core);
                            });
                    });
                }
            })?;
        self.acceptor = Some(Acceptor { stop, thread });
        Ok(())
    }

    /// A copy of the listening socket's descriptor, for the successor of a hand-over (or, on a
    /// Mac, for the next image of the process).
    ///
    /// # Errors
    /// What the system said.
    pub(in crate::server) fn listener_fd(&self) -> std::io::Result<OwnedFd> {
        self.listener.as_fd().try_clone_to_owned()
    }

    /// Stops answering: no connection is accepted from here on (one that comes waits in the
    /// socket's backlog), the request being answered is finished, and the next request of a
    /// connection that is open is refused. The socket's file stays.
    pub(in crate::server) fn pause(&mut self) {
        self.gate.close_and_drain();
        if let Some(Acceptor { stop, thread }) = self.acceptor.take() {
            // The thread polls the read end; a byte on the write end wakes it, and the stop of the
            // sessions wakes it when it waits for a place.
            let _ = rustix::io::write(&stop, &[0]);
            self.sessions.stopping(true);
            let _ = thread.join();
        }
    }

    /// Answers again after [`Control::pause`].
    ///
    /// # Errors
    /// What the system said when the thread cannot be started.
    #[cfg(any(target_os = "linux", test))]
    pub(in crate::server) fn resume(&mut self) -> std::io::Result<()> {
        self.gate.open();
        self.accept()
    }

    /// Gives up the socket's file to a successor: it is not removed when this is dropped.
    pub(in crate::server) fn leave_path(&mut self) {
        self.owns_path = false;
    }
}

impl Drop for Control {
    /// Stops accepting and removes the socket file, unless it was given to a successor or is
    /// another's by now. Connections that are open finish their request and end when their client
    /// closes.
    fn drop(&mut self) {
        if let Some(Acceptor { stop, thread }) = self.acceptor.take() {
            let _ = rustix::io::write(&stop, &[0]);
            self.sessions.stopping(true);
            let _ = thread.join();
        }
        let ours =
            std::fs::metadata(&self.path).is_ok_and(|meta| (meta.dev(), meta.ino()) == self.file);
        if self.owns_path && ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
#[path = "control_holders_tests.rs"]
mod holders_tests;
#[cfg(test)]
#[path = "control_tests.rs"]
mod tests;
