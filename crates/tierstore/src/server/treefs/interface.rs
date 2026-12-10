//! The `fs` interface of the one process (`docs/design/one-service.md`, sections 2.3 and 3.5):
//! the mount a cache node's `tierstore` serves itself when its file has an `[[interface]]` of type
//! `fs`, with a core that calls the node's cache and tree store (`in_process.rs`) instead of
//! asking another process. Linux only: the mount is a FUSE mount; macOS serves the same interface by
//! its NFS front (`nfs/interface.rs`).
//!
//! The start (`cache_cli.rs`, `cache_cli_mount.rs`) opens the cache and the tree store and then gets
//! the mount, before it binds or takes a socket of a front, in this order (`launch.rs`):
//!
//! 1. **Take** it, with the sockets and the cache lock, from a running instance in one
//!    conversation on `server.handoff_socket` (`take 1`, `ready`, `mount`; the one hand-over of
//!    `docs/design/one-service.md` section 3.1, [`Mounted`]):
//!    the device is put in the store before `ack`, read only after the instance's `bye`, and the
//!    cache takes the write role at its `written`. An instance that holds no mount answers
//!    `refused`, and is asked for its sockets and lock alone; the mount is then adopted or made
//!    ([`Service::take`]), and the sockets are accepted once it is. Nothing is asked on `take-fs 1`,
//!    which no release after this one answers. Sockets that cannot be accepted leave the mount to
//!    the service manager's store ([`Taking::abandon`]).
//! 2. Else **adopt** the descriptor the service manager kept under the name `fuse`, unless the
//!    kernel aborted its connection.
//! 3. Else **mount afresh**: a mount of this file system that the kernel's table of mounts shows
//!    at the mount point has no server, and is aborted and detached, with no look at the mount
//!    point.
//!
//! Steps 2 and 3 are taken only while the start holds the lock of the mount (`mount_lock.rs`),
//! which the process that serves the mount holds and hands over with it in step 1: a start that
//! finds it held asks the hand-over again (`cache_cli_mount.rs`).
//!
//! The mount is served, and the instance it was taken from told `ready`, before the start binds a
//! socket of a front, and the service manager is told `READY=1` once the fronts serve too. The
//! watch of the mount (`health.rs`) looks at it once before, and every few seconds while the
//! process holds it: `/readyz` answers 503 with the reason while the mount point does not show the
//! connection the process serves, and a connection the kernel aborted ends the process in
//! failure, as a hung one does.
//!
//! While it serves, the process offers its mount in the one hand-over on `server.handoff_socket`
//! ([`Served::offered`]); once it is given up there, the process serves S3 and OCI alone until a
//! successor takes their sockets.
//!
//! A start that fails once the mount is served (a socket of a front cannot be bound or taken) stops
//! reading the connection and leaves the mount where it is, for the next start: it never unmounts
//! it, since the instance it was taken from may serve it again.
//!
//! A stop drains the fronts first and serves the mount throughout, since a fill a job waits for may
//! need the upstream; then the readers stop and the mount is left to the service manager's store
//! (a process with no manager unmounts, as `tierstore fs` does). A process whose mount a successor
//! took goes on serving S3 and OCI until the successor takes their sockets, and leaves its state of
//! the mount to the end of the process. A mount that cannot be served on (the connection a restart
//! adopted was aborted because requests stayed unanswered, or a hand-over that did not complete
//! left the readers stopped) is let go at once, as `tierstore fs` lets it go, since no request can
//! be answered on it; it stops the fronts as a signal does, and the process ends in failure, so
//! that the unit starts again.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::runtime::Handle;
use tokio::sync::Notify;

use crate::server::handoff::{self, Claim, MountWant, Predecessor, TakenMount};
use crate::server::local_cache::LocalCache;
use crate::server::local_cache::trees::TreeStore;
use crate::server::metricz::Gauges;
use crate::server::ready::ReadyCheck;

