//! The NFSv3 file system over the core: [`TreeNfs`] answers the procedures `nfsserve` decodes from
//! the inode numbers of the core (`docs/design/virtual-build-fs.md` sections 6.3 and 8).
//!
//! Everything is read-only: each procedure that would change a tree is answered `NFS3ERR_ROFS`.
//! Every entry reports one fixed, old time, so that the client's caches never revalidate.
//!
//! A file's bytes are read one of two ways:
//!
//! - **A file of a tree served from the read path** (`local_cache::served`; a tree placed from its
//!   L2 sidecar on a node with a read path, `[cache]`'s or its local cache's;
//!   `docs/design/fetch-cache-serve.md` 5.6): read through the tree's session in this process, from
//!   the entry of its pack in the in-process entry store, by the reader protocol of 5.1 with its
//!   post-read recheck. A read whose cells are not present awaits the engine for them, as a parked
//!   FUSE read does, and reads again when they land; a cell evicted between the wait and the read
//!   is waited for again. A `bad` cell, a wait answered `eio`, and a lost fill answer `NFS3ERR_IO`;
//!   a lost fill also marks the whole tree lost, so that every later read of it answers
//!   `NFS3ERR_IO` and the sources that hold it are failed (`tree-lost`). LOOKUP, GETATTR, ACCESS,
//!   READLINK and READDIR of such a tree answer from the placed tree, the version 2 projection of
//!   the same L2 list, lost or not. The READ of a file of such a tree whose session is not open
//!   yet (a tree placed before a hand-over) opens it first, on a blocking thread, and is answered
//!   `NFS3ERR_IO` if it cannot be opened.
//! - **Any other file**: from the cache file of its blob, which the core fills on the first read;
//!   the open cache files are kept in a sharded cache.
//!
//! Either way a read that waits longer than `fs.nfs.jukebox_after` is answered `NFS3ERR_JUKEBOX`,
//! which has the client ask again, while the fill goes on.
//!
//! No call into the core that may wait runs on a worker of the runtime, which would hold up every
//! other request on that worker: a call about an inode whose answer may read a tree
//! (`Core::may_read`: an inode of a tree of folder records, whose stats, lookups and listings may
//! fill folder records, or of a tree that is not in memory, which the core reads first), a lookup
//! in the namespace, and the parent of a directory above the fs locations run on a blocking thread
//! of the wait lane (`blocking.rs`), as a fill does; the read of a file's bytes from its cache file
//! runs on one of the work lane. A call about any other inode answers from memory, here.
//!
//! Every call of `nfsserve` into the file system is timed from its start to its end, under its
//! kind (`core/requests.rs`): `lookup`, `getattr`, `access`, `read`, `readdir` (READDIR and
//! READDIRPLUS both list through it), `readlink`, and `other` for FSINFO and the changes refused.
//! The attributes the protocol layer reads for a procedure of another kind are calls of their own
//! (`getattr`). What `nfsserve` answers with no call (NULL, an unknown procedure, a change it
//! refuses itself on a read-only file system) is not timed.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nfsserve::auth_unix;
use nfsserve::nfs::{
    ACCESS3_EXECUTE, ACCESS3_LOOKUP, ACCESS3_READ, FSF_HOMOGENEOUS, FSF_SYMLINK, fattr3, fileid3,
    filename3, fsinfo3, ftype3, nfs_fh3, nfspath3, nfsstat3, nfstime3, post_op_attr, sattr3,
    specdata3,
};
use nfsserve::vfs::{DirEntry, NFSFileSystem, ReadDirResult, VFSCapabilities};
#[cfg(any(target_os = "macos", test))]
use tierstore_fetch_api::list::NodeIndex;
use tokio::sync::watch;

