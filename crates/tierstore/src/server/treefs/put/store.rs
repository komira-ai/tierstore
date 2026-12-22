//! The staged-file store: the names of the put directory, the staged files under them, and the
//! calls a frontend makes on them (see the module above).
//!
//! One lock, `table`, holds the names, the numbers of the files, the open handles, the use of each
//! directory and the journal. It is held for short work on the maps only; the file write under it
//! on a request is the append of a journal line (a single `write(2)`, no `fsync`), which the order
//! of the lines needs. The sweep's rewrite of the journal (`compact.rs`) is done outside it; the
//! rewrite at a hand-over ([`StagedStore::reopen_journal`], once, while the sweep is held) is done
//! under it. Each staged file has a lock of its own, `body`, over its file and its
//! inline hash, held for the whole of a write (so the write and the hash agree) and for the hash at
//! a commit. A thread that holds a body may take the table; no thread takes a body while it holds
//! the table.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustix::fs::{AtFlags, Mode, OFlags};
use tierstore_limits::{Lease, Manager};

use super::error::PutError;
use super::hasher::InlineHash;
use super::journal::{Journal, Record};
use super::names::{PutDir, Sha256Digest, check_component, is_part};
use super::replay::live_records;
use super::sweep::Orphan;
use crate::Clock;
use crate::server::local_cache::{Disk, Room};
use crate::server::treefs::locked;

pub(in crate::server) use super::commit::Commit;
use super::commit::FILE_RUNNING;

/// The ending of the name of a staged file in the stage directory.
const STAGE_SUFFIX: &str = ".stage";

/// The settings of the put directory (`fs.put.*`). A limit that is `None` is not applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) struct PutSettings {
    /// The key prefixes a job may write under, each ending in `/` (`fs.put.prefixes`).
    pub prefixes: Vec<String>,
    /// The most bytes of one object (`fs.put.max_object_bytes`).
    pub max_object_bytes: Option<u64>,
    /// The most staged bytes of one directory (`fs.put.max_dir_bytes`).
    pub max_dir_bytes: Option<u64>,
    /// The most names of one directory, staged or committed (`fs.put.max_dir_files`).
    pub max_dir_files: Option<u64>,
    /// The free bytes of the stage's volume below which a create is refused
    /// (`fs.put.min_free_bytes`).
    pub min_free_bytes: Option<u64>,
    /// How long a staged file is kept from its create (`fs.put.stage_ttl_secs`).
    pub stage_ttl: Duration,
    /// How long a committed name is shown from its commit (`fs.put.committed_ttl_secs`).
    pub committed_ttl: Duration,
}

/// An open handle of a staged file, which a create gives and a release ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) struct Handle(pub(super) u64);

/// What a name of the put directory is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) enum Kind {
    /// A `.part` file, staged.
    Staged,
    /// A name committed upstream, with the SHA-256 of its bytes; shown, never read.
    Committed(Sha256Digest),
}

/// The attributes of a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) struct Attr {
    /// The bytes.
    pub size: u64,
    /// When it was made (staged) or committed, in milliseconds since the Unix epoch.
    pub ms: u64,
    /// Staged or committed.
    pub kind: Kind,
}

/// What a rename did.
#[derive(Debug)]
pub(in crate::server) enum Rename<'a> {
    /// A `.part` name has another `.part` name.
    Renamed,
    /// The commit: the caller puts the staged file upstream and finishes it.
    Commit(Commit<'a>),
}

/// A staged file's bytes and their hash.
pub(super) struct Body {
    /// `<id>.stage`, open to read and write.
    pub file: File,
    /// The hash of what was written in order.
    pub hash: InlineHash,
    /// The charge of the file, one staged file on the store's manager (`store_limits.rs`),
    /// released when the file is taken out of the table.
    pub _staged: Lease,
}

/// A name of the put directory.
#[derive(Debug)]
pub(super) struct Entry {
    /// The directory.
    pub dir: String,
    /// The name.
    pub name: String,
    /// When it was made (staged) or committed.
    pub ms: u64,
    /// The bytes.
    pub size: u64,
    /// The SHA-256 of a committed name; none while staged.
    pub committed: Option<Sha256Digest>,
}

