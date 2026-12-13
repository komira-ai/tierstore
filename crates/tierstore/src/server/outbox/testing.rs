//! What the outbox's tests share: the lane files on the crash-modelling file system of
//! `tierstore-journal` ([`MemFs`]), lane files whose syncs a test holds and releases
//! ([`HeldSyncs`]), lane files whose directory is not there until it is made ([`Unmade`]), and
//! records to write.

use std::io;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use tierstore_journal::fake::MemFs;

use super::files::{LaneFiles, LaneName};
use super::format::{Header, Kind, Level, WriteMode};
use super::lanes::{LaneConfig, Lanes, Stored};
use super::replay::Replay;
use super::{lock, wait};

/// The name the floor file has in a [`MemFs`] of lane files: lane files are numbered from 1.
const MEM_FLOOR: LaneName = LaneName(0);

/// The name the file of the node's id has in a [`MemFs`] of lane files: no lane file's number
/// reaches it.
const MEM_NODE: LaneName = LaneName(u64::MAX);

impl LaneFiles for MemFs<LaneName> {
    fn list(&self) -> io::Result<Vec<LaneName>> {
        let mut names = self.names();
        names.retain(|name| *name != MEM_FLOOR && *name != MEM_NODE);
        Ok(names)
    }

    fn create(&self, name: LaneName) -> io::Result<()> {
        if self.current(name).is_some() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        self.resize_file(name, 0)
    }

    fn len(&self, name: LaneName) -> io::Result<u64> {
        self.current(name)
            .map(|b| b.len() as u64)
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    fn read_at(&self, name: LaneName, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let size = LaneFiles::len(self, name)?;
        let n = (len as u64).min(size.saturating_sub(offset));
        self.read_range(name, offset, n)
    }

    fn write_at(&self, name: LaneName, offset: u64, bytes: &[u8]) -> io::Result<()> {
        self.write_file(name, offset, bytes)
    }

    fn sync_data(&self, name: LaneName) -> io::Result<()> {
        self.sync_file(name)
    }

    fn sync_dir(&self) -> io::Result<()> {
        self.sync_names()
    }

    fn make_dir(&self) -> io::Result<()> {
        Ok(())
    }

    /// A [`MemFs`] cannot remove a file: its bytes are cut to none, which a replay passes over.
    fn remove(&self, name: LaneName) -> io::Result<()> {
        self.resize_file(name, 0)
    }

    fn read_floor(&self) -> io::Result<Option<Vec<u8>>> {
        Ok(self.current(MEM_FLOOR))
    }

    /// Written in place and synced, not renamed: a test crashes the floor only where it says so.
    fn write_floor(&self, bytes: &[u8]) -> io::Result<()> {
        self.resize_file(MEM_FLOOR, 0)?;
        self.write_file(MEM_FLOOR, 0, bytes)?;
        self.sync_file(MEM_FLOOR)?;
        self.sync_names()
    }

    fn read_node(&self) -> io::Result<Option<Vec<u8>>> {
        Ok(self.current(MEM_NODE))
    }

    /// Written and synced, as the floor is: a test crashes it only where it says so.
    fn write_node(&self, bytes: &[u8]) -> io::Result<()> {
        self.resize_file(MEM_NODE, 0)?;
        self.write_file(MEM_NODE, 0, bytes)?;
        self.sync_file(MEM_NODE)?;
        self.sync_names()
    }
}

/// The files of a [`MemFs`] whose syncs, while held, wait until the test releases them one at a
/// time: so a test sees a group commit round in progress, with no clock.
pub(super) struct HeldSyncs {
    pub(super) fs: MemFs<LaneName>,
    state: Mutex<Held>,
    changed: Condvar,
}

#[derive(Default)]
struct Held {
    holding: bool,
    /// The syncs that started, in order.
    started: Vec<LaneName>,
    /// The syncs the test let through.
    released: usize,
    /// Whether a sync panics once let through.
    panicking: bool,
    /// Whether the next sync fails, and if so whether the device dropped the file's pages that
    /// were not synced (the file is then as it was at its last good sync).
    failing: Option<bool>,
}

impl HeldSyncs {
    pub(super) fn new(fs: MemFs<LaneName>) -> Self {
        Self {
            fs,
            state: Mutex::new(Held::default()),
            changed: Condvar::new(),
        }
    }

