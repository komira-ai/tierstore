//! The last steps of a fill of an object, whoever read its bytes: the fill's own task
//! (`fill`) or the read of the S3 front whose body it copied (`tee`).

use std::sync::Arc;

use super::fill::{Filled, Published, Reserved, Staged, Stop};
use super::layout::{Name, Sidecar};
use super::metrics::bump;
use super::{Inner, locked};

impl Inner {
    /// Puts the whole, checked file `staged` in the cache as `sidecar` says: links it, puts it in
    /// the index, drops it again if a delete marked the fill, and gives back the room `reservation`
    /// held. The last steps of every fill of an object, whoever read its bytes.
    pub(super) async fn settle(
        self: &Arc<Self>,
        staged: &Staged,
        name: &Name,
        sidecar: &Sidecar,
        generation: u64,
        reservation: Reserved,
    ) -> Result<Filled, Stop> {
        let fresh = match self.commit(staged, name, sidecar, generation).await? {
            Published::New => true,
            Published::Existed => false,
            Published::Lost => return Err(Stop::Lost),
        };
        #[cfg(test)]
        self.trace_after_publish();
        if !self.owns(generation) {
            if fresh {
                self.remove_linked(&name.hex);
            }
            return Err(Stop::Lost);
        }
        let checked = Some(self.clock.now());
        let kept = (sidecar.size, sidecar.tag.clone(), sidecar.modified);
        locked(&self.index).insert_from(&name.hex, kept, checked, sidecar.origin);
        self.retire_partial(&name.hex);
        // A delete that came while the object was being read marked this fill: what it read is
        // gone from the upstream, so it is not kept (the mark is looked for after the entry is
        // in the index; see `forget`).
        if self.is_invalidated(&name.hex) {
            self.drop_entry(&name.hex);
            return Err(Stop::Invalidated);
        }
        drop(reservation);
        if fresh {
            bump(&self.counters.fills);
        }
        self.relieve().await;
        Ok(Filled::Kept)
    }
}
