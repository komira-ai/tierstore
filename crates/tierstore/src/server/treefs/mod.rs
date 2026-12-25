//! The virtual build file system (`docs/design/virtual-build-fs.md`): the `fs` interface of a
//! cache node's file, served by the node's own process (`interface` on Linux, `nfs` on macOS). One
//! mount per node, `fs.mountpoint`, shows the trees that clients attach by digest for their runs,
//! and any tree whose digest a lookup names (`core/implicit.rs`, until it is idle for
//! `fs.tree_idle_secs`), lazily: a file's bytes are filled into the node's cache on the file's
//! first open, by calls of the cache of this process (`in_process`, with the values of `fills`).
//! The verb `tierstore fs` serves nothing: it says so and exits 2.
//!
//! - [`config`]: the params of the `fs` interface.
//! - [`ino`], [`table`], [`tree`]: the inode numbers (invariant I1), the table of tree numbers in
//!   the runtime directory, and a flattened tree.
//! - [`attach`], [`control`]: the attachments (of runs, and of lookups) and the control socket
//!   the attachments of runs are made on.
//! - [`in_process`]: the core's requests of the node's cache and tree store (fills, the
//!   placements, the put, the reports).
//! - [`core`]: the operations of a filesystem on inode numbers, with no protocol in them.
//! - `start`: what a start does before a frontend serves (the runtime directory, the core, the
//!   attachments made again, before the serving or behind it, the control socket), and the
//!   signals that end the process. It has no mount in it, so that the FUSE frontend and one
//!   without FUSE call it alike. `steps` says how long each step of a start took.
//! - `node_fs` and `run` (Linux): the FUSE frontend on `tsfuse` and the process around it;
//!   `put_fs` (Linux): the put directory on `tsfuse`, to which `node_fs` passes the requests of
//!   `put/`.
//! - `tree_fs` (Linux): a mount of one tree on `tsfuse` over `tierstore-tree` (the read path of
//!   `docs/design/fetch-cache-serve.md`), which a mount process serves once it attaches to the
//!   node's shared cache (section 23 of that design).
//! - [`nfs`] (macOS serves it; built and tested everywhere): the NFSv3 frontend, over loopback,
//!   and the mount around it; on macOS also the `fs` interface of a cache node's file, served by
//!   the node's own process (`nfs/interface.rs`).
//! - `interface` (Linux): the mount of the `fs` interface of a cache node's file, served by the
//!   node's own process: its start (as `launch`'s, before the sockets of the fronts) and its stop
//!   (after the fronts drain).
//! - `kernel_queue` (Linux): the figures the kernel keeps of the queue of the mount's connection,
//!   which `/metricz` shows.
//! - `launch`, `serving`, `sd`, `init_record`, `handle`, `recover` and `handover` (Linux): crash
//!   recovery and the hand-over of the mount. The mount's `/dev/fuse` descriptor is kept by the
//!   service manager (`sd`), so the mount outlives the process; a process that takes the
//!   connection over serves it from the record of the kernel's handshake (`init_record`) without a
//!   handshake (`serving`); the file handles of the process before are told by their numbers
//!   (`handle`); a kernel that cannot send the unanswered requests again is waited on for a bounded
//!   time (`recover`); and a running instance offers the connection to a new one in the one
//!   hand-over (`server/handoff/`), with no moment in which no one holds it (`handover` makes the
//!   offer of the mount). `launch` decides at a start which of these applies.
//!
//! The core serves a frontend in either of two ways: with opens and handles, and a count of the
//! lookups the kernel holds until it forgets them (FUSE); or by inode alone, with the reads of
//! [`core::Core::blob_file`] and no count, so that a tree leaves memory when it is detached (a
//! protocol with no open and no forget, as NFS).
//!
//! Every open is a cached open: every read the page cache misses is answered by a `pread` of the
//! cache file, or of the span of the pack a file of a placed tree is. There is no passthrough; a
//! process that takes over a connection an earlier release answered with passthrough answers the
//! opens of the blobs that release registered a backing id for with that id (`backing`).

mod attach;
#[cfg(any(target_os = "linux", test))]
mod backing;
mod config;
pub(in crate::server) mod control;
pub(in crate::server) mod core;
mod fills;
mod groups;
#[cfg(any(target_os = "linux", test))]
mod handle;
mod in_process;
mod ino;
// What the process vouches for of the pages the kernel keeps: the node's FUSE mount's; macOS
// serves NFS, whose reads only doubt files, and tells the kernel nothing (its tests are Linux's).
#[cfg_attr(
    not(target_os = "linux"),
    expect(
        dead_code,
        reason = "the FUSE mount alone answers opens and has the kernel drop pages; macOS serves NFS"
    )
)]
mod pages;
// The put directory: served by the FUSE frontend on Linux; its NFS frontend is a later change.
#[cfg_attr(
    all(not(test), not(target_os = "linux")),
    expect(
        dead_code,
        reason = "the NFS frontend of the put directory, which calls the store, is a later change"
    )
)]
mod put;
mod table;
mod tree;
// The mount of one tree on `tsfuse`, built and tested here, and its READs, which the node's mount
// reads the files of the trees served from the read path through (`local_cache::served`).
#[cfg(target_os = "linux")]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the node's mount serves the trees of the read path through `TreeReads`; no \
                  process mounts one tree alone (one-service.md)"
    )
)]
mod tree_fs;