/// What the names of one directory use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct DirUse {
    /// The names, staged and committed.
    pub files: u64,
    /// The bytes of its staged files.
    pub bytes: u64,
}

/// What the lock `table` guards.
pub(super) struct Table {
    /// Every name, by the number of its staged file.
    pub entries: BTreeMap<u64, Entry>,
    /// The number of each name, by directory and name.
    pub names: BTreeMap<(String, String), u64>,
    /// The body of each staged file.
    pub bodies: BTreeMap<u64, Arc<Mutex<Body>>>,
    /// The staged file of each open handle.
    pub handles: BTreeMap<u64, u64>,
    /// The open handles of each staged file that has one, kept with `handles`.
    pub open_by_file: BTreeMap<u64, BTreeSet<u64>>,
    /// The key of each staged file whose commit is running.
    pub uploading: BTreeMap<u64, String>,
    /// The keys whose commit is running, kept with `uploading`.
    pub uploading_keys: BTreeSet<String>,
    /// What each directory uses.
    pub dirs: BTreeMap<String, DirUse>,
    /// The directories that stopped holding a name since the start.
    pub dirs_emptied: u64,
    /// The files a start found with no entry, removed ten minutes after it.
    pub orphans: Vec<Orphan>,
    /// The number the next staged file gets.
    pub next_id: u64,
    /// The number the next handle gets.
    pub next_handle: u64,
    /// The journal.
    pub journal: Journal,
    /// While the journal is being rewritten outside the lock: the records appended since the
    /// snapshot the rewrite began from, which the new journal ends with.
    pub captured: Option<Vec<Record>>,
    /// The store's manager of its staged files and committed names (`store_limits.rs`).
    pub limits: Manager,
    /// The committed names, by the time of the commit and the number, oldest first.
    pub committed_order: BTreeSet<(u64, u64)>,
    /// The charge of the committed names: the one item of the manager's list that stands for
    /// them all, kept with `committed_order`.
    pub committed_lease: Lease,
    /// The committed names evicted for the budget since the start.
    pub committed_evicted: u64,
}

impl Table {
    /// Adds the name `entry` as the number `id`.
    pub(super) fn insert(&mut self, id: u64, entry: Entry) {
        let use_ = self.dirs.entry(entry.dir.clone()).or_default();
        use_.files += 1;
        if entry.committed.is_none() {
            use_.bytes += entry.size;
        } else {
            let _ = self.committed_order.insert((entry.ms, id));
            self.charge_names();
        }
        let _ = self
            .names
            .insert((entry.dir.clone(), entry.name.clone()), id);
        let _ = self.entries.insert(id, entry);
    }

    /// Removes the name numbered `id`, its body and its handles, and gives back the entry (none
    /// if there was none). The caller writes the journal and removes the staged file.
    pub(super) fn take(&mut self, id: u64) -> Option<Entry> {
        let entry = self.entries.remove(&id)?;
        let _ = self.names.remove(&(entry.dir.clone(), entry.name.clone()));
        let _ = self.bodies.remove(&id);
        self.end_upload(id);
        for handle in self.open_by_file.remove(&id).unwrap_or_default() {
            let _ = self.handles.remove(&handle);
        }
        let use_ = self.dirs.entry(entry.dir.clone()).or_default();
        use_.files -= 1;
        if entry.committed.is_none() {
            use_.bytes -= entry.size;
        } else {
            let _ = self.committed_order.remove(&(entry.ms, id));
        }
        if use_.files == 0 {
            let _ = self.dirs.remove(&entry.dir);
            self.dirs_emptied += 1;
        }
        if entry.committed.is_some() {
            self.charge_names();
        }
        Some(entry)
    }

    /// The number of the name `name` of `dir`.
    pub(super) fn id_of(&self, dir: &PutDir, name: &str) -> Option<u64> {
        self.names
            .get(&(dir.as_str().to_owned(), name.to_owned()))
            .copied()
    }

