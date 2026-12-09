//! The marks of the read path's evictor ([`stack`](super::stack)): a pass that finds `packs-v2/`
//! taking more than [`START_TENTHS`] tenths (90 percent) of its budget lets go of the entries
//! nothing uses (closed entries, then whole unheld open ones, least recently used first) until it
//! takes at most [`STOP_TENTHS`] tenths (80 percent), so the fills between two passes find room
//! under the budget. The cells of held entries are punched only past the budget itself: an entry
//! a mount or a read holds is in use.

/// The tenths of the budget past which a pass lets go of the entries nothing uses.
pub(crate) const START_TENTHS: u64 = 9;

/// The tenths of the budget a pass past [`START_TENTHS`] lets those entries go down to.
pub(crate) const STOP_TENTHS: u64 = 8;

/// What a pass brings the entries nothing uses down to, in a store that takes `used` bytes of
/// `budget`: [`STOP_TENTHS`] of the budget once `used` is past [`START_TENTHS`] of it, and the
/// budget while it is not (a store within it has nothing to let go of).
pub(crate) fn unused_target(budget: u64, used: u64) -> u64 {
    if used > tenths(budget, START_TENTHS) {
        tenths(budget, STOP_TENTHS)
    } else {
        budget
    }
}

/// `n` tenths of `bytes`, rounded down, with no overflow for any `bytes` (`n` is at most 10).
fn tenths(bytes: u64, n: u64) -> u64 {
    bytes / 10 * n + bytes % 10 * n / 10
}