#[cfg(target_os = "linux")]
mod fetches;
#[cfg(target_os = "linux")]
mod handover;
#[cfg(target_os = "linux")]
mod health;
#[cfg(target_os = "linux")]
mod init_record;
#[cfg(target_os = "linux")]
mod interface;
#[cfg(target_os = "linux")]
mod kernel_queue;
#[cfg(target_os = "linux")]
mod launch;
#[cfg(target_os = "linux")]
pub(in crate::server) mod mount_lock;
#[cfg(target_os = "linux")]
mod node_fs;
// The put directory on `tsfuse` (section 18 of `docs/design/fetch-cache-serve.md`, row T-F9),
// checked against what the handler on fuser answered.
#[cfg(target_os = "linux")]
mod put_fs;
#[cfg(target_os = "linux")]
mod recover;
#[cfg(target_os = "linux")]
mod run;
#[cfg(target_os = "linux")]
mod sd;
#[cfg(target_os = "linux")]
mod serving;
// The start is the FUSE frontend's on Linux and the NFS frontend's on macOS; on a target that serves
// neither it is built for the tests.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
mod start;
#[cfg(any(target_os = "linux", target_os = "macos", test))]
mod steps;

// Built on every target, so that it is tested, and measured, where the FUSE frontend is the one
// that serves; macOS serves it.
#[cfg_attr(
    all(target_os = "linux", not(test)),
    expect(
        dead_code,
        reason = "the NFS frontend serves on macOS; Linux serves FUSE"
    )
)]
mod nfs;

pub(super) use config::{
    DEFAULT_CONTROL_SOCKET, DEFAULT_MOUNTPOINT, DEFAULT_RUNTIME_DIR, DEFAULT_TREE_LIST_RAM_BYTES,
    FsSettings, FsTable, Lookup, id_of,
};
#[cfg(test)]
pub(super) use config::{builders, from_params};
pub(super) use groups::{Database, Found, system as system_names};
#[cfg(target_os = "linux")]
pub(super) use interface::{Mounted, Served, Service};
pub(super) use nfs::config::DEFAULT_LISTEN as DEFAULT_NFS_LISTEN;
pub(super) use nfs::config::NfsTable;
#[cfg(test)]
pub(super) use nfs::front_testing::NfsFront;
pub(super) use nfs::helper as command_helper;
#[cfg(any(target_os = "macos", test))]
pub(super) use nfs::{NfsServed, NfsService};
pub(super) use put::config::PutTable;
pub(super) use put::config::check_prefix_list;
#[cfg(test)]
pub(super) use put::config::off_linux as put_off_linux;
pub(super) use put::{PutDir, check_component};
#[cfg(target_os = "linux")]
pub(super) use sd::tell_ready;
#[cfg(target_os = "linux")]
pub(super) use start::StartError;

use std::sync::{Mutex, MutexGuard};

/// The data of `mutex`, whether or not a thread panicked holding it: the state it guards is
/// whole at every point a panic can come from.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
#[cfg(target_os = "linux")]
mod fakedev;
#[cfg(test)]
#[cfg(target_os = "linux")]
mod handover_service_tests;
#[cfg(test)]
pub(in crate::server) mod live_testing;
#[cfg(test)]
#[cfg(target_os = "linux")]
mod recovery_tests;
#[cfg(test)]
pub(in crate::server) mod testing;
#[cfg(test)]
pub(in crate::server) mod testing_image;
#[cfg(test)]
pub(in crate::server) mod testing_reads;
#[cfg(test)]
pub(in crate::server) mod testing_records;
#[cfg(test)]
pub(in crate::server) mod testing_upstream;

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::locked;

    /// Asserts that the data of a mutex is had after a thread panicked holding it.
    #[test]
    fn the_data_of_a_mutex_a_thread_panicked_holding_is_still_had() {
        let mutex = Arc::new(Mutex::new(5));
        let held = Arc::clone(&mutex);
        let thread = std::thread::spawn(move || {
            let _guard = held.lock().unwrap();
            panic!("a thread dies holding the lock");
        });
        assert!(thread.join().is_err());
        assert_eq!(*locked(&mutex), 5);
    }
}
