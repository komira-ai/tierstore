//! The writes of the directory backend that make or replace the file of one name, each run as few
//! tasks of the blocking pool as its locks allow: a create-only put of a held body is one task
//! (write the temporary file, sync it, take the lock between processes where the key needs it,
//! link, sync the directory), a replacement is two (write and sync the temporary file and take
//! that lock; then, under the backend's own lock, check the tag, if it has one, rename and sync
//! the directory),
//! and a streamed body is one task per chunk and one to seal and sync the file. The order of the
//! calls on the disk is the one the doc of [`DirBackend`] gives: a file is synced before its name
//! is made, and the directory is synced after.
//!
//! Each temporary file is held by a [`Scratch`] that a task takes and gives back, so that when the
//! caller is dropped half way the file goes with the task's answer, whatever the task had done.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt;
use sha2::{Digest, Sha256};

use bytes::Bytes;
use tokio::fs;

use super::entries::{self, EntryLock};
use super::sync::SyncDir;
use super::{
    DirBackend, PLAIN_MODE, Scratch, TAG_LEN, classify, failed, finish, header, io_error, sha256,
};
use crate::{Error, PartBody};

/// Runs `work` on a thread of the blocking pool and gives its answer. In the binary the call
/// takes a slot of the work lane of the process's blocking calls first (`crate::blocking`); a
/// library user's runtime is its own, and the call goes to its pool as it is.
pub(super) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Error> {
    #[cfg(feature = "server")]
    let task = crate::blocking::work(work).await;
    #[cfg(not(feature = "server"))]
    let task = tokio::task::spawn_blocking(work).await;
    task.map_err(|why| Error::Other(why.to_string()))
}

/// [`blocking`] for a call that may wait for the lock between processes, which another call of
/// this process may hold while it waits for a call of the work lane: in the binary it takes a slot
/// of the wait lane, so that the calls that wait for the lock never hold every thread.
pub(super) async fn blocking_locked<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Error> {
    #[cfg(feature = "server")]
    let task = crate::blocking::wait(work).await;
    #[cfg(not(feature = "server"))]
    let task = tokio::task::spawn_blocking(work).await;
    task.map_err(|why| Error::Other(why.to_string()))
}

/// What a write needs of its backend on the blocking thread.
#[derive(Clone)]
pub(super) struct Disk {
    pub(super) root: PathBuf,
    pub(super) syncer: Arc<dyn SyncDir>,
    /// Set once a sync of the root has succeeded after the subdirectory of `_entries/` was known
    /// to exist (see `DirBackend::entry_lock`).
    pub(super) root_synced: Arc<AtomicBool>,
}

impl Disk {
    /// Syncs `dir`, whose entries a call has just changed.
    pub(super) fn sync(&self, dir: &Path) -> Result<(), Error> {
        self.syncer.sync_dir(dir).map_err(io_error(dir))
    }

    /// Takes the lock between processes if `locked`, making the subdirectory if it is not there,
    /// and syncs the root with it held until one sync of the root has succeeded.
    pub(super) fn lock(&self, locked: bool) -> Result<Option<EntryLock>, Error> {
        if !locked {
            return Ok(None);
        }
        let syncer = Arc::clone(&self.syncer);
        let lock = entries::lock(&self.root.join(entries::DIR), || syncer.lock_reached())?;
        if !self.root_synced.load(Ordering::SeqCst) {
            self.sync(&self.root)?;
            self.root_synced.store(true, Ordering::SeqCst);
        }
        Ok(Some(lock))
    }
}

/// Makes the new file at `path`, for writing, with the mode [`PLAIN_MODE`] (less the umask). It is
/// an error if the name is taken, so that two writers never write to one file.
fn create_new(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(PLAIN_MODE)
        .open(path)
}

/// Writes `pieces`, one after the other, to the new file at `path`, and syncs it.
pub(super) fn write_new(path: &Path, pieces: &[&[u8]]) -> Result<(), Error> {
    let written = create_new(path).and_then(|mut file| {
        pieces.iter().try_for_each(|piece| file.write_all(piece))?;
        file.sync_all()
    });
    written.map_err(io_error(path))
}

