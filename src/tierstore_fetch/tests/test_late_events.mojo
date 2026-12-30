# =============================================================================
# test_late_events.mojo: an event under an id the engine does not know, or
# under the id of another kind of action, is ignored (engine.mojo's header:
# "An event for an id the engine no longer knows is ignored"), and the work
# in flight goes on as if it never came.
#
# The Rust engine has no such events: its tasks own their futures, so a
# late or stray answer cannot reach it. These cases are the sans-IO
# engine's own; the test drives the engine by hand (`_next`) so that it holds
# the ids of the GET and the jobs it sends the events under.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_fetch import (
    ACTION_GET,
    ACTION_LOCATE,
    ACTION_OPEN,
    ACTION_PUBLISH,
    ACTION_VERIFY,
    Action,
    ClientId,
    DriveSignals,
    JobReader,
    Located,
    UpstreamError,
    VERDICT_MATCH,
    WaitId,
    WaitOutcome,
)
from tierstore_fetch.testing import MIB, Pack, Rig, generation, hot, hot_dev, location

comptime CLIENT = ClientId(1)
comptime NEVER = UInt64(1) << 40
"""An id the engine never gives: its ids count up from 1."""


struct _Count(JobReader):
    """Counts the bytes of a job."""

    var bytes: Int

    def __init__(out self):
        self.bytes = 0

    def read[o: Origin](mut self, bytes: Span[UInt8, o]):
        self.bytes += len(bytes)


def _next(mut rig: Rig) raises -> Action:
    """The engine's next action that is not OPEN or LOCATE; those are
    answered as the rig answers them."""
    for _ in range(100):
        var polled = rig.engine.poll()
        if not polled:
            raise Error("the engine has no action")
        var a = polled.value().copy()
        if a.kind == ACTION_OPEN:
            var entry = rig.store.open(a.pack.value(), a.size)
            rig.engine.opened(a.id, entry^)
        elif a.kind == ACTION_LOCATE:
            var answer = rig.upstream.locate_as(a.key, a.class_)
            rig.engine.located(a.id, answer.located.value())
        else:
            return a^
    raise Error("the engine keeps asking to OPEN or LOCATE")


def _one_cell(rig: Rig, key: String) raises -> Pack:
    """A pack of one cell, held by node 1."""
    var pack = Pack.new(key, MIB, 3)
    rig.add_hot(pack)
    return pack^


def _same_counts(a: Rig, before_gets: UInt64, before_fills: UInt64, before_locates: UInt64) raises:
    var s = a.stats()
    assert_equal(s.total_gets(), before_gets)
    assert_equal(s.fills, before_fills)
    assert_equal(s.locates, before_locates)
    assert_equal(s.cells_published, 0)
    assert_equal(s.bytes_fetched, 0)
    assert_equal(s.bytes_wasted, 0)
    assert_equal(s.fills_failed, 0)


def test_events_under_ids_the_engine_never_gave_are_ignored() raises:
    """With a GET in flight, every event under an id the engine never gave
    (an OPEN, a LOCATE, a GET, a job, a wait) changes nothing and asks for
    nothing, and the GET in flight then completes the wait.
    Catches: a stray event taken for one of the engine's own (a fill opened
    or failed, a part answered, a job's verdict or publish counted), or a
    stray id that breaks the work in flight."""
    var rig = Rig.default_rig()
    var pack = _one_cell(rig, "stray")
    var id = rig.engine.wait(pack.spec, pack.all(), CLIENT)
    var get = _next(rig)
    assert_equal(get.kind, ACTION_GET)
    var s = rig.stats()
    var gets = s.total_gets()
    var fills = s.fills
    var locates = s.locates

    var entry = rig.store.open(pack.id(), pack.size())
    rig.engine.opened(NEVER, entry^)
    rig.engine.open_failed(NEVER)
    rig.engine.located(NEVER, Located.found(location(generation(1), pack.size(), [hot(1, pack.size())])))
    rig.engine.locate_failed(NEVER, UpstreamError.not_found(pack.key(), hot_dev(1)))
    rig.engine.get_waiting(NEVER)
    rig.engine.get_out(NEVER)
    rig.engine.get_answer(NEVER, generation(1), DriveSignals.none())
    var bytes = pack.bytes()
    assert_false(rig.engine.wants_bytes(NEVER))
    assert_equal(rig.engine.get_chunk(NEVER, Span(bytes)), 0)
    rig.engine.get_end(NEVER)
    rig.engine.get_failed(NEVER, UpstreamError.not_found(pack.key(), hot_dev(1)))
    var count = _Count()
    rig.engine.read_job(NEVER, count)
    assert_equal(count.bytes, 0)
    rig.engine.verified(NEVER, VERDICT_MATCH)
    rig.engine.published(NEVER, True)
    rig.engine.rechecked(NEVER, Optional[UInt8](VERDICT_MATCH))
    assert_false(Bool(rig.engine.outcome(WaitId(NEVER))))
    rig.engine.end_wait(WaitId(NEVER))
    assert_false(rig.engine.busy())
    assert_false(Bool(rig.engine.poll()))
    _same_counts(rig, gets, fills, locates)
    assert_false(Bool(rig.engine.outcome(id)))

    rig.engine.get_out(get.id)
    rig.engine.get_answer(get.id, generation(1), DriveSignals.none())
    assert_equal(rig.engine.get_chunk(get.id, Span(bytes)), len(bytes))
    rig.engine.get_end(get.id)
    rig.run()
    assert_equal(rig.outcome(id).value(), WaitOutcome.ready())
    assert_equal(rig.stats().cells_published, 1)
    assert_true(rig.entry_bytes(pack, 0, MIB) == bytes)