    /// Opens the handle `handle` of the staged file numbered `id`.
    pub(super) fn open_handle(&mut self, handle: u64, id: u64) {
        let _ = self.handles.insert(handle, id);
        let _ = self.open_by_file.entry(id).or_default().insert(handle);
    }

    /// Ends the handle `handle`, and gives the number of the file it was a handle of (none if it
    /// was not open).
    pub(super) fn close_handle(&mut self, handle: u64) -> Option<u64> {
        let id = self.handles.remove(&handle)?;
        let open = self.open_by_file.entry(id).or_default();
        let _ = open.remove(&handle);
        if open.is_empty() {
            let _ = self.open_by_file.remove(&id);
        }
        Some(id)
    }

    /// Marks the commit of the staged file numbered `id` to `key` as running.
    pub(super) fn start_upload(&mut self, id: u64, key: String) {
        let _ = self.uploading_keys.insert(key.clone());
        let _ = self.uploading.insert(id, key);
    }

    /// Ends the running commit of the staged file numbered `id`, if there is one.
    pub(super) fn end_upload(&mut self, id: u64) {
        if let Some(key) = self.uploading.remove(&id) {
            let _ = self.uploading_keys.remove(&key);
        }
    }

    /// Gives back the file number `id`, taken by a create that was refused, if no number was taken
    /// after it; else it is left unused, as the number of a removed file is.
    pub(super) fn give_back(&mut self, id: u64) {
        if self.next_id == id + 1 {
            self.next_id = id;
        }
    }

    /// Appends `record` to the journal, and to the records a rewrite outside the lock follows.
    ///
    /// # Errors
    /// What the write said; the record is then in neither.
    pub(super) fn append(&mut self, record: &Record) -> io::Result<()> {
        self.journal.append(record)?;
        if let Some(captured) = self.captured.as_mut() {
            captured.push(record.clone());
        }
        Ok(())
    }

    /// Appends `record` to the journal; a failure is said, and the change it records stands.
    pub(super) fn note(&mut self, record: &Record) {
        if let Err(error) = self.append(record) {
            tracing::warn!("tierstore fs: the put journal is not written ({record:?}): {error}");
        }
    }
}

/// The staged files of the put directory, under one stage directory.
pub(in crate::server) struct StagedStore {
    /// The settings.
    pub(super) settings: PutSettings,
    /// The stage directory.
    pub(super) stage: PathBuf,
    /// The stage directory, open, which every staged file is made and removed beneath.
    pub(super) stage_fd: OwnedFd,
    /// The time, for the ages of the names.
    pub(super) clock: Arc<dyn Clock>,
    /// The free space of the stage's volume.
    pub(super) disk: Arc<dyn Disk>,
    /// Asks the cache on the stage's volume to make room there: called, with no lock of the store
    /// held, before a create is refused for the free space or a write that found the volume full
    /// is failed.
    pub(super) room: Room,
    /// The errors the next writes of staged files fail with, the last first, in place of the
    /// write.
    #[cfg(test)]
    pub(super) failing_writes: Mutex<Vec<rustix::io::Errno>>,
    /// The manager of the staged files and the committed names (`store_limits.rs`).
    pub(super) limits: Manager,
    /// The names, the handles and the journal; the manager's list holds it weakly, as the item of
    /// the committed names.
    pub(super) table: Arc<Mutex<Table>>,
    /// Held for the whole of a rewrite of the journal, so that one runs at a time; no request
    /// takes it.
    pub(super) rewriting: Mutex<()>,
    /// Called in a compaction while the journal's new file is written, outside the table's lock.
    #[cfg(test)]
    pub(super) while_rewriting: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Called in a commit's finish once room was made for its name at the bound, before the
    /// table's lock is taken again.
    #[cfg(test)]
    pub(super) while_making_room: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Called in a create once its number is taken, before its staged file is made, with no
    /// lock of the store held.
    #[cfg(test)]
    pub(super) while_staging: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl std::fmt::Debug for StagedStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagedStore")
            .field("stage", &self.stage)
            .finish_non_exhaustive()
    }
}