use super::config::NfsSettings;
use super::fdcache::FdCache;
use super::handle;
use crate::server::local_cache::opens::requests::RequestKind;
#[cfg(any(target_os = "macos", test))]
use crate::server::local_cache::served::{ObjectFile, Session};
#[cfg(any(target_os = "macos", test))]
use crate::server::treefs::core::Found;
use crate::server::treefs::core::{Attr, Core, Errno, FIXED_MTIME, FileBytes, Kind, Looked};
use crate::server::treefs::{ino, locked};

/// A future that is ready when a read has waited long enough for a fill; one is made for each read
/// that has to fill. The process makes it a timer, a test makes it ready or never.
pub(super) type Patience = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// The state of a fill: not done, or the open file or why there is none.
type Fill = Option<Result<Arc<FileBytes>, nfsstat3>>;

/// The cookie verifier of every listing: the same for every start, so that a client's cookies
/// outlive a restart.
const SERVER_ID: [u8; 8] = *b"tierstfs";

/// The block a file's `used` bytes are counted in.
const BLOCK: u64 = 512;

/// The most bytes one READ is answered with, the `rtmax` of FSINFO: the kernel client never asks
/// for more, and a client that does gets a short read (legal in NFS3: the reply's count says how
/// many bytes came and `eof` whether more remain), so that a request's buffer is at most 1 MiB
/// however large its `count` and the file are.
const RTMAX: u32 = 1024 * 1024;

/// The most entries one READDIR or READDIRPLUS answers with: 4096 entries of about 180 bytes
/// (attributes, handle and name) are about 0.7 MiB. A client that asks for more is answered a page
/// that is not the end, and asks again from the last file id of it, as it does for any page.
const READDIR_PAGE: usize = 4096;

/// How many bytes a READ of `count` at `offset` of a file of `size` bytes is answered with.
fn read_len(size: u64, offset: u64, count: u32) -> u64 {
    size.saturating_sub(offset)
        .min(u64::from(count))
        .min(u64::from(RTMAX))
}

/// How many entries a listing that asked for `max_entries` is answered with at most: at least
/// one, so that a listing always goes on, and at most [`READDIR_PAGE`].
fn page_len(max_entries: usize) -> usize {
    max_entries.clamp(1, READDIR_PAGE)
}

/// The NFS status for a failure of the core.
fn status(errno: Errno) -> nfsstat3 {
    match errno {
        Errno::NoEnt => nfsstat3::NFS3ERR_NOENT,
        Errno::Acces => nfsstat3::NFS3ERR_ACCES,
        Errno::NotDir => nfsstat3::NFS3ERR_NOTDIR,
        Errno::IsDir => nfsstat3::NFS3ERR_ISDIR,
        Errno::Inval => nfsstat3::NFS3ERR_INVAL,
        Errno::Io => nfsstat3::NFS3ERR_IO,
        Errno::Stale => nfsstat3::NFS3ERR_STALE,
        #[cfg(any(target_os = "linux", test))]
        Errno::RoFs => nfsstat3::NFS3ERR_ROFS,
    }
}

/// The NFS status for a failure of the core on an inode that a client had a handle of: an inode
/// the core does not have is a stale handle (a handle of a mount of an earlier boot, or of a tree
/// the table does not know), not a missing name.
fn handled(errno: Errno) -> nfsstat3 {
    match errno {
        Errno::NoEnt => nfsstat3::NFS3ERR_STALE,
        other => status(other),
    }
}

/// The time every entry reports.
fn fixed_time() -> nfstime3 {
    nfstime3 {
        seconds: u32::try_from(FIXED_MTIME).unwrap_or(u32::MAX),
        nseconds: 0,
    }
}

/// The attributes of an inode as NFS reports them.
fn fattr(attr: &Attr) -> fattr3 {
    let (ftype, used) = match attr.kind {
        Kind::Dir => (ftype3::NF3DIR, 0),
        Kind::File => (ftype3::NF3REG, attr.size.div_ceil(BLOCK) * BLOCK),
        Kind::Symlink => (ftype3::NF3LNK, 0),
    };
    let time = fixed_time();
    fattr3 {
        ftype,
        mode: u32::from(shown(attr)),
        nlink: attr.nlink,
        uid: attr.uid,
        gid: attr.gid,
        size: attr.size,
        used,
        rdev: specdata3::default(),
        fsid: 1,
        fileid: attr.ino,
        atime: time,
        mtime: time,
        ctime: time,
    }
}

