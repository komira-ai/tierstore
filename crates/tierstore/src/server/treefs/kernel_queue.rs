//! The kernel's queue of the mount's connection on `/metricz`: the figures the kernel shows of the
//! connection this process serves (`/sys/fs/fuse/connections/<n>/`, `recover.rs`), read at each
//! scrape, so that a wait in front of the process shows where the times of its requests
//! (`tierstore_fs_request_seconds`, which begins when a request is read) cannot:
//!
//! - `tierstore_fuse_kernel_waiting`: the requests that wait for an answer, those the process has
//!   not read yet and those it read and has not answered.
//! - `tierstore_fuse_kernel_max_background`: the most requests the kernel keeps in the background
//!   (reads ahead, writes back, the releases of files): what the process's answer to `INIT` asked,
//!   at most the kernel's `max_user_bgreq`.
//! - `tierstore_fuse_kernel_congestion_threshold`: the number of requests in the background at
//!   which the kernel counts the connection as congested; a newer kernel may not act on it.
//!
//! During a hand-over the instance that hands the mount over and the one that takes it serve the
//! same connection, and each shows the same figures.
//!
//! The directory of a connection belongs to the user the mount was made for, the one the service
//! runs as, so the process reads it with no privilege. A figure the kernel does not show, or shows
//! as no number, has no line, never a number it is not; a node with no mount of this file system
//! at its mount point when the start got it shows none. Reading the files makes no request of the
//! mount, so a scrape never waits on it.

use std::fmt::Write as _;
use std::sync::Arc;

use super::recover::Connection;
use crate::server::metricz::Gauges;

/// The gauges of `connection`, read each time they are rendered.
pub(super) fn gauges(connection: Connection) -> Gauges {
    Arc::new(move || {
        let figures = [
            ("tierstore_fuse_kernel_waiting", connection.waiting()),
            (
                "tierstore_fuse_kernel_max_background",
                connection.max_background(),
            ),
            (
                "tierstore_fuse_kernel_congestion_threshold",
                connection.congestion_threshold(),
            ),
        ];
        let mut text = String::new();
        for (name, value) in figures {
            if let Some(value) = value {
                let _ = write!(text, "# TYPE {name} gauge\n{name} {value}\n");
            }
        }
        text
    })
}

#[cfg(test)]
#[path = "kernel_queue_tests.rs"]
mod tests;
