//! What systemd gives one unit of `tierstore@.service` that the switches of the case `switch`
//! depend on, for a node started by the rig: a notify socket (`NOTIFY_SOCKET`) with a descriptor
//! store of one descriptor (`FileDescriptorStoreMax=1`), and a start that passes the stored
//! descriptor as systemd does (`LISTEN_PID`, `LISTEN_FDS`, `LISTEN_FDNAMES`, the descriptor at 3).
//!
//! A [`Manager`] binds a datagram socket and a thread receives on it, with the descriptors each
//! datagram carries (`SCM_RIGHTS`):
//!
//! - `FDSTORE=1` with `FDNAME=<name>` stores the descriptors, under the name, while the store has
//!   room; a descriptor sent to a full store is refused, as systemd refuses it: it is closed and
//!   counted ([`Manager::refused`]);
//! - `FDSTOREREMOVE=1` with `FDNAME=<name>` takes the descriptors of that name out of the store;
//! - `BARRIER=1` closes the descriptor it carries at once, which is how the sender learns that
//!   every datagram it sent before has been handled;
//! - every other message (`READY=1`, ...) is ignored, and so are the descriptors it carries.
//!
//! [`for_unit`] makes the command of a start. It needs no `unsafe` code: the stored descriptor is
//! the standard input of `/bin/sh`, which moves it to descriptor 3 and sets `LISTEN_PID` to its own
//! process id before it replaces itself with the program.

use std::io::{self, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg};

/// The most descriptors one datagram carries: the kernel's limit per message.
const MOST_FDS: usize = 253;

/// The descriptors the store keeps (`FileDescriptorStoreMax=1` of the unit).
const STORE_MAX: usize = 1;

/// The name systemd gives a descriptor stored without an `FDNAME`.
const DEFAULT_NAME: &str = "stored";

/// What the shell of a start does with the stored descriptor it is given as its standard input:
/// moves it to 3, takes the null device as its input, and runs the program (`$0`, with the
/// arguments `$@`) with `LISTEN_PID` its own process id, which `exec` keeps.
const SCRIPT: &str = r#"exec 3<&0 </dev/null; LISTEN_PID=$$ exec "$0" "$@""#;

/// The variables of the service manager, which a start sets or takes away.
const LISTEN_VARIABLES: [&str; 3] = ["LISTEN_PID", "LISTEN_FDS", "LISTEN_FDNAMES"];

/// The descriptors the manager keeps for a unit.
#[derive(Debug, Default)]
struct Store {
    fds: Vec<(String, OwnedFd)>,
    refused: usize,
}

impl Store {
    /// Handles the datagram `text` that carried `fds` (module docs). The descriptors a message
    /// does not store are closed here.
    fn handle(&mut self, text: &str, fds: Vec<OwnedFd>) {
        let has = |line: &str| text.lines().any(|each| each == line);
        let name = text
            .lines()
            .find_map(|line| line.strip_prefix("FDNAME="))
            .unwrap_or(DEFAULT_NAME);
        if has("FDSTORE=1") {
            for fd in fds {
                if self.fds.len() < STORE_MAX {
                    self.fds.push((name.to_owned(), fd));
                } else {
                    self.refused += 1;
                }
            }
        } else if has("FDSTOREREMOVE=1") {
            self.fds.retain(|(stored, _)| stored != name);
        }
    }
}