/// The mode of a tree entry as NFS presents it: the permission bits with the owner's read and
/// execute also set for the group and for everyone else, and no setuid, setgid or sticky bit; the
/// write bits are never added. The mount is read-only and refuses every write; a tree is readable
/// by anyone who knows its digest; the server knows no job user (a job's user changes from job to
/// job), so an allow list or a per-user owner would put users into the server; and a setuid file
/// owned by the service account must not run as it.
fn presented(perm: u16) -> u16 {
    let owner_rx = (perm >> 6) & 0o5;
    (perm & 0o777) | (owner_rx << 3) | owner_rx
}

/// The mode `attr` is served with: the namespace's directories (the mount's root, `trees/` and the
/// directories above the fs locations of the placements) as they are, so that they do not look
/// listable, and every entry of a tree as [`presented`].
fn shown(attr: &Attr) -> u16 {
    if namespace(attr.ino) {
        attr.perm
    } else {
        presented(attr.perm)
    }
}

/// The permission bits of `attr`, as [`shown`], for a caller who says it is `auth`: the owner's, the
/// group's, or everyone else's, as a file system picks them.
fn class_bits(attr: &Attr, auth: &auth_unix) -> u16 {
    let perm = shown(attr);
    let in_group = auth.gid() == attr.gid || auth.gids().contains(&attr.gid);
    if auth.uid() == attr.uid {
        (perm >> 6) & 0o7
    } else if in_group {
        (perm >> 3) & 0o7
    } else {
        perm & 0o7
    }
}

/// The bits of `requested` the user of `auth` is granted on the inode `id`, whose attributes are
/// `attr`: the answer to ACCESS.
fn granted(attr: &Attr, id: fileid3, auth: &auth_unix, requested: u32) -> u32 {
    let bits = class_bits(attr, auth);
    let mut granted = 0;
    // Nobody lists the namespace, whatever its mode says (the core's rule).
    if bits & 0o4 != 0 && !namespace(id) {
        granted |= ACCESS3_READ;
    }
    if bits & 0o1 != 0 {
        granted |= match attr.kind {
            Kind::Dir => ACCESS3_LOOKUP,
            _ => ACCESS3_EXECUTE,
        };
    }
    // Modify, extend and delete are never granted: the tree is read-only.
    granted & requested
}

/// The NFS file system of the core.
pub(super) struct TreeNfs {
    core: Arc<Core>,
    fds: Arc<FdCache>,
    patience: Patience,
    /// The epoch of the mount, which its handles carry.
    epoch: u32,
    /// The fills that are on, by inode.
    filling: Arc<Mutex<HashMap<fileid3, watch::Receiver<Fill>>>>,
}

impl TreeNfs {
    /// The file system of `core`, the mount of `epoch`.
    pub(super) fn new(
        core: Arc<Core>,
        settings: &NfsSettings,
        patience: Patience,
        epoch: u32,
    ) -> Self {
        Self {
            core,
            fds: Arc::new(FdCache::new(
                settings.fd_cache_shards,
                settings.fd_cache_per_shard,
            )),
            patience,
            epoch,
            filling: Arc::default(),
        }
    }