use super::config::FsSettings;
use super::fills::Calls;
use super::handover::{self, HandoverError};
use super::health::{self, Health, Look, WATCH_EVERY};
use super::kernel_queue;
use super::launch::{self, End, Platform, Started, ended, hang, leave_to_kernel};
use super::mount_lock::{self, Held, MountLock};
use super::recover::Connection;
use super::run::{Kernel, Prepared, Running};
use super::sd::Manager;
use super::start::StartError;
use super::steps::Steps;

/// What the start of a cache node asks of the platform: its service manager, and the `fs`
/// interface of its file, if any.
pub(in crate::server) struct Service {
    fs: Option<FsSettings>,
    platform: Platform,
}

impl Service {
    /// The service manager this process was started by, if any, and the `fs` interface `fs`.
    pub(in crate::server) fn of_process(fs: Option<FsSettings>) -> Self {
        Self {
            fs,
            platform: Platform::of_process(),
        }
    }

    /// The same, on `platform`.
    #[cfg(test)]
    pub(super) fn on(fs: Option<FsSettings>, platform: Platform) -> Self {
        Self { fs, platform }
    }

    /// Whether the file has an `fs` interface.
    pub(in crate::server) fn has_mount(&self) -> bool {
        self.fs.is_some()
    }

    /// The start of the `fs` interface, if the file has one, for the one hand-over
    /// ([`Mounted`]); else this, as it was.
    ///
    /// # Errors
    /// The file has no `fs` interface: the service, given back.
    pub(in crate::server) fn mounted(self) -> Result<Mounted, Box<Self>> {
        match self.fs {
            Some(settings) => Ok(Mounted {
                lock_path: mount_lock::path_in(&settings.runtime_dir),
                settings,
                platform: self.platform,
            }),
            None => Err(Box::new(self)),
        }
    }

    /// Gets the mount of the `fs` interface, if the file has one: adopted or made (see the module),
    /// with a core that calls `cache` and `trees`, holding `lock`, the lock of the mount, which the
    /// start took before it ([`Mounted::try_lock`]; none for a file with no `fs` interface);
    /// [`Taking::serve`] then serves it. The mount of a running instance is taken in the one
    /// hand-over instead ([`Mounted::take_handed`]).
    ///
    /// # Errors
    /// [`StartError`]: why the mount is not got.
    pub(in crate::server) async fn take(
        self,
        (cache, trees): (LocalCache, Option<TreeStore>),
        lock: Option<MountLock>,
    ) -> Result<Taking, StartError> {
        let Self { fs, platform } = self;
        let manager = platform.manager.clone();
        let kernel = platform.kernel.clone();
        let lock = Held::of(lock);
        let Some(settings) = fs else {
            return Ok(Taking {
                manager,
                kernel,
                lock,
                mount: None,
                ready: None,
            });
        };
        let runtime = Handle::current();
        let reach = Calls {
            cache,
            trees,
            runtime: runtime.clone(),
        };
        let mine = settings.clone();
        // The start waits for the cache's answers (the attachments are made again through it),
        // which are worked out on the runtime: it runs on a thread of its own, not one of the
        // blocking pool.
        let started = crate::blocking::own_thread("ts-fs-start", move || {
            let mut steps = Steps::new(Arc::clone(&platform.clock));
            let started = runtime.block_on(launch::start((&mine, &reach), &platform, &mut steps));
            tracing::info!(
                "tierstore fs: the start of the mount took {} ms",
                steps.total()
            );
            started
        })
        .await
        .unwrap_or_else(|gave_none| gave_none.resume())?;
        Ok(Taking {
            manager,
            kernel,
            lock,
            mount: Some((settings, started)),
            ready: None,
        })
    }
}

/// The start of a file's `fs` interface, as the one hand-over takes the mount
/// ([`Service::mounted`]).
pub(in crate::server) struct Mounted {
    settings: FsSettings,
    platform: Platform,
    /// The lock of the mount (`mount_lock.rs`) in `settings.runtime_dir`.
    lock_path: PathBuf,
}