/// A create-only link of a synced temporary file to the name of an object.
pub(super) struct Link {
    pub(super) temp: Scratch,
    pub(super) path: PathBuf,
    pub(super) key: String,
    /// Whether the lock between processes is taken (see `DirBackend::entry_lock`).
    pub(super) locked: bool,
    /// The file the previous release made for the key, which takes the key if it exists.
    pub(super) legacy: Option<PathBuf>,
}

/// How a link went, when it was made.
pub(super) enum Linked {
    /// The name is made and its directory synced.
    Durable,
    /// The name is made, but the sync of its directory failed with this error: the caller removes
    /// the name again, with the lock still held.
    Unsynced(Error),
}

/// Links `link.temp` to `link.path` if nothing is there (a hard link fails where the name is
/// taken), removes the temporary file and syncs the directory. Gives the lock, held, so that
/// the caller undoes a link whose sync failed before another process can see the key free.
pub(super) fn link_name(disk: &Disk, link: Link) -> (Option<EntryLock>, Result<Linked, Error>) {
    let lock = match disk.lock(link.locked) {
        Ok(lock) => lock,
        Err(error) => return (None, Err(error)),
    };
    let Link {
        temp,
        path,
        key,
        legacy,
        ..
    } = link;
    // The key is taken where the previous release made it, though not under the name a write
    // makes now.
    if legacy.is_some_and(|old| old.try_exists().unwrap_or(false)) {
        return (lock, Err(Error::AlreadyExists(key)));
    }
    let linked = std::fs::hard_link(&temp.0, &path);
    drop(temp);
    let taken = ErrorKind::AlreadyExists;
    if let Err(why) = linked {
        let error = classify(&key, &path, &why, taken, Error::AlreadyExists);
        return (lock, Err(error));
    }
    let dir = path.parent().unwrap_or(&disk.root);
    match disk.sync(dir) {
        Ok(()) => (lock, Ok(Linked::Durable)),
        Err(error) => (lock, Ok(Linked::Unsynced(error))),
    }
}

/// Reads the content tag of the object `key` from its file at `path`. A file with a hashed name
/// that holds another key is not found.
fn read_tag(path: &Path, key: &str) -> std::io::Result<[u8; TAG_LEN]> {
    let mut file = File::open(path)?;
    let mut tag = [0_u8; TAG_LEN];
    file.read_exact(&mut tag)?;
    let expected = header(key);
    let mut held = vec![0_u8; expected.len()];
    file.read_exact(&mut held)?;
    if held != expected {
        return Err(ErrorKind::NotFound.into());
    }
    Ok(tag)
}

/// A replacement of the object `key` by a synced temporary file: if the object has the tag
/// `etag`, or, with no `etag`, whatever the key holds or nothing (a plain put). The caller holds
/// the lock between processes where the key needs it and the backend's `replacing` lock.
pub(super) struct Swap {
    pub(super) temp: Scratch,
    pub(super) key: String,
    pub(super) etag: Option<String>,
    /// The file the object is in, if the key makes a file name: the previous release's file
    /// `legacy` is, if it exists.
    pub(super) path: Option<PathBuf>,
    pub(super) legacy: Option<PathBuf>,
}

/// Moves `swap.temp` over the file of the object if its tag is `swap.etag`, and syncs the
/// directory: [`Error::NotFound`] if there is no object, [`Error::PreconditionFailed`] if its tag
/// is another. With no `swap.etag` nothing is checked: the file is moved to the name whether or
/// not an object has it. The temporary file is gone either way.
pub(super) fn swap_in(disk: &Disk, swap: Swap) -> Result<(), Error> {
    let Swap {
        temp,
        key,
        etag,
        path,
        legacy,
    } = swap;
    let path = legacy
        .filter(|old| old.try_exists().unwrap_or(false))
        .or(path);
    let Some(path) = path else {
        return Err(Error::NotFound(key));
    };
    if let Some(etag) = etag {
        let tag = read_tag(&path, &key);
        let tag =
            tag.map_err(|why| classify(&key, &path, &why, ErrorKind::NotFound, Error::NotFound))?;
        if hex::encode(tag) != etag {
            return Err(Error::PreconditionFailed(key));
        }
    }
    let renamed = std::fs::rename(&temp.0, &path);
    drop(temp);
    renamed.map_err(io_error(&path))?;
    disk.sync(path.parent().unwrap_or(&disk.root))
}