    /// A change of a tree, refused (`NFS3ERR_ROFS`) and timed as `other`.
    fn refused<T>(&self) -> Result<T, nfsstat3> {
        let arrival = self.core.request_begins();
        self.core.request_ends(arrival, RequestKind::Other);
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    /// What `call` of the core answers: on a blocking thread of the wait lane (`blocking.rs`) if
    /// it `may_wait`, as a fill does, so that it holds up no other request; here if not.
    async fn called<T: Send + 'static>(
        &self,
        may_wait: bool,
        call: impl FnOnce(&Core) -> Result<T, Errno> + Send + 'static,
    ) -> Result<T, Errno> {
        if !may_wait {
            return call(&self.core);
        }
        let core = Arc::clone(&self.core);
        crate::blocking::wait(move || call(&core))
            .await
            .unwrap_or(Err(Errno::Io))
    }

    /// What `call` of the core answers for `id`: on a blocking thread of the wait lane if the
    /// answer may read a tree (`Core::may_read`: `id` is of a tree read lazily, whose stats and
    /// listings may fill folder records, `core/lazy.rs`, or of a tree that is not in memory), and
    /// here for any other inode.
    async fn about<T: Send + 'static>(
        &self,
        id: fileid3,
        call: impl FnOnce(&Core) -> Result<T, Errno> + Send + 'static,
    ) -> Result<T, Errno> {
        self.called(self.core.may_read(id), call).await
    }

    /// The attributes of `id`, as [`TreeNfs::about`] has the core answer them.
    async fn attr_of(&self, id: fileid3) -> Result<Attr, Errno> {
        self.about(id, move |core| core.getattr(id))
            .await
            .map(|entry| entry.attr)
    }

    /// The core's answer to a lookup of `name` in `dirid`. A lookup in the namespace may read a
    /// tree that no run has attached through the cache (`core/implicit.rs`), or ask it where
    /// a path is among the placements (`core/placed.rs`), and one in a tree may read the tree
    /// ([`TreeNfs::about`]), so either runs on a blocking thread of the wait lane.
    async fn looked(&self, dirid: fileid3, name: &str) -> Result<Looked, Errno> {
        let may_wait = namespace(dirid) || self.core.may_read(dirid);
        let name = name.to_owned();
        self.called(may_wait, move |core| core.lookup(dirid, &name))
            .await
    }

    /// The parent of `dirid`: a directory above the fs locations may ask the cache where the
    /// placements are (`core/placed.rs`), and any other inode may read its tree
    /// ([`TreeNfs::about`]), so either runs on a blocking thread of the wait lane.
    async fn parent_of(&self, dirid: fileid3) -> Result<fileid3, Errno> {
        let may_wait = ino::is_placed_dir(dirid) || self.core.may_read(dirid);
        self.called(may_wait, move |core| core.parent(dirid)).await
    }

    /// The answer to LOOKUP of `filename` in `dirid`.
    async fn looked_up(&self, dirid: fileid3, filename: &filename3) -> Result<fileid3, nfsstat3> {
        let Ok(name) = std::str::from_utf8(filename.as_ref()) else {
            return Err(nfsstat3::NFS3ERR_NOENT);
        };
        match name {
            "." => self
                .attr_of(dirid)
                .await
                .map(|attr| attr.ino)
                .map_err(handled),
            ".." => self.parent_of(dirid).await.map_err(handled),
            _ => match self.looked(dirid, name).await {
                Ok(Looked::Found(entry)) => Ok(entry.attr.ino),
                Ok(Looked::Absent(_)) => Err(nfsstat3::NFS3ERR_NOENT),
                // A name the namespace lacks is a missing name; a directory the core lacks is a
                // stale handle.
                Err(Errno::NoEnt) if namespace(dirid) => Err(nfsstat3::NFS3ERR_NOENT),
                Err(errno) => Err(handled(errno)),
            },
        }
    }

    /// The answer to READ of `count` bytes of `id` from `offset`.
    async fn read_bytes(
        &self,
        id: fileid3,
        offset: u64,
        count: u32,
    ) -> Result<(Vec<u8>, bool), nfsstat3> {
        let attr = self.attr_of(id).await.map_err(handled)?;
        match attr.kind {
            Kind::Dir => return Err(nfsstat3::NFS3ERR_ISDIR),
            Kind::Symlink => return Err(nfsstat3::NFS3ERR_INVAL),
            Kind::File => {}
        }
        let wanted = read_len(attr.size, offset, count);
        if wanted == 0 {
            return Ok((Vec::new(), offset >= attr.size));
        }
        #[cfg(any(target_os = "macos", test))]
        if let Some(file) = self.lazy(id).await? {
            return self.read_object(id, &file, offset, wanted).await;
        }
        #[cfg(any(target_os = "macos", test))]
        if let Some((session, node)) = self.served(id).await? {
            return self
                .read_served(id, (&session, node), offset, wanted, attr.size)
                .await;
        }
        let file = self.file(id).await?;
        let core = Arc::clone(&self.core);
        // `wanted` is at most `RTMAX`.
        let wanted = wanted as usize;
        // A read of the cache file, which waits for nothing else of the process: the work lane.
        let data = crate::blocking::work(move || {
            file.read(offset, wanted)
                .map_err(|error| status(core.unreadable(id, offset, &error.to_string())))
        })
        .await
        .unwrap_or(Err(nfsstat3::NFS3ERR_IO))?;
        let end = offset + data.len() as u64 >= attr.size;
        Ok((data, end))
    }

    /// The answer to ACCESS of `requested` on `id` by the user of `auth`.
    async fn access_of(
        &self,
        id: fileid3,
        auth: Option<&auth_unix>,
        requested: u32,
    ) -> Result<u32, nfsstat3> {
        let auth = auth.ok_or(nfsstat3::NFS3ERR_ACCES)?;
        let attr = self.attr_of(id).await.map_err(handled)?;
        Ok(granted(&attr, id, auth, requested))
    }

    /// The session and the index of the file `id` if its tree is served from the read path: a
    /// session not open yet is opened on a blocking thread of the wait lane (`blocking.rs`,
    /// `Core::served_file`), as a fill is.
    ///
    /// # Errors
    /// `NFS3ERR_IO` when the session could not be opened.
    #[cfg(any(target_os = "macos", test))]
    async fn served(&self, id: fileid3) -> Result<Option<(Arc<Session>, NodeIndex)>, nfsstat3> {
        match self.core.served_file_now(id) {
            Found::Open(served) => Ok(Some(served)),
            Found::Unopened => {
                let core = Arc::clone(&self.core);
                crate::blocking::wait(move || core.served_file(id))
                    .await
                    .unwrap_or(Err(Errno::Io))
                    .map_err(status)
            }
            Found::Not => Ok(None),
        }
    }

    /// The file `id` if it is of a tree of folder records (`core/lazy.rs`): checked in the read
    /// path, on a blocking thread of the wait lane if its tree's session does not keep it yet,
    /// as an open of it is; `NFS3ERR_JUKEBOX` if that is not done by the patience (the check goes
    /// on, and the client's next READ finds the file kept).
    ///
    /// # Errors
    /// `NFS3ERR_IO` when its bytes could not be had, `NFS3ERR_STALE` for an entry this process
    /// was not told of.
    #[cfg(any(target_os = "macos", test))]
    async fn lazy(&self, id: fileid3) -> Result<Option<Arc<ObjectFile>>, nfsstat3> {
        match self.core.lazy_file_now(id) {
            Found::Open(file) => Ok(Some(file)),
            Found::Unopened => {
                let core = Arc::clone(&self.core);
                let checked = crate::blocking::wait(move || {
                    let mut timing = core.open_begins();
                    let file = core.lazy_file(id, &mut timing);
                    core.open_ends(timing, file.is_ok());
                    file
                });
                tokio::select! {
                    biased;
                    file = checked => file.unwrap_or(Err(Errno::Io)).map_err(status),
                    () = (self.patience)() => Err(nfsstat3::NFS3ERR_JUKEBOX),
                }
            }
            Found::Not => Ok(None),
        }
    }

    /// The answer to READ of `wanted` bytes at `offset` of `file`, the file `id` of a tree of
    /// folder records: the bytes, read from the read path; `NFS3ERR_JUKEBOX` if a cell the evictor
    /// took since is not there again by the patience; `NFS3ERR_IO` for a read that failed.
    #[cfg(any(target_os = "macos", test))]
    async fn read_object(
        &self,
        id: fileid3,
        file: &ObjectFile,
        offset: u64,
        wanted: u64,
    ) -> Result<(Vec<u8>, bool), nfsstat3> {
        let read = tokio::select! {
            // A read of cells that are present is answered whatever the patience.
            biased;
            read = file.read(offset, wanted) => read,
            () = (self.patience)() => return Err(nfsstat3::NFS3ERR_JUKEBOX),
        };
        let data =
            read.map_err(|error| status(self.core.unreadable(id, offset, &error.to_string())))?;
        let end = offset + data.len() as u64 >= file.size();
        Ok((data, end))
    }

    /// The answer to READ of `wanted` bytes at `offset` of the file `id` of `size` bytes, the file
    /// `node` of a tree served from the read path through `session`: the bytes once its cells are
    /// present, `NFS3ERR_JUKEBOX` if they are not by the patience (the engine's fill goes on, and
    /// the client's next READ waits for it again), and `NFS3ERR_IO` for a read that failed or a
    /// tree that is lost.
    #[cfg(any(target_os = "macos", test))]
    async fn read_served(
        &self,
        id: fileid3,
        (session, node): (&Session, NodeIndex),
        offset: u64,
        wanted: u64,
        size: u64,
    ) -> Result<(Vec<u8>, bool), nfsstat3> {
        let read = tokio::select! {
            // A read of cells that are present is answered whatever the patience.
            biased;
            read = session.read(node, offset, wanted) => read,
            () = (self.patience)() => return Err(nfsstat3::NFS3ERR_JUKEBOX),
        };
        let data =
            read.map_err(|error| status(self.core.unreadable(id, offset, &error.to_string())))?;
        let end = offset + data.len() as u64 >= size;
        Ok((data, end))
    }

    /// The open cache file of the file `id`: the cached descriptor, else the core's, which fills
    /// the blob first. The fill goes on in a thread of its own, so that a read that waits longer
    /// than the patience is answered `NFS3ERR_JUKEBOX` and finds the descriptor cached when the
    /// client asks again.
    async fn file(&self, id: fileid3) -> Result<Arc<FileBytes>, nfsstat3> {
        if let Some(file) = self.fds.get(id) {
            return Ok(file);
        }
        let mut done = self.fill_of(id);
        tokio::select! {
            // A fill whose task died leaves no answer: that is an I/O error.
            result = done.wait_for(Option::is_some) => result
                .ok()
                .and_then(|answer| answer.clone())
                .unwrap_or(Err(nfsstat3::NFS3ERR_IO)),
            () = (self.patience)() => Err(nfsstat3::NFS3ERR_JUKEBOX),
        }
    }

    /// The receiver of the fill of `id`: one blocking task fills a blob however many reads ask for
    /// it, so a client that is told JUKEBOX and asks again, or eight threads that read one cold
    /// header, wait for the fill that is on and do not start another. That fill is the open of the
    /// file, timed from the read that started it to the descriptor or its failure, and waiting
    /// meanwhile (`core/opens.rs`).
    fn fill_of(&self, id: fileid3) -> watch::Receiver<Fill> {
        let mut filling = locked(&self.filling);
        if let Some(done) = filling.get(&id) {
            return done.clone();
        }
        let (sender, receiver) = watch::channel(None);
        filling.insert(id, receiver.clone());
        let (core, fds, table) = (
            Arc::clone(&self.core),
            Arc::clone(&self.fds),
            Arc::clone(&self.filling),
        );
        let timing = core.open_begins();
        // The blocking task starts now, not when the watcher is first polled; it waits for the
        // cache's fill, so it takes a slot of the wait lane.
        let blocking = crate::blocking::spawn_wait(move || {
            let mut timing = timing;
            let got = core.blob_file(id, &mut timing);
            let got = got.and_then(|file| file.ok_or(Errno::Io));
            core.open_ends(timing, got.is_ok());
            let file = Arc::new(got?.0);
            fds.insert(id, Arc::clone(&file));
            Ok::<_, Errno>(file)
        });
        tokio::spawn(async move {
            let result = blocking.await.unwrap_or(Err(Errno::Io)).map_err(status);
            // Out of the table first, so that a read that finds no descriptor after a failure
            // starts a fill of its own.
            let _ = locked(&table).remove(&id);
            sender.send_replace(Some(result));
        });
        receiver
    }
}

