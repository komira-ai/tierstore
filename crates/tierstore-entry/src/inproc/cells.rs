//! [`Cells`]: where an in-process entry keeps its cell bytes and touch epochs.
//!
//! On Linux they live in the entry's sealed state memfd (`StatePage`: the page a mount maps
//! read-only, 5.1), so the daemon's in-process store can pass the memfd to a mount of the same
//! process through the mount protocol (5.4). On macOS, where the NFS server runs in the process
//! and nothing is passed, they are atomics on the heap. Either way a cell is an `&AtomicU8` and an
//! epoch an `&AtomicU32`, so the entry's CAS rules do not depend on where they live.

use tierstore_fetch_api::cell::CellByte;
use tierstore_fetch_api::page::StatePageLayout;

#[cfg(target_os = "linux")]
use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::BorrowedFd;
use std::sync::atomic::{AtomicU8, AtomicU32};

#[cfg(target_os = "linux")]
use super::SEQ;
#[cfg(target_os = "linux")]
use crate::state::StatePage;

/// The cell bytes and touch epochs of one entry, in the state memfd.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub(crate) struct Cells {
    page: StatePage,
    cell_count: u32,
}

#[cfg(target_os = "linux")]
impl Cells {
    /// A new state memfd of `layout`, sealed for mounts, with the cell `i` set to `bytes[i]` (the
    /// journal's recovery) and every touch epoch 0. The store's mapping stays writable after the
    /// seals, so the bytes are written through it.
    pub(crate) fn new(layout: StatePageLayout, bytes: &[CellByte]) -> io::Result<Self> {
        let page = StatePage::create(layout)?;
        (0..layout.cell_count)
            .zip(bytes)
            .for_each(|(i, b)| page.cell(i).into_iter().for_each(|c| c.store(b.0, SEQ)));
        Ok(Self {
            page,
            cell_count: layout.cell_count,
        })
    }

    /// The byte of `cell`, `None` outside the pack.
    pub(crate) fn cell(&self, cell: u32) -> Option<&AtomicU8> {
        self.page.cell(cell)
    }

    /// The touch epoch of `group`, `None` outside the pack.
    pub(crate) fn epoch(&self, group: u32) -> Option<&AtomicU32> {
        self.page.epoch(group)
    }

    /// Every cell byte, in cell order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &AtomicU8> {
        let page = &self.page;
        (0..self.cell_count).filter_map(move |i| page.cell(i))
    }

    /// The state memfd, as `open-pack` passes it.
    pub(crate) fn fd(&self) -> BorrowedFd<'_> {
        self.page.fd()
    }
}

/// The cell bytes and touch epochs of one entry, atomics on the heap.
#[cfg(not(target_os = "linux"))]
#[derive(Debug)]
pub(crate) struct Cells {
    cells: Box<[AtomicU8]>,
    epochs: Box<[AtomicU32]>,
}

#[cfg(not(target_os = "linux"))]
impl Cells {
    /// Cells set to `bytes` (the journal's recovery) and every touch epoch 0.
    pub(crate) fn new(layout: StatePageLayout, bytes: &[CellByte]) -> std::io::Result<Self> {
        Ok(Self {
            cells: bytes.iter().map(|b| AtomicU8::new(b.0)).collect(),
            epochs: (0..layout.group_count())
                .map(|_| AtomicU32::new(0))
                .collect(),
        })
    }

    /// The byte of `cell`, `None` outside the pack.
    pub(crate) fn cell(&self, cell: u32) -> Option<&AtomicU8> {
        self.cells.get(cell as usize)
    }

    /// The touch epoch of `group`, `None` outside the pack.
    pub(crate) fn epoch(&self, group: u32) -> Option<&AtomicU32> {
        self.epochs.get(group as usize)
    }

    /// Every cell byte, in cell order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &AtomicU8> {
        self.cells.iter()
    }
}