/// The temporary file of a streamed object being written: room for the content tag, the header,
/// and the chunks so far.
struct Writing {
    file: File,
    temp: Scratch,
}

/// One step of a streamed write, on the blocking pool: `step` on the file. The file and its
/// scratch go into the task and come back, so a caller dropped meanwhile leaves the removal of
/// the file to the task's answer.
async fn step(
    writing: Writing,
    step: impl FnOnce(&mut File) -> std::io::Result<()> + Send + 'static,
) -> Result<Writing, Error> {
    let done = blocking(move || {
        let mut writing = writing;
        match step(&mut writing.file) {
            Ok(()) => Ok(writing),
            // The scratch goes with `writing` here, and the file with it.
            Err(why) => Err(failed(&writing.temp.0, &why)),
        }
    });
    done.await?
}

/// Writes the chunks of `body` to the new temporary file `temp` behind room for the content tag
/// and `header`, then the tag of the whole over that room, and syncs the file. Gives the file,
/// still held by its scratch (it is not linked to any name), and the tag. A body that ends with
/// an error, or a write that fails, removes the file.
pub(super) async fn stage(
    temp: Scratch,
    header: Vec<u8>,
    body: &mut PartBody<'_>,
) -> Result<(Scratch, [u8; TAG_LEN]), Error> {
    let mut hasher = Sha256::new();
    let first = body.next().await.transpose()?;
    if let Some(chunk) = &first {
        hasher.update(chunk);
    }
    let path = temp.0.clone();
    let opened = blocking(move || {
        let made = create_new(&temp.0).and_then(|mut file| {
            file.write_all(&[0_u8; TAG_LEN])?;
            file.write_all(&header)?;
            first.map_or(Ok(()), |chunk| file.write_all(&chunk))?;
            Ok(file)
        });
        made.map(|file| Writing { file, temp })
    });
    let mut writing = opened.await?.map_err(io_error(&path))?;
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        hasher.update(&chunk);
        writing = step(writing, move |file| file.write_all(&chunk)).await?;
    }
    let tag = finish(hasher);
    let writing = step(writing, move |file| {
        file.write_all_at(&tag, 0)?;
        file.sync_all()
    })
    .await?;
    Ok((writing.temp, tag))
}

impl DirBackend {
    /// What a write needs of this backend on a thread of the blocking pool.
    pub(super) fn disk(&self) -> Disk {
        Disk {
            root: self.root.clone(),
            syncer: Arc::clone(&self.syncer),
            root_synced: Arc::clone(&self.root_synced),
        }
    }

    /// Whether a write of `key` takes the lock between processes (see [`DirBackend::entry_lock`]).
    pub(super) fn locks(&self, key: &str) -> bool {
        entries::rest(key).is_some() || self.locked_keys
    }

    /// Moves the synced temporary file `temp` over the file of the object `key` if the object has
    /// the content tag `etag` (whatever it holds, or none, with no `etag`), and syncs the
    /// directory. The temporary file is gone either way. The caller holds the lock between
    /// processes where the key needs it, and the `replacing` lock.
    pub(super) async fn install(
        &self,
        temp: Scratch,
        key: &str,
        etag: Option<&str>,
    ) -> Result<(), Error> {
        let path = self.path(key).ok();
        let swap = Swap {
            temp,
            key: key.to_owned(),
            etag: etag.map(str::to_owned),
            path,
            legacy: entries::legacy(&self.root, key),
        };
        let disk = self.disk();
        blocking(move || swap_in(&disk, swap)).await?
    }