#[async_trait]
impl NFSFileSystem for TreeNfs {
    fn capabilities(&self) -> VFSCapabilities {
        VFSCapabilities::ReadOnly
    }

    fn root_dir(&self) -> fileid3 {
        ino::ROOT
    }

    /// A call that names a user (`AUTH_SYS`) is served, whichever user it names: the service
    /// listens on loopback only and serves a read-only tree, so any local user may read it, as any
    /// client that holds a key may read through the S3 front. A call that names no user is
    /// `NFS3ERR_ACCES`: `ACCESS` and the client's own checks of the mode bits need a user.
    fn authorize(&self, auth: Option<&auth_unix>) -> Result<(), nfsstat3> {
        auth.map(|_| ()).ok_or(nfsstat3::NFS3ERR_ACCES)
    }

    async fn access(
        &self,
        id: fileid3,
        auth: Option<&auth_unix>,
        requested: u32,
    ) -> Result<u32, nfsstat3> {
        let arrival = self.core.request_begins();
        let granted = self.access_of(id, auth, requested).await;
        self.core.request_ends(arrival, RequestKind::Access);
        granted
    }

    async fn lookup(&self, dirid: fileid3, filename: &filename3) -> Result<fileid3, nfsstat3> {
        let arrival = self.core.request_begins();
        let looked = self.looked_up(dirid, filename).await;
        self.core.request_ends(arrival, RequestKind::Lookup);
        looked
    }

