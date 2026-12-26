//! The directories the kernel was told of that the put directory lets go of without a FORGET.
//!
//! The kernel sends a FORGET for a directory only when it evicts it, which a node with free memory
//! may never do, so the table of the directories told of would only grow, at the rate of job starts,
//! until its bound refused every new job's directory. So the table lets go of a directory the
//! kernel may still hold when one of these is true:
//!
//! - no request named it for the stage TTL (`fs.put.stage_ttl_secs`, longer than any job), at a
//!   sweep;
//! - it is among the least recently named directories that may go, and a sweep finds the table
//!   above its high mark (`PUT_DIRS_HIGH_PERCENT` of its bound, `bounds.rs`), or a hand-over
//!   left it there: the resource manager's sweep (`limits.rs`) walks its list from where its last
//!   pass stopped, in the order of the namings, as far as its cap of a pass, and lets go of those
//!   that may go until the table is at its low mark (`PUT_DIRS_LOW_PERCENT`), so that a job start
//!   finds room;
//! - it is among the first that may go on the manager's list from where its last pass stopped
//!   (round to the oldest once it reaches the most recently named), and a new directory finds the
//!   table at its bound (the process's, `limits.rs`): the backstop of a burst between two sweeps, which lets
//!   go of one and a small batch more.
//!
//! The sweep and the room-making ask about every directory in use they meet (up to the manager's
//! cap of a pass, the next going on from there), and name none of them: a directory in use keeps
//! the place its last request gave it, so once it may go it is among the first to go.
//!
//! A directory may go only when its answer stays the same once it is gone ([`PutSpace::may_let_go`]):
//! it is at or under a prefix and not the prefix itself, no name of the store is at or below it,
//! and if `mkdir` made it, the directory above it holds no file (so that a lookup of it is still a
//! directory). Such a directory is a directory because of its path alone, and its inode number is a
//! hash of its path, so a lookup of it after it went tells of it again under the number it had (as
//! for any directory, two paths of one number are refused with `EIO` only while both are held). A
//! request by its number alone (what the kernel holds: the root of a job's bind mount, an open
//! directory, a working directory) finds it in the record of the directories let go of
//! (`let_go.rs`), which keeps its path, its lookups and whether `mkdir` made it, and tells of it
//! again as it was: a job that holds its directory and writes nothing for hours is answered as if
//! it had never gone. A lookup of its path takes it back from the record the same way, and a FORGET
//! of it while it is there is counted there. Only a directory the record forgot (48 hours after it
//! was let go of, or past the record's bound) is `ESTALE` to a request by its number alone, until a
//! lookup of its path; the kernel looks the path up again for a path walk that finds `ESTALE`. A
//! request names a directory when it looks it up or asks by its number, so the one a running job
//! uses is the last to go.

use std::sync::MutexGuard;

use super::super::bounds::{PUT_DIRS_HIGH_PERCENT, PUT_DIRS_LOW_PERCENT};
use super::{Dir, PutSpace, State, parent_of};
use crate::server::treefs::locked;

/// The high and low marks of a table of `most` directories ([`PUT_DIRS_HIGH_PERCENT`] and
/// [`PUT_DIRS_LOW_PERCENT`] of it, rounded down): the manager's marks of 900 and 800 thousandths
/// of its budget, as counts of directories. Worked out without overflow for any `most`.
pub(super) fn marks(most: usize) -> (usize, usize) {
    let percent = |part: usize| most / 100 * part + most % 100 * part / 100;
    (
        percent(PUT_DIRS_HIGH_PERCENT),
        percent(PUT_DIRS_LOW_PERCENT),
    )
}

impl PutSpace {
    /// Whether the directory `dir` may go while the kernel holds it (see the module).
    pub(super) fn may_let_go(&self, dir: &Dir) -> bool {
        #[cfg(test)]
        let _ = self
            .limits
            .asked
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let path = dir.path.as_str();
        let prefix = self
            .store
            .settings
            .prefixes
            .iter()
            .any(|prefix| prefix.strip_suffix('/') == Some(path));
        let kept = self.under(path).is_none()
            || prefix
            || self.store.holds_under(path)
            || (dir.made && self.store.holds(parent_of(path)));
        !kept
    }

    /// Lets go of the directory `ino` at `now` if it may go, keeping it in the record of those let
    /// go of: whether it went.
    pub(super) fn try_let_go(&self, state: &mut State, ino: u64, now: u64) -> bool {
        let gone = state
            .dirs
            .get(&ino)
            .filter(|dir| self.may_let_go(dir))
            .map(|dir| (dir.path.clone(), dir.lookups, dir.made));
        let Some((path, lookups, made)) = gone else {
            return false;
        };
        let _ = state.dirs.remove(&ino);
        state.let_go.note(ino, (&path, lookups, made), now);
        true
    }

