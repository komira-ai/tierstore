//! What the outbox writes to its directory besides records: the next lane files, the floor, and
//! the removal of the lane files whose records are all below it (`docs/design/ack-levels.md` 6.5).
//!
//! A settling makes them under the disk lock, `Shared::disk`, which the loss of the cache lock
//! takes too ([`Shared::take_loss`]): a settling checks the loss under it and then writes, so once
//! the outbox has taken the loss nothing is written and no lane file removed, whether the
//! settling began before the loss or after it. A settling runs on a blocking thread, so without
//! that lock one that passed its check before the loss could write its floor after it, into a
//! directory the process that takes the lock may be replaying already.

use std::io;

use super::Shared;
use crate::server::outbox::files::LaneName;
use crate::server::outbox::{floor, lock};

impl Shared {
    /// Writes `floor` when it is above the one on the disk, and removes the lane files that lanes
    /// moved off, that no read holds and whose records are all below it. Called by a settling,
    /// under the disk lock, once it checked the loss.
    pub(super) fn write_down(&self, floor: u64) -> io::Result<()> {
        if floor > self.state().floor {
            self.files.write_floor(&floor::encode(floor))?;
            self.state().floor = floor;
        }
        let doomed: Vec<LaneName> = {
            let mut state = self.state();
            let floor = state.floor;
            let doomed: Vec<LaneName> = state
                .files
                .iter()
                .filter(|(_, f)| f.left && !f.kept && f.readers == 0 && f.max_seq < floor)
                .map(|(name, _)| *name)
                .collect();
            for name in &doomed {
                state.files.remove(name);
            }
            doomed
        };
        for name in &doomed {
            self.files.remove(*name)?;
        }
        if !doomed.is_empty() {
            self.files.sync_dir()?;
        }
        Ok(())
    }

    /// Takes the loss of the cache lock: from its return no settling writes or removes anything.
    /// Waits for a settling in flight, which ends first.
    pub(super) fn take_loss(&self) {
        let _disk = lock(&self.disk);
        self.state().lost = true;
    }
}