/// The name of the staged file numbered `id` in the stage directory.
pub(super) fn stage_name(id: u64) -> String {
    format!("{id:020}{STAGE_SUFFIX}")
}

/// The number of the staged file called `name`, if it is one: 20 digits and `.stage`.
pub(super) fn stage_id(name: &str) -> Option<u64> {
    let digits = name.strip_suffix(STAGE_SUFFIX)?;
    if digits.len() != 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Opens the staged file numbered `id` of the stage directory `stage_fd` to read and write, with
/// `extra` flags: beneath that directory, and following no symbolic link (`openat2` with
/// `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS` on Linux, `O_NOFOLLOW` elsewhere). A new file has the mode
/// 0600.
pub(super) fn open_beneath(stage_fd: &OwnedFd, id: u64, extra: OFlags) -> io::Result<File> {
    let flags = extra | OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    // `openat2` refuses a mode without `O_CREAT`.
    let mode = if extra.contains(OFlags::CREATE) {
        Mode::RUSR | Mode::WUSR
    } else {
        Mode::empty()
    };
    let name = stage_name(id);
    #[cfg(target_os = "linux")]
    let fd = {
        use rustix::fs::ResolveFlags;
        let resolve =
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
        rustix::fs::openat2(stage_fd, name.as_str(), flags, mode, resolve)?
    };
    #[cfg(not(target_os = "linux"))]
    let fd = rustix::fs::openat(stage_fd, name.as_str(), flags, mode)?;
    Ok(File::from(fd))
}

impl StagedStore {
    /// The path of the staged file numbered `id`.
    pub(super) fn stage_path(&self, id: u64) -> PathBuf {
        self.stage.join(stage_name(id))
    }

    /// Makes the staged file numbered `id`, create-only, readable and writable by this process
    /// alone.
    fn make_stage_file(&self, id: u64) -> io::Result<File> {
        open_beneath(&self.stage_fd, id, OFlags::CREATE | OFlags::EXCL)
    }

    /// Removes the staged file numbered `id`; a failure is said and left to the next start.
    pub(super) fn remove_stage_file(&self, id: u64) {
        let name = stage_name(id);
        if let Err(error) = rustix::fs::unlinkat(&self.stage_fd, name.as_str(), AtFlags::empty()) {
            tracing::warn!("tierstore fs: cannot remove the staged file {name}: {error}");
        }
    }

    /// Removes the staged file numbered `id` of a create that was refused, with the table let go,
    /// and then gives its number back.
    fn abandon(&self, id: u64) {
        self.remove_stage_file(id);
        locked(&self.table).give_back(id);
    }

    /// Whether `table` has room for the new name `name` in `dir`: [`PutError::Exists`] when it is
    /// taken, [`PutError::Quota`] when `dir` holds `max_dir_files` names.
    fn check_room_for(&self, table: &Table, dir: &PutDir, name: &str) -> Result<(), PutError> {
        if table.id_of(dir, name).is_some() {
            return Err(PutError::Exists);
        }
        let files = table.dirs.get(dir.as_str()).map_or(0, |use_| use_.files);
        if self.settings.max_dir_files.is_some_and(|max| files >= max) {
            return Err(PutError::Quota("files"));
        }
        Ok(())
    }

    /// Creates the `.part` file `name` in `dir` (`O_CREAT|O_EXCL`), and gives its handle, open to
    /// write.
    ///
    /// # Errors
    /// - [`PutError::InvalidName`], [`PutError::NameTooLong`]: not a name.
    /// - [`PutError::NotPermitted`]: the name does not end in `.part`.
    /// - [`PutError::Exists`]: the name is taken in `dir`.
    /// - [`PutError::Quota`]: `dir` holds `max_dir_files` names.
    /// - [`PutError::Budget`]: the store holds its budget of staged files (`store_limits.rs`).
    /// - [`PutError::NoSpace`]: the stage's volume has less than `min_free_bytes` free, and still
    ///   has after the cache on it was asked to make room (the store's `room`).
    /// - [`PutError::Io`]: the free space, the staged file or the journal could not be had.
    pub(in crate::server) fn create(&self, dir: &PutDir, name: &str) -> Result<Handle, PutError> {
        check_component(name)?;
        let _key = dir.key(name)?;
        if !is_part(name) {
            return Err(PutError::NotPermitted("a new file's name ends in .part"));
        }
        // The free space and the staged file are had with the table let go: a volume that stalls
        // (a commit of its file system's journal behind the cache's fills) holds this create, and
        // not every lookup, getattr and write of the put directory, which take the table.
        let mut asked = false;
        loop {
            self.check_room_for(&locked(&self.table), dir, name)?;
            let Some(min) = self.settings.min_free_bytes else {
                break;
            };
            let free = self.disk.space(&self.stage)?.free;
            if free >= min {
                break;
            }
            if asked {
                return Err(PutError::NoSpace { free, min });
            }
            // The cache's eviction may take a while; every check is made again after it.
            (self.room)(min);
            asked = true;
        }
        let staged = self.charge_staged()?;
        // The number is taken under the table, so no other create makes the same file; one that
        // is not used (the create refused below) is given back.
        let id = {
            let mut table = locked(&self.table);
            let id = table.next_id;
            table.next_id += 1;
            id
        };
        #[cfg(test)]
        {
            let hook = locked(&self.while_staging).clone();
            let _ = hook.map(|hook| hook());
        }
        let file = match self.make_stage_file(id) {
            Ok(file) => file,
            Err(error) => {
                locked(&self.table).give_back(id);
                return Err(error.into());
            }
        };
        let mut table = locked(&self.table);
        // Another create may have taken the name, or filled the directory, meanwhile.
        if let Err(refused) = self.check_room_for(&table, dir, name) {
            drop((table, file));
            self.abandon(id);
            return Err(refused);
        }
        let ms = self.clock.now();
        let record = Record::Create {
            id,
            dir: dir.as_str().to_owned(),
            name: name.to_owned(),
            ms,
        };
        if let Err(error) = table.append(&record) {
            drop((table, file));
            self.abandon(id);
            return Err(error.into());
        }
        let handle = table.next_handle;
        table.next_handle += 1;
        table.open_handle(handle, id);
        let body = Body {
            file,
            hash: InlineHash::new(),
            _staged: staged,
        };
        let _ = table.bodies.insert(id, Arc::new(Mutex::new(body)));
        table.insert(
            id,
            Entry {
                dir: dir.as_str().to_owned(),
                name: name.to_owned(),
                ms,
                size: 0,
                committed: None,
            },
        );
        Ok(Handle(handle))
    }

    /// Writes `bytes` at `offset` of the file of `handle`, and gives the number written (all).
    ///
    /// # Errors
    /// - [`PutError::BadHandle`]: the handle is not open, or its file was removed.
    /// - [`PutError::TooLarge`]: the file would be over `max_object_bytes`.
    /// - [`PutError::Quota`]: its directory would be over `max_dir_bytes`.
    /// - [`PutError::Busy`]: a commit of the file is running.
    /// - [`PutError::Io`]: the write failed (`ENOSPC` only once the cache on the volume was asked
    ///   for room and the write made again); the digest is then computed at commit.
    pub(in crate::server) fn write(
        &self,
        handle: Handle,
        offset: u64,
        bytes: &[u8],
    ) -> Result<usize, PutError> {
        let end = offset
            .checked_add(bytes.len() as u64)
            .ok_or(PutError::TooLarge)?;
        let (id, body) = {
            let table = locked(&self.table);
            let id = *table.handles.get(&handle.0).ok_or(PutError::BadHandle)?;
            let body = table.bodies.get(&id).ok_or(PutError::BadHandle)?;
            (id, Arc::clone(body))
        };
        let mut body = locked(&body);
        let growth = self.reserve(id, end)?;
        let mut written = self.write_at(&body.file, bytes, offset);
        if written
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::StorageFull)
        {
            // The volume is full: the cache on it is asked for this write's bytes past the free
            // space the store keeps, and the write is made once more. Only the body is held.
            let keep = self.settings.min_free_bytes.unwrap_or(0);
            (self.room)(keep.saturating_add(bytes.len() as u64));
            written = self.write_at(&body.file, bytes, offset);
        }
        if let Err(error) = written {
            body.hash = InlineHash::unknown();
            self.unreserve(id, growth);
            return Err(error.into());
        }
        body.hash.wrote(offset, bytes);
        Ok(bytes.len())
    }

    /// Writes `bytes` at `offset` of the staged file `file`, all of them (a test may fail it).
    fn write_at(&self, file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
        #[cfg(test)]
        if let Some(errno) = locked(&self.failing_writes).pop() {
            return Err(errno.into());
        }
        file.write_all_at(bytes, offset)
    }

    /// Makes the staged file numbered `id` at least `end` bytes long in the table, under the
    /// limits, and gives the bytes it grew by. The caller holds its body.
    pub(super) fn reserve(&self, id: u64, end: u64) -> Result<u64, PutError> {
        let mut table = locked(&self.table);
        if table.uploading.contains_key(&id) {
            return Err(PutError::Busy(FILE_RUNNING));
        }
        let Table { entries, dirs, .. } = &mut *table;
        let entry = entries.get_mut(&id).ok_or(PutError::BadHandle)?;
        let growth = end.saturating_sub(entry.size);
        if growth == 0 {
            return Ok(0);
        }
        if self.settings.max_object_bytes.is_some_and(|max| end > max) {
            return Err(PutError::TooLarge);
        }
        let use_ = dirs.entry(entry.dir.clone()).or_default();
        let over = self
            .settings
            .max_dir_bytes
            .is_some_and(|max| use_.bytes.saturating_add(growth) > max);
        if over {
            return Err(PutError::Quota("bytes"));
        }
        use_.bytes += growth;
        entry.size = end;
        Ok(growth)
    }

    /// Gives back `growth` bytes [`reserve`](Self::reserve) took for the staged file numbered `id`
    /// for a write that failed. The caller holds its body.
    pub(super) fn unreserve(&self, id: u64, growth: u64) {
        let mut table = locked(&self.table);
        let Table { entries, dirs, .. } = &mut *table;
        if let Some(entry) = entries.get_mut(&id) {
            entry.size -= growth;
            dirs.entry(entry.dir.clone()).or_default().bytes -= growth;
        }
    }

    /// Ends `handle`, and gives the number of its file. Ending one that is not open does nothing.
    pub(in crate::server) fn release(&self, handle: Handle) -> Option<u64> {
        locked(&self.table).close_handle(handle.0)
    }

    /// Renames the `.part` file `src` of `dir` to `dst` in the same directory: to another `.part`
    /// name, a change of the name alone; to any other name, the commit, which the caller finishes
    /// with the answer of the upload ([`Commit::finish`]).
    ///
    /// # Errors
    /// - [`PutError::InvalidName`], [`PutError::NameTooLong`]: not a name, or a key too long.
    /// - [`PutError::NotPermitted`]: `src` is not a `.part` name.
    /// - [`PutError::NotFound`]: no `src` is staged in `dir`.
    /// - [`PutError::Exists`]: the `.part` name `dst` is staged.
    /// - [`PutError::Busy`]: a commit of `src`, or of the key of `dst`, is running, or (for a
    ///   commit) a handle of `src` is open.
    /// - [`PutError::DigestMismatch`]: the bytes do not hash to the digest `src` names.
    /// - [`PutError::TooLarge`]: the file is over `max_object_bytes`.
    /// - [`PutError::Io`]: the journal could not be written, or the file read.
    pub(in crate::server) fn rename(
        &self,
        dir: &PutDir,
        src: &str,
        dst: &str,
    ) -> Result<Rename<'_>, PutError> {
        let key = Self::checked_names(dir, src, dst)?;
        if is_part(dst) {
            self.rename_part(dir, src, dst)?;
            return Ok(Rename::Renamed);
        }
        self.begin_commit(dir, src, dst, key).map(Rename::Commit)
    }

    /// The key of `dst` in `dir`, if `src` and `dst` are names and `src` is a `.part` name.
    pub(super) fn checked_names(dir: &PutDir, src: &str, dst: &str) -> Result<String, PutError> {
        check_component(src)?;
        check_component(dst)?;
        let key = dir.key(dst)?;
        if !is_part(src) {
            return Err(PutError::NotPermitted("only a .part name is renamed"));
        }
        Ok(key)
    }

    /// Gives the staged file `src` of `dir` the `.part` name `dst`.
    pub(super) fn rename_part(&self, dir: &PutDir, src: &str, dst: &str) -> Result<(), PutError> {
        let mut table = locked(&self.table);
        let id = table.id_of(dir, src).ok_or(PutError::NotFound)?;
        if src == dst {
            return Ok(());
        }
        if table.id_of(dir, dst).is_some() {
            return Err(PutError::Exists);
        }
        if table.uploading.contains_key(&id) {
            return Err(PutError::Busy(FILE_RUNNING));
        }
        let record = Record::Rename {
            id,
            name: dst.to_owned(),
        };
        table.append(&record)?;
        let Table { entries, names, .. } = &mut *table;
        let entry = entries.get_mut(&id).ok_or(PutError::NotFound)?;
        let src = std::mem::replace(&mut entry.name, dst.to_owned());
        let _ = names.remove(&(entry.dir.clone(), src));
        let _ = names.insert((entry.dir.clone(), dst.to_owned()), id);
        Ok(())
    }

    /// Removes the `.part` file `name` of `dir` (the abort).
    ///
    /// # Errors
    /// - [`PutError::InvalidName`], [`PutError::NameTooLong`]: not a name.
    /// - [`PutError::NotPermitted`]: `name` is not a `.part` name.
    /// - [`PutError::NotFound`]: no `name` is staged in `dir`.
    /// - [`PutError::Busy`]: a commit of it is running.
    pub(in crate::server) fn unlink(&self, dir: &PutDir, name: &str) -> Result<(), PutError> {
        check_component(name)?;
        if !is_part(name) {
            return Err(PutError::NotPermitted("only a .part name is removed"));
        }
        let mut table = locked(&self.table);
        let id = table.id_of(dir, name).ok_or(PutError::NotFound)?;
        if table.uploading.contains_key(&id) {
            return Err(PutError::Busy(FILE_RUNNING));
        }
        let _ = table.take(id);
        table.note(&Record::Remove { id });
        drop(table);
        self.remove_stage_file(id);
        Ok(())
    }

    /// The attributes of the name `name` of `dir`, if it has one (a frontend asks [`find`],
    /// which gives the number too).
    ///
    /// [`find`]: StagedStore::find
    #[cfg(test)]
    pub(in crate::server) fn lookup(&self, dir: &PutDir, name: &str) -> Option<Attr> {
        self.find(dir, name).map(|(_, attr)| attr)
    }

    /// The directory, the name and the attributes of the name numbered `id`, if there is one.
    pub(in crate::server) fn by_id(&self, id: u64) -> Option<(String, String, Attr)> {
        let table = locked(&self.table);
        let entry = table.entries.get(&id)?;
        Some((entry.dir.clone(), entry.name.clone(), attr(entry)))
    }

    /// A new handle of the staged file numbered `id`, open to write: the handle of an open that
    /// the process before this one gave out, which a request names after a takeover.
    ///
    /// # Errors
    /// [`PutError::BadHandle`]: no file numbered `id` is staged (it was committed or removed).
    pub(in crate::server) fn adopt(&self, id: u64) -> Result<Handle, PutError> {
        let mut table = locked(&self.table);
        if !table.bodies.contains_key(&id) {
            return Err(PutError::BadHandle);
        }
        let handle = table.next_handle;
        table.next_handle += 1;
        table.open_handle(handle, id);
        Ok(Handle(handle))
    }

    /// The open handles and the number of the staged file of each, in the order of the handles.
    pub(in crate::server) fn open_handles(&self) -> Vec<(Handle, u64)> {
        locked(&self.table)
            .handles
            .iter()
            .map(|(handle, id)| (Handle(*handle), *id))
            .collect()
    }

    /// The numbers of the open handles of the staged file numbered `id`.
    pub(in crate::server) fn handles_of(&self, id: u64) -> Vec<u64> {
        locked(&self.table)
            .open_by_file
            .get(&id)
            .map_or_else(Vec::new, |open| open.iter().copied().collect())
    }

    /// How many directories hold a name, and how many stopped holding one since the start.
    pub(in crate::server) fn dirs_named(&self) -> (usize, u64) {
        let table = locked(&self.table);
        (table.dirs.len(), table.dirs_emptied)
    }

    /// Whether a name is in the directory `dir` itself.
    pub(in crate::server) fn holds(&self, dir: &str) -> bool {
        locked(&self.table).dirs.contains_key(dir)
    }

    /// Whether a name is in the directory `dir` or in one below it.
    pub(in crate::server) fn holds_under(&self, dir: &str) -> bool {
        let below = format!("{dir}/");
        let table = locked(&self.table);
        table.dirs.contains_key(dir)
            || table
                .dirs
                .range(below.clone()..)
                .next()
                .is_some_and(|(of, _)| of.starts_with(&below))
    }

    /// The directories that hold a name, in the order of their bytes.
    pub(in crate::server) fn dirs(&self) -> Vec<String> {
        locked(&self.table).dirs.keys().cloned().collect()
    }

    /// Writes the journal afresh with the live names alone, and appends to that file from now on:
    /// for a process that serves again after a successor that did not complete its start may
    /// have replaced the file.
    ///
    /// # Errors
    /// What the system said; the journal is then the one before.
    pub(in crate::server) fn reopen_journal(&self) -> io::Result<()> {
        let _rewriting = locked(&self.rewriting);
        let mut table = locked(&self.table);
        table.journal = Journal::rewrite(&self.stage, &live_records(&table.entries))?;
        Ok(())
    }

    /// The number and the attributes of the name `name` of `dir`, if it has one.
    pub(in crate::server) fn find(&self, dir: &PutDir, name: &str) -> Option<(u64, Attr)> {
        let table = locked(&self.table);
        let id = table.id_of(dir, name)?;
        table.entries.get(&id).map(|entry| (id, attr(entry)))
    }

    /// At most `take` of the names of `dir` after the first `skip`, each with its number and its
    /// attributes, in the order of their bytes: a page of a listing, cut under the lock, so that no
    /// call copies more than it gives.
    pub(in crate::server) fn list_numbered_page(
        &self,
        dir: &PutDir,
        (skip, take): (usize, usize),
    ) -> Vec<(String, u64, Attr)> {
        let table = locked(&self.table);
        let from = (dir.as_str().to_owned(), String::new());
        table
            .names
            .range(from..)
            .take_while(|((of, _), _)| of == dir.as_str())
            .skip(skip)
            .take(take)
            .filter_map(|((_, name), id)| Some((name.clone(), *id, attr(table.entries.get(id)?))))
            .collect()
    }

    /// The names of `dir`, each with its number and its attributes, in the order of their bytes.
    #[cfg(test)]
    pub(in crate::server) fn list_numbered(&self, dir: &PutDir) -> Vec<(String, u64, Attr)> {
        self.list_numbered_page(dir, (0, usize::MAX))
    }

    /// The names of `dir` and their attributes, in the order of their bytes (a frontend asks
    /// [`list_numbered_page`], which gives the numbers too).
    ///
    /// [`list_numbered_page`]: StagedStore::list_numbered_page
    #[cfg(test)]
    pub(in crate::server) fn list(&self, dir: &PutDir) -> Vec<(String, Attr)> {
        self.list_numbered(dir)
            .into_iter()
            .map(|(name, _, attr)| (name, attr))
            .collect()
    }
}

/// The attributes of `entry`.
fn attr(entry: &Entry) -> Attr {
    Attr {
        size: entry.size,
        ms: entry.ms,
        kind: entry.committed.map_or(Kind::Staged, Kind::Committed),
    }
}
