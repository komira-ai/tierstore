# =============================================================================
# test_mount_link.mojo: the verbs `tierstore mount` and `tierstore unmount`
# with a link in place of a bind mount, as on macOS and on Linux without
# CAP_SYS_ADMIN, against the real mount provider called in process (the Rust
# release's crates/tierstore/src/server/verbs/mount_link_tests.rs). The link
# is ordinary file code, so these run on every system, unprivileged. The link
# points at the directory the provider answered; a path where something is is
# refused; a link there is taken as a mount; a renewal not answered with the
# directory links the path again; a link removed from another shell ends the
# mount; `unmount` removes the link and releases the tree; and a process
# without CAP_SYS_ADMIN is given the link.
# =============================================================================

from std.collections import Optional
from std.os import listdir
from std.testing import assert_equal, assert_false, assert_true

from libc.path_calls import FileKind, lstat, readlink
from tierstore_trees.mount_node import absolute, source_of
from tierstore_trees.mount_system import LinkMounter, SystemMounter, Way, mounter_of
from tierstore_trees.mount_testing import (
    ProviderCalls,
    STEP_NOT_PREPARED,
    STEP_OBSERVE_LINK,
    STEP_RELEASE,
    STEP_STOP,
    STEP_UNMOUNT,
    Served,
    Steps,
    ScriptedCalls,
    dir_of,
    lines_text,
    linked_line,
    listed,
    mounting,
    unknown,
)
from tierstore_trees.mount_verb import unmount
from tierstore_trees.provider_error import NOT_PREPARED_HERE
from tierstore_trees.seams import LinesSpeaker

comptime HOUR_MS: UInt64 = 3_600_000
comptime THIRD_OF_TWO_LOOKS: UInt64 = 30_000
"""A `trees.ttl_max` of 30 s: a third of it is two looks (of 5 s) at the path."""

comptime LinkSteps = Steps[ProviderCalls, LinkMounter]
comptime NobodySteps = Steps[ScriptedCalls, LinkMounter]


def _link_steps(served: Served, at: String) -> LinkSteps:
    return LinkSteps(served.calls.copy(), LinkMounter(), at)


def _gone(path: String) raises -> Bool:
    """Whether nothing is at `path`, a link not followed."""
    return not Bool(lstat(path))


def test_a_link_points_at_the_directory_the_mount_service_answered() raises:
    """A mount where nothing is makes the path a link to the directory the
    provider answered for its source, says so naming that directory, and at
    a stop removes the link, releases the source and says that too. Catches a
    link to another directory (the node's mount point, the tree's ref) or a
    link left behind at the stop. Ports
    `a_link_points_at_the_directory_the_mount_service_answered`."""
    var served = Served("mlink")
    var at = served.path("tree")
    var steps = _link_steps(served, at)
    steps.at(1, STEP_OBSERVE_LINK)
    steps.at(1, STEP_NOT_PREPARED)
    steps.at(2, STEP_STOP)
    var said = mounting(served.node(HOUR_MS), served.id, at, served.calls, LinkMounter(), steps)
    assert_false(Bool(said.done))
    var dir = dir_of(at)
    assert_equal(lines_text(steps.notes()), lines_text(listed(String("links to ", dir), String("mounted ", dir))))
    assert_equal(
        lines_text(said.err),
        lines_text(listed(linked_line(served.id, at, dir), String("tierstore mount: unmounted ", at))),
    )
    assert_true(_gone(at))
    assert_false(Bool(served.released(at)))


def _refused(served: Served, nobody: ScriptedCalls, at: String) raises -> String:
    """Why a link mount at `at` is refused, the service being `nobody`'s."""
    var steps = NobodySteps(nobody.copy(), LinkMounter(), at)
    var said = mounting(served.node(HOUR_MS), served.id, at, nobody, LinkMounter(), steps)
    assert_equal(len(said.err), 0)
    return said.done.value()