impl Mounted {
    /// What this start asks a running instance for of the mount in the one hand-over: its mount
    /// point and control socket, the wait of its quiesce (`params.handoff_wait`), the check of the
    /// device's kind, and, before `ack`, the check that the runtime state loads and the device put
    /// in the service manager's store, so that from `ack` on someone always holds the connection.
    pub(in crate::server) fn want(&self) -> MountWant<'_> {
        let settings = &self.settings;
        let manager = &self.platform.manager;
        MountWant {
            mountpoint: &settings.mountpoint,
            control: &settings.control_socket,
            wait: settings.handoff_wait,
            device: self.platform.kernel.device,
            lock: &self.lock_path,
            prepare: Box::new(move |device| launch::prepare(settings, manager, device)),
        }
    }

    /// Takes the lock of the mount without waiting (`mount_lock.rs`): what a start holds before it
    /// adopts or makes the mount; `None` while another process holds it.
    ///
    /// # Errors
    /// [`StartError::Io`]: the runtime directory or the lock file cannot be made or opened.
    pub(in crate::server) fn try_lock(&self) -> Result<Option<MountLock>, StartError> {
        MountLock::try_take(&self.settings)
    }

    /// The service again, for a start that adopts or makes the mount ([`Service::take`]).
    pub(in crate::server) fn service(self) -> Service {
        Service {
            fs: Some(self.settings),
            platform: self.platform,
        }
    }

    /// Takes over the mount a running instance handed over in the one hand-over (`mount`, once it
    /// said `done`), with a core that calls `cache` and `trees`: the runtime state is read again
    /// and the connection made ready to serve, reading nothing of the device; [`Taking::serve`]
    /// says `ready` on `ready` and reads it after the `bye`. A take-over that fails drops `ready`:
    /// the running instance, which has not handed over, resumes and serves on.
    ///
    /// # Errors
    /// [`StartError`]: the runtime state or the connection cannot be made ready.
    pub(in crate::server) async fn take_handed(
        self,
        (cache, trees): (LocalCache, Option<TreeStore>),
        mount: TakenMount,
        ready: handoff::Ready,
    ) -> Result<Taking, StartError> {
        let Self {
            settings,
            platform,
            lock_path,
        } = self;
        let manager = platform.manager.clone();
        let kernel = platform.kernel.clone();
        let runtime = Handle::current();
        let reach = Calls {
            cache,
            trees,
            runtime: runtime.clone(),
        };
        let mine = settings.clone();
        let TakenMount {
            device,
            control,
            lock,
        } = mount;
        // The lock of the mount the running instance offered with it: held from here, as that
        // instance holds it until it gives the mount up.
        let lock = lock.and_then(|fd| match MountLock::received(fd, &lock_path) {
            Ok(lock) => Some(lock),
            Err(why) => {
                tracing::warn!("tierstore fs: the offered lock of the mount is not taken: {why}");
                None
            }
        });
        // The take-over waits for the cache's answers (the attachments are made again through it),
        // which are worked out on the runtime: it runs on a thread of its own, not one of the
        // blocking pool.
        let running = crate::blocking::own_thread("ts-fs-take", move || {
            let mut steps = Steps::new(Arc::clone(&platform.clock));
            let prepared = Prepared::load(&mine)?;
            let running = Running::take_over((&mine, &reach), prepared, device, control)?;
            let _ = steps.done("taking the mount over");
            Ok::<_, StartError>(running)
        })
        .await
        .unwrap_or_else(|gave_none| gave_none.resume())?;
        let connection = kernel.tierstore_connection_of(&settings.mountpoint);
        Ok(Taking {
            manager,
            kernel,
            lock: Held::of(lock),
            mount: Some((
                settings,
                Started {
                    running: Arc::new(running),
                    hung: None,
                    connection,
                },
            )),
            ready: Some(ready),
        })
    }
}

/// A mount got, and not yet read where it was taken ([`Service::take`], [`Mounted::take_handed`]).
pub(in crate::server) struct Taking {
    manager: Manager,
    /// Where the kernel shows the mounts, which the watch of the mount reads (`health.rs`).
    kernel: Kernel,
    /// The lock of the mount, held from before the mount was adopted, made or taken.
    lock: Held,
    mount: Option<(FsSettings, Started)>,
    /// The connection of the one hand-over the mount was taken in, on which `ready` is said.
    ready: Option<handoff::Ready>,
}