def test_events_of_a_get_after_its_body_ended_and_of_jobs_of_another_kind_are_ignored() raises:
    """After a GET's body ended, more events of that GET (sent, answered,
    failed, a chunk, the end again) are ignored; a publish's answer under a
    VERIFY job's id, and a verdict under a PUBLISH job's id, are ignored too.
    The cell is published once, with nothing wasted.
    Catches: a late chunk or failure of a finished GET taken (bytes counted
    twice, a retry), or a job's answer taken for a job of another kind."""
    var rig = Rig.default_rig()
    var pack = _one_cell(rig, "late")
    var id = rig.engine.wait(pack.spec, pack.all(), CLIENT)
    var get = _next(rig)
    assert_equal(get.kind, ACTION_GET)
    var bytes = pack.bytes()
    rig.engine.get_out(get.id)
    rig.engine.get_answer(get.id, generation(1), DriveSignals.none())
    assert_equal(rig.engine.get_chunk(get.id, Span(bytes)), len(bytes))
    rig.engine.get_end(get.id)

    var verify = _next(rig)
    assert_equal(verify.kind, ACTION_VERIFY)
    rig.engine.get_out(get.id)
    rig.engine.get_answer(get.id, generation(1), DriveSignals.none())
    assert_false(rig.engine.wants_bytes(get.id))
    assert_equal(rig.engine.get_chunk(get.id, Span(bytes)), 0)
    rig.engine.get_end(get.id)
    rig.engine.get_failed(get.id, UpstreamError.transport(pack.key(), hot_dev(1), "late"))
    rig.engine.published(verify.id, True)
    rig.engine.rechecked(verify.id, Optional[UInt8](VERDICT_MATCH))
    var seen = _Count()
    rig.engine.read_job(verify.id, seen)
    assert_equal(seen.bytes, len(bytes))
    rig.engine.verified(verify.id, VERDICT_MATCH)

    var publish = _next(rig)
    assert_equal(publish.kind, ACTION_PUBLISH)
    rig.engine.verified(publish.id, VERDICT_MATCH)
    rig.engine.rechecked(publish.id, Optional[UInt8](VERDICT_MATCH))
    assert_false(Bool(rig.engine.outcome(id)))
    var entry = rig.entry(pack)
    entry.publish(publish.cell, Span(bytes))
    rig.engine.published(publish.id, True)
    rig.engine.published(publish.id, True)
    rig.run()
    assert_equal(rig.outcome(id).value(), WaitOutcome.ready())
    var s = rig.stats()
    assert_equal(s.cells_published, 1)
    assert_equal(s.bytes_published, MIB)
    assert_equal(s.bytes_fetched, MIB)
    assert_equal(s.bytes_wasted, 0)
    assert_equal(s.total_gets(), 1)


def main() raises:
    test_events_under_ids_the_engine_never_gave_are_ignored()
    print("test_events_under_ids_the_engine_never_gave_are_ignored: PASS")
    test_events_of_a_get_after_its_body_ended_and_of_jobs_of_another_kind_are_ignored()
    print("test_events_of_a_get_after_its_body_ended_and_of_jobs_of_another_kind_are_ignored: PASS")