def test_a_path_that_exists_is_refused_for_a_link() raises:
    """A path where something is (an empty directory, a file), a path below
    a file, and a path whose parent does not exist are each refused naming
    the path, ask the service nothing (the scripted service records every
    call), and leave what is there as it was. Catches a link made inside an
    existing directory, a file replaced by a link, or a service asked about
    a path that can never be linked. Ports
    `a_path_that_exists_is_refused_for_a_link`."""
    var served = Served("mlink_exists")
    var nobody = ScriptedCalls(String(served.root, "/nobody.sock"))
    var wanted = String(" exists; name a path where nothing is, which is made a link to the tree")

    var empty = served.at
    assert_equal(_refused(served, nobody, empty), String(empty, wanted))
    assert_equal(len(listdir(empty)), 0)

    var file = served.path("file")
    with open(file, "w") as f:
        f.write("x")
    assert_equal(_refused(served, nobody, file), String(file, wanted))
    with open(file, "r") as f:
        assert_equal(f.read(), "x")

    var below = String(file, "/inner")
    assert_equal(_refused(served, nobody, below), String(below, ": Not a directory (os error 20)"))

    var orphan = String(absolute(served.root), "/no/such/tree")
    assert_equal(_refused(served, nobody, orphan), String(orphan, ": No such file or directory (os error 2)"))
    assert_equal(len(nobody.calls()), 0)


def test_a_link_at_the_path_is_refused_naming_the_tree_it_shows() raises:
    """A link at the path, whose source holds a tree, is taken as a mount: a
    mount of another tree there is refused naming the tree the source holds,
    leaves the link where it points, and releases nothing. Catches a second
    mount that replaces a running mount's link or releases its tree. Ports
    `a_link_at_the_path_is_refused_naming_the_tree_it_shows`."""
    var served = Served("mlink_held")
    var at = served.path("tree")
    var dir = served.placed(at)
    var link = LinkMounter()
    link.bind(dir, at)
    var steps = _link_steps(served, at)
    var said = mounting(served.node(HOUR_MS), unknown(), at, served.calls, link, steps)
    assert_equal(said.done.value(), String(at, " has tree ", served.id, " mounted; unmount it first"))
    assert_equal(readlink(at), dir)
    var again = served.calls.copy()
    assert_equal(again.mount(source_of(at)), dir)


def test_a_refused_tree_leaves_nothing_at_the_path() raises:
    """A tree the service refuses (an id the store has no tree of) is told as
    for a bind, releases the source and leaves nothing at the path. Catches a
    link made before the tree is placed, or left after a refusal. Ports
    `a_refused_tree_leaves_nothing_at_the_path`."""
    var served = Served("mlink_unknown")
    var at = served.path("tree")
    var steps = _link_steps(served, at)
    var said = mounting(served.node(HOUR_MS), unknown(), at, served.calls, LinkMounter(), steps)
    assert_equal(said.done.value(), String("no tree ", unknown(), " in this store"))
    assert_true(_gone(at))
    assert_false(Bool(served.released(at)))


def test_a_renewal_not_answered_with_the_directory_links_the_path_again() raises:
    """A renewal not answered with the directory (the source released behind
    the mount's back) removes the link, places the tree again and makes the
    link again to the directory the provider answers, and the mount goes on
    until its stop. Catches a link left pointing at a placement that is gone,
    or a second link refused because the first is still there. Ports
    `a_renewal_not_answered_with_the_directory_links_the_path_again`."""
    var served = Served("mlink_again")
    var at = served.path("tree")
    var steps = _link_steps(served, at)
    steps.at(1, STEP_RELEASE)
    steps.at(3, STEP_OBSERVE_LINK)
    steps.at(4, STEP_STOP)
    # A third of `trees.ttl_max` is two looks: the renewal after the second fails.
    var said = mounting(served.node(THIRD_OF_TWO_LOOKS), served.id, at, served.calls, LinkMounter(), steps)
    assert_false(Bool(said.done))
    var dir = dir_of(at)
    assert_equal(lines_text(steps.notes()), String("links to ", dir))
    assert_equal(
        lines_text(said.err),
        lines_text(
            listed(
                linked_line(served.id, at, dir),
                String(
                    "tierstore mount: the renewal of ", at, " was answered the mount service at ", served.calls.socket(),
                    " answered Unavailable: ", NOT_PREPARED_HERE, "; mounting it again",
                ),
                String("tierstore mount: unmounted ", at),
            )
        ),
    )
    assert_true(_gone(at))
    assert_false(Bool(served.released(at)))


