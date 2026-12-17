//! The file system of the tests of the local cache: the machine's, with the answers a test
//! changes ([`FakeDisk`]).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use tokio::sync::Semaphore;

use super::disk::ROOMY;
use super::testing_gate::{BlockingGate, StageCreates};
use super::{Disk, Space, SystemDisk};

/// What a [`FakeDisk`] does wrongly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) enum Quirk {
    /// Nothing: it is the file system of the machine.
    None,
    /// A second link to a name that exists succeeds and changes nothing.
    LinkOverwrites,
    /// The name made by a link holds other bytes than the file it was linked to.
    SecondDiffers,
    /// The file that was linked holds other bytes after the link.
    FirstDiffers,
    /// Every file reports one link.
    OneLink,
    /// Every link fails with this kind of error.
    LinkFails(io::ErrorKind),
    /// `space` fails, as a `statvfs` that the system refuses.
    SpaceFails,
    /// `sync_data` fails, as an `fdatasync` that reports a writeback error.
    SyncFails,
    /// `sync_data` says the bytes are on the drive, and every byte of the file reads as zero
    /// after it: a drive that lost the writes and does not say so.
    SyncLoses,
}

/// The file system of the machine, with the answers a test changes; its space is [`ROOMY`].
pub(in crate::server) struct FakeDisk {
    pub(in crate::server) quirk: Mutex<Quirk>,
    /// The space `space` reports, if a test sets one ([`ROOMY`] otherwise).
    pub(in crate::server) space: Mutex<Option<Space>>,
    /// Every call of `touch`, in order.
    pub(in crate::server) touched: Mutex<Vec<(PathBuf, u64)>>,
    /// The number of calls of `finish_stage`.
    finished: AtomicU64,
    /// The number of calls of `sync_data`.
    synced: AtomicU64,
    /// The number of calls of `link`.
    links_made: Mutex<u32>,
    /// The making of stage files, which a test can hold or fail.
    pub(in crate::server) creates: StageCreates,
    /// The gate that holds every write to a stage file, once set.
    write_gate: Mutex<Option<Arc<Semaphore>>>,
    /// The gate that holds every `link`, once set (the thread that calls it waits).
    link_gate: Mutex<Option<Arc<BlockingGate>>>,
    /// The gate that holds every `space`, once set (the thread that calls it waits).
    space_gate: Mutex<Option<Arc<BlockingGate>>>,
    /// The calls of `space` that wait at `space_gate`, counted when they arrive.
    space_waiting: AtomicU64,
    /// The names of every call of `link`, in order: from and to.
    pub(in crate::server) linked: Mutex<Vec<(PathBuf, PathBuf)>>,
    /// What a test has every call of `touch` do, after it is noted.
    pub(in crate::server) touch_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl FakeDisk {
    pub(in crate::server) fn new() -> Self {
        Self {
            quirk: Mutex::new(Quirk::None),
            space: Mutex::new(None),
            touched: Mutex::new(Vec::new()),
            finished: AtomicU64::new(0),
            synced: AtomicU64::new(0),
            links_made: Mutex::new(0),
            creates: StageCreates::default(),
            write_gate: Mutex::new(None),
            link_gate: Mutex::new(None),
            space_gate: Mutex::new(None),
            space_waiting: AtomicU64::new(0),
            linked: Mutex::new(Vec::new()),
            touch_hook: Mutex::new(None),
        }
    }

    /// Holds every write to a stage file from now on until a permit is added to the gate that is
    /// returned: a disk that hangs.
    pub(in crate::server) fn hold_writes(&self) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        let mut held = self
            .write_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *held = Some(Arc::clone(&gate));
        gate
    }

    /// Holds every `link` from now on, on its thread, until the gate that is returned is opened.
    pub(in crate::server) fn hold_links(&self) -> Arc<BlockingGate> {
        let gate = Arc::new(BlockingGate::new());
        let mut held = self
            .link_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *held = Some(Arc::clone(&gate));
        gate
    }

    /// Holds every `space` from now on, on its thread (the eviction pass asks for it), until the
    /// gate that is returned is opened.
    pub(in crate::server) fn hold_space(&self) -> Arc<BlockingGate> {
        let gate = Arc::new(BlockingGate::new());
        let mut held = self
            .space_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *held = Some(Arc::clone(&gate));
        gate
    }