    /// Links the synced temporary file `temp` to `path` if nothing is there: a hard link fails
    /// where the name is taken. The temporary file is gone either way. Where the link was made,
    /// the directory is synced before this returns. If that sync fails the name is removed again
    /// (and the directory synced, best effort), so that an object that was not acknowledged is
    /// not left visible and a retry of the create-only put can succeed; if the name cannot be
    /// removed the error says that it may exist without being durable. The link, its checks and
    /// the sync are one task of the blocking pool, with the lock between processes held from the
    /// check to the sync, and over the undoing of a link whose sync failed.
    pub(super) async fn publish(&self, temp: Scratch, path: &Path, key: &str) -> Result<(), Error> {
        let disk = self.disk();
        let link = self.link(temp, path, key);
        let (_entry, linked) = blocking_locked(move || link_name(&disk, link)).await?;
        match linked? {
            Linked::Durable => Ok(()),
            Linked::Unsynced(synced) => self.unlink_unsynced(path, synced).await,
        }
    }

    /// The link of `temp` to the name `path` of the object `key`.
    pub(super) fn link(&self, temp: Scratch, path: &Path, key: &str) -> Link {
        Link {
            temp,
            path: path.to_owned(),
            key: key.to_owned(),
            locked: self.locks(key),
            legacy: entries::legacy(&self.root, key),
        }
    }

    /// Removes the name `path` that a create-only put linked and whose directory sync failed with
    /// `synced`, and gives the error of the put. The caller holds the lock between processes.
    pub(super) async fn unlink_unsynced(&self, path: &Path, synced: Error) -> Result<(), Error> {
        let dir = path.parent().unwrap_or(&self.root);
        // Under the lock of the replacements, so that the rollback is no exception to a check
        // and a removal that no delete or replacement of this backend can split.
        let rolled_back = {
            let _replacing = self.replacing.lock().await;
            fs::remove_file(path).await
        };
        match rolled_back {
            Ok(()) => {
                let _ = self.sync(dir).await;
                Err(synced)
            }
            Err(why) => {
                let text = format!(
                    "{}: the name may exist without being durable: the directory sync failed ({synced}) and the name could not be removed ({why})",
                    path.display()
                );
                Err(Error::Other(text))
            }
        }
    }

    /// Makes the object `key` with this body, create-only: the temporary file is written, synced
    /// and linked to the name, and the directory synced, as one task of the blocking pool.
    pub(super) async fn create(&self, key: &str, body: Bytes) -> Result<[u8; TAG_LEN], Error> {
        let path = self.path(key)?;
        let tag = sha256(&body);
        let temp = Scratch(self.temp(&self.root));
        let (disk, link) = (self.disk(), self.link(temp, &path, key));
        let head = header(key);
        let made = blocking_locked(move || {
            match write_new(&link.temp.0, &[tag.as_slice(), head.as_slice(), &body]) {
                Ok(()) => link_name(&disk, link),
                Err(error) => (None, Err(error)),
            }
        });
        let (_entry, linked) = made.await?;
        match linked? {
            Linked::Durable => Ok(tag),
            Linked::Unsynced(synced) => self.unlink_unsynced(&path, synced).await.map(|()| tag),
        }
    }

    /// Writes this body for the object `key` to a new temporary file and syncs it, and then takes
    /// the lock between processes where the key needs it, as one task of the blocking pool.
    pub(super) async fn write_held(
        &self,
        key: &str,
        body: Bytes,
    ) -> Result<(Scratch, [u8; TAG_LEN], Option<entries::EntryLock>), Error> {
        let tag = sha256(&body);
        let temp = Scratch(self.temp(&self.root));
        let (disk, locked, head) = (self.disk(), self.locks(key), header(key));
        let written = blocking_locked(move || {
            write_new(&temp.0, &[tag.as_slice(), head.as_slice(), &body])?;
            let lock = disk.lock(locked)?;
            Ok((temp, tag, lock))
        });
        written.await?
    }

    /// Replaces the object `key` if it has the content tag `etag`, and gives the new tag. The new
    /// body is written and synced before the locks are taken, so that they are held only for the
    /// check, the rename and the sync of the directory.
    pub(super) async fn replace(
        &self,
        key: &str,
        body: Bytes,
        etag: &str,
    ) -> Result<String, Error> {
        self.files(key)
            .map_err(|_| Error::NotFound(key.to_owned()))?;
        let (temp, tag, _entry) = self.write_held(key, body).await?;
        let _replacing = self.replacing.lock().await;
        self.install(temp, key, Some(etag)).await?;
        Ok(hex::encode(tag))
    }
}
