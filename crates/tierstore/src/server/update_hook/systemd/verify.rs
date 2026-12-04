//! `verify`: observes that the staged release serves, and records it; before the commit, a new
//! instance whose cache is still read-only defers it ([`writable`]). On a node with a mount
//! provider, the new instance, once it is the cache's writer, must also pass the mount check
//! ([`mount_check`]): its provider prepares, mounts and releases the two trees of the check, and
//! every file of them reads back right.

use super::super::PUBLIC_PORT;
use super::super::look::{verified, writable};
use super::super::mount_check::{self, Read};
use super::super::params::Params;
use super::super::ports::UnitState;
use super::super::record::{Marker, Record};
use super::super::report::{Done, Reason};
use super::{Ctx, next_of, unit_name};

/// The `verify` step: before the commit, `next` must be active and serve the target version as the
/// cache's writer (the step is deferred while it activates or its cache is read-only) and pass the
/// mount check on a node with a mount provider, and `verified` is recorded; after the commit, the
/// version alone is observed.
pub(super) fn verify(c: &Ctx<'_, '_>, params: &Params, record: &Record) -> Result<Done, Done> {
    let target = &params.target_version;
    // After the commit, `verify` watches the promotion: the build, and nothing of the units. The
    // old instance may still drain, after `cleanup`, and answer `/readyz` with 503 on the sockets
    // the two share: a look it answers is no verdict, and hostkeeper asks again.
    if record.committed() {
        let mode = c
            .look()
            .observed(target)
            .map_err(|done| not_ready_yet(done, &format!("port {PUBLIC_PORT}"), params))?;
        return Ok(verified(mode, target));
    }
    if !record.updating || !record.has(Marker::Swapped) {
        return Err(Done::fail(
            Reason::OutOfOrder,
            "verify follows a cutover that succeeded",
        ));
    }
    let next = next_of(record)?;
    let state = c.ports.units.state(next)?;
    match state {
        UnitState::Active => {}
        // The new instance waits for the cache lock the old one holds until the old one drains:
        // hostkeeper asks again, and ends the deferrals itself at `verify_deadline_secs`.
        UnitState::Activating => {
            return Err(Done::deferred(
                Reason::NotReady,
                format!("{} is still activating", unit_name(next)),
                params.verify_retry_secs,
            ));
        }
        other => {
            return Err(Done::fail(
                Reason::NotReady,
                format!("{} is {other:?}, not active", unit_name(next)),
            ));
        }
    }
    let observed = c
        .look()
        .observed(target)
        .map_err(|done| not_ready_yet(done, &unit_name(next), params))?;
    // Before the commit the new instance must be the cache's writer: until it is, the node's jobs
    // cannot fill their trees and their calls of the mount provider wait, and the node stays in
    // its update.
    let mode = writable(observed, &unit_name(next), params.verify_retry_secs)?;
    // The writer answers the mount provider's calls: the provider must now do its job.
    let mounted = mount_check::on_node(c.ports.host, c.ports.provider, params, Read::Mount)?;
    // `verified` follows its act: everything above was observed.
    if !record.has(Marker::Verified) {
        c.save(&record.with(Marker::Verified))?;
    }
    Ok(verified(mode, target).led_by(mounted))
}

/// `done` deferred when it is a look at `/readyz` that was not answered ready, so that hostkeeper
/// asks again (`verify_retry_secs`) and ends the deferrals itself at `verify_deadline_secs`: `what`
/// does not answer it yet. Any other failure is `done` as it is.
fn not_ready_yet(done: Done, what: &str, params: &Params) -> Done {
    if done.report.reason == Some(Reason::NotReady) {
        Done::deferred(
            Reason::NotReady,
            format!("{what} does not answer /readyz yet"),
            params.verify_retry_secs,
        )
    } else {
        done
    }
}