impl Taking {
    /// Serves the mount [`Service::take`] or [`Mounted::take_handed`] got: a mount that was taken
    /// is read once the instance it came from has said `bye`. Taken in the one hand-over, the
    /// `ready` said there is this one, and the connection after its `bye` is the caller's
    /// ([`Served::predecessor`]): the cache takes the write role at that instance's `written`.
    ///
    /// # Errors
    /// The instance the mount was taken from gave up first and serves on: the mount is left where
    /// it is ([`abandon`]).
    pub(in crate::server) async fn serve(self) -> Result<Served, StartError> {
        let Self {
            manager,
            kernel,
            lock,
            mount,
            ready,
        } = self;
        let claim = Arc::new(Claim::default());
        let stuck = Arc::new(Stuck::default());
        let Some((settings, started)) = mount else {
            return Ok(Served {
                manager,
                lock,
                mount: None,
                claim,
                stuck,
                predecessor: None,
            });
        };
        let Started {
            running,
            hung,
            connection,
        } = started;
        // A mount taken over is read only once the instance it came from has said `bye`; one
        // adopted or made has no instance to tell, and its readers run.
        let mut predecessor = None;
        // A mount taken from an instance that offered no lock with it (a release before the lock)
        // is taken with the lock before `ready`: that instance holds none, and one that another
        // process holds means that process may serve a mount here too, which the taker does not
        // take over.
        if ready.is_some()
            && !lock.holds()
            && let Err(why) = take_lock_before(&settings, &lock)
        {
            // The instance it came from has not been told `ready`, and serves on.
            running.give_up();
            abandon(running).await;
            return Err(why);
        }
        let told = match ready {
            None => Ok(()),
            Some(ready) => match ready.send_keeping().await {
                Ok(after) => {
                    predecessor = Some(after);
                    running
                        .start_reading()
                        .map_err(super::start::io("reading the connection taken over"))
                }
                Err(why) => {
                    // That instance gave up first and serves on, on its control socket's file.
                    running.give_up();
                    Err(StartError::from(why))
                }
            },
        };
        if let Err(why) = told {
            abandon(running).await;
            return Err(why);
        }
        // The requests the instance before left unanswered stay so where the kernel refused to send
        // them again: watched as at a restart that could not ask for them (`recover.rs`).
        let hung = if predecessor.is_some() && running.resend_failed() {
            super::launch::watch(&settings, &kernel)
        } else {
            hung
        };
        let health = Arc::new(Health::default());
        let queue = connection
            .map(|number| kernel_queue::gauges(Connection::new(&kernel.connections, number)));
        let look = match running.device() {
            Ok(device) => {
                let look = Look {
                    kernel,
                    mountpoint: settings.mountpoint.clone(),
                    connection,
                    device,
                };
                // Looked at once before the service manager is told the unit is ready, so that
                // `/readyz` says from its first answer what the watch would.
                let _ = health.note(&look.look(), &settings.mountpoint);
                Some(look)
            }
            Err(why) => {
                tracing::warn!("tierstore fs: the mount is not watched: {why}");
                None
            }
        };
        Ok(Served {
            manager,
            lock,
            mount: Some(Mount {
                settings,
                running,
                hung,
                look,
                health,
                queue,
            }),
            claim,
            stuck,
            predecessor,
        })
    }

    /// Leaves the mount as [`abandon`] does: what a start does when it cannot go on before the
    /// start of the fronts (the sockets of the instance that holds none could not be taken).
    pub(in crate::server) async fn abandon(self) {
        let Self { mount, ready, .. } = self;
        if let Some((_, started)) = mount {
            abandon(started.running).await;
        }
        drop(ready);
    }
}

/// Stops reading the connection of `running`, on a thread of its own, and leaves the mount
/// where it is: to the service manager's store, which holds the descriptor, or, without a
/// manager, to the next start, which aborts and detaches a mount no one serves. It is never
/// unmounted: the instance it was taken from may serve it again (a taker gone before `ready`
/// leaves that instance serving). What a start does with a mount it served and cannot go on with.
async fn abandon(running: Arc<Running>) {
    let leaving =
        crate::blocking::own_thread("ts-fs-leave", move || match Arc::try_unwrap(running) {
            Ok(alone) => alone.leave(),
            Err(_shared) => tracing::warn!("tierstore fs: the mount is still being handed over"),
        });
    leaving.await.unwrap_or_else(|gave_none| gave_none.resume());
}

