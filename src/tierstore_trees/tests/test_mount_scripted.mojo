# =============================================================================
# test_mount_scripted.mojo: the verb `tierstore mount` against a mount service
# whose answers a test scripts (mount_testing.ScriptedCalls), with a fake
# mounter and waits that never sleep: the answers the node's provider gives
# only under load, at a fault or never (UNAVAILABLE and its waits, a status
# that is not one of the protocol's refusals, another directory at a renewal,
# a failed `Release`), each with its exact words; and the bound of the fake
# waits (`Steps`), which fails a mount its test never ends. It ports the Rust
# release's crates/tierstore/src/server/verbs/mount_scripted_tests.rs and
# mount_steps_tests.rs.
# =============================================================================

from std.os import makedirs
from std.testing import assert_equal, assert_false, assert_true

from tierstore_trees.mount_node import MountNode, absolute
from tierstore_trees.mount_testing import (
    Fake,
    ProviderCalls,
    SCRIPTED_DIR,
    STEP_OBSERVE_LINK,
    STEP_RELEASE,
    STEP_STOP,
    STEP_UNMOUNT,
    Served,
    ScriptedCalls,
    Steps,
    WAITS_MOST,
    lines_text,
    listed,
    mounted_line,
    mounting,
)
from tierstore_trees.mount_verb import unmount
from tierstore_trees.mount_waits import AGAIN_MS, WATCH_MS, Waits
from tierstore_trees.provider_error import ANOTHER_REF
from tierstore_trees.seams import LinesSpeaker
from tierstore_trees.testing import scratch

comptime HOUR_MS: UInt64 = 3_600_000
comptime SCRIPTED_ID = "3333333333333333333333333333333333333333333333333333333333333333"
comptime OTHER_ID = "4444444444444444444444444444444444444444444444444444444444444444"

comptime CODE_INTERNAL = 13
comptime CODE_UNAVAILABLE = 14
comptime CODE_FAILED_PRECONDITION = 9
comptime CODE_INVALID_ARGUMENT = 3

comptime ScriptedSteps = Steps[ScriptedCalls, Fake]


struct Rig(Movable):
    """A scripted service on a socket name in a scratch folder, and an empty
    directory to mount at."""

    var service: ScriptedCalls
    var at: String

    def __init__(out self, name: String) raises:
        var root = scratch(name)
        makedirs(String(root, "/mnt"), exist_ok=True)
        self.service = ScriptedCalls(String(root, "/scripted.sock"))
        self.at = absolute(String(root, "/mnt"))

    def node(self, ttl_max_ms: UInt64) -> MountNode:
        return MountNode(self.service.socket(), ttl_max_ms, String("cas/"))

    def steps(self, fake: Fake) -> ScriptedSteps:
        return ScriptedSteps(self.service.copy(), fake.copy(), self.at)

    def answered(self, code: String, why: String) -> String:
        """What a person is told the service answered `code` with `why`."""
        return String("the mount service at ", self.service.socket(), " answered ", code, ": ", why)


def _waiting(why: String) -> String:
    return String("tierstore mount: waiting for the mount service: ", why)


