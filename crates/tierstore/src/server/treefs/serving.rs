//! A FUSE session being served: the readers of the `/dev/fuse` descriptor, and what a process does
//! to them across a crash, a restart and a hand-over (`docs/design/virtual-build-fs.md` sections
//! 7.2 and 7.3). The library is `tsfuse` (`docs/design/fetch-cache-serve.md` 5.2).
//!
//! Three ways to have one: [`Serving::mount`] makes the mount and the handshake; [`Serving::adopt`]
//! serves a connection the kernel has already set up, from the descriptor and the recorded
//! outcome of its `INIT` (the descriptor came from the service manager's store or from the
//! running instance); [`Serving::restart`] serves it again after [`Serving::stop_reading`].
//!
//! The connection has one descriptor, the one the service manager keeps and a hand-over passes:
//! `fs.threads` readers each read a `dup` of it, so every reader has the one processing queue of
//! that descriptor, and the kernel's requests a process read and did not answer stay on the
//! descriptor that outlives it (no clone a supervisor does not hold, `FUSE_DEV_IOC_CLONE`, is
//! made). [`Serving::stop_reading`] ends the readers with every request they had read passed to
//! the core; where the kernel cannot send requests again each is answered first, and where it can
//! the requests still parked are left to the next process, which asks the kernel to send them again
//! before it reads ([`Serving::restart`] with `resend`, `core/handing.rs`). The descriptor stays open, in this process and wherever else it is held,
//! so the kernel keeps the connection; a request that arrives meanwhile waits in the kernel for the
//! next reader.

use std::io;
use std::num::NonZeroUsize;
use std::os::fd::OwnedFd;
use std::sync::Arc;

use tsfuse::abi::{InitConfig, InitFlags, Negotiated};
use tsfuse::mount::{Mount, MountOptions, Mounter};
use tsfuse::{DevFd, Fs, Handover, ReplyConfig, Session};

use super::backing::{self, BackingId, Guard, Saved};
use super::config::FsSettings;
use super::core::Core;
use super::init_record::Outcome;
use super::node_fs::NodeFs;

/// The name the mount shows in `/proc/mounts`, as its source and as its type's subtype
/// (`fuse.tierstore-fs`).
pub(super) const NAME: &str = "tierstore-fs";

/// Whether the mount of `settings`, made by the user `own_uid`, lets other users in
/// (`allow_other`): where the settings let them in and the jobs run as a user other than the one
/// who mounts (`fs.owner`). A node whose jobs run as its own user is the one user of its mount,
/// so it does not ask for what, through `fusermount3`, a user other than root is given only by
/// `user_allow_other` in `/etc/fuse.conf`.
pub(super) fn lets_others_in(settings: &FsSettings, own_uid: u32) -> bool {
    settings.allow_other && settings.owner.0 != own_uid
}

/// The options of the mount: read-write (the put directory is below its root), `nosuid`,
/// `nodev`, `default_permissions` (the kernel checks the modes, which the core reports), and
/// `allow_other` where other users are let in ([`lets_others_in`]: jobs run as other users).
pub(super) fn mount_options(allow_other: bool) -> MountOptions {
    MountOptions {
        read_only: false,
        nosuid: true,
        nodev: true,
        default_permissions: true,
        allow_other,
        fsname: NAME.to_owned(),
        subtype: Some(NAME.to_owned()),
    }
}

/// What the mount asks of the kernel at `INIT`: the put mount's terms of `tsfuse` (a `max_write`
/// of 1 MiB for the put directory's writes, `max_background` 1024). The node's mount answers every
/// OPEN and OPENDIR with a handle, so the `NO_OPEN` flags those terms ask for change nothing: the
/// kernel skips an open only after an OPEN answered `ENOSYS`.
pub(super) fn init_config() -> InitConfig {
    InitConfig::put()
}

/// Has `core` tell the kernel through a copy of `device` to drop what it keeps of a file this
/// process does not vouch for (`pages.rs`).
///
/// # Errors
/// What the system said when the descriptor cannot be copied or the thread started.
fn notify_through(core: &Core, device: &OwnedFd) -> io::Result<()> {
    let notifier = DevFd::from_fd(device.try_clone()?);
    core.pages().notify_through(Arc::new(notifier))
}