    /// From now on, a sync waits for [`HeldSyncs::release`].
    pub(super) fn hold(&self) {
        lock(&self.state).holding = true;
    }

    /// From now on, a sync panics.
    pub(super) fn panic_syncs(&self) {
        lock(&self.state).panicking = true;
    }

    /// The next sync fails, the file's pages kept.
    pub(super) fn fail_next_sync(&self) {
        lock(&self.state).failing = Some(false);
    }

    /// The next sync fails, and the file is as it was at its last good sync: the kernel dropped
    /// its pages that were not synced.
    pub(super) fn drop_pages_at_next_sync(&self) {
        lock(&self.state).failing = Some(true);
    }

    /// Lets `n` more held syncs through.
    pub(super) fn release(&self, n: usize) {
        lock(&self.state).released += n;
        self.changed.notify_all();
    }

    /// Waits until `n` syncs have started; the files they sync.
    pub(super) fn wait_started(&self, n: usize) -> Vec<LaneName> {
        let mut s = lock(&self.state);
        while s.started.len() < n {
            s = wait(&self.changed, s);
        }
        s.started.clone()
    }
}

impl LaneFiles for HeldSyncs {
    fn list(&self) -> io::Result<Vec<LaneName>> {
        self.fs.list()
    }

    fn create(&self, name: LaneName) -> io::Result<()> {
        LaneFiles::create(&self.fs, name)
    }

    fn len(&self, name: LaneName) -> io::Result<u64> {
        LaneFiles::len(&self.fs, name)
    }

    fn read_at(&self, name: LaneName, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        LaneFiles::read_at(&self.fs, name, offset, len)
    }

    fn write_at(&self, name: LaneName, offset: u64, bytes: &[u8]) -> io::Result<()> {
        LaneFiles::write_at(&self.fs, name, offset, bytes)
    }

    fn sync_data(&self, name: LaneName) -> io::Result<()> {
        let mut s = lock(&self.state);
        s.started.push(name);
        let me = s.started.len();
        self.changed.notify_all();
        while s.holding && s.released < me {
            s = wait(&self.changed, s);
        }
        let (panicking, failing) = (s.panicking, s.failing.take());
        drop(s);
        assert!(!panicking, "a sync of {name} that panics");
        if let Some(dropped) = failing {
            if dropped {
                let synced = self.fs.durable(name).unwrap_or_default();
                self.fs.resize_file(name, 0)?;
                self.fs.write_file(name, 0, &synced)?;
            }
            return Err(io::Error::other("the device failed the sync"));
        }
        LaneFiles::sync_data(&self.fs, name)
    }

    fn sync_dir(&self) -> io::Result<()> {
        LaneFiles::sync_dir(&self.fs)
    }

    fn make_dir(&self) -> io::Result<()> {
        LaneFiles::make_dir(&self.fs)
    }

    fn remove(&self, name: LaneName) -> io::Result<()> {
        LaneFiles::remove(&self.fs, name)
    }

    fn read_floor(&self) -> io::Result<Option<Vec<u8>>> {
        LaneFiles::read_floor(&self.fs)
    }

    fn write_floor(&self, bytes: &[u8]) -> io::Result<()> {
        LaneFiles::write_floor(&self.fs, bytes)
    }

    fn read_node(&self) -> io::Result<Option<Vec<u8>>> {
        LaneFiles::read_node(&self.fs)
    }

    fn write_node(&self, bytes: &[u8]) -> io::Result<()> {
        LaneFiles::write_node(&self.fs, bytes)
    }
}

/// The files of a [`MemFs`] whose directory is not there until [`LaneFiles::make_dir`] makes it:
/// a listing is `NotFound` before, as a [`DirLaneFiles`](super::files::DirLaneFiles) of a path
/// that does not exist, or another error a directory can give.
pub(super) struct Unmade {
    pub(super) fs: MemFs<LaneName>,
    made: AtomicBool,
    unlisted: io::ErrorKind,
}

impl Unmade {
    pub(super) fn new(fs: MemFs<LaneName>) -> Self {
        Self::refusing(fs, io::ErrorKind::NotFound)
    }