def test_while_the_service_is_unavailable_it_is_asked_again_saying_each_new_reason_once() raises:
    """A `Prepare` or a `Mount` answered UNAVAILABLE is asked again after
    `AGAIN_MS`, each new reason said once (a reason said already is not said
    again), until the tree is placed and bound. Catches a reason said at every
    ask, a reason never said, or an ask not repeated. Ports
    `while_the_service_is_unavailable_it_is_asked_again_saying_each_new_reason_once`."""
    var rig = Rig("mscript_wait")
    rig.service.then_prepare(CODE_UNAVAILABLE, "warming")
    rig.service.then_prepare(CODE_UNAVAILABLE, "warming")
    rig.service.then_prepare(CODE_UNAVAILABLE, "loading")
    rig.service.then_mount(CODE_UNAVAILABLE, "placing")
    var fake = Fake()
    var steps = rig.steps(fake)
    steps.at(1, STEP_STOP)
    var said = mounting(rig.node(HOUR_MS), SCRIPTED_ID, rig.at, rig.service, fake, steps)
    assert_false(Bool(said.done))
    assert_equal(steps.agains(), 4)
    assert_equal(
        lines_text(said.err),
        lines_text(
            listed(
                _waiting("warming"),
                _waiting("loading"),
                _waiting("placing"),
                mounted_line(SCRIPTED_ID, rig.at),
                String("tierstore mount: unmounted ", rig.at),
            )
        ),
    )
    assert_equal(
        lines_text(rig.service.calls()),
        lines_text(
            listed("Prepare", "Prepare", "Prepare", "Prepare", "Prepare", "Mount", "Prepare", "Mount", "Release")
        ),
    )
    assert_equal(
        lines_text(fake.calls()),
        lines_text(listed(String("Bind ", SCRIPTED_DIR, " ", rig.at), String("Unmount ", rig.at))),
    )


def test_a_refusal_of_the_prepare_releases_the_source_and_is_told() raises:
    """A `Prepare` refused other than for another tree (FAILED_PRECONDITION,
    INVALID_ARGUMENT) is `tree <id> is refused:` and the reason, any other
    status is told naming the socket, and each releases the source and binds
    nothing. Catches a refusal told in the wrong words, a source left held,
    or a bind made after a refusal. Ports
    `a_refusal_of_the_prepare_releases_the_source_and_is_told`."""
    var codes = List[Int]()
    codes.append(CODE_FAILED_PRECONDITION)
    codes.append(CODE_INVALID_ARGUMENT)
    codes.append(CODE_INTERNAL)
    var whys = listed("the store refuses it", "not a ref", "a bug")
    for i in range(3):
        var rig = Rig(String("mscript_prepare", i))
        rig.service.then_prepare(codes[i], whys[i])
        var fake = Fake()
        var said = mounting(rig.node(HOUR_MS), SCRIPTED_ID, rig.at, rig.service, fake, rig.steps(fake))
        var wanted = String("tree ", SCRIPTED_ID, " is refused: ", whys[i])
        if codes[i] == CODE_INTERNAL:
            wanted = rig.answered("Internal", whys[i])
        assert_equal(said.done.value(), wanted)
        assert_equal(lines_text(rig.service.calls()), lines_text(listed("Prepare", "Release")))
        assert_equal(len(fake.calls()), 0)


def test_a_mount_answered_with_another_status_releases_the_source_and_is_told() raises:
    """A `Mount` answered with a status that is not one of the protocol's
    refusals is told naming the socket, releases the source and binds
    nothing. Catches a status told as a refusal of the tree, a source left
    held, or a bind made. Ports
    `a_mount_answered_with_another_status_releases_the_source_and_is_told`."""
    var rig = Rig("mscript_status")
    rig.service.then_mount(CODE_INTERNAL, "a bug")
    var fake = Fake()
    var said = mounting(rig.node(HOUR_MS), SCRIPTED_ID, rig.at, rig.service, fake, rig.steps(fake))
    assert_equal(said.done.value(), rig.answered("Internal", "a bug"))
    assert_equal(lines_text(rig.service.calls()), lines_text(listed("Prepare", "Prepare", "Mount", "Release")))
    assert_equal(len(fake.calls()), 0)


def test_a_release_that_fails_is_said_with_how_to_finish_it() raises:
    """A `Release` that fails at the stop is said with the service's answer
    and with `tierstore unmount <path>`, which releases it, and the stop still
    ends with success. Catches a failed release that is swallowed, or one that
    fails the stop. Ports `a_release_that_fails_is_said_with_how_to_finish_it`."""
    var rig = Rig("mscript_release")
    rig.service.then_release(CODE_UNAVAILABLE, "busy")
    var fake = Fake()
    var steps = rig.steps(fake)
    steps.at(1, STEP_STOP)
    var said = mounting(rig.node(HOUR_MS), SCRIPTED_ID, rig.at, rig.service, fake, steps)
    assert_false(Bool(said.done))
    var shown = rig.at
    assert_equal(
        lines_text(said.err),
        lines_text(
            listed(
                mounted_line(SCRIPTED_ID, shown),
                String(
                    "tierstore mount: the tree of ", shown, " was not released: ", rig.answered("Unavailable", "busy"),
                    "; `tierstore unmount ", shown, "` releases it",
                ),
                String("tierstore mount: unmounted ", shown),
            )
        ),
    )