    async fn getattr(&self, id: fileid3) -> Result<fattr3, nfsstat3> {
        let arrival = self.core.request_begins();
        let got = self
            .attr_of(id)
            .await
            .map(|attr| fattr(&attr))
            .map_err(handled);
        self.core.request_ends(arrival, RequestKind::Getattr);
        got
    }

    async fn setattr(&self, _id: fileid3, _setattr: sattr3) -> Result<fattr3, nfsstat3> {
        self.refused()
    }

    async fn read(
        &self,
        id: fileid3,
        offset: u64,
        count: u32,
    ) -> Result<(Vec<u8>, bool), nfsstat3> {
        let arrival = self.core.request_begins();
        let read = self.read_bytes(id, offset, count).await;
        self.core.request_ends(arrival, RequestKind::Read);
        read
    }
    async fn write(&self, _id: fileid3, _offset: u64, _data: &[u8]) -> Result<fattr3, nfsstat3> {
        self.refused()
    }

    async fn create(
        &self,
        _dirid: fileid3,
        _filename: &filename3,
        _attr: sattr3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        self.refused()
    }

    async fn create_exclusive(
        &self,
        _dirid: fileid3,
        _filename: &filename3,
    ) -> Result<fileid3, nfsstat3> {
        self.refused()
    }

