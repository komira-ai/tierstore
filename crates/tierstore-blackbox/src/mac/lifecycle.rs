//! The steps of the check that hold the node to its contract over the life of its mount, each
//! while the thing happens and judged by what the check looks at, never by a pause:
//!
//! - A config update under load ([`Run::update_under_load`]): more trees than a start makes
//!   again at once (`fs.reattach_concurrency`, 16) mounted, an upstream that holds every answer
//!   ([`UPSTREAM_DELAY`]), so every first read of a file waits for a slow fill, readers reading
//!   them all, and `SIGUSR2`, the hand-over to the next image (komira-ai/tierstore#658: a
//!   hand-over that left the mount unanswered past its dead timeout lost it). At every look, from
//!   the signal until every reader read every tree again, the mount must be listed as
//!   tierstore's (so `/readyz` is never 200 while it is missing) and no read may fail.
//! - The mount taken away ([`Run::taken_away`]): `umount -f` while readers read through it,
//!   and its mount point held by a file (the directory set aside), so that no mount can be made
//!   there: `/readyz` must say `not mounted: <mount point>` within [`NOTICED_WITHIN`] and stay not
//!   200 for [`HELD_LOOKS`] looks more; once the directory is back, the mount must come back and
//!   the readers read the tree whole again (komira-ai/tierstore#656: a node that looked at its
//!   mount only at its start answered 200 with no mount, and never mounted again). Without the
//!   hold, the node mounts again at its watch's next look, and a `/readyz` of a second ago could
//!   not tell a node that noticed from one that never looks.
//! - A start whose mount cannot be made ([`Run::unmountable`]): a second node, after the first
//!   stopped, whose mount point is [`UNMOUNTABLE`], a directory of root's on every Mac, which no
//!   other account may mount on and the node refuses to try. It must print its start line (its S3
//!   front bound), answer `/readyz` 503 `not mounted: <mount point> (<why>)` at each of
//!   [`UNMOUNTABLE_LOOKS`] looks with the process the check started still running, and stop with
//!   status 0 (komira-ai/tierstore#697: 0.3.226 and 0.3.227 ended such a start with status 1 before
//!   any front was bound, and launchd started them again about once a minute).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::listing::At;
use super::node::{self, Place};
use super::{LOOK_EVERY, NOTICED_WITHIN, Run, TREE_WITHIN};
use crate::mac::Mac;
use crate::tree::{Tree, TreeError};

/// The trees the config update under load mounts: more than the 16 a start makes again at once.
pub(crate) const LOAD_TREES: usize = 20;

/// The files of each of them, and their bytes.
pub(crate) const LOAD_TREE_FILES: usize = 32;
pub(crate) const LOAD_FILE_BYTES: usize = 4096;

/// The readers that read them all.
pub(crate) const LOAD_READERS: usize = 8;

/// How long the upstream holds each answer while the trees are read: every fill is slow.
pub(crate) const UPSTREAM_DELAY: Duration = Duration::from_millis(250);

/// The bound on the readers' reading every tree again after the hand-over.
pub(crate) const LOAD_WITHIN: Duration = Duration::from_secs(300);

/// The passes each reader must end after a hand-over, or after its mount came back: the last
/// of two began after it.
pub(crate) const READ_AGAIN: u64 = 2;

/// The readers of the mount taken away.
pub(crate) const TAKEN_READERS: usize = 2;

/// The looks `/readyz` must stay not 200, once it said the mount is gone, while its mount point
/// is held: more than two looks of tierstore's watch, which looks every 5 seconds.
pub(crate) const HELD_LOOKS: u32 = 12;

/// The times the check takes the mount away and sets its directory aside, before it gives up on
/// finding the mount point free of tierstore's mount (the watch may mount again in between).
const HOLD_TRIES: u32 = 3;

/// The end of the name the mount point's directory is set aside under, beside it.
const AWAY: &str = ".away";

/// The mount point of the start whose mount cannot be made: a directory every Mac has, root's,
/// outside the job's directory. macOS lets an account that is not root mount only on a directory
/// it owns, and tierstore refuses before `mount_nfs` (the mount point is not the mount user's):
/// nothing is mounted there, and the node writes nothing there (it makes a mount point only where
/// there is none).
pub(crate) const UNMOUNTABLE: &str = "/private/var/empty";

/// The directory of the second node's files, below the root.
pub(crate) const UNMOUNTABLE_DIR: &str = "u";

/// The looks at the second node, a second apart: minutes of a process that stays up.
pub(crate) const UNMOUNTABLE_LOOKS: u32 = 180;

/// The `n`th tree of the config update under load.
pub(crate) fn load_tree(n: usize) -> Result<Tree, TreeError> {
    Tree::new(
        &format!("mac-check-load-{n}"),
        LOAD_TREE_FILES,
        LOAD_FILE_BYTES,
    )
}