def test_a_renewal_answered_with_another_directory_unmounts_and_binds_the_new_one() raises:
    """A renewal answered with another directory than the bind shows is said,
    removes the bind, and binds the directory the tree is placed at again.
    Catches a bind left at the old directory. Ports
    `a_renewal_answered_with_another_directory_unmounts_and_binds_the_new_one`."""
    var other = String("/scripted/other")
    var rig = Rig("mscript_moved")
    rig.service.then_mount_dir(SCRIPTED_DIR)
    rig.service.then_mount_dir(other)
    rig.service.then_mount_dir(other)
    var fake = Fake()
    var steps = rig.steps(fake)
    steps.at(2, STEP_STOP)
    var said = mounting(rig.node(3 * UInt64(WATCH_MS)), SCRIPTED_ID, rig.at, rig.service, fake, steps)
    assert_false(Bool(said.done))
    var at = rig.at
    assert_equal(
        lines_text(fake.calls()),
        lines_text(
            listed(
                String("Bind ", SCRIPTED_DIR, " ", at),
                String("Unmount ", at),
                String("Bind ", other, " ", at),
                String("Unmount ", at),
            )
        ),
    )
    assert_equal(
        lines_text(said.err),
        lines_text(
            listed(
                mounted_line(SCRIPTED_ID, at),
                String(
                    "tierstore mount: the renewal of ", at, " was answered with another directory, ", other,
                    "; mounting it again",
                ),
                String("tierstore mount: unmounted ", at),
            )
        ),
    )


def test_a_stop_while_the_tree_is_placed_again_releases_it_and_binds_nothing() raises:
    """A stop while the tree is being placed again after a failed renewal (its
    bind removed already) releases the source, binds nothing more and ends
    with success. Catches a stop that waits out the placement, or one that
    binds again. Ports
    `a_stop_while_the_tree_is_placed_again_releases_it_and_binds_nothing`."""
    var rig = Rig("mscript_replace")
    rig.service.then_prepare_ok()
    rig.service.then_prepare_ok()
    rig.service.then_prepare(CODE_UNAVAILABLE, "warming")
    rig.service.then_mount_dir(SCRIPTED_DIR)
    rig.service.then_mount(CODE_UNAVAILABLE, "gone")
    var fake = Fake()
    var steps = rig.steps(fake)
    steps.at_again(1, STEP_STOP)
    var said = mounting(rig.node(3 * UInt64(WATCH_MS)), SCRIPTED_ID, rig.at, rig.service, fake, steps)
    assert_false(Bool(said.done))
    var at = rig.at
    assert_equal(
        lines_text(fake.calls()),
        lines_text(listed(String("Bind ", SCRIPTED_DIR, " ", at), String("Unmount ", at))),
    )
    assert_equal(
        lines_text(said.err),
        lines_text(
            listed(
                mounted_line(SCRIPTED_ID, at),
                String(
                    "tierstore mount: the renewal of ", at, " was answered ", rig.answered("Unavailable", "gone"),
                    "; mounting it again",
                ),
                _waiting("warming"),
                String("tierstore mount: unmounted ", at),
            )
        ),
    )
    var calls = rig.service.calls()
    assert_equal(calls[len(calls) - 1], "Release")