    async fn mkdir(
        &self,
        _dirid: fileid3,
        _dirname: &filename3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        self.refused()
    }

    async fn remove(&self, _dirid: fileid3, _filename: &filename3) -> Result<(), nfsstat3> {
        self.refused()
    }

    async fn rename(
        &self,
        _from_dirid: fileid3,
        _from_filename: &filename3,
        _to_dirid: fileid3,
        _to_filename: &filename3,
    ) -> Result<(), nfsstat3> {
        self.refused()
    }

    async fn readdir(
        &self,
        dirid: fileid3,
        start_after: fileid3,
        max_entries: usize,
    ) -> Result<ReadDirResult, nfsstat3> {
        let arrival = self.core.request_begins();
        let listed = self
            .about(dirid, move |core| {
                listing(core, dirid, start_after, max_entries)
            })
            .await
            .map_err(handled);
        self.core.request_ends(arrival, RequestKind::Readdir);
        listed
    }

    async fn symlink(
        &self,
        _dirid: fileid3,
        _linkname: &filename3,
        _symlink: &nfspath3,
        _attr: &sattr3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        self.refused()
    }

    async fn readlink(&self, id: fileid3) -> Result<nfspath3, nfsstat3> {
        let arrival = self.core.request_begins();
        let link = self
            .about(id, move |core| core.readlink(id))
            .await
            .map(|target| target.as_bytes().into())
            .map_err(handled);
        self.core.request_ends(arrival, RequestKind::Readlink);
        link
    }

