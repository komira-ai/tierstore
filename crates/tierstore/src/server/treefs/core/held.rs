//! What the core tells the control socket of the holders of the cache's read path
//! (`control.rs`, `holders`; `local_cache/served/holders.rs`).

use crate::server::local_cache::served::{HoldersList, Most};

use super::Core;

impl Core {
    /// The holders of the groups of the cache's read path and what they hold, bounded by `most`.
    pub(in crate::server::treefs) fn holders(&self, most: Most) -> HoldersList {
        self.fills.holders(most)
    }
}