def test_a_placement_again_that_is_refused_ends_the_mount_with_the_refusal() raises:
    """A placement again after a failed renewal that the service refuses ends
    the mount with the refusal: the bind removed already, the source released,
    nothing bound again. Catches a mount that goes on without a bind. Ports
    `a_placement_again_that_is_refused_ends_the_mount_with_the_refusal`."""
    var rig = Rig("mscript_again_refused")
    rig.service.then_prepare_ok()
    rig.service.then_prepare_ok()
    rig.service.then_prepare(CODE_FAILED_PRECONDITION, "the store refuses it")
    rig.service.then_mount_dir(SCRIPTED_DIR)
    rig.service.then_mount(CODE_INTERNAL, "a bug")
    var fake = Fake()
    var said = mounting(rig.node(3 * UInt64(WATCH_MS)), SCRIPTED_ID, rig.at, rig.service, fake, rig.steps(fake))
    assert_equal(said.done.value(), String("tree ", SCRIPTED_ID, " is refused: the store refuses it"))
    assert_equal(
        lines_text(rig.service.calls()),
        lines_text(listed("Prepare", "Prepare", "Mount", "Mount", "Prepare", "Release")),
    )
    var at = rig.at
    assert_equal(
        lines_text(fake.calls()),
        lines_text(listed(String("Bind ", SCRIPTED_DIR, " ", at), String("Unmount ", at))),
    )
    assert_equal(
        lines_text(said.err),
        lines_text(
            listed(
                mounted_line(SCRIPTED_ID, at),
                String(
                    "tierstore mount: the renewal of ", at, " was answered ", rig.answered("Internal", "a bug"),
                    "; mounting it again",
                ),
            )
        ),
    )


def test_a_path_already_mounted_is_refused_naming_its_tree_and_releases_nothing() raises:
    """A path that is a mount already is refused naming the tree its source
    holds: the other tree a `Prepare` refusal names, this tree at another
    refusal, and the service's answer when it answers otherwise; and none of
    them releases the running mount's source. Catches a second mount that
    releases or takes over the running mount's source. Ports
    `a_path_already_mounted_is_refused_naming_its_tree_and_releases_nothing`."""
    for i in range(3):
        var rig = Rig(String("mscript_held", i))
        var wanted: String
        if i == 0:
            rig.service.then_prepare(CODE_FAILED_PRECONDITION, String(ANOTHER_REF, "cas/l/", OTHER_ID))
            wanted = String(rig.at, " has tree ", OTHER_ID, " mounted; unmount it first")
        elif i == 1:
            rig.service.then_prepare(CODE_FAILED_PRECONDITION, "expired")
            wanted = String(rig.at, " has tree ", SCRIPTED_ID, " mounted; unmount it first")
        else:
            rig.service.then_prepare(CODE_UNAVAILABLE, "busy")
            wanted = rig.answered("Unavailable", "busy")
        var fake = Fake()
        fake.mounted_before(SCRIPTED_DIR, rig.at)
        var said = mounting(rig.node(HOUR_MS), SCRIPTED_ID, rig.at, rig.service, fake, rig.steps(fake))
        assert_equal(said.done.value(), wanted)
        assert_equal(lines_text(rig.service.calls()), "Prepare")
        assert_equal(len(fake.calls()), 0)


def test_the_sleeper_takes_its_most_waits_of_each_kind() raises:
    """The fake waits take `WAITS_MOST` looks at the path and as many waits
    before the service is asked again, each kind counted on its own, without
    giving the stop or flagging an excess. Catches a bound that counts both
    kinds together or fires at its limit instead of past it. Ports
    `the_sleeper_takes_its_most_waits_of_each_kind`."""
    var steps = ScriptedSteps(ScriptedCalls("s.sock"), Fake(), "/p")
    for _ in range(WAITS_MOST):
        assert_false(steps.sleep_ms(WATCH_MS))
        assert_false(steps.sleep_ms(AGAIN_MS))
    assert_equal(steps.looks(), WAITS_MOST)
    assert_equal(steps.agains(), WAITS_MOST)
    assert_false(steps.exceeded())
    assert_false(steps.stopped())