/// An error of `tsfuse` as the system error the process reports.
fn system(error: impl std::error::Error + Send + Sync + 'static) -> io::Error {
    io::Error::other(error)
}

/// The readers of one connection.
pub(super) struct Serving {
    /// The readers; none once they have stopped.
    readers: Option<tsfuse::Serving>,
    /// The frontend the readers serve, whose parked requests a stop waits for.
    fs: Arc<NodeFs>,
    /// This process's own copy of the descriptor, to store, to hand over and to serve again.
    device: OwnedFd,
    /// The terms the connection was set up with.
    negotiated: Negotiated,
    /// The mount, where this process made it and unmounts it.
    mount: Option<Mount>,
    /// Whether the kernel was asked to send requests again and refused: requests the process
    /// before read stay unanswered.
    resend_failed: bool,
}

/// The number of readers of `settings`.
fn readers(settings: &FsSettings) -> NonZeroUsize {
    NonZeroUsize::new(settings.threads).unwrap_or(NonZeroUsize::MIN)
}

/// The session of `device`, set up with `negotiated`, read by `readers` readers on `dup`s of it,
/// without a handshake and without asking the kernel to send anything again, and leaving every
/// INTERRUPT unanswered.
fn attach(device: &OwnedFd, negotiated: Negotiated, readers: NonZeroUsize) -> io::Result<Session> {
    let mut devices = Vec::with_capacity(readers.get());
    for _ in 0..readers.get() {
        devices.push(device.try_clone()?);
    }
    let handover = Handover::new(negotiated, devices).map_err(system)?;
    let session = Session::attach(handover).map_err(system)?;
    // Every request is answered by the frontend, as on the library before this one: an INTERRUPT
    // never replaces an answer (a commit of the put directory that goes on, a lookup the core
    // counted) with `EINTR`.
    session.ignore_interrupts();
    Ok(session)
}

/// Where an earlier release answered the connection's `INIT` with passthrough, has the core answer
/// the opens of the blobs of `saved` with the backing ids that release registered (`backing.rs`);
/// `None` leaves the core as it is.
fn adopt_backing(
    core: &Arc<Core>,
    settings: &FsSettings,
    outcome: &Outcome,
    saved: Option<&[Saved]>,
) {
    if let (Some(saved), true) = (saved, outcome.flags.contains(InitFlags::PASSTHROUGH)) {
        let wrap = |id| -> Guard { Arc::new(BackingId(id)) };
        core.adopt_backing(&settings.runtime_dir.join(backing::FILE), saved, &wrap);
    }
}

impl Serving {
    /// Mounts at `fs.mountpoint` and runs the handshake with the kernel; the readers start.
    ///
    /// # Errors
    /// What the system said when the mount, the handshake or the threads fail.
    pub(super) fn mount(core: &Arc<Core>, settings: &FsSettings) -> io::Result<Self> {
        let others = lets_others_in(settings, rustix::process::geteuid().as_raw());
        let (device, mount) = Mounter::default()
            .mount(&settings.mountpoint, &mount_options(others))
            .map_err(system)?;
        let served = Self::serve_mount(core, settings, device, &mount);
        if served.is_err() {
            // A mount no process serves is not left behind (its descriptor is closed, so it would
            // answer `ENOTCONN`); a lazy unmount detaches it even where it is in use.
            let _ = mount.unmount(true);
        }
        served
    }

    /// Runs the handshake on `device`, the descriptor of `mount`, and starts the readers.
    fn serve_mount(
        core: &Arc<Core>,
        settings: &FsSettings,
        device: DevFd,
        mount: &Mount,
    ) -> io::Result<Self> {
        let kept = device.try_clone_fd()?;
        let session = Session::init(device, &init_config()).map_err(system)?;
        let negotiated = *session.negotiated();
        // The handshake's descriptor is the session's; the readers read copies of it.
        drop(session);
        // What the kernel offered, what the reply granted, and what was asked and not offered.
        tracing::info!(terms = ?negotiated, "tierstore fs: the handshake's terms");
        let session = attach(&kept, negotiated, readers(settings))?;
        Self::start(
            session,
            (core, readers(settings)),
            (kept, negotiated),
            (Some(mount.clone()), false),
        )
    }

