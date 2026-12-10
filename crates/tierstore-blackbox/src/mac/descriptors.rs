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
//!
//! The check holds the connections at descriptors numbered [`OPEN_MAX`] and above, so the step
//! needs the check's limit to reach [`HELD_NEEDS`] ([`Run::room_for_held`]). Where it does not, the
//! step is skipped with a line that says so, and the check goes on: a job of the farm's Macs is
//! held to its share of the host's open-file table (2457 descriptors, soft and hard, to each
//! process of a job, and to all of them together; komira-ai/jobscheduler#1439 and #1440), which no
//! job raises. What the step guards, that the node's commands start while no descriptor below
//! 10240 is free, is tested on macOS by the node's own test
//! `a_command_runs_while_no_descriptor_below_10240_is_free` (`treefs/nfs/spawn_fds_tests.rs`).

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

/// The descriptors the check's limit must reach for the step: one for each of the
/// [`HELD_CONNECTIONS`], at the numbers from [`OPEN_MAX`] up.
pub(crate) const HELD_NEEDS: u64 = OPEN_MAX + HELD_CONNECTIONS as u64;

/// The bound on the node's showing more than [`OPEN_MAX`] descriptors once the connections are
/// made: it accepts each as it comes.
pub(crate) const HELD_WITHIN: Duration = Duration::from_secs(60);

/// The line of `/metricz` that counts the node's descriptors.
pub(crate) const OPEN_FDS: &str = "process_open_fds";

impl<M: Mac, W: Write> Run<'_, M, W> {
    /// Whether the check's limit of descriptors leaves room for the connections the step holds:
    /// `Err` says why not, as the line of the skipped step.
    pub(super) fn room_for_held(&self) -> Result<(), String> {
        match self.mac.descriptors() {
            Some(most) if most < HELD_NEEDS => Err(format!(
                "the check may hold {most} descriptors (its soft limit, raised as far as its hard limit lets it), fewer than the {HELD_NEEDS} it needs to hold {HELD_CONNECTIONS} connections at numbers from {OPEN_MAX}: a job of the farm's Macs is held to its share of the host's open-file table; the node's commands with no descriptor below {OPEN_MAX} free are tested on macOS by its test a_command_runs_while_no_descriptor_below_10240_is_free"
            )),
            _ => Ok(()),
        }
    }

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