    /// Tells of the directory `ino` again, as the record of those let go of kept it, at `now`, if
    /// the record has it. At the bound it first has the manager make room, letting go of others
    /// that may go, with the lock dropped (`limits.rs`); when none may, the table holds one more
    /// than its bound, a directory the record held (so the two hold no more than their bounds
    /// together).
    pub(super) fn recall<'a>(
        &'a self,
        mut state: MutexGuard<'a, State>,
        ino: u64,
        now: u64,
    ) -> MutexGuard<'a, State> {
        if !state.let_go.has(ino) {
            return state;
        }
        if self.full() {
            drop(state);
            self.make_room_for_one();
            state = locked(&self.state);
        }
        // Another request may have taken it back while the lock was dropped.
        let gone = state.let_go.take(ino);
        let dir = gone.map(|gone| self.told(ino, gone.path.into(), (gone.lookups, gone.made), now));
        state.dirs_recalled += u64::from(dir.is_some());
        state.dirs.extend(dir.map(|dir| (ino, dir)));
        state
    }

    /// After a hand-over that left the table above its high mark (every directory handed over is
    /// told of, whatever the budget, as the node must start), has the manager let go of the least
    /// recently named that may go down to the low mark, as a sweep would, and says so.
    pub(super) fn trim_taken_over(&self) {
        let took = locked(&self.state).dirs.len();
        let trimmed = self.sweep_limits();
        if trimmed > 0 {
            let most = usize::try_from(self.most_dirs()).unwrap_or(usize::MAX);
            let (high, low) = marks(most);
            let held = locked(&self.state).dirs.len();
            tracing::info!(
                "tierstore fs: the put directory took over {took} directories, above its high \
                 mark of {high}, and let go of {trimmed} of the least recently named that may go \
                 down to its low mark of {low}: it holds {held}"
            );
        }
    }

    /// Lets go of the directories no request named for the stage TTL that may go, then, above the
    /// high mark, has the manager let go of the least recently named that may go down to the low
    /// mark, forgets those let go of `LET_GO_KEPT` (`let_go.rs`) before, and says what changed
    /// since the sweep before (and, when the table stayed above the low mark, how many directories
    /// it holds, none of which may go).
    pub(super) fn sweep_dirs(&self) {
        let now = self.clock.now();
        let ttl = super::millis(self.store.settings.stage_ttl);
        let mut state = locked(&self.state);
        let idle: Vec<u64> = state
            .dirs
            .iter()
            .filter(|(_, dir)| now.saturating_sub(dir.ms) >= ttl)
            .map(|(ino, _)| *ino)
            .collect();
        let mut idle_gone = 0_u64;
        for ino in idle {
            if self.try_let_go(&mut state, ino, now) {
                idle_gone += 1;
            }
        }
        let before = state.dirs.len();
        drop(state);
        let most = usize::try_from(self.most_dirs()).unwrap_or(usize::MAX);
        let (high, low) = marks(most);
        let trimmed = self.sweep_limits();
        let mut state = locked(&self.state);
        let _ = state.let_go.expire(now);
        let full_gone = state.dirs_let_go_full - state.dirs_said_full;
        state.dirs_said_full = state.dirs_let_go_full;
        let recalled = state.dirs_recalled - state.dirs_said_recalled;
        state.dirs_said_recalled = state.dirs_recalled;
        let forgotten = state.let_go.forgotten() - state.dirs_said_forgotten;
        state.dirs_said_forgotten = state.let_go.forgotten();
        let (held, kept) = (state.dirs.len(), state.let_go.held());
        drop(state);
        let stuck = (before > high && held > low).then_some(held);
        let short = stuck.map_or_else(String::new, |stuck| {
            format!(", above its low mark as {stuck} it holds may not go")
        });
        let changed = idle_gone + trimmed + full_gone + recalled + forgotten;
        if changed > 0 || stuck.is_some() {
            tracing::info!(
                "tierstore fs: the put directory let go of {idle_gone} directories the kernel \
                 holds and no request named for the stage TTL, {trimmed} of the least recently \
                 named above its high mark of {high} down to its low mark of {low}, and \
                 {full_gone} at its bound of {most}, told of {recalled} again that a request \
                 named, and forgot {forgotten} it had let go of, since the last sweep: it holds \
                 {held}{short} and keeps {kept} let go of"
            );
        }
    }
}