    /// Serves the connection of `device`, which the kernel set up with `outcome`. Where an earlier
    /// release answered the connection's `INIT` with passthrough, the core answers the opens of the
    /// blobs of `saved` with the backing ids that release registered (`backing.rs`); `None` leaves
    /// the core as it is (it already has them, if there are any). With
    /// `resend`, where the connection can, the kernel is asked to send again the requests the
    /// process before read and did not answer: before the first reader starts, since the kernel
    /// puts back every request that is being processed, those the new readers have taken too.
    ///
    /// # Errors
    /// What the system said when the descriptor cannot be copied or the threads started.
    pub(super) fn adopt(
        core: &Arc<Core>,
        settings: &FsSettings,
        device: OwnedFd,
        outcome: Outcome,
        (saved, resend): (Option<&[Saved]>, bool),
    ) -> io::Result<Self> {
        let negotiated = outcome.negotiated();
        let session = attach(&device, negotiated, readers(settings))?;
        adopt_backing(core, settings, &outcome, saved);
        let resend_failed = resend && !ask_again(&session, outcome.flags);
        Self::start(
            session,
            (core, readers(settings)),
            (device, negotiated),
            (None, resend_failed),
        )
    }

    /// [`Serving::adopt`] with no reader started and nothing asked of the kernel: the connection a
    /// successor took over, which it reads only once the instance it took it from has said `bye`
    /// ([`Serving::restart`] starts the readers).
    ///
    /// # Errors
    /// What the system said when the frontend cannot be made.
    pub(super) fn paused(
        core: &Arc<Core>,
        settings: &FsSettings,
        device: OwnedFd,
        outcome: Outcome,
        saved: &[Saved],
    ) -> io::Result<Self> {
        adopt_backing(core, settings, &outcome, Some(saved));
        notify_through(core, &device)?;
        Ok(Self {
            readers: None,
            fs: Arc::new(
                NodeFs::new(Arc::clone(core), readers(settings))?.reading_trees(
                    ReplyConfig::for_session(&outcome.negotiated(), readers(settings).get()),
                )?,
            ),
            device,
            negotiated: outcome.negotiated(),
            mount: None,
            resend_failed: false,
        })
    }

    /// Starts the readers of `session`, which serve `core`.
    fn start(
        session: Session,
        (core, fetchers): (&Arc<Core>, NonZeroUsize),
        (device, negotiated): (OwnedFd, Negotiated),
        (mount, resend_failed): (Option<Mount>, bool),
    ) -> io::Result<Self> {
        notify_through(core, &device)?;
        let fs = NodeFs::new(Arc::clone(core), fetchers)?
            .reading_trees(ReplyConfig::for_session(&negotiated, fetchers.get()))?;
        let fs = Arc::new(fs);
        let readers = session
            .serve(Arc::clone(&fs) as Arc<dyn Fs>)
            .map_err(system)?;
        Ok(Self {
            readers: Some(readers),
            fs,
            device,
            negotiated,
            mount,
            resend_failed,
        })
    }

    /// Whether readers of the device are running.
    #[cfg(test)]
    pub(super) fn reading(&self) -> bool {
        self.readers.is_some()
    }

    /// The outcome of the handshake this connection was set up with, as the record keeps it.
    pub(super) fn outcome(&self) -> Outcome {
        Outcome::of(&self.negotiated)
    }

    /// A copy of the descriptor of the connection.
    ///
    /// # Errors
    /// What the system said.
    pub(super) fn device(&self) -> io::Result<OwnedFd> {
        self.device.try_clone()
    }

    /// Whether the kernel was asked to send requests again and did not: what the process before
    /// read and did not answer stays so.
    pub(super) fn resend_failed(&self) -> bool {
        self.resend_failed
    }

    /// The frontend the readers answer from: a hand-over's quiesce settles its parked requests
    /// with it (`NodeFs::settle`) while they still read, without holding the serving.
    pub(super) fn frontend(&self) -> Arc<NodeFs> {
        Arc::clone(&self.fs)
    }

    /// Whether the kernel can send the requests of this connection again (`FUSE_HAS_RESEND`, Linux
    /// 6.9 and later): the next process to read it asks for those this one leaves unanswered.
    pub(super) fn resends(&self) -> bool {
        self.negotiated.granted.contains(InitFlags::HAS_RESEND)
    }

