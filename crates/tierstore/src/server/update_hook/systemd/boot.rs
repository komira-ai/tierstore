//! `uninstall` and `restore`: the steps that need no update in flight.

use super::super::params::Params;
use super::super::ports::{Instance, UnitState};
use super::super::record::{Marker, Record};
use super::super::report::Done;
use super::cleanup::finish;
use super::{Ctx, unit_name};

/// Stops both instances, removes both markers and the copy of the binary the units run. The data
/// directory, the configuration and the record directory stay; the record says nothing is in
/// flight and nothing serves.
pub(super) fn uninstall(c: &Ctx<'_, '_>) -> Result<Done, Done> {
    for instance in Instance::ALL {
        c.ports.units.stop(instance)?;
    }
    for instance in Instance::ALL {
        c.ports.markers.clear(instance)?;
    }
    c.ports.host.remove_binary()?;
    c.save(&Record::idle(None))?;
    Ok(Done::ok(
        "tierstore@a and tierstore@b are stopped, their markers and binary removed",
    ))
}

/// The boot step: the instance the record names runs, and the markers say so. An update that
/// swapped names `next`; every other record names `live`. Before that instance is started, the
/// binary of the release `current` names (the params' staged release, at boot) is put where the
/// units run it, as `cutover` and `rollback` leave it. A first install that crashed before
/// `swapped` has no `live`: restore records nothing and touches nothing, and an instance that
/// systemd started by itself is left to the rollback of the update in flight.
///
/// Both instances are enabled and start by themselves at boot (the later one takes the sockets of
/// the earlier one, so one serves in the end), and a unit that systemd restarts runs the binary of
/// `current`, so no step is needed to make the right one run: this step makes the record and the
/// markers say what runs, and never stops the instance that serves. hostkeeper runs it at every
/// start of its own, not only after a reboot, so it may also find the old instance of a finished
/// hand-over still draining beside the new one.
///
/// - The instance the record names runs: the other, if it runs, drains and ends by itself and
///   loses only its marker.
/// - The record names the instance that does not run, the other one serves (it is active or
///   activating), and no update is in flight: the other one is the one that serves. The record is
///   saved with the letters exchanged (`live` is the instance that runs), the markers follow, and
///   nothing is stopped.
/// - The same, with an update in flight that `cleanup` has not committed (whether or not its
///   `cutover` saved a marker: a `cutover` that ended before it saved `swapped` may have started
///   `next`): the record, the markers and the units are left as they are. The update's own steps
///   (`cutover` again, or `rollback`, which starts the instance the record names as `live` and
///   has it take the sockets) decide, and a record with its letters exchanged would send a
///   `rollback` to the instance that runs the staged release.
/// - The other one only drains (deactivating) and the record names no update in flight, or
///   neither runs: the instance the record names is started.
///
/// A record whose update is committed and still in flight (a `cleanup` that ended before it
/// finished, or one of an earlier release that gave up while the old instance drained) is
/// finished here, as `cleanup` finishes it; the instance it names as `next` is started, and the
/// old instance, if it runs, is not stopped.
pub(super) fn restore(
    c: &Ctx<'_, '_>,
    params: &Params,
    record: Option<&Record>,
) -> Result<Done, Done> {
    let Some((record, mut desired)) = record.and_then(|record| {
        let desired = if record.updating && record.has(Marker::Swapped) {
            record.next
        } else {
            record.live
        };
        desired.map(|desired| (record, desired))
    }) else {
        return Ok(Done::ok("nothing recorded: no instance is to run"));
    };
    let named = desired;
    let mut drains = Vec::new();
    let mut adopted = None;
    let other = c.ports.units.state(desired.other())?;
    if other.running() {
        let state = c.ports.units.state(desired)?;
        let serving = matches!(other, UnitState::Active | UnitState::Activating);
        if matches!(state, UnitState::Active | UnitState::Activating) {
            drains.push(unit_name(desired.other()));
        } else if !record.updating && serving {
            // The instance that runs serves, whatever the record says: it is adopted, and the
            // letters are exchanged.
            desired = desired.other();
            c.save(&Record {
                live: Some(desired),
                next: record.next.map(|_| named),
                ..record.clone()
            })?;
            adopted = Some(desired);
        } else if record.updating && !record.committed() {
            return Ok(Done::ok(format!(
                "{} runs and {} does not: the update on record is not finished, and its own \
                 steps decide which instance serves; nothing is changed",
                unit_name(desired.other()),
                unit_name(desired),
            )));
        }
    }
    c.ports.markers.clear(desired.other())?;
    c.ports.markers.set(desired)?;
    c.ports.host.install_binary(&params.staged_release)?;
    c.ports.units.start(desired)?;
    let mut said = match adopted {
        Some(serving) => format!(
            "{} serves and is kept: the record named {}, and now names {}",
            unit_name(serving),
            unit_name(named),
            unit_name(serving),
        ),
        None => format!("{} started", unit_name(desired)),
    };
    if record.updating && record.committed() {
        finish(c, record)?;
        said.push_str("; the committed update is finished");
    }
    for unit in drains {
        said.push_str(&format!("; {unit} still drains and ends by itself"));
    }
    Ok(Done::ok(said))
}