/// Takes the lock of the mount of `settings` into `lock`, where a mount is taken over from an
/// instance that offered no lock with it (a release before the lock), before `ready`.
///
/// # Errors
/// [`StartError::Io`]: another process holds the lock, or its file cannot be opened; the mount is
/// not taken over, and the instance it came from serves on.
fn take_lock_before(settings: &FsSettings, lock: &Held) -> Result<(), StartError> {
    let path = mount_lock::path_in(&settings.runtime_dir);
    match MountLock::try_take(settings)? {
        Some(taken) => {
            lock.hold(taken);
            Ok(())
        }
        None => Err(StartError::Io {
            what: format!(
                "taking the mount over, the lock of the mount {}",
                path.display()
            ),
            source: std::io::Error::new(std::io::ErrorKind::WouldBlock, "another process holds it"),
        }),
    }
}

/// The mount a start serves.
struct Mount {
    settings: FsSettings,
    running: Arc<Running>,
    /// Receives when the watch of a restart has aborted the connection.
    hung: Option<tokio::sync::oneshot::Receiver<()>>,
    /// What the watch of the mount looks at (`health.rs`); none where the device could not be
    /// copied for it.
    look: Option<Look>,
    /// What the last look found, which `/readyz` says.
    health: Arc<Health>,
    /// The gauges of the kernel's queue of its connection (`kernel_queue.rs`); none where the
    /// kernel's table showed no mount of this file system at the mount point.
    queue: Option<Gauges>,
}

/// What a start of a cache node got from the platform: the service manager, and the mount of the
/// `fs` interface, if the file has one.
pub(in crate::server) struct Served {
    manager: Manager,
    /// The lock of the mount, which the one hand-over offers with the mount and drops at the
    /// give-up.
    lock: Held,
    mount: Option<Mount>,
    /// Whether the one hand-over has given the mount up.
    claim: Arc<Claim>,
    /// Told when a resume of the one hand-over cannot serve the mount again.
    stuck: Arc<Stuck>,
    /// The connection to the instance the mount was taken from in the one hand-over, after its
    /// `bye`, until [`Served::predecessor`] takes it.
    predecessor: Option<Predecessor>,
}

/// What a resume of the one hand-over that cannot serve the mount again tells [`Served::serve`],
/// which then stops the process.
#[derive(Default)]
struct Stuck {
    why: Mutex<Option<std::io::Error>>,
    told: Notify,
}

impl Stuck {
    /// Tells it `why`.
    fn tell(&self, why: &std::io::Error) {
        let copy = std::io::Error::new(why.kind(), why.to_string());
        *self.why.lock().unwrap_or_else(PoisonError::into_inner) = Some(copy);
        self.told.notify_one();
    }

    /// Waits until it is told, and gives what it was told.
    async fn told(&self) -> std::io::Error {
        self.told.notified().await;
        let why = self
            .why
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        why.unwrap_or_else(|| std::io::Error::other("the mount cannot be served again"))
    }
}

impl Served {
    /// Tells the service manager that the unit is ready (`READY=1`); a manager that cannot be told
    /// is said, and the process goes on.
    pub(in crate::server) fn ready(&self) {
        if let Err(why) = self.manager.ready() {
            tracing::warn!("tierstore: cannot tell the service manager it is ready: {why}");
        }
    }

    /// The connection to the instance the mount was taken from in the one hand-over, after its
    /// `bye`: the cache takes the write role with the lock it handed over at that instance's
    /// `written` (`handoff::follow`), and the connection is held until this process ends. None for
    /// a mount adopted or made, and once taken.
    pub(in crate::server) fn predecessor(&mut self) -> Option<Predecessor> {
        self.predecessor.take()
    }