fn locked(store: &Mutex<Store>) -> MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The notify socket and the descriptor store of one unit, served by a thread of its own until the
/// manager is dropped.
#[derive(Debug)]
pub(crate) struct Manager {
    socket: PathBuf,
    store: Arc<Mutex<Store>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Manager {
    /// Binds the notify socket at `socket` (which must not exist) and serves it.
    ///
    /// # Errors
    /// What the system said when the socket cannot be bound (a path over the limit of a Unix
    /// socket's, or one that exists).
    pub(crate) fn start(socket: &Path) -> io::Result<Self> {
        let datagram = UnixDatagram::bind(socket)?;
        let store = Arc::new(Mutex::new(Store::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (store, stop) = (Arc::clone(&store), Arc::clone(&stop));
            std::thread::spawn(move || receive(&datagram, &store, &stop))
        };
        Ok(Self {
            socket: socket.to_owned(),
            store,
            stop,
            thread: Some(thread),
        })
    }

    /// The notify socket's path, which is `NOTIFY_SOCKET` of the unit's process.
    pub(crate) fn socket(&self) -> &Path {
        &self.socket
    }

    /// The names the stored descriptors are kept under.
    pub(crate) fn names(&self) -> Vec<String> {
        locked(&self.store)
            .fds
            .iter()
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// How many descriptors the store has refused for want of room.
    #[cfg(test)]
    pub(crate) fn refused(&self) -> usize {
        locked(&self.store).refused
    }

    /// A duplicate of the stored descriptor and its name, for a start; none when the store is
    /// empty. The store keeps its own.
    ///
    /// # Errors
    /// What the system said when the descriptor cannot be duplicated.
    pub(crate) fn stored(&self) -> io::Result<Option<(String, OwnedFd)>> {
        let store = locked(&self.store);
        let Some((name, fd)) = store.fds.first() else {
            return Ok(None);
        };
        Ok(Some((name.clone(), fd.try_clone()?)))
    }

    /// Drops the store, closing its descriptors: what the manager does when the unit stops.
    pub(crate) fn clear(&self) {
        locked(&self.store).fds.clear();
    }
}

impl Drop for Manager {
    /// Ends the thread: it is woken with an empty datagram, and joined.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = UnixDatagram::unbound().and_then(|waker| waker.send_to(b"", &self.socket));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Receives datagrams on `socket` and hands each to the store, until `stop` is set or the socket
/// fails.
fn receive(socket: &UnixDatagram, store: &Mutex<Store>, stop: &AtomicBool) {
    let mut buffer = [0u8; 4096];
    while !stop.load(Ordering::SeqCst) {
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MOST_FDS))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let mut iov = [IoSliceMut::new(&mut buffer)];
        let Ok(got) = recvmsg(socket, &mut iov, &mut control, RecvFlags::CMSG_CLOEXEC) else {
            return;
        };
        // Owned at once, so that every descriptor received is closed whatever the message says.
        let fds: Vec<OwnedFd> = control
            .drain()
            .filter_map(|message| match message {
                RecvAncillaryMessage::ScmRights(rights) => Some(rights),
                _ => None,
            })
            .flatten()
            .collect();
        let text = String::from_utf8_lossy(&buffer[..got.bytes]).into_owned();
        locked(store).handle(&text, fds);
    }
}

/// The command that starts the unit whose `command` is given, as the manager of the unit whose
/// notify socket is `notify` starts it, and the standard input to start it with.
///
/// With a stored descriptor (its name and the descriptor) the program runs under `/bin/sh`
/// ([`SCRIPT`]) with `LISTEN_FDS=1` and `LISTEN_FDNAMES=<name>`, and the descriptor is its
/// descriptor 3. With none, it is `command` itself with no variable of the manager but
/// `NOTIFY_SOCKET`, and the null device as its input. The variables, the working directory and the
/// arguments of `command` are kept.
pub(crate) fn for_unit(
    command: &Command,
    notify: &Path,
    stored: Option<(String, OwnedFd)>,
) -> (Command, Stdio) {
    let (mut unit, stdin) = match stored {
        None => {
            let mut plain = Command::new(command.get_program());
            plain.args(command.get_args());
            for variable in LISTEN_VARIABLES {
                plain.env_remove(variable);
            }
            (plain, Stdio::null())
        }
        Some((name, fd)) => {
            let mut shell = Command::new("/bin/sh");
            shell
                .arg("-c")
                .arg(SCRIPT)
                .arg(command.get_program())
                .args(command.get_args());
            shell.env_remove("LISTEN_PID");
            shell.env("LISTEN_FDS", "1").env("LISTEN_FDNAMES", name);
            (shell, Stdio::from(fd))
        }
    };
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => unit.env(key, value),
            None => unit.env_remove(key),
        };
    }
    if let Some(dir) = command.get_current_dir() {
        unit.current_dir(dir);
    }
    unit.env("NOTIFY_SOCKET", notify);
    (unit, stdin)
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod tests;