    /// How many stage files have been ended (a fill or a keep wrote one and handed it over).
    pub(in crate::server) fn finished(&self) -> u64 {
        self.finished.load(Ordering::SeqCst)
    }

    /// How many times the data file of an entry by extents was synced.
    pub(in crate::server) fn synced(&self) -> u64 {
        self.synced.load(Ordering::SeqCst)
    }

    /// How many calls of `space` wait at the gate of [`hold_space`](Self::hold_space).
    pub(in crate::server) fn space_waiting(&self) -> u64 {
        self.space_waiting.load(Ordering::SeqCst)
    }

    pub(in crate::server) fn set(&self, quirk: Quirk) {
        *self.quirk.lock().unwrap_or_else(PoisonError::into_inner) = quirk;
    }

    pub(in crate::server) fn set_space(&self, total: u64, free: u64) {
        let space = Space { total, free };
        *self.space.lock().unwrap_or_else(PoisonError::into_inner) = Some(space);
    }

    fn quirk(&self) -> Quirk {
        *self.quirk.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Disk for FakeDisk {
    fn space(&self, _path: &Path) -> io::Result<Space> {
        let gate = self
            .space_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(gate) = gate {
            let _ = self.space_waiting.fetch_add(1, Ordering::SeqCst);
            gate.wait();
        }
        if self.quirk() == Quirk::SpaceFails {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        let set = *self.space.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(set.unwrap_or(ROOMY))
    }

    fn link(&self, from: &Path, to: &Path) -> io::Result<()> {
        let call = {
            let mut made = self
                .links_made
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *made += 1;
            *made
        };
        self.linked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((from.to_path_buf(), to.to_path_buf()));
        let gate = self
            .link_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(gate) = gate {
            gate.wait();
        }
        let quirk = self.quirk();
        if let Quirk::LinkFails(kind) = quirk {
            return Err(io::Error::from(kind));
        }
        if quirk == Quirk::LinkOverwrites && call == 2 {
            return Ok(());
        }
        SystemDisk.link(from, to)?;
        match quirk {
            Quirk::SecondDiffers => {
                std::fs::remove_file(to)?;
                std::fs::write(to, b"other bytes")?;
            }
            Quirk::FirstDiffers => {
                std::fs::remove_file(from)?;
                std::fs::write(from, b"other bytes")?;
            }
            _ => {}
        }
        Ok(())
    }

    fn finish_stage<'a>(&'a self, file: &'a mut tokio::fs::File) -> BoxFuture<'a, io::Result<()>> {
        let _ = self.finished.fetch_add(1, Ordering::SeqCst);
        crate::blocking::busy::counted(tokio::io::AsyncWriteExt::flush(file)).boxed()
    }

    fn create_stage<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<tokio::fs::File>> {
        self.creates.create(path).boxed()
    }

    fn write_stage<'a>(
        &'a self,
        file: &'a mut tokio::fs::File,
        bytes: &'a [u8],
    ) -> BoxFuture<'a, io::Result<()>> {
        async move {
            let gate = self
                .write_gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(gate) = gate {
                gate.acquire().await.expect("the gate stays open").forget();
            }
            crate::blocking::busy::counted(tokio::io::AsyncWriteExt::write_all(file, bytes)).await
        }
        .boxed()
    }

    fn sync_data(&self, file: &std::fs::File) -> io::Result<()> {
        let _ = self.synced.fetch_add(1, Ordering::SeqCst);
        match self.quirk() {
            Quirk::SyncFails => Err(io::Error::from_raw_os_error(5)),
            Quirk::SyncLoses => {
                let len = file.metadata()?.len();
                file.set_len(0)?;
                file.set_len(len)
            }
            _ => SystemDisk.sync_data(file),
        }
    }

    fn links(&self, path: &Path) -> io::Result<u64> {
        match self.quirk() {
            Quirk::OneLink => Ok(1),
            _ => SystemDisk.links(path),
        }
    }

    fn touch(&self, path: &Path, millis: u64) -> io::Result<()> {
        self.touched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((path.to_path_buf(), millis));
        let hook = self
            .touch_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(hook) = hook {
            hook();
        }
        SystemDisk.touch(path, millis)
    }
}
