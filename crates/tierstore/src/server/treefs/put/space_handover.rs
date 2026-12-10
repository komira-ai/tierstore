//! What the put directory hands its successor at a hand-over, and what the successor takes over.

use std::collections::BTreeMap;

use super::super::carry::{Handed, HeldDir};
use super::super::names::PutDir;
use super::{PutSpace, dir_ino, parent_of};
use crate::server::treefs::locked;

impl PutSpace {
    /// What a successor is handed: the directories the kernel holds, with the lookups of each
    /// where known, and the opens it holds, with the number of the staged file of each.
    pub(in crate::server) fn handed(&self) -> Handed {
        let state = locked(&self.state);
        let dirs = state
            .dirs
            .values()
            .map(|dir| HeldDir {
                lookups: dir.lookups,
                made: dir.made,
                path: dir.path.clone(),
            })
            .collect();
        let of_handle: BTreeMap<u64, u64> = self
            .store
            .open_handles()
            .into_iter()
            .map(|(handle, id)| (handle.0, id))
            .collect();
        let opens = state
            .handles
            .iter()
            .filter_map(|(fh, handle)| Some((*fh, *of_handle.get(&handle.0)?)))
            .collect();
        Handed { dirs, opens }
    }

    /// Takes over what the process before handed over (see [`PutSpace::handed`]). An open whose
    /// file is no longer staged is left out. Without a hand-over (`None`: a start after a crash),
    /// the directories of the store's names and those above them are known, with their lookups
    /// unknown, so that a directory the kernel holds that has a name is found again. Each is
    /// counted as named now. Every directory is told of whatever the budget; a table left above
    /// its high mark is then trimmed to its low mark (`space_dirs.rs`).
    pub(in crate::server) fn take_over(&self, handed: Option<Handed>) {
        self.adopt(handed);
        self.trim_taken_over();
    }

    /// Tells of the directories and adopts the opens of `handed` (see [`PutSpace::take_over`]).
    fn adopt(&self, handed: Option<Handed>) {
        let now = self.clock.now();
        let mut state = locked(&self.state);
        let Some(Handed { dirs, opens }) = handed else {
            for dir in self.store.dirs() {
                let mut path = dir.as_str();
                while !path.is_empty() {
                    let ino = dir_ino(path);
                    let told = || self.told(ino, path.to_owned(), (None, false), now);
                    let dir = state.dirs.entry(ino).or_insert_with(told);
                    self.name(dir, now);
                    path = parent_of(path);
                }
            }
            return;
        };
        for HeldDir {
            lookups,
            made,
            path,
        } in dirs
        {
            if path.is_empty() || PutDir::parse(&path).is_err() {
                continue;
            }
            let ino = dir_ino(&path);
            let dir = self.told(ino, path, (lookups, made), now);
            let _ = state.dirs.insert(ino, dir);
        }
        for (fh, id) in opens {
            if let Ok(handle) = self.store.adopt(id) {
                let _ = state.handles.insert(fh, handle);
            }
        }
    }
}