    async fn fsinfo(&self, root_fileid: fileid3) -> Result<fsinfo3, nfsstat3> {
        let arrival = self.core.request_begins();
        let root = self
            .attr_of(root_fileid)
            .await
            .map_or(post_op_attr::Void, |attr| {
                post_op_attr::attributes(fattr(&attr))
            });
        let info = fsinfo3 {
            obj_attributes: root,
            rtmax: RTMAX,
            rtpref: RTMAX,
            rtmult: 4096,
            wtmax: 0,
            wtpref: 0,
            wtmult: 0,
            dtpref: 1024 * 1024,
            maxfilesize: u64::MAX >> 1,
            time_delta: nfstime3 {
                seconds: 1,
                nseconds: 0,
            },
            properties: FSF_SYMLINK | FSF_HOMOGENEOUS,
        };
        self.core.request_ends(arrival, RequestKind::Other);
        Ok(info)
    }

    fn id_to_fh(&self, id: fileid3) -> nfs_fh3 {
        handle::of(id, self.epoch)
    }

    fn fh_to_id(&self, fh: &nfs_fh3) -> Result<fileid3, nfsstat3> {
        handle::ino_of(fh, self.epoch)
    }

    fn serverid(&self) -> nfsserve::nfs::cookieverf3 {
        SERVER_ID
    }
}

/// The entries of the directory `dirid` after the one numbered `start_after`, a page of at most
/// `max_entries` of them, and whether it is the last.
fn listing(
    core: &Core,
    dirid: fileid3,
    start_after: fileid3,
    max_entries: usize,
) -> Result<ReadDirResult, Errno> {
    let mut entries = Vec::new();
    let mut end = true;
    core.readdir_after(dirid, start_after, &mut |item| {
        if entries.len() >= page_len(max_entries) {
            end = false;
            return false;
        }
        entries.push(DirEntry {
            fileid: item.entry.attr.ino,
            name: item.name.into_bytes().into(),
            attr: fattr(&item.entry.attr),
        });
        true
    })?;
    Ok(ReadDirResult { entries, end })
}

/// Whether `id` is a directory of the namespace: the mount's root, `trees/`, or a directory above
/// the fs locations of the placements.
fn namespace(id: fileid3) -> bool {
    ino::split(id).0 == 0 || ino::is_placed_dir(id)
}

#[cfg(test)]
#[path = "blocking_tests.rs"]
mod blocking_tests;

#[cfg(test)]
#[path = "engine_read_tests.rs"]
mod engine_read_tests;

#[cfg(test)]
#[path = "lazy_tests.rs"]
mod lazy_tests;

#[cfg(test)]
#[path = "fs_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "opens_tests.rs"]
mod opens_tests;

#[cfg(test)]
#[path = "requests_tests.rs"]
mod requests_tests;
