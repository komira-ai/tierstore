//! Making room for one request: letting go of the least recently used unused items that hold what
//! it lacks, just enough and a small batch more; and the synchronous whole-request reservation
//! built on it.

use crate::charge::Charge;
use crate::manager::{Manager, Reservation};
use crate::refusal::Refusal;

/// The items [`Manager::make_room`] lets go of beyond what the request lacks.
pub const INLINE_BATCH: usize = 16;

/// What one call of [`Manager::make_room`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RoomResult {
    /// What `held` of each resource the request lacked fell by while items were let go.
    pub freed: Charge,
    /// A resource it could not free enough of before it had examined its cap of items.
    pub capped: bool,
    /// A resource it went round every item of without freeing enough.
    pub nothing_left: bool,
}

impl Manager {
    /// Lets go of unused items to make room for `charge` (not yet written).
    pub fn make_room(&self, _charge: &Charge) -> RoomResult {
        todo!()
    }

    /// Reserves the whole of `charge`, making room first (not yet written).
    ///
    /// # Errors
    ///
    /// A [`Refusal`] with the numbers.
    pub fn reserve(&self, _charge: &Charge) -> Result<Reservation, Refusal> {
        todo!()
    }
}