def test_the_sleeper_flags_a_test_that_waits_past_its_most_of_either_kind() raises:
    """The wait past `WAITS_MOST` of a kind gives the stop and sets the flag
    that fails a test, for the looks at the path and for the waits before the
    service is asked again alike. Catches a bound on one kind only. Ports
    `the_sleeper_fails_a_test_that_asks_the_service_again_past_its_most`
    (the Rust test panics; the flag is what the Mojo tests read)."""
    var agains = ScriptedSteps(ScriptedCalls("s.sock"), Fake(), "/p")
    for _ in range(WAITS_MOST):
        _ = agains.sleep_ms(AGAIN_MS)
    assert_false(agains.exceeded())
    assert_true(agains.sleep_ms(AGAIN_MS))
    assert_true(agains.exceeded())
    assert_true(agains.stopped())

    var looks = ScriptedSteps(ScriptedCalls("s.sock"), Fake(), "/p")
    for _ in range(WAITS_MOST):
        _ = looks.sleep_ms(WATCH_MS)
    assert_false(looks.exceeded())
    assert_true(looks.sleep_ms(WATCH_MS))
    assert_true(looks.exceeded())


def test_a_mount_its_test_never_ends_is_flagged_at_the_sleepers_most_looks() raises:
    """A mount whose test never ends it (its stop is never given, and nothing
    refuses it) is stopped at the look past `WAITS_MOST` and flagged, instead
    of looking at the path forever. Catches the hang of a test whose mount was
    not refused as it expected. Ports
    `a_mount_its_test_never_ends_fails_at_the_sleepers_most_looks`."""
    var served = Served("mscript_unended")
    var fake = Fake()
    var steps = Steps[ProviderCalls, Fake](served.calls.copy(), fake.copy(), served.at)
    var said = mounting(served.node(HOUR_MS), served.id, served.at, served.calls, fake, steps)
    assert_false(Bool(said.done))
    assert_true(steps.exceeded())
    assert_equal(steps.looks(), WAITS_MOST + 1)


struct _StopAt(Waits):
    """Waits that never sleep, whose stop comes at the `at`-th look at the
    stop latch (counted from 1)."""

    var at: Int
    var asked: Int

    def __init__(out self, at: Int):
        self.at = at
        self.asked = 0

    def __init__(out self, *, copy: Self):
        self.at = copy.at
        self.asked = copy.asked

    def stopped(mut self) -> Bool:
        self.asked += 1
        return self.asked >= self.at

    def sleep_ms(mut self, ms: UInt64) -> Bool:
        return False


def _stopped_before(at: String) -> String:
    return String("tierstore mount: stopped before ", at, " was mounted; the tree is released")


def test_a_stop_that_comes_between_the_steps_of_the_placement_releases_the_source() raises:
    """A stop that comes after the second `Prepare` and before the `Mount`, or
    after the `Mount` and before the bind, ends the mount saying it stopped
    before the path was mounted, with the source released and nothing bound.
    Catches: a stop that waits for the bind, or a bind made after a stop."""
    for i in range(2):
        var rig = Rig(String("mscript_between", i))
        var fake = Fake()
        var said = mounting(rig.node(HOUR_MS), SCRIPTED_ID, rig.at, rig.service, fake, _StopAt(3 + i))
        assert_false(Bool(said.done))
        assert_equal(lines_text(said.err), _stopped_before(rig.at))
        var wanted = String("Prepare\nPrepare\nRelease")
        if i == 1:
            wanted = String("Prepare\nPrepare\nMount\nRelease")
        assert_equal(lines_text(rig.service.calls()), wanted)
        assert_equal(len(fake.calls()), 0)


def test_a_stop_while_the_mount_waits_for_the_service_releases_the_source() raises:
    """A stop that comes during the wait before a `Mount` answered UNAVAILABLE
    is asked again says the reason once, then that it stopped before the path
    was mounted, with the source released. Catches: a stop that is taken for
    another ask."""
    var rig = Rig("mscript_stop_unavailable")
    rig.service.then_mount(CODE_UNAVAILABLE, "placing")
    var fake = Fake()
    var steps = rig.steps(fake)
    steps.at_again(1, STEP_STOP)
    var said = mounting(rig.node(HOUR_MS), SCRIPTED_ID, rig.at, rig.service, fake, steps)
    assert_false(Bool(said.done))
    assert_equal(lines_text(said.err), lines_text(listed(_waiting("placing"), _stopped_before(rig.at))))
    assert_equal(lines_text(rig.service.calls()), lines_text(listed("Prepare", "Prepare", "Mount", "Release")))
    assert_equal(len(fake.calls()), 0)


