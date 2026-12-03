//! Which answers of a running instance a start that finds the lock of the mount held asks again.

use std::path::PathBuf;

use super::again;
use crate::server::cli::HandingError;
use crate::server::handoff::HandoffError;

/// Asserts that a refusal and an answer that did not come in time are asked again, and that every
/// other failure of the hand-off ends the start as before: other addresses than the settings
/// name, an answer outside the protocol, a system error, and a failure that is not the
/// hand-off's. Catches a start that waits for ever on an instance it can never take from, or one
/// that gives up on an instance that is only busy.
#[test]
fn a_busy_or_slow_instance_is_asked_again_and_nothing_else_is() {
    let refused = HandingError::Handoff(HandoffError::Refused("busy".to_owned()));
    let slow = HandingError::Handoff(HandoffError::Timeout(PathBuf::from("/h.sock")));
    assert!(again(&refused));
    assert!(again(&slow));
    let mismatch = HandingError::Handoff(HandoffError::Mismatch {
        offered: Vec::new(),
        wanted: Vec::new(),
    });
    let protocol = HandingError::Handoff(HandoffError::Protocol("x"));
    let io = HandingError::Sockets(std::io::Error::other("x"));
    for other in [mismatch, protocol, io] {
        assert!(!again(&other), "{other}");
    }
}