    /// Stops the readers and returns when each has answered the request it held and stopped. The
    /// connection stays open. Calling it again, with no restart between, does nothing. The stop is
    /// a hand-over of `tsfuse`: a request the file system had not answered when its reader stopped
    /// (a commit of the put directory still running, a request parked) is answered when it ends,
    /// and is never answered `EIO` for being left behind. Where the kernel cannot send requests
    /// again ([`Serving::resends`]), it also waits until every request the readers parked is
    /// answered (by `fs.fetch_timeout` after it was parked, for an open or a READ of a served
    /// tree); where it can, it waits for none of them: the next process asks for those still
    /// unanswered.
    pub(super) fn stop_reading(&mut self) {
        let Some(readers) = self.readers.take() else {
            return;
        };
        // A reader that failed has stopped too; the error is said.
        let ended = readers.hand_over();
        let _ = ended.inspect_err(|why| tracing::warn!("tierstore fs: a reader failed: {why}"));
        // The requests the readers parked (`fetches.rs`), each by its time, and, only where the
        // kernel cannot send requests again, the READs of the trees served from the read path,
        // each by `fs.fetch_timeout` from the drain's start at the latest (`TreeReads::drain`).
        self.fs.drain(!self.resends());
    }

    /// Ends the READs still parked after [`Serving::stop_reading`], unanswered, for the successor
    /// the kernel sends them to again (`NodeFs::leave_parked`): how many. Where the kernel cannot
    /// send them again the stop waited for each, and none is left.
    pub(super) fn leave_parked(&self) -> u64 {
        self.fs.leave_parked()
    }

    /// Serves the connection again after [`Serving::stop_reading`], from the same descriptor and
    /// outcome. With `resend`, where the connection can, the kernel is first asked to send again
    /// the requests the readers before read and did not answer: the successor of a hand-over, once
    /// its predecessor said `bye`, for those the predecessor left parked or held when it died; and
    /// the predecessor itself, serving on after a hand-over that did not complete, for those whose
    /// error it left to the successor (`core/handing.rs`). Without it nothing is asked: the
    /// requests still parked are answered where they are.
    ///
    /// # Errors
    /// What the system said.
    pub(super) fn restart(
        &mut self,
        core: &Arc<Core>,
        settings: &FsSettings,
        resend: bool,
    ) -> io::Result<()> {
        self.stop_reading();
        let device = self.device.try_clone()?;
        let session = attach(&device, self.negotiated, readers(settings))?;
        // Before any reader starts: the kernel puts back every request being processed, those
        // the new readers would have taken too.
        let resend_failed = resend && !ask_again(&session, self.negotiated.granted);
        // The new readers have no handle on the mount, if there was one: a later `unmount` leaves
        // the mount, as the successor that was to take it over would have.
        *self = Self::start(
            session,
            (core, readers(settings)),
            (device, self.negotiated),
            (None, resend_failed),
        )?;
        Ok(())
    }

    /// Ends the readers, and unmounts what this process mounted. The readers of a mount are not
    /// stopped first: they answer what the kernel sends until the unmount ends the connection's
    /// reads, and are then joined.
    ///
    /// # Errors
    /// What the system said when the mount could not be unmounted.
    pub(super) fn unmount(mut self) -> io::Result<()> {
        let Some(mount) = self.mount.take() else {
            self.stop_reading();
            return Ok(());
        };
        let Some(readers) = self.readers.take() else {
            return Ok(());
        };
        mount.unmount(false).map_err(system)?;
        readers.join().map_err(system)?;
        Ok(())
    }
}

/// Asks the kernel to send again the requests the readers before read and did not answer, where
/// the connection set up with `flags` can (`FUSE_HAS_RESEND`, Linux 6.9 and later): whether nothing
/// is left unasked, which is false only when the kernel refused the notification (said on stderr).
fn ask_again(session: &Session, flags: InitFlags) -> bool {
    if !flags.contains(InitFlags::HAS_RESEND) {
        return true;
    }
    match session.resend() {
        Ok(()) => {
            tracing::info!(
                "tierstore fs: asked the kernel to send again the requests the earlier process read and did not answer"
            );
            true
        }
        Err(why) => {
            tracing::warn!("tierstore fs: the kernel was not asked to send requests again: {why}");
            false
        }
    }
}

#[cfg(test)]
#[path = "serving_tests.rs"]
mod tests;