def test_a_stop_that_comes_after_the_looks_or_after_a_renewal_ends_the_mount() raises:
    """A stop that comes after the looks at the path (before the renewal), or
    after a renewal answered with another directory (before the tree is
    placed again), unmounts and releases and ends with success, the bind made
    once. Catches: a renewal made after a stop, or a tree placed again for a
    mount that was stopped."""
    for i in range(2):
        var rig = Rig(String("mscript_stop_hold", i))
        rig.service.then_mount_dir(SCRIPTED_DIR)
        rig.service.then_mount_dir("/scripted/other")
        var fake = Fake()
        var said = mounting(rig.node(3 * UInt64(WATCH_MS)), SCRIPTED_ID, rig.at, rig.service, fake, _StopAt(5 + i))
        assert_false(Bool(said.done))
        assert_equal(
            lines_text(said.err),
            lines_text(listed(mounted_line(SCRIPTED_ID, rig.at), String("tierstore mount: unmounted ", rig.at))),
        )
        assert_equal(
            lines_text(fake.calls()),
            lines_text(listed(String("Bind ", SCRIPTED_DIR, " ", rig.at), String("Unmount ", rig.at))),
        )
        var calls = rig.service.calls()
        assert_equal(calls[len(calls) - 1], "Release")


def test_a_renewal_with_another_directory_keeps_the_tree_when_the_bind_cannot_be_removed() raises:
    """A renewal answered with another directory whose old bind the system
    refuses to remove ends the mount with `cannot unmount <path>: <why>` and
    says the tree is kept until `tierstore unmount` releases it: nothing is
    released and nothing is bound again. Catches: a source released under a
    bind that is still there."""
    var rig = Rig("mscript_kept")
    rig.service.then_mount_dir(SCRIPTED_DIR)
    rig.service.then_mount_dir("/scripted/other")
    var fake = Fake.refusing_unmount("Device or resource busy (os error 16)")
    var said = mounting(rig.node(3 * UInt64(WATCH_MS)), SCRIPTED_ID, rig.at, rig.service, fake, rig.steps(fake))
    var at = rig.at
    assert_equal(
        said.done.value(),
        String(
            "cannot unmount ", at, ": Device or resource busy (os error 16); the tree is kept until `tierstore unmount ",
            at, "` releases it",
        ),
    )
    assert_equal(lines_text(fake.calls()), String("Bind ", SCRIPTED_DIR, " ", at))
    assert_equal(lines_text(rig.service.calls()), lines_text(listed("Prepare", "Prepare", "Mount", "Mount")))


def _unmount_said(path: String, var service: ScriptedCalls, var fake: Fake) -> String:
    """What `unmount` of `path` raises, or `unmounted`."""
    try:
        unmount(path, service^, fake^, LinesSpeaker())
    except e:
        return String(e)
    return String("unmounted")


def test_an_unmount_says_a_mount_table_it_cannot_read_and_a_release_that_fails() raises:
    """An unmount whose mount table cannot be read says so with the system's
    words and releases nothing; one of a path that is not mounted whose
    `Release` the service answers UNAVAILABLE says what the service
    answered. Catches: a table that cannot be read taken for a path that is
    not mounted, or a failed release taken for an unmount."""
    var rig = Rig("mscript_unmount")
    var said = _unmount_said(rig.at, rig.service.copy(), Fake.unreadable_at(1))
    assert_equal(said, "cannot read the mount table: Input/output error (os error 5)")
    assert_equal(len(rig.service.calls()), 0)
    rig.service.then_release(CODE_UNAVAILABLE, "busy")
    assert_equal(_unmount_said(rig.at, rig.service.copy(), Fake()), rig.answered("Unavailable", "busy"))
    assert_equal(lines_text(rig.service.calls()), "Release")


