//! The directories the kernel was told of that the put directory lets go of without a FORGET.
//!
//! The kernel sends a FORGET for a directory only when it evicts it, which a node with free memory
//! may never do, so the table of the directories told of would only grow, at the rate of job starts,
//! until its bound refused every new job's directory. So the table lets go of a directory the
//! kernel may still hold when one of these is true:
//!
//! - it is the least recently named directory that may go, and a new directory finds the table at
//!   its bound (`MOST_PUT_DIRS`, `bounds.rs`);
//! - no request named it for the stage TTL (`fs.put.stage_ttl_secs`, longer than any job), at a
//!   sweep.
//!
//! A directory may go only when its answer stays the same once it is gone ([`PutSpace::may_let_go`]):
//! it is at or under a prefix and not the prefix itself, no name of the store is at or below it,
//! and if `mkdir` made it, the directory above it holds no file (so that a lookup of it is still a
//! directory). Such a directory is a directory because of its path alone, and its inode number is a
//! hash of its path, so a lookup of it after it went tells of it again under the number it had (as
//! for any directory, two paths of one number are refused with `EIO` only while both are held). A
//! request by its number alone (what the kernel holds: an open directory, a working directory, the
//! root of a bind mount) is `ESTALE` until a lookup of its path; the kernel looks the path up again
//! for a path walk that finds `ESTALE`, as for a directory a process before this one was asked for.
//! A request names a directory when it looks it up or asks by its number, so the one a running job
//! uses is the last to go.
//!
//! What a directory let go of loses, until the kernel forgets it or a later bound or sweep takes it
//! again: the lookups counted on it (told of again, it counts from the lookup that found it, so the
//! kernel's FORGET of the lookups it held before lets it go, and a request by its number alone is
//! `ESTALE` again until the next lookup of its path), and that `mkdir` made it (a lookup of it is a
//! directory while the directory above it holds no file; once that directory holds one, the name
//! is not there, and a `mkdir` of it makes it again).

use super::{Dir, PutSpace, State, parent_of};
use crate::server::treefs::locked;

/// The most directories a new directory at the bound looks at, the least recently named first,
/// for one that may go. One that may not go is counted as named now, so the next looks past it.
const MOST_LOOKED_AT: usize = 64;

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

    /// Lets go of the least recently named directory that may go, for a new one at the bound:
    /// whether one went.
    pub(super) fn make_room(&self, state: &mut State) -> bool {
        let oldest: Vec<u64> = state
            .by_use
            .iter()
            .take(MOST_LOOKED_AT)
            .map(|&(_, ino)| ino)
            .collect();
        for ino in oldest {
            let goes = state.dirs.get(&ino).is_some_and(|dir| self.may_let_go(dir));
            if goes {
                state.remove_dir(ino);
                state.dirs_let_go_full += 1;
                return true;
            }
            state.touch(ino, None);
        }
        false
    }

    /// Lets go of the directories no request named for the stage TTL that may go, and says what
    /// went since the sweep before, at the bound and here.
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
            let goes = state.dirs.get(&ino).is_some_and(|dir| self.may_let_go(dir));
            if goes {
                state.remove_dir(ino);
                idle_gone += 1;
            }
        }
        state.dirs_let_go_idle += idle_gone;
        let full_gone = state.dirs_let_go_full - state.dirs_said_full;
        state.dirs_said_full = state.dirs_let_go_full;
        let (held, most) = (state.dirs.len(), state.most_dirs);
        drop(state);
        if idle_gone > 0 || full_gone > 0 {
            tracing::info!(
                "tierstore fs: the put directory let go of {idle_gone} directories the kernel \
                 holds and no request named for the stage TTL, and {full_gone} at its bound of \
                 {most}, since the last sweep: it holds {held}"
            );
        }
    }
}
