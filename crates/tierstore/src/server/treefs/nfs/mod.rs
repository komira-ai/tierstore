//! The NFSv3 frontend of the `fs` interface (macOS): the trees the core serves, read-only, over
//! the NFS and MOUNT protocols on a loopback socket, mounted at `fs.mountpoint` by `mount_nfs`
//! (`docs/design/virtual-build-fs.md` section 8; decision C9). FSKit may replace it later.
//!
//! - [`config`]: the `nfs` params of the `fs` interface.
//! - `boot`: the epoch of the boot, which the table of tree numbers and the handles carry, so that
//!   a restart of the server keeps them and a reboot does not.
//! - `handle`: the file handle, the core's inode number and the epoch.
//! - `fs`: the procedures, on the core. The protocol under it is the `nfsserve` crate (our fork),
//!   which decodes the RPCs and calls one trait, `NFSFileSystem`.
//! - `fdcache`: the open cache files of the files read lately.
//! - `mount`: the mount and unmount commands, behind a runner a test replaces.
//! - `helper`: the process that runs those commands for the node (`tierstore command-helper`), so
//!   that how many descriptors the node holds never stops a command from starting.
//! - `run`: the start and the leave around it, which the `fs` interface starts and stops (and
//!   which the tests drive as the loop of a process of its own).
//! - `interface`: the front as the `fs` interface of the one process, started and stopped by the
//!   start of a build node (`cache_cli.rs`), with a core that calls the node's cache.
//! - `watch`: the look at the mount every few seconds while the front serves, which `/readyz`
//!   answers by and which mounts the export again when it is gone.
//!
//! The frontend is built and tested on every target; the one process whose file has an `fs`
//! interface serves it on macOS only, where Linux has FUSE (`run.rs` and `interface.rs` of the
//! parent).

mod boot;
pub(in crate::server) mod config;
mod error;
mod fdcache;
mod fs;
mod handle;
pub(in crate::server) mod helper;
mod interface;
mod mount;
mod run;
mod watch;

#[cfg(test)]
mod fixtures;
#[cfg(test)]
pub(in crate::server) mod front_testing;
#[cfg(test)]
mod hook_read_tests;
#[cfg(test)]
mod uid_tests;
#[cfg(test)]
mod wire_client;
#[cfg(test)]
mod wire_tests;

#[cfg(any(target_os = "macos", test))]
pub(in crate::server) use interface::{NfsServed, NfsService};
