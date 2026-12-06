//! The step of the check that takes the mount away while the node holds more descriptors than
//! macOS starts a program with ([`Run::many_descriptors`]).
//!
//! macOS refuses to start a program with a descriptor numbered [`OPEN_MAX`] or more
//! (`posix_spawn_file_actions_adddup2` says `EBADF`), whatever the process's own limit, and a
//! command's output is read through a pipe whose ends take the lowest free numbers. A node of the
//! farm's Macs held more than 10240 descriptors, and from then on every command it ran failed
//! `Bad file descriptor`: its watch could list the mounts no more, and when the mount was gone,
//! `mount_nfs` could not make it again, so the mount was lost for good (0.3.230). The check makes
//! the node hold that many by holding [`HELD_CONNECTIONS`] idle connections to its S3 front (the
//! node's file lets the front take them and keep them, `node.rs`), waits until the node's
//! `process_open_fds` on `/metricz` is above [`OPEN_MAX`], takes the mount away (`umount -f`), and
//! then the node must mount again with `/readyz` 200 within
//! [`BACK_WITHIN`](super::BACK_WITHIN), and a tree be read through the mount, all while the
//! connections are held. The connections are let go however the step ends.

use std::io::Write;
use std::time::Duration;

use super::node::Layout;
use super::{LOOK_EVERY, Run};
use crate::mac::Mac;

/// The number macOS refuses a started program's descriptors from (`OPEN_MAX`).
pub(crate) const OPEN_MAX: u64 = 10240;

/// The connections the check holds to the node's S3 front: each is a descriptor of the node, so
/// the node holds more than [`OPEN_MAX`] with them alone, as the node of a farm Mac held 10,359 to
/// 11,833.
pub(crate) const HELD_CONNECTIONS: usize = 10_400;

/// The bound on the node's showing more than [`OPEN_MAX`] descriptors once the connections are
/// made: it accepts each as it comes.
pub(crate) const HELD_WITHIN: Duration = Duration::from_secs(60);

/// The line of `/metricz` that counts the node's descriptors.
pub(crate) const OPEN_FDS: &str = "process_open_fds";

impl<M: Mac, W: Write> Run<'_, M, W> {
    /// The mount taken away while the node holds more than [`OPEN_MAX`] descriptors: it must come
    /// back, and a tree be read through it (module docs).
    pub(super) fn many_descriptors(&mut self) -> Result<String, String> {
        let layout = self.layout()?.clone();
        let front = self.front()?;
        self.mac.hold_connections(&front, HELD_CONNECTIONS)?;
        let done = self.while_held(&layout, &front);
        self.mac.let_go_connections();
        done
    }

    /// The step, while the connections are held.
    fn while_held(&mut self, layout: &Layout, front: &str) -> Result<String, String> {
        let point = layout.mountpoint.clone();
        let fds = self.many_open(front)?;
        self.must("/sbin/umount", &["-f", &point.display().to_string()])?;
        let back = self.back(&point)?;
        let dir = self.read(layout)?;
        Ok(format!(
            "{HELD_CONNECTIONS} connections held to the S3 front, {OPEN_FDS} {fds}; umount -f; then {back}; the tree read at {}",
            dir.display()
        ))
    }

    /// The node's descriptors, once `/metricz` of `front` counts more than [`OPEN_MAX`] of them,
    /// within [`HELD_WITHIN`].
    fn many_open(&mut self, front: &str) -> Result<u64, String> {
        let began = self.mac.now();
        loop {
            self.running()?;
            let (status, body) = self.mac.get(front, "/metricz")?;
            let fds = open_fds(&body);
            if status == 200
                && let Some(fds) = fds.filter(|fds| *fds > OPEN_MAX)
            {
                return Ok(fds);
            }
            if self.mac.now() >= began + HELD_WITHIN {
                let shown = fds.map_or_else(|| "no line".to_owned(), |fds| fds.to_string());
                return Err(format!(
                    "/metricz did not count more than {OPEN_MAX} descriptors of the node within {}s of {HELD_CONNECTIONS} connections to its S3 front: {status}, {OPEN_FDS} {shown}",
                    HELD_WITHIN.as_secs()
                ));
            }
            self.mac.pause(LOOK_EVERY);
        }
    }
}

/// The count of descriptors `/metricz`'s `metricz` gives, if it has the line.
fn open_fds(metricz: &str) -> Option<u64> {
    metricz.lines().find_map(|line| {
        let (name, value) = line.split_once(' ')?;
        (name == OPEN_FDS).then(|| value.trim().parse().ok())?
    })
}

#[cfg(test)]
#[path = "descriptors_tests.rs"]
mod tests;