def test_the_steps_of_the_sleeper_note_what_fails_and_a_stop_given_before_ends_every_wait() raises:
    """The steps of the fake waits note a `Release` the service refuses, an
    unmount the mounter refuses and a path that is no link; a stop given
    before makes every wait end at once, uncounted. The scripted service
    keeps its script across `at` to another socket."""
    var rig = Rig("mscript_steps")
    rig.service.then_release(CODE_UNAVAILABLE, "busy")
    var fake = Fake.refusing_unmount("busy")
    var steps = rig.steps(fake)
    steps.at(1, STEP_RELEASE)
    steps.at(2, STEP_UNMOUNT)
    steps.at(3, STEP_OBSERVE_LINK)
    for _ in range(3):
        assert_false(steps.sleep_ms(WATCH_MS))
    var notes = steps.notes()
    assert_equal(len(notes), 3)
    assert_equal(notes[0], "the release failed")
    assert_equal(notes[1], "the unmount failed: busy")
    assert_true(notes[2].startswith("no link: "), notes[2])
    steps.stop_now()
    assert_true(steps.sleep_ms(WATCH_MS))
    assert_equal(steps.looks(), 3)
    var elsewhere = rig.service.at("other.sock")
    assert_equal(elsewhere.socket(), "other.sock")
    assert_equal(rig.service.socket(), String(scratch("mscript_steps"), "/scripted.sock"))


def test_the_fake_mounter_binds_over_a_bind_and_refuses_an_unmount_of_a_path_that_is_not_one() raises:
    """The fake mounter's table takes a bind over a path already bound (the
    last directory shows) and an unmount removes it; an unmount of a path
    that is not a mount point is `Invalid argument (os error 22)`, as
    umount(2) answers it."""
    var fake = Fake()
    fake.mounted_before("/a", "/at")
    fake.mounted_before("/b", "/at")
    fake.bind("/c", "/at")
    assert_equal(lines_text(fake.calls()), "Bind /c /at")
    fake.unmount("/at")
    var said = String()
    try:
        fake.unmount("/at")
    except e:
        said = String(e)
    assert_equal(said, "Invalid argument (os error 22)")


def main() raises:
    test_while_the_service_is_unavailable_it_is_asked_again_saying_each_new_reason_once()
    test_a_refusal_of_the_prepare_releases_the_source_and_is_told()
    test_a_mount_answered_with_another_status_releases_the_source_and_is_told()
    test_a_release_that_fails_is_said_with_how_to_finish_it()
    test_a_renewal_answered_with_another_directory_unmounts_and_binds_the_new_one()
    test_a_stop_while_the_tree_is_placed_again_releases_it_and_binds_nothing()
    test_a_placement_again_that_is_refused_ends_the_mount_with_the_refusal()
    test_a_path_already_mounted_is_refused_naming_its_tree_and_releases_nothing()
    test_the_sleeper_takes_its_most_waits_of_each_kind()
    test_the_sleeper_flags_a_test_that_waits_past_its_most_of_either_kind()
    test_a_mount_its_test_never_ends_is_flagged_at_the_sleepers_most_looks()
    test_a_stop_that_comes_between_the_steps_of_the_placement_releases_the_source()
    test_a_stop_while_the_mount_waits_for_the_service_releases_the_source()
    test_a_stop_that_comes_after_the_looks_or_after_a_renewal_ends_the_mount()
    test_a_renewal_with_another_directory_keeps_the_tree_when_the_bind_cannot_be_removed()
    test_an_unmount_says_a_mount_table_it_cannot_read_and_a_release_that_fails()
    test_the_steps_of_the_sleeper_note_what_fails_and_a_stop_given_before_ends_every_wait()
    test_the_fake_mounter_binds_over_a_bind_and_refuses_an_unmount_of_a_path_that_is_not_one()
    print("test_mount_scripted: PASS")