    /// What `/readyz` asks of the mount: the reason the last look of its watch found
    /// (`health.rs`), `not mounted: <mount point>` and the like, while there is one; none without
    /// a mount.
    pub(in crate::server) fn ready_check(&self) -> Option<ReadyCheck> {
        let health = Arc::clone(&self.mount.as_ref()?.health);
        Some(Arc::new(move || health.problem()))
    }

    /// The gauges `/metricz` shows of the kernel's queue of the mount's connection
    /// (`kernel_queue.rs`); none without a mount, or where the kernel's table showed no mount of
    /// this file system at the mount point.
    pub(in crate::server) fn fuse_queue(&self) -> Option<Gauges> {
        self.mount.as_ref()?.queue.clone()
    }

    /// The mount as the one hand-over offers it on `server.handoff_socket` (`Offer::with_mount`),
    /// sharing the claim [`Served::serve`] waits on; none without a mount.
    pub(in crate::server) fn offered(&self) -> Option<handoff::Mount> {
        let mount = self.mount.as_ref()?;
        let stuck = Arc::clone(&self.stuck);
        let told: handover::Stuck = Arc::new(move |why| stuck.tell(why));
        Some(handover::offered(
            &mount.running,
            &mount.settings,
            (self.manager.clone(), self.lock.clone()),
            (told, Arc::clone(&self.claim)),
        ))
    }

    /// Leaves the mount, as [`abandon`] does, when the start fails after it was served (a socket of
    /// a front that cannot be bound or taken); nothing without a mount. The connection to the
    /// instance it was taken from in the one hand-over ends: that instance, the cache lock's other
    /// holder, unlocks it.
    pub(in crate::server) async fn abandon(self) {
        if let Some(mount) = self.mount {
            abandon(mount.running).await;
        }
        drop(self.predecessor);
    }

    /// Serves the mount until `drained` is notified, when the fronts have drained, and then leaves
    /// it (section 3.5), and ends as handed over once a successor has it in the one hand-over
    /// ([`Served::offered`]). `failed` is notified when the mount cannot be served on, so that the
    /// fronts stop as at a signal. Returns at once without a mount.
    ///
    /// # Errors
    /// [`StartError::Aborted`] for a connection aborted because requests stayed unanswered;
    /// [`StartError::Handover`] for a hand-over that left the readers stopped; what the system said
    /// when the mount could not be unmounted.
    pub(in crate::server) async fn serve(
        self,
        drained: Arc<Notify>,
        failed: Arc<Notify>,
    ) -> Result<(), StartError> {
        let Self {
            manager,
            lock,
            mount,
            claim,
            stuck,
            predecessor,
        } = self;
        // A connection the caller did not take is held while the mount is served: its end tells
        // the instance the mount came from that this one is gone. The lock of the mount is held
        // until the process ends, or until the one hand-over gives the mount up.
        let _held = (predecessor, lock);
        let Some(Mount {
            settings,
            running,
            hung,
            look,
            health,
            queue: _,
        }) = mount
        else {
            return Ok(());
        };
        let watched = Arc::clone(&claim);
        let watching = async move {
            match look {
                Some(look) => health::watch(look, health, watched, WATCH_EVERY).await,
                None => std::future::pending().await,
            }
        };
        let end = tokio::select! {
            () = claim.given_up() => End::Handed,
            why = stuck.told() => {
                failed.notify_one();
                leave_to_kernel(running);
                return Err(HandoverError::Stuck(why).into());
            }
            () = hang(hung) => {
                failed.notify_one();
                End::Hung
            }
            () = watching => {
                // No request on the connection can be answered again: the unit starts again, on
                // a new mount.
                tracing::error!(
                    "tierstore fs: the connection of {} was aborted: ending",
                    settings.mountpoint.display()
                );
                failed.notify_one();
                End::Hung
            }
            () = drained.notified() => End::Signal,
        };
        if matches!(end, End::Handed) {
            tracing::info!(
                "tierstore fs: a successor serves the mount; S3 and OCI are served until it takes them"
            );
        }
        let leaving =
            crate::blocking::own_thread("ts-fs-end", move || ended(end, running, &manager));
        leaving.await.unwrap_or_else(|gave_none| gave_none.resume())
    }
}

#[cfg(test)]
#[path = "interface_tests.rs"]
mod tests;
