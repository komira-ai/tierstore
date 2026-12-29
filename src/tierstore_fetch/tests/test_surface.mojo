# =============================================================================
# test_surface.mojo: the parts of the engine's surface the ported Rust tests
# do not read: the engine's handle on its budget, the class's wire header, how
# an action and an upstream error print, and the test upstream's move of an
# object to another location.
#
# The Rust types get their names and messages from `Display` and `thiserror`
# (crates/tierstore-fetch-api/src/upstream.rs); the Mojo ones are written out,
# so each arm is checked here, by exact equality.
# =============================================================================

from std.testing import assert_equal, assert_raises, assert_true

from tierstore_fetch import (
    ACTION_OPEN,
    Action,
    ByteRange,
    Class,
    ClientId,
    DeviceRef,
    DriveSignals,
    EngineConfig,
    Source,
    UpstreamError,
    WaitOutcome,
)
from tierstore_fetch.testing import (
    MIB,
    Pack,
    Rig,
    Script,
    drive,
    generation,
    hot,
    hot_dev,
    location,
)


def test_the_engines_budget_is_the_one_it_charges_and_gives_permits_back_to() raises:
    """While a GET waits for its answer, the budget the engine hands out has
    one permit fewer and the GET's charge logged; once the part is served the
    permit is back.
    Catches: a `budget()` that hands out a copy the engine does not charge,
    or a permit kept after its part ended."""
    var pack = Pack.new("surface/budget", MIB, 1)
    var rig = Rig.for_pack(pack, 4, EngineConfig())
    rig.upstream.script(hot_dev(1), Script.no_answer())
    var id = rig.wait(pack, pack.all(), ClientId(1))
    rig.run()
    assert_equal(rig.engine.budget().free(), 3)
    assert_equal(len(rig.engine.budget().charges()), 1)
    assert_true(rig.engine.budget().charges()[0].devices[0] == hot_dev(1))
    assert_true(not rig.outcome(id))
    # The first-byte timeout retries, after its backoff, on the same copy,
    # which now serves (its one scripted silence is used up).
    for _ in range(60):
        if rig.outcome(id):
            break
        rig.advance(1000)
    assert_true(rig.outcome(id).value() == WaitOutcome.ready())
    rig.engine.end_wait(id)
    assert_equal(rig.engine.budget().free(), 4)


def test_a_class_names_itself_on_the_wire_as_demand_prepare_or_background() raises:
    """Each class's header, and its print, is its wire name.
    Catches: a class sent to the upstream under another class's name."""
    assert_equal(Class.DEMAND.header(), "demand")
    assert_equal(Class.PREPARE.header(), "prepare")
    assert_equal(Class.BACKGROUND.header(), "background")
    assert_equal(String(Class.DEMAND), "demand")
    assert_equal(String(Class.PREPARE), "prepare")
    assert_equal(String(Class.BACKGROUND), "background")


def test_an_action_prints_its_kind_and_its_id() raises:
    """Every kind of action prints as its name and its id, and a kind the
    engine never makes as `?`; the first action of a wait prints as an
    open.
    Catches: a log line that names another kind of action or another id."""
    var pack = Pack.new("surface/action", MIB, 2)
    var rig = Rig.for_pack(pack, 4, EngineConfig())
    _ = rig.wait(pack, pack.all(), ClientId(1))
    var first = rig.engine.poll().value().copy()
    assert_equal(first.kind, ACTION_OPEN)
    assert_equal(String(first), String("open ", first.id))
    var names: List[String] = ["open", "locate", "get", "cancel", "verify", "publish", "recheck", "report"]
    for k in range(len(names)):
        assert_equal(String(Action(UInt8(k), UInt64(40 + k))), String(names[k], " ", 40 + k))
    assert_equal(String(Action.cancel(7)), "cancel 7")
    assert_equal(String(Action(UInt8(8), 3)), "? 3")


def test_an_upstream_error_prints_the_message_of_the_rust_error_of_its_kind() raises:
    """Each kind of upstream error prints its key, its device and the fields
    of its kind, as the Rust error's message does.
    Catches: a message that drops the key, the device or the kind's field, or
    prints one kind under another's words."""
    var d = drive(2, 9)
    assert_equal(String(UpstreamError.not_found("p/a", hot_dev(1))), '"p/a": not found at hot(1)')
    assert_equal(
        String(UpstreamError.precondition_failed("p/a", hot_dev(1), generation(0xAB))),
        '"p/a": hot(1) holds another generation (' + "ab" * 16 + ")",
    )
    assert_equal(
        String(UpstreamError.precondition_failed("p/a", hot_dev(1), None)),
        '"p/a": hot(1) holds another generation (not said)',
    )
    assert_equal(
        String(UpstreamError.unavailable("p/b", d, 250, DriveSignals.none())),
        '"p/b": drive(2, ' + "09" * 16 + ") unavailable (retry after 250 ms)",
    )
    assert_equal(
        String(UpstreamError.corrupt("p/c", hot_dev(3), 4096)),
        '"p/c": hot(3) found a crc mismatch at 4096',
    )
    assert_equal(
        String(UpstreamError.transport("p/d", hot_dev(4), "connection reset")),
        '"p/d": transport to hot(4): connection reset',
    )


def test_an_object_moved_to_another_location_is_located_there_with_its_bytes() raises:
    """After the test upstream moves an object to a copy on another node at
    another generation, a LOCATE answers the new copy, the GET goes to it
    with the new generation, and the bytes read are the object's; moving an
    object never added is refused.
    Catches: a move that leaves the old location in the LOCATE answer, or
    one that loses the object's bytes."""
    var pack = Pack.new("surface/moved", 2 * MIB, 3)
    var rig = Rig.for_pack(pack, 4, EngineConfig())
    var sources: List[Source] = [hot(2, pack.size())]
    rig.upstream.set_location(pack.key(), location(generation(2), pack.size(), sources^))
    rig.upstream.hold(pack.key(), hot_dev(2), generation(2), pack.bytes())
    assert_true(rig.read(pack, pack.all(), ClientId(1)) == WaitOutcome.ready())
    var gets = rig.upstream.gets()
    assert_true(len(gets) >= 1)
    for i in range(len(gets)):
        assert_true(gets[i].source.device == hot_dev(2))
        assert_true(gets[i].generation == generation(2))
    assert_equal(len(rig.upstream.locates()), 1)
    assert_true(rig.entry_bytes(pack, 0, pack.size()) == pack.bytes())
    var elsewhere: List[Source] = [hot(1, MIB)]
    with assert_raises(contains="no object `surface/none` was added"):
        rig.upstream.set_location("surface/none", location(generation(1), MIB, elsewhere^))


def main() raises:
    test_the_engines_budget_is_the_one_it_charges_and_gives_permits_back_to()
    print("test_the_engines_budget_is_the_one_it_charges_and_gives_permits_back_to: PASS")
    test_a_class_names_itself_on_the_wire_as_demand_prepare_or_background()
    print("test_a_class_names_itself_on_the_wire_as_demand_prepare_or_background: PASS")
    test_an_action_prints_its_kind_and_its_id()
    print("test_an_action_prints_its_kind_and_its_id: PASS")
    test_an_upstream_error_prints_the_message_of_the_rust_error_of_its_kind()
    print("test_an_upstream_error_prints_the_message_of_the_rust_error_of_its_kind: PASS")
    test_an_object_moved_to_another_location_is_located_there_with_its_bytes()
    print("test_an_object_moved_to_another_location_is_located_there_with_its_bytes: PASS")