// What the text of the constants says of them.
const _: () = assert!(LOAD_TREES > 16);
const _: () = assert!(LOAD_TREE_FILES > super::TREE_FILES);
const _: () = assert!(READ_AGAIN >= 2);
const _: () = assert!(HELD_LOOKS as u64 * LOOK_EVERY.as_secs() > 2 * 5);

impl<M: Mac, W: Write> Run<'_, M, W> {
    /// 5: the config update under load (the module's text).
    pub(super) fn update_under_load(&mut self) -> Result<String, String> {
        let layout = self.layout()?.clone();
        self.front()?;
        let mut trees = Vec::with_capacity(LOAD_TREES);
        for n in 0..LOAD_TREES {
            let tree = load_tree(n).map_err(|why| why.to_string())?;
            for (key, bytes) in tree.objects() {
                self.mac.put(&layout.bucket, key, bytes)?;
            }
            trees.push(tree);
        }
        self.mac.slow_upstream(UPSTREAM_DELAY);
        let mut placed = Vec::with_capacity(LOAD_TREES);
        let mut sources = Vec::with_capacity(LOAD_TREES);
        for tree in trees {
            let source = self.next_source();
            let dir = self.below(&layout, &source, &tree)?;
            sources.push(source);
            placed.push((tree, dir));
        }
        self.mac.start_readers(&placed, LOAD_READERS);
        let point = layout.mountpoint.clone();
        let handed = self.update(node::LOADED_BUDGET, |run| run.loaded(&point))?;
        let after = self.mac.reads();
        let began = self.mac.now();
        let reads = loop {
            self.running()?;
            self.loaded(&point)?;
            let reads = self.mac.reads();
            if reads.again_since(&after, READ_AGAIN) {
                break self.mac.stop_readers();
            }
            if self.mac.now() >= began + LOAD_WITHIN {
                return Err(format!(
                    "the readers did not each read every tree again within {}s of the hand-over: {:?} passes, {:?} before it",
                    LOAD_WITHIN.as_secs(),
                    reads.passes,
                    after.passes
                ));
            }
            self.mac.pause(LOOK_EVERY);
        };
        self.mac.slow_upstream(Duration::ZERO);
        let front = self.front()?;
        let (status, body) = self.mac.get(&front, "/readyz")?;
        if status != 200 {
            return Err(format!(
                "/readyz answered {status} {} after the hand-over under load, with the mount in place",
                body.trim_end()
            ));
        }
        for source in &sources {
            self.mac
                .release(&layout.socket, source)
                .map_err(|why| format!("the Release of {}: {why}", source.run))?;
        }
        Ok(format!(
            "{LOAD_TREES} trees of {LOAD_TREE_FILES} files read by {LOAD_READERS} readers, the upstream holding each answer {}ms; {handed}; every reader read every tree again, {} passes, none failed, tierstore's mount at every look",
            UPSTREAM_DELAY.as_millis(),
            reads.total()
        ))
    }

    /// A look under load: tierstore's mount must be at `point`, and no read may have failed.
    fn loaded(&mut self, point: &Path) -> Result<(), String> {
        let at = self.at(point)?;
        if at != At::Ours {
            let front = self.front()?;
            let (status, body) = self.mac.get(&front, "/readyz")?;
            return Err(format!(
                "{} lost tierstore's mount under load: {at}, /readyz {status} {}",
                point.display(),
                body.trim_end()
            ));
        }
        let reads = self.mac.reads();
        match &reads.first_failure {
            None => Ok(()),
            Some(why) => Err(format!(
                "a read through the mount failed under load ({} of {} passes failed): {why}",
                reads.failed,
                reads.total()
            )),
        }
    }

    /// 6: the mount taken away (the module's text).
    pub(super) fn taken_away(&mut self) -> Result<String, String> {
        let layout = self.layout()?.clone();
        let front = self.front()?;
        let tree = self.tree.clone().ok_or("no tree")?;
        let point = layout.mountpoint.clone();
        let shown = point.display().to_string();
        let source = self.next_source();
        let dir = self.below(&layout, &source, &tree)?;
        self.mac.start_readers(&[(tree, dir)], TAKEN_READERS);
        self.hold(&point)?;
        let gone = format!("not mounted: {shown}");
        let began = self.mac.now();
        let noticed = loop {
            self.running()?;
            let (status, body) = self.mac.get(&front, "/readyz")?;
            if status != 200 && body.starts_with(&gone) {
                break format!("{status} {}", body.trim_end());
            }
            if self.mac.now() >= began + NOTICED_WITHIN {
                return Err(format!(
                    "/readyz answered {status} {} for {}s while nothing was mounted at {shown}",
                    body.trim_end(),
                    NOTICED_WITHIN.as_secs()
                ));
            }
            self.mac.pause(LOOK_EVERY);
        };
        let after = (self.mac.now() - began).as_secs();
        for look in 1..=HELD_LOOKS {
            self.mac.pause(LOOK_EVERY);
            self.running()?;
            let (status, body) = self.mac.get(&front, "/readyz")?;
            if status == 200 {
                return Err(format!(
                    "/readyz answered 200 {} at look {look} of {HELD_LOOKS} with {shown} held, after it had answered {noticed}",
                    body.trim_end()
                ));
            }
        }
        self.unhold()?;
        let back = self.back(&point)?;
        let before = self.mac.reads();
        let began = self.mac.now();
        let reads = loop {
            let reads = self.mac.reads();
            if reads.again_since(&before, READ_AGAIN) {
                break self.mac.stop_readers();
            }
            if self.mac.now() >= began + TREE_WITHIN {
                return Err(format!(
                    "the readers did not read the tree whole again within {}s of the mount's return: {:?} passes, {:?} whole since the last that failed; first failure: {}",
                    TREE_WITHIN.as_secs(),
                    reads.passes,
                    reads.clean,
                    reads.first_failure.as_deref().unwrap_or("none")
                ));
            }
            self.mac.pause(LOOK_EVERY);
            self.running()?;
        };
        self.mac
            .release(&layout.socket, &source)
            .map_err(|why| format!("the Release of {}: {why}", source.run))?;
        Ok(format!(
            "umount -f with {TAKEN_READERS} readers reading, the mount point held; /readyz {noticed} after {after}s, not 200 at {HELD_LOOKS} looks more; then {back}; the readers read the tree whole again ({} passes failed while it was gone)",
            reads.failed
        ))
    }

    /// Takes tierstore's mount away from `point` (`umount -f`) and sets the directory aside, then
    /// holds its place with a file, so that no mount can be made there: tried again when the
    /// watch mounted again before the directory was set aside, at most [`HOLD_TRIES`] times.
    fn hold(&mut self, point: &Path) -> Result<(), String> {
        let shown = point.display().to_string();
        let away = format!("{shown}{AWAY}");
        let mut tries = 0;
        loop {
            tries += 1;
            self.must("/sbin/umount", &["-f", &shown])?;
            let moved = self.mac.run("/bin/mv", &[&shown, &away])?;
            if moved.ok() {
                break;
            }
            if tries >= HOLD_TRIES {
                return Err(format!(
                    "{shown} could not be set aside in {HOLD_TRIES} tries: /bin/mv {shown} {away} exited {:?}: {}",
                    moved.code,
                    moved.stderr.trim_end()
                ));
            }
        }
        self.held = Some((point.to_owned(), away));
        self.mac.write(point, b"", 0o600)
    }

    /// The mount point's directory back in its place, when a file holds it.
    pub(super) fn unhold(&mut self) -> Result<(), String> {
        if let Some((point, away)) = self.held.take() {
            let shown = point.display().to_string();
            self.must("/bin/rm", &[&shown])?;
            self.must("/bin/mv", &[&away, &shown])?;
        }
        Ok(())
    }

    /// 9: a start whose mount cannot be made (the module's text).
    pub(super) fn unmountable(&mut self) -> Result<String, String> {
        let dir = self.root.join(UNMOUNTABLE_DIR);
        let upstream = self.mac.upstream();
        let (text, layout) = node::derive(
            self.farm,
            &Place {
                dir: &dir,
                upstream: &upstream,
                ids: self.mac.ids(),
            },
            node::BUDGET,
        )?;
        let point = PathBuf::from(UNMOUNTABLE);
        let (text, layout) = node::with_mount_point(&text, &layout, &point)?;
        let started = self.launch(&text, layout)?;
        // The start says why from its first answer; each look of tierstore's watch sets the
        // reason without the why for as long as its try of the mount takes, then with it.
        let gone = format!("not mounted: {UNMOUNTABLE}");
        let why = format!("{gone} (");
        let mut said = String::new();
        for look in 1..=UNMOUNTABLE_LOOKS {
            if look > 1 {
                self.mac.pause(LOOK_EVERY);
            }
            self.running().map_err(|why| {
                format!("{why} at look {look} of {UNMOUNTABLE_LOOKS}, its mount not made")
            })?;
            let (status, body) = self.mac.get(&started.front, "/readyz")?;
            let body = body.trim_end();
            let with_why = body.starts_with(&why) && body.ends_with(')');
            if status != 503 || !(with_why || (look > 1 && body == gone)) {
                return Err(format!(
                    "/readyz answered {status} {body} at look {look} of {UNMOUNTABLE_LOOKS}, not 503 {why}<why>)"
                ));
            }
            let at = self.at(&point)?;
            if at == At::Ours {
                return Err(format!(
                    "tierstore mounted at {UNMOUNTABLE}, which the job's account may not: {at}"
                ));
            }
            if with_why {
                body.clone_into(&mut said);
            }
        }
        let stopped = self.stop()?;
        Ok(format!(
            "{}; pid {} ran through {UNMOUNTABLE_LOOKS} looks, at each /readyz 503 {said}, or without the why while a look of the watch tried the mount; {stopped}",
            started.line, started.pid
        ))
    }
}

#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod tests;
