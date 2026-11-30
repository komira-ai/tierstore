//! The descriptors an in-process entry passes on Linux (5.1, 5.4): its cells live in the sealed
//! state memfd and a read-only descriptor of its data file goes with it, so the daemon's
//! in-process store can serve the mounts of its own process through the mount protocol.
//!
//! Catches: an entry that passes no descriptor, a data descriptor that can write, a state memfd
//! a mount can map writable or that does not show the entry's cells and touches, and a restart
//! whose recovered cells do not reach the memfd.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32};

use tierstore_fetch_api::cell::{CellByte, CellState};
use tierstore_fetch_api::entry::{Entry, StateView};
use tierstore_fetch_api::page::{StatePageLayout, epoch_of};

use super::{BOOT, MIB, OTHER_BOOT, byte, cell_bytes, open, publish, scratch, store};
use crate::inproc::InProcEntry;
use crate::map::{SEQ, atomic, map_shared};

/// The state memfd of `e` as a mount maps it: a `PROT_READ, MAP_SHARED` mapping of its own
/// descriptor of the memfd, and the layout of the page.
fn mounted(e: &InProcEntry) -> (crate::map::Mapping, StatePageLayout) {
    let fd = e.fds().unwrap().state.try_clone_to_owned().unwrap();
    let layout = StatePageLayout::for_pack(e.size()).unwrap();
    let map = map_shared(&Arc::new(File::from(fd)), layout.len(), libc::PROT_READ).unwrap();
    (map, layout)
}

/// The cell bytes a mount reads through its mapping of `e`'s state memfd.
fn mounted_cells(e: &InProcEntry) -> Vec<CellByte> {
    let (map, layout) = mounted(e);
    (0..layout.cell_count)
        .map(|i| {
            let at = layout.cells_offset() + u64::from(i);
            CellByte(atomic::<AtomicU8>(&map, at).unwrap().load(SEQ))
        })
        .collect()
}

/// The cell bytes of `e` as it says them itself.
fn own_cells(e: &InProcEntry) -> Vec<CellByte> {
    (0..e.cell_count()).map(|i| e.load(i).unwrap()).collect()
}

#[test]
fn the_data_descriptor_refuses_writes_and_reads_what_was_published() {
    let dir = scratch("inproc-fds-data");
    let s = store(&dir, Some(BOOT));
    let e = open(&s, "p", 3 * MIB + 5);
    publish(&e, 2, 7);
    let data = File::from(e.fds().unwrap().data.try_clone_to_owned().unwrap());
    let err = data.write_all_at(&[1], 0).unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::EBADF));
    let mut got = vec![0u8; MIB as usize];
    data.read_exact_at(&mut got, 2 * MIB).unwrap();
    assert_eq!(got, cell_bytes(&e, 2, 7));
}

#[test]
fn the_state_memfd_maps_read_only_and_never_writable_and_shows_the_entrys_cells() {
    let dir = scratch("inproc-fds-state");
    let s = store(&dir, Some(BOOT));
    let e = open(&s, "p", 3 * MIB + 5);
    publish(&e, 1, 5);
    let fd = e.fds().unwrap().state.try_clone_to_owned().unwrap();
    let layout = StatePageLayout::for_pack(e.size()).unwrap();
    let err = map_shared(
        &Arc::new(File::from(fd)),
        layout.len(),
        libc::PROT_READ | libc::PROT_WRITE,
    )
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        io::Error::from_raw_os_error(libc::EPERM).to_string()
    );
    let seen = mounted_cells(&e);
    assert_eq!(seen[1], byte(CellState::Present));
    assert_eq!(seen[0], byte(CellState::Absent));
    assert_eq!(seen, own_cells(&e));
    // A later transition of the entry shows through the same kind of mapping.
    publish(&e, 3, 6);
    assert_eq!(mounted_cells(&e)[3], byte(CellState::Present));
    assert_eq!(mounted_cells(&e), own_cells(&e));
}

#[test]
fn a_touch_of_the_entry_shows_in_the_epoch_of_the_state_memfd() {
    let dir = scratch("inproc-fds-epoch");
    let s = store(&dir, Some(BOOT));
    let e = open(&s, "p", 20 * MIB);
    e.touch(5_000, 1);
    let (map, layout) = mounted(&e);
    let epoch = |g: u32| {
        let at = layout.epochs_offset() + 4 * u64::from(g);
        atomic::<AtomicU32>(&map, at).unwrap().load(SEQ)
    };
    assert_eq!(epoch(1), epoch_of(5_000));
    assert_eq!(epoch(0), 0, "another group is not touched");
    assert_eq!(e.touch_epoch(1), Some(epoch_of(5_000)));
}

#[test]
fn cells_committed_before_a_crash_in_the_same_boot_are_present_in_the_state_memfd_after_it() {
    let dir = scratch("inproc-fds-restart");
    {
        let s = store(&dir, Some(BOOT));
        let e = open(&s, "p", 3 * MIB + 5);
        publish(&e, 0, 1);
        publish(&e, 3, 4);
        e.commit_batch().unwrap();
        publish(&e, 1, 2);
        // Dropped without close: a process crash.
    }
    let s = store(&dir, Some(BOOT));
    let e = open(&s, "p", 3 * MIB + 5);
    let durable = CellByte::new(CellState::Present, true);
    let seen = mounted_cells(&e);
    assert_eq!(seen[0], durable);
    assert_eq!(seen[3], durable);
    assert_eq!(seen[1], byte(CellState::Absent), "never committed");
    assert_eq!(seen[2], byte(CellState::Absent));
    assert_eq!(seen, own_cells(&e));
}

#[test]
fn cells_of_another_boot_are_recheck_in_the_state_memfd_after_a_restart() {
    let dir = scratch("inproc-fds-other-boot");
    {
        let s = store(&dir, Some(BOOT));
        let e = open(&s, "p", 2 * MIB);
        publish(&e, 1, 3);
        e.commit_batch().unwrap();
    }
    let s = store(&dir, Some(OTHER_BOOT));
    let e = open(&s, "p", 2 * MIB);
    let seen = mounted_cells(&e);
    assert_eq!(seen[1].state(), Some(CellState::Recheck));
    assert_eq!(seen[0].state(), Some(CellState::Absent));
    assert_eq!(seen, own_cells(&e));
}
