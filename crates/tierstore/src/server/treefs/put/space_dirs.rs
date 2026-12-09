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
//!   above its high mark (`PUT_DIRS_HIGH_PERCENT` of `MOST_PUT_DIRS`, `bounds.rs`): the sweep walks
//!   the table from the least recently named on, as far as it must, and lets go of those that may
//!   go until the table is at its low mark (`PUT_DIRS_LOW_PERCENT`), so that a job start finds
//!   room;
//! - it is the least recently named directory that may go, and a new directory finds the table at
//!   its bound (`MOST_PUT_DIRS`): the backstop of a burst between two sweeps.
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

use super::super::bounds::{PUT_DIRS_HIGH_PERCENT, PUT_DIRS_LOW_PERCENT};
use super::{Dir, PutSpace, State, parent_of};
use crate::server::treefs::locked;

/// The most directories a new directory at the bound looks at, the least recently named first,
/// for one that may go. One that may not go is counted as named now, so the next looks past it.
pub(super) const MOST_LOOKED_AT: usize = 64;

/// The high and low marks of a table of `most` directories ([`PUT_DIRS_HIGH_PERCENT`] and
/// [`PUT_DIRS_LOW_PERCENT`] of it, rounded down).
pub(super) fn marks(most: usize) -> (usize, usize) {
    (
        most * PUT_DIRS_HIGH_PERCENT / 100,
        most * PUT_DIRS_LOW_PERCENT / 100,
    )
}

/// What a sweep's trim of a table above its high mark did.
#[derive(Debug, Default)]
struct Trim {
    /// The directories it let go of.
    gone: u64,
    /// When it walked the whole table and stayed above the low mark: the directories it found
    /// that may not go.
    short: Option<u64>,
}

/// When a request last named a directory.
#[derive(Clone, Copy, Debug)]
pub(super) struct Used {
    /// The count of `State::ticks` then: the order of the namings.
    tick: u64,
    /// The time then, in milliseconds since the epoch.
    ms: u64,
}

impl State {
    /// Notes that a request names the directory `ino`; at `ms`, or with the time of its last naming
    /// kept when none.
    pub(super) fn touch(&mut self, ino: u64, ms: Option<u64>) {
        self.ticks += 1;
        let before = self.used.get(&ino).copied();
        let used = Used {
            tick: self.ticks,
            ms: ms.or(before.map(|used| used.ms)).unwrap_or_default(),
        };
        if let Some(before) = before {
            let _ = self.by_use.remove(&(before.tick, ino));
        }
        let _ = self.used.insert(ino, used);
        let _ = self.by_use.insert((used.tick, ino));
    }

    /// Takes the directory `ino` out of the table.
    pub(super) fn remove_dir(&mut self, ino: u64) {
        let _ = self.dirs.remove(&ino);
        let used = self.used.remove(&ino);
        let _ = used.map(|used| self.by_use.remove(&(used.tick, ino)));
    }
}

impl PutSpace {
    /// Whether the directory `dir` may go while the kernel holds it (see the module).
    pub(super) fn may_let_go(&self, dir: &Dir) -> bool {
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
    fn try_let_go(&self, state: &mut State, ino: u64, now: u64) -> bool {
        let gone = state
            .dirs
            .get(&ino)
            .filter(|dir| self.may_let_go(dir))
            .map(|dir| (dir.path.clone(), dir.lookups, dir.made));
        let Some((path, lookups, made)) = gone else {
            return false;
        };
        state.remove_dir(ino);
        state.let_go.note(ino, (&path, lookups, made), now);
        true
    }

    /// Lets go of the least recently named directory that may go, for a new one at the bound:
    /// whether one went.
    pub(super) fn make_room(&self, state: &mut State, now: u64) -> bool {
        let oldest: Vec<u64> = state
            .by_use
            .iter()
            .take(MOST_LOOKED_AT)
            .map(|&(_, ino)| ino)
            .collect();
        for ino in oldest {
            if self.try_let_go(state, ino, now) {
                state.dirs_let_go_full += 1;
                return true;
            }
            state.touch(ino, None);
        }
        false
    }

    /// Lets go of the least recently named directories that may go, at `now`, while the table is
    /// above its low mark, when it is above its high mark (see the module).
    fn trim(&self, state: &mut State, now: u64) -> Trim {
        let (high, low) = marks(state.most_dirs);
        let mut trim = Trim::default();
        if state.dirs.len() <= high {
            return trim;
        }
        let oldest: Vec<u64> = state.by_use.iter().map(|&(_, ino)| ino).collect();
        let mut oldest = oldest.into_iter();
        let mut kept = 0_u64;
        while state.dirs.len() > low {
            let Some(ino) = oldest.next() else {
                trim.short = Some(kept);
                break;
            };
            if self.try_let_go(state, ino, now) {
                trim.gone += 1;
            } else {
                kept += 1;
            }
        }
        trim
    }

    /// Tells of the directory `ino` again, as the record of those let go of kept it, at `now`:
    /// whether the record had it. At the bound it first lets go of another that may go; when none
    /// may, the table holds one more than its bound, a directory the record held (so the two hold
    /// no more than their bounds together).
    pub(super) fn recall(&self, state: &mut State, ino: u64, now: u64) -> bool {
        let Some(gone) = state.let_go.take(ino) else {
            return false;
        };
        if state.dirs.len() >= state.most_dirs {
            let _ = self.make_room(state, now);
        }
        let dir = Dir {
            path: gone.path.into(),
            lookups: gone.lookups,
            made: gone.made,
        };
        let _ = state.dirs.insert(ino, dir);
        state.touch(ino, Some(now));
        state.dirs_recalled += 1;
        true
    }

    /// Lets go of the directories no request named for the stage TTL that may go, then, above the
    /// high mark, of the least recently named that may go down to the low mark, forgets those let
    /// go of `LET_GO_KEPT` (`let_go.rs`) before, and says what changed since the sweep before (and,
    /// when the trim stayed above the low mark, how many directories may not go).
    pub(super) fn sweep_dirs(&self) {
        let now = self.clock.now();
        let ttl = super::millis(self.store.settings.stage_ttl);
        let mut state = locked(&self.state);
        let idle: Vec<u64> = state
            .used
            .iter()
            .filter(|(_, used)| now.saturating_sub(used.ms) >= ttl)
            .map(|(ino, _)| *ino)
            .collect();
        let mut idle_gone = 0_u64;
        for ino in idle {
            if self.try_let_go(&mut state, ino, now) {
                idle_gone += 1;
            }
        }
        let trim = self.trim(&mut state, now);
        let _ = state.let_go.expire(now);
        let full_gone = state.dirs_let_go_full - state.dirs_said_full;
        state.dirs_said_full = state.dirs_let_go_full;
        let recalled = state.dirs_recalled - state.dirs_said_recalled;
        state.dirs_said_recalled = state.dirs_recalled;
        let forgotten = state.let_go.forgotten() - state.dirs_said_forgotten;
        state.dirs_said_forgotten = state.let_go.forgotten();
        let (held, most, kept) = (state.dirs.len(), state.most_dirs, state.let_go.gauge().held);
        drop(state);
        let (high, low) = marks(most);
        let trimmed = trim.gone;
        let short = trim.short.map_or_else(String::new, |stuck| {
            format!(", above its low mark as {stuck} it holds may not go")
        });
        if idle_gone > 0
            || trimmed > 0
            || trim.short.is_some()
            || full_gone > 0
            || recalled > 0
            || forgotten > 0
        {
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