    /// A directory whose listing fails with `unlisted` until it is made.
    pub(super) fn refusing(fs: MemFs<LaneName>, unlisted: io::ErrorKind) -> Self {
        Self {
            fs,
            made: AtomicBool::new(false),
            unlisted,
        }
    }
}

impl LaneFiles for Unmade {
    fn list(&self) -> io::Result<Vec<LaneName>> {
        if !self.made.load(Ordering::SeqCst) {
            return Err(self.unlisted.into());
        }
        self.fs.list()
    }

    fn create(&self, name: LaneName) -> io::Result<()> {
        LaneFiles::create(&self.fs, name)
    }

    fn len(&self, name: LaneName) -> io::Result<u64> {
        LaneFiles::len(&self.fs, name)
    }

    fn read_at(&self, name: LaneName, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        LaneFiles::read_at(&self.fs, name, offset, len)
    }

    fn write_at(&self, name: LaneName, offset: u64, bytes: &[u8]) -> io::Result<()> {
        LaneFiles::write_at(&self.fs, name, offset, bytes)
    }

    fn sync_data(&self, name: LaneName) -> io::Result<()> {
        LaneFiles::sync_data(&self.fs, name)
    }

    fn sync_dir(&self) -> io::Result<()> {
        LaneFiles::sync_dir(&self.fs)
    }

    fn make_dir(&self) -> io::Result<()> {
        self.made.store(true, Ordering::SeqCst);
        LaneFiles::make_dir(&self.fs)
    }

    fn remove(&self, name: LaneName) -> io::Result<()> {
        LaneFiles::remove(&self.fs, name)
    }

    fn read_floor(&self) -> io::Result<Option<Vec<u8>>> {
        LaneFiles::read_floor(&self.fs)
    }

    fn write_floor(&self, bytes: &[u8]) -> io::Result<()> {
        LaneFiles::write_floor(&self.fs, bytes)
    }

    fn read_node(&self) -> io::Result<Option<Vec<u8>>> {
        LaneFiles::read_node(&self.fs)
    }

    fn write_node(&self, bytes: &[u8]) -> io::Result<()> {
        LaneFiles::write_node(&self.fs, bytes)
    }
}

/// `n` lanes of `lane_bytes`.
pub(super) fn config(n: usize, lane_bytes: u64) -> LaneConfig {
    LaneConfig {
        lanes: NonZeroUsize::new(n).unwrap(),
        lane_bytes,
    }
}

/// The header of a plain put of `key` at `level`, in the policy's own group, with no declared
/// length.
pub(super) fn put(key: &str, level: Level) -> Header {
    Header {
        kind: Kind::Put,
        level,
        mode: WriteMode::Plain,
        key: key.to_owned(),
        group: String::new(),
        declared_len: None,
        generation: 0,
    }
}

/// Writes a record of `header` with `body` and commits it.
pub(super) fn write<F: LaneFiles>(lanes: &Arc<Lanes<F>>, header: &Header, body: &[u8]) -> Stored {
    let mut w = lanes.begin(header).unwrap();
    w.write(body).unwrap();
    w.commit().unwrap()
}

/// The bytes `n` of a body: distinct per key and position.
pub(super) fn body(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| seed.wrapping_add((i % 251) as u8))
        .collect()
}

/// Opens the lanes of `fs` again, as a restart does, with one lane.
pub(super) fn reopen(fs: &MemFs<LaneName>) -> (Arc<Lanes<MemFs<LaneName>>>, Replay) {
    Lanes::open(fs.clone(), config(1, 1 << 30)).unwrap()
}

/// The keys of the replayed records, in sequence order.
pub(super) fn keys(replay: &Replay) -> Vec<String> {
    replay
        .records
        .iter()
        .map(|r| r.header.key.clone())
        .collect()
}
