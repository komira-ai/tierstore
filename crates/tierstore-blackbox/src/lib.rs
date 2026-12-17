//! The black-box test of a released `tierstore` (README.md): the binary of the package under test,
//! started with a node file of the farm's shape and driven only from outside, through its
//! mount-provider socket, its mount, its `/metricz`, its process and its files, as the job agent
//! drives it (Prepare, Mount, a read of the tree through the mount, Release).
//!
//! A passthrough bench forwards here too: `tierstore-bench` ([`bench`]).
//!
//! Two programs forward here: `tierstore-blackbox`, the driver ([`driver_main`]), and `fake-s3`,
//! the upstream the node is pointed at ([`fake_main`]). The modules the tests of this crate drive
//! with those programs are public: [`os`] (a process the rig starts and stops, its memory, a full
//! disk), [`provider`] (a client of the provider's socket), [`rig`] (what a case asks of a node),
//! [`live`] (that rig over a running node and its upstream), [`holders`] (the holds the node's
//! `fs` control socket lists), [`during`] (a load on the mount while
//! the node is switched, and its judge), [`job`] (the stand-in job a case runs in the mount),
//! [`tree`] (a tree as a CAS service
//! writes it) and [`metrics`].
//! Everything else is the driver's own.
//!
//! A third program forwards here too: `tierstore-mac-check` ([`mac_check_main`], `src/mac.rs`), the
//! release's macOS build started and checked on a farm Mac, as the driver of its black-box test. It
//! drives the node with the same clients ([`provider`], [`tree`]), so they and the check build on
//! every system; the driver and its rig are Linux only (the mount is FUSE, the memory is read from
//! /proc), and their modules say so.

#[cfg(target_os = "linux")]
pub mod bench;
#[cfg(target_os = "linux")]
mod cases;
mod clock;
#[cfg(target_os = "linux")]
mod config;
mod deb;
#[cfg(target_os = "linux")]
mod driver;
#[cfg(target_os = "linux")]
pub mod during;
#[cfg(target_os = "linux")]
mod fake;
#[cfg(target_os = "linux")]
mod farm;
#[cfg(target_os = "linux")]
mod held;
#[cfg(target_os = "linux")]
pub mod holders;
mod http;
#[cfg(target_os = "linux")]
pub mod job;
#[cfg(target_os = "linux")]
pub mod live;
mod mac;
#[cfg(target_os = "linux")]
mod manager;
#[cfg(target_os = "linux")]
pub mod metrics;
#[cfg(target_os = "linux")]
pub mod os;
#[cfg(target_os = "linux")]
mod port;
pub mod provider;
#[cfg(target_os = "linux")]
pub mod rig;
#[cfg(target_os = "linux")]
mod sigv4;
mod start_line;
pub mod tree;

#[cfg(target_os = "linux")]
pub use bench::main as bench_main;
pub use deb::main as deb_unzstd_main;
#[cfg(target_os = "linux")]
pub use driver::main as driver_main;
#[cfg(target_os = "linux")]
pub use fake::main as fake_main;
pub use mac::main as mac_check_main;