def test_a_link_removed_elsewhere_ends_the_mount_and_releases() raises:
    """A link removed from another shell ends the mount at the next look: the
    source is released and the verb says so. Catches a mount that holds its
    tree with nothing at its path. Ports
    `a_link_removed_elsewhere_ends_the_mount_and_releases`."""
    var served = Served("mlink_gone")
    var at = served.path("tree")
    var steps = _link_steps(served, at)
    steps.at(1, STEP_UNMOUNT)
    var said = mounting(served.node(HOUR_MS), served.id, at, served.calls, LinkMounter(), steps)
    assert_false(Bool(said.done))
    assert_equal(len(steps.notes()), 0)
    assert_equal(
        lines_text(said.err),
        lines_text(
            listed(
                linked_line(served.id, at, dir_of(at)),
                String("tierstore mount: ", at, " was unmounted; the tree is released"),
            )
        ),
    )
    assert_true(_gone(at))
    assert_false(Bool(served.released(at)))


def test_unmount_removes_the_link_and_releases() raises:
    """`unmount` of a path that is a link removes the link and releases the
    source; a second `unmount` there, with nothing left, succeeds; and
    `unmount` of a directory, which is no link, releases the source and
    leaves the directory. Catches a link left after the unmount, a tree left
    held, or a person's own directory removed. Ports
    `unmount_removes_the_link_and_releases`."""
    var served = Served("unmlink")
    var at = served.path("tree")
    var dir = served.placed(at)
    var link = LinkMounter()
    link.bind(dir, at)
    var speaker = LinesSpeaker()
    var line = String("tierstore unmount: unmounted ", at)
    for _ in range(2):
        unmount(at, served.calls.copy(), LinkMounter(), speaker.copy())
        assert_true(_gone(at))
        assert_false(Bool(served.released(at)))
    assert_equal(lines_text(speaker.err_lines()), lines_text(listed(line, line)))

    var kept = served.at
    _ = served.placed(kept)
    var kept_speaker = LinesSpeaker()
    unmount(kept, served.calls.copy(), LinkMounter(), kept_speaker.copy())
    assert_equal(lines_text(kept_speaker.err_lines()), String("tierstore unmount: unmounted ", kept))
    assert_true(lstat(kept).value().kind == FileKind.DIRECTORY)
    assert_false(Bool(served.released(kept)))


def test_without_cap_sys_admin_the_mount_is_a_link_and_unmount_removes_it() raises:
    """A process whose effective capabilities lack CAP_SYS_ADMIN (the status
    given here) is given the link and not the bind; its mount makes the path
    a link to the directory the service answered, says so, and at a stop
    removes the link and releases the tree; and `unmount` with that mounter
    removes a tree's link at the path and releases the tree. Catches a bind
    tried without the capability, or a link the stop or `unmount` leaves.
    Ports `without_cap_sys_admin_the_mount_is_a_link_and_unmount_removes_it`."""
    var mounter = mounter_of(Optional[String](String("CapEff:\t0000000000000001\n")))
    assert_true(mounter.way() == Way.LINK)
    var served = Served("mlink_noadmin")
    var at = served.path("tree")
    var steps = Steps[ProviderCalls, SystemMounter](served.calls.copy(), mounter.copy(), at)
    steps.at(1, STEP_OBSERVE_LINK)
    steps.at(2, STEP_STOP)
    var said = mounting(served.node(HOUR_MS), served.id, at, served.calls, mounter, steps)
    assert_false(Bool(said.done))
    var dir = dir_of(at)
    assert_equal(lines_text(steps.notes()), String("links to ", dir))
    assert_equal(
        lines_text(said.err),
        lines_text(listed(linked_line(served.id, at, dir), String("tierstore mount: unmounted ", at))),
    )
    assert_true(_gone(at))
    assert_false(Bool(served.released(at)))

    var placed = served.placed(at)
    var bound = mounter.copy()
    bound.bind(placed, at)
    var speaker = LinesSpeaker()
    unmount(at, served.calls.copy(), mounter.copy(), speaker.copy())
    assert_equal(lines_text(speaker.err_lines()), String("tierstore unmount: unmounted ", at))
    assert_true(_gone(at))
    assert_false(Bool(served.released(at)))


def main() raises:
    test_a_link_points_at_the_directory_the_mount_service_answered()
    test_a_path_that_exists_is_refused_for_a_link()
    test_a_link_at_the_path_is_refused_naming_the_tree_it_shows()
    test_a_refused_tree_leaves_nothing_at_the_path()
    test_a_renewal_not_answered_with_the_directory_links_the_path_again()
    test_a_link_removed_elsewhere_ends_the_mount_and_releases()
    test_unmount_removes_the_link_and_releases()
    test_without_cap_sys_admin_the_mount_is_a_link_and_unmount_removes_it()
    print("test_mount_link: PASS")
