//! A record that a force left: an update in flight past its cutover, and a release that is none
//! of its two. hostkeeper's force puts a release in place and loads the job on it with no step of
//! the hook, so a record of an update stays in flight while `current` names a third release; no
//! order of the update's updater is coming (the update that was forced over is given up), and the
//! next update's `prepare` and `rollback` adopt what runs instead of refusing the record.

use super::super::params::Params;
use super::super::record::Record;
use super::super::report::Done;
use super::Ctx;

/// What a step does with the record of an update that a force left ([`Record::left_by_a_force`]):
/// when the job is loaded and answers the version of the release `current` names, the record is
/// saved at rest, and the note that leads the step's detail is returned. `None` for any other
/// record or host: the step then goes by its own rules, which refuse the record as before.
pub(super) fn adopt(
    c: &Ctx<'_, '_>,
    params: &Params,
    record: &mut Record,
) -> Result<Option<String>, Done> {
    let Some(previous) = record.left_by_a_force(params) else {
        return Ok(None);
    };
    if !c.ports.launchd.loaded(c.label)? || !c.look().answers(&previous.version) {
        return Ok(None);
    }
    let note = format!(
        "the record of the update to {} {} was left by a force: the host runs {} on {}; adopted",
        record.to.clone().unwrap_or_default().display(),
        record.version.as_deref().unwrap_or_default(),
        previous.version,
        c.label,
    );
    let at_rest = record.adopting(None);
    c.save(record, at_rest)?;
    Ok(Some(note))
}
