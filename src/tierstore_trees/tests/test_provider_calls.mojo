# =============================================================================
# test_provider_calls.mojo: the four calls of the mount provider against a
# real tree store and a store in memory: a source prepared and mounted at its
# path, the refusals of what a request names, the preparation tried again,
# the release and the sweep, and a restart. It ports the tests of the Rust
# release's crates/tierstore/src/server/provider/sources_tests.rs,
# release_tests.rs, slots_tests.rs and content_addressed_tests.rs that need
# no file system, no cache read path and no metrics.
#
# A Mount here runs the preparation it would wait for in Rust: where a Rust
# test holds a read open to see a Mount wait, this provider has no wait.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache import TreeStore as NodeTrees, TreesConfig
from tierstore_cache.tree_store_testing import AllHeld, at_one, fs_at, small_tree
from tierstore_trees.memory_store import MemoryStore
from tierstore_trees.provider import MountProvider, ProviderSettings
from tierstore_trees.seams import VirtualTicks
from tierstore_trees.provider_error import NOT_PREPARED_HERE
from tierstore_trees.provider_testing import (
    AGENT,
    HOUR_MS,
    MOUNT,
    Rig,
    path_of,
    place_of,
    source,
)
from tierstore_trees.provider_wire import KeptAttempt, Source
from tierstore_trees.folder_tree import tree_from_folder
from tierstore_trees.provider_testing import make_folder
from tierstore_trees.testing import scratch, write_file
from tstr_codec import BlobSource, TreeDigest
from tstree_codec import ListEntry, TreeList

comptime REF_WHY = "3 the ref is not the key of a tree list: cas/l/ and 64 lowercase hex digits"


def _put(mut rig: Rig, bytes: List[UInt8]) -> String:
    """Puts `bytes` in the store at the key of a tree list, `cas/l/` and
    their SHA-256, and answers the key."""
    var key = String("cas/l/", TreeDigest.of(Span(bytes)).hex())
    rig.provider.reader().plant(key, bytes.copy())
    return key^


def _empty_files(names: List[String]) raises -> List[UInt8]:
    """The version 1 list of empty files at `names`."""
    var entries = List[ListEntry]()
    for i in range(len(names)):
        entries.append(ListEntry.file(names[i], 0o644, 0))
    return TreeList(entries^).encode()


def _refusal(mut rig: Rig, run: String, key: String) -> String:
    """What a Mount of the source `run`/0, prepared with `key`, answers."""
    var prepared = rig.prepare_said(source(run, 0), key)
    if prepared != "ok":
        return prepared
    return rig.mount_said(source(run, 0))


def _no_keep() -> List[String]:
    return List[String]()


def _no_attempts() -> List[KeptAttempt]:
    return List[KeptAttempt]()


def _one(run: String) -> List[String]:
    var out = List[String]()
    out.append(run)
    return out^


def _sidecar_bytes() raises -> Int:
    """The length of the L2 sidecar of the rig's tree."""
    var folder = String(scratch("provider-sidecar-probe"), "/folder")
    make_folder(folder)
    return len(tree_from_folder(folder, "cas/").manifest)


def test_a_prepared_source_is_placed_at_its_path_and_no_file_is_read() raises:
    """A Prepare answers at once and reads nothing; the Mount answers
    /run/tierstore/fs/mount-provider/<agent>/<run>/0, the tree is placed at
    that path with `bin/tool` and `empty` in it, not ready; the sidecar was
    read once and the list and the files not at all. Catches a Prepare that
    reads before it answers, a tree placed at another path, or a preparation
    that reads the list when the sidecar is there."""
    var rig = Rig("provider-placed")
    rig.provider.prepare(source("js.1", 0), rig.key, 1)
    assert_equal(len(rig.provider.reader().log), 0)
    assert_equal(rig.provider.waiting(), 1)
    assert_equal(rig.provider.mount(source("js.1", 0)), path_of("js.1", 0))
    assert_equal(path_of("js.1", 0), String(MOUNT, "/mount-provider/6167656e742d31/6a732e31/0"))
    var now = rig.provider.ticks().now
    var tool = rig.provider.trees().locate_fs(String(place_of("js.1", 0), "/bin/tool"), now)
    assert_true(Bool(tool))
    assert_equal(tool.value().path, "bin/tool")
    assert_true(Bool(rig.provider.trees().locate_fs(String(place_of("js.1", 0), "/empty"), now)))
    var placed = rig.provider.trees().placement(tool.value().placement, now)
    assert_true(placed.value().tree == rig.tree.id)
    assert_equal(rig.gets(rig.sidecar), 1)
    assert_equal(rig.gets(rig.key), 0)
    assert_equal(len(rig.provider.reader().log), 1)
    assert_equal(rig.provider.waiting(), 0)


def test_work_runs_the_preparations_waiting_and_a_mount_then_reads_nothing() raises:
    """Two sources prepared: `work` runs both preparations, in order, and
    answers 2; a second `work` runs none; the Mounts then read nothing.
    Catches a preparation run twice, or one left to the Mount after `work`."""
    var rig = Rig("provider-work")
    rig.provider.prepare(source("js.1", 0), rig.key, 1)
    rig.provider.prepare(source("js.1", 1), rig.key, 0)
    assert_equal(rig.provider.work(), 2)
    assert_equal(rig.provider.work(), 0)
    assert_equal(rig.gets(rig.sidecar), 2)
    assert_equal(rig.provider.mount(source("js.1", 1)), path_of("js.1", 1))
    assert_equal(rig.provider.mount(source("js.1", 0)), path_of("js.1", 0))
    assert_equal(rig.gets(rig.sidecar), 2)
    assert_equal(rig.provider.held(), 2)


def test_a_ref_the_provider_cannot_use_is_refused_with_its_reason() raises:
    """With trees of at most 5000 bytes and lists of at most the length of
    the rig's sidecar: a ref with nothing at it is `no tree list at <ref>`; a
    version 1 list with a line that is not an entry is refused with the
    line; a file of 5 bytes with no sha256 is refused; a file `a` and a file
    `a/b` is `the tree is refused: file and directory at one path "a/b"`; a
    tree of 40 files whose sidecar is over the bound is `the L2 sidecar <key>
    is over <bound> bytes`; and the rig's tree of 6000 bytes, whose sidecar is
    exactly the bound and is read, is `the tree is refused: tree too large:
    6000 bytes of files, at most 5000`. Each is FAILED_PRECONDITION and none
    is placed. Catches a refusal answered UNAVAILABLE, which an agent would
    ask again for ever, a reason lost, or a bound off by one."""
    var bound = _sidecar_bytes()
    var rig = Rig(
        "provider-refused",
        TreesConfig(max_bytes=5000),
        ProviderSettings(String(MOUNT), 16384, UInt64(bound)),
    )
    var missing = String("cas/l/", TreeDigest.of("never written".as_bytes()).hex())
    assert_equal(_refusal(rig, "js.missing", missing), String("9 no tree list at ", missing))
    var malformed = List[UInt8]()
    malformed.extend(Span('{"format":"tierstore.tree-list","version":1}\n{}\n'.as_bytes()))
    var key = _put(rig, malformed)
    assert_true(_refusal(rig, "js.malformed", key).startswith("9 tree list line 2: malformed: "))
    var unhashed = List[ListEntry]()
    unhashed.append(ListEntry.file("a", 0o644, 5, BlobSource("k", 0), None))
    key = _put(rig, TreeList(unhashed^).encode())
    assert_equal(_refusal(rig, "js.unhashed", key), "9 tree list line 2: file without sha256")
    var below = List[String]()
    below.append("a")
    below.append("a/b")
    key = _put(rig, _empty_files(below))
    assert_equal(_refusal(rig, "js.below", key), '9 the tree is refused: file and directory at one path "a/b"')
    var folder = String(scratch("provider-refused-forty"), "/folder")
    for n in range(40):
        var name = String("/file-", n) if n >= 10 else String("/file-0", n)
        write_file(String(folder, name), List[UInt8](), 0o644)
    var forty = tree_from_folder(folder, "cas/")
    assert_true(len(forty.manifest) > bound)
    var forty_key = String("cas/l/", forty.id.hex())
    rig.provider.reader().plant(forty_key, forty.list.copy())
    rig.provider.reader().plant(String("cas/l2/", forty.id.hex()), forty.manifest.copy())
    assert_equal(
        _refusal(rig, "js.long", forty_key),
        String("9 the L2 sidecar cas/l2/", forty.id.hex(), " is over ", bound, " bytes"),
    )
    assert_equal(
        _refusal(rig, "js.large", rig.key.copy()), "9 the tree is refused: tree too large: 6000 bytes of files, at most 5000"
    )
    assert_equal(len(rig.paths()), 0)


def test_a_list_read_for_want_of_a_sidecar_over_the_bound_is_refused() raises:
    """A version 1 list of one byte more than the bound, with no sidecar, is
    `the tree list is over <bound> bytes`, and one of exactly the bound is
    read. Catches a list read whole past its bound."""
    var names = List[String]()
    names.append("a")
    var list = _empty_files(names)
    var rig = Rig("provider-list-bound", TreesConfig(), ProviderSettings(String(MOUNT), 16384, UInt64(len(list) - 1)))
    var key = _put(rig, list)
    assert_equal(_refusal(rig, "js.1", key), String("9 the tree list is over ", len(list) - 1, " bytes"))
    var exact = Rig("provider-list-exact", TreesConfig(), ProviderSettings(String(MOUNT), 16384, UInt64(len(list))))
    key = _put(exact, list)
    assert_equal(_refusal(exact, "js.1", key), path_of("js.1", 0))


def test_a_tree_with_no_sidecar_is_placed_from_its_list() raises:
    """With the sidecar gone, the version 2 list itself is read after the
    sidecar's absence and the tree is placed from it; a version 1 list of an
    empty file is placed too. Catches a tree refused for want of a sidecar,
    which a put of an older release leaves."""
    var rig = Rig("provider-no-sidecar")
    rig.provider.reader().forget(rig.sidecar)
    assert_equal(rig.mounted("js.1", 0), path_of("js.1", 0))
    assert_equal(rig.gets(rig.sidecar), 1)
    assert_equal(rig.gets(rig.key), 1)
    var names = List[String]()
    names.append("only")
    var key = _put(rig, _empty_files(names))
    assert_equal(_refusal(rig, "js.v1", key), path_of("js.v1", 0))
    var now = rig.provider.ticks().now
    assert_true(Bool(rig.provider.trees().locate_fs(String(place_of("js.v1", 0), "/only"), now)))


def test_a_failed_preparation_is_begun_again_by_the_next_mount() raises:
    """A read of the sidecar answered 500 makes the Mount UNAVAILABLE `the L2
    sidecar <key> was not read: <the store's words>`; the next Mount reads
    again and answers the path. Catches a failed read kept as a refusal, so
    that the source never mounts."""
    var rig = Rig("provider-fail-mount")
    rig.provider.reader().answer_once("GET", rig.sidecar, 500)
    rig.provider.prepare(source("js.1", 0), rig.key, 1)
    assert_equal(
        rig.mount_said(source("js.1", 0)),
        String(
            "14 the L2 sidecar ",
            rig.sidecar,
            " was not read: StoreError[TRANSPORT] GET mem://",
            rig.sidecar,
            " status=500",
        ),
    )
    assert_equal(rig.provider.mount(source("js.1", 0)), path_of("js.1", 0))
    assert_equal(rig.gets(rig.sidecar), 2)


def test_a_failed_preparation_is_begun_again_by_the_next_prepare() raises:
    """After a failed read, a Prepare with the same ref answers at once and
    makes the source wait for its preparation again; `work` reads the
    sidecar again and the Mount answers. Catches a Prepare that leaves a
    failed source failed."""
    var rig = Rig("provider-fail-prepare")
    rig.provider.reader().answer_once("GET", rig.sidecar, 503)
    rig.provider.prepare(source("js.1", 0), rig.key, 1)
    assert_equal(rig.provider.work(), 1)
    assert_equal(rig.provider.waiting(), 0)
    rig.provider.prepare(source("js.1", 0), rig.key, 1)
    assert_equal(rig.provider.waiting(), 1)
    assert_equal(rig.provider.work(), 1)
    assert_equal(rig.gets(rig.sidecar), 2)
    assert_equal(rig.provider.mount(source("js.1", 0)), path_of("js.1", 0))


def test_a_failed_read_of_the_list_is_unavailable_and_tried_again() raises:
    """With no sidecar, a read of the list answered 500 is UNAVAILABLE `the
    tree list was not read: <the store's words>`, and the next Mount places
    the tree. Catches a failed read of the list taken for no list."""
    var rig = Rig("provider-fail-list")
    rig.provider.reader().forget(rig.sidecar)
    rig.provider.reader().answer_once("GET", rig.key, 500)
    rig.provider.prepare(source("js.1", 0), rig.key, 1)
    assert_equal(
        rig.mount_said(source("js.1", 0)),
        String("14 the tree list was not read: StoreError[TRANSPORT] GET mem://", rig.key, " status=500"),
    )
    assert_equal(rig.provider.mount(source("js.1", 0)), path_of("js.1", 0))


def test_a_tree_the_node_cannot_make_now_is_unavailable() raises:
    """With room for no placement, the Mount is UNAVAILABLE `the tree was not
    made: too many placements: ...`, and asks again at the next Mount. Catches
    a store full for now taken for a tree refused for ever."""
    var rig = Rig("provider-unmade", TreesConfig(max_placements=0))
    var why = String(
        "14 the tree was not made: too many placements: placements: budget 0, held 0 (0 in use), needed 1: every",
        " item that holds it is in use",
    )
    assert_equal(_refusal(rig, "js.1", rig.key.copy()), why)
    assert_equal(rig.mount_said(source("js.1", 0)), why)
    assert_equal(rig.gets(rig.sidecar), 2)


def test_a_source_past_the_cap_of_placements_mounts_once_a_held_source_is_released() raises:
    """With room for two placements, a third source's Mount is UNAVAILABLE
    with the store's words; once one of the two is released the third
    mounts. Catches a release that leaves its placement's room taken."""
    var rig = Rig("provider-cap", TreesConfig(max_placements=2))
    assert_equal(rig.mounted("js.1", 0), path_of("js.1", 0))
    assert_equal(rig.mounted("js.1", 1), path_of("js.1", 1))
    assert_equal(
        _refusal(rig, "js.2", rig.key.copy()),
        String(
            "14 the tree was not made: too many placements: placements: budget 2, held 2 (2 in use), needed 1:",
            " every item that holds it is in use",
        ),
    )
    assert_equal(rig.release_said(source("js.1", 0)), "ok")
    assert_equal(rig.provider.mount(source("js.2", 0)), path_of("js.2", 0))


def test_bad_sources_refs_and_modes_are_refused_by_name() raises:
    """No source is `no source`; an empty agent and a run of 121 bytes are
    refused by name and a run of 120 taken; a ref not under `cas/l/`, too
    short, or in uppercase is refused with the form of a ref; the modes
    READ_WRITE, COPY_ON_WRITE and 99 are `tierstore makes read-only trees:
    the mode must be READ_ONLY`, and none (0) is taken; a source is checked
    before its ref, and the ref before the mode; a Mount and a Release of no
    source, and a Sweep of no agent, are refused by name. Catches a request
    taken with a name or a mode the provider cannot honour."""
    var rig = Rig("provider-bad")
    var key = rig.key
    var long_run = String()
    for _ in range(120):
        long_run += "r"
    assert_equal(rig.prepare_said(None, key), "3 no source")
    assert_equal(rig.prepare_said(Source("", "js.1", 0, 0), key), "3 the agent is 1 to 120 bytes")
    assert_equal(rig.prepare_said(Source(AGENT, String(long_run, "r"), 0, 0), key), "3 the run is 1 to 120 bytes")
    assert_equal(rig.prepare_said(Source(AGENT, long_run, 0, 0), key), "ok")
    assert_equal(rig.prepare_said(source("js.1", 0), key.replace("cas/l/", "cas/t/")), REF_WHY)
    assert_equal(rig.prepare_said(source("js.1", 0), "cas/l/other"), REF_WHY)
    assert_equal(rig.prepare_said(source("js.1", 0), String(key[byte = 0 : key.byte_length() - 1])), REF_WHY)
    assert_equal(rig.prepare_said(source("js.1", 0), key.upper().replace("CAS/L/", "cas/l/")), REF_WHY)
    var read_only = "9 tierstore makes read-only trees: the mode must be READ_ONLY"
    assert_equal(rig.prepare_said(source("js.1", 0), key, 2), read_only)
    assert_equal(rig.prepare_said(source("js.1", 0), key, 3), read_only)
    assert_equal(rig.prepare_said(source("js.1", 0), key, 99), read_only)
    assert_equal(rig.prepare_said(source("js.1", 0), key, -1), read_only)
    assert_equal(rig.prepare_said(source("js.1", 0), key, 0), "ok")
    assert_equal(rig.prepare_said(None, "bad", 2), "3 no source")
    assert_equal(rig.prepare_said(source("js.2", 0), "bad", 2), REF_WHY)
    assert_equal(rig.mount_said(None), "3 no source")
    assert_equal(rig.release_said(None), "3 no source")
    var swept = String("ok")
    try:
        _ = rig.provider.sweep("", _no_keep(), _no_attempts())
    except e:
        swept = String(e.code, " ", e.reason)
    assert_equal(swept, "3 the agent is 1 to 120 bytes")


def test_prepare_is_idempotent_by_source_and_ref() raises:
    """A second Prepare of a mounted source with its ref is a success that
    reads nothing; one with another ref is FAILED_PRECONDITION `the source
    was prepared with another ref, <first ref>`. Catches a second Prepare
    that prepares again, or that silently takes another tree."""
    var rig = Rig("provider-idempotent")
    assert_equal(rig.mounted("js.1", 0), path_of("js.1", 0))
    assert_equal(rig.prepare_said(source("js.1", 0), rig.key.copy()), "ok")
    assert_equal(rig.provider.waiting(), 0)
    assert_equal(rig.gets(rig.sidecar), 1)
    var other = String("cas/l/", TreeDigest().hex())
    assert_equal(
        rig.prepare_said(source("js.1", 0), other), String("9 the source was prepared with another ref, ", rig.key)
    )
    assert_equal(rig.provider.held(), 1)


def test_a_refused_source_stays_refused_and_a_release_ends_it() raises:
    """A source whose list is missing stays refused through a Prepare with
    the same ref and a second Mount, reading nothing more; once released, a
    Prepare with a good ref places it. Catches a refusal read again at every
    call, or kept past a release."""
    var rig = Rig("provider-refused-sticky")
    var missing = String("cas/l/", TreeDigest.of("gone".as_bytes()).hex())
    var why = String("9 no tree list at ", missing)
    assert_equal(_refusal(rig, "js.1", missing), why)
    var reads = len(rig.provider.reader().log)
    assert_equal(rig.prepare_said(source("js.1", 0), missing), "ok")
    assert_equal(rig.mount_said(source("js.1", 0)), why)
    assert_equal(len(rig.provider.reader().log), reads)
    assert_equal(rig.release_said(source("js.1", 0)), "ok")
    assert_equal(rig.mounted("js.1", 0), path_of("js.1", 0))


def test_release_removes_the_placement_and_is_idempotent() raises:
    """A Release of a mounted source takes its placement away; a second
    Release and one of a source never prepared are successes; a Mount after
    it is UNAVAILABLE `the source is not prepared here`; a Prepare and a
    Mount then place it again. Catches a release that leaves the tree, or
    one refused for a source already gone, which an agent's retry would
    meet."""
    var rig = Rig("provider-release")
    assert_equal(rig.mounted("js.1", 0), path_of("js.1", 0))
    assert_equal(rig.release_said(source("js.1", 0)), "ok")
    assert_false(Bool(rig.provider.trees().locate_fs(place_of("js.1", 0), rig.provider.ticks().now)))
    assert_equal(rig.provider.held(), 0)
    assert_equal(rig.release_said(source("js.1", 0)), "ok")
    assert_equal(rig.release_said(source("js.never", 3)), "ok")
    assert_equal(rig.mount_said(source("js.1", 0)), String("14 ", NOT_PREPARED_HERE))
    assert_equal(rig.mounted("js.1", 0), path_of("js.1", 0))


def test_a_release_before_the_preparation_ran_reads_nothing() raises:
    """A source prepared and released before any Mount or `work` is
    forgotten without a read, and a later `work` runs nothing. Catches a
    release that leaves a preparation to place a tree nobody holds."""
    var rig = Rig("provider-release-early")
    rig.provider.prepare(source("js.1", 0), rig.key, 1)
    assert_equal(rig.release_said(source("js.1", 0)), "ok")
    assert_equal(rig.provider.work(), 0)
    assert_equal(len(rig.provider.reader().log), 0)
    assert_equal(len(rig.paths()), 0)


def test_a_tree_two_sources_share_goes_with_the_last_release() raises:
    """Two sources of one tree: two placements of one tree; the first release
    leaves one placement and the tree, the second leaves none. Catches a
    release that takes away a tree another source still mounts."""
    var rig = Rig("provider-shared")
    _ = rig.mounted("js.1", 0)
    _ = rig.mounted("js.2", 0)
    assert_equal(rig.provider.trees().placement_count(), 2)
    assert_equal(rig.provider.trees().tree_count(), 1)
    assert_equal(rig.release_said(source("js.1", 0)), "ok")
    assert_equal(rig.provider.trees().placement_count(), 1)
    assert_equal(rig.provider.trees().tree_count(), 1)
    assert_equal(rig.provider.mount(source("js.2", 0)), path_of("js.2", 0))
    assert_equal(rig.release_said(source("js.2", 0)), "ok")
    assert_equal(rig.provider.trees().placement_count(), 0)
    assert_equal(rig.provider.trees().tree_count(), 0)


def test_a_sweep_releases_the_runs_not_kept_and_leaves_other_agents() raises:
    """agent-1's js.1/0, js.2/0 and js.2/1, and agent-2's js.1/0: a sweep of
    agent-1 keeping js.2 releases 1; one of agent-2 keeping js.1 releases 0;
    one of agent-1 keeping nothing releases 2; agent-2's tree is left.
    Catches a sweep that releases another agent's sources or a kept run's."""
    var rig = Rig("provider-sweep")
    _ = rig.mounted("js.1", 0)
    _ = rig.mounted("js.2", 0)
    _ = rig.mounted("js.2", 1)
    rig.provider.prepare(Source("agent-2", "js.1", 0, 0), rig.key, 1)
    _ = rig.provider.mount(Source("agent-2", "js.1", 0, 0))
    assert_equal(rig.provider.sweep(AGENT, _one("js.2"), _no_attempts()), UInt32(1))
    assert_equal(rig.provider.sweep("agent-2", _one("js.1"), _no_attempts()), UInt32(0))
    assert_equal(rig.provider.sweep(AGENT, _no_keep(), _no_attempts()), UInt32(2))
    var left = rig.paths()
    assert_equal(len(left), 1)
    assert_equal(left[0], "mount-provider/6167656e742d32/6a732e31/0")
    assert_equal(rig.provider.held(), 1)


def test_a_sweep_releases_a_source_whose_preparation_has_not_run() raises:
    """A source prepared and not yet placed is swept and counted, and its
    preparation never runs. Catches a sweep that sees placements alone."""
    var rig = Rig("provider-sweep-waiting")
    rig.provider.prepare(source("js.1", 0), rig.key, 1)
    assert_equal(rig.provider.sweep(AGENT, _no_keep(), _no_attempts()), UInt32(1))
    assert_equal(rig.provider.work(), 0)
    assert_equal(rig.provider.held(), 0)


def test_after_a_restart_the_placements_are_found_by_their_paths() raises:
    """A provider started again over the same tree store holds no source,
    and still answers a Mount of js.1/0 with its path (renewing its lease),
    a Mount of js.9 `not prepared here`, a Release of js.1/0, and a sweep of
    what is left; a source prepared again after the restart mounts. Catches
    a restart that loses the trees the mount still shows, or that cannot
    release them."""
    var rig = Rig("provider-restart")
    _ = rig.mounted("js.1", 0)
    _ = rig.mounted("js.2", 0)
    _ = rig.mounted("js.3", 0)
    rig.later(3 * HOUR_MS)
    rig.restarted()
    assert_equal(rig.provider.held(), 0)
    assert_equal(rig.provider.mount(source("js.1", 0)), path_of("js.1", 0))
    var now = rig.provider.ticks().now
    var at = rig.provider.trees().locate_fs(place_of("js.1", 0), now).value().placement.copy()
    assert_equal(rig.provider.trees().placement(at, now).value().expires_ms, now + 24 * HOUR_MS)
    assert_equal(rig.mount_said(source("js.9", 0)), String("14 ", NOT_PREPARED_HERE))
    assert_equal(rig.release_said(source("js.1", 0)), "ok")
    assert_equal(rig.prepare_said(source("js.3", 0), rig.key.copy()), "ok")
    assert_equal(rig.provider.mount(source("js.3", 0)), path_of("js.3", 0))
    assert_equal(rig.provider.sweep(AGENT, _one("js.3"), _no_attempts()), UInt32(1))
    assert_equal(len(rig.paths()), 1)


def test_a_placement_above_a_sources_path_is_not_the_sources() raises:
    """A placement at the run directory of agent-1's js.9 is not the source
    js.9/0's: its Mount is `not prepared here`, its Release changes nothing,
    a sweep of agent-1 keeping js.1 releases nothing, and the placement is
    left. Catches a source that takes a placement above its path for its
    own, which a release or a sweep would then take away."""
    var rig = Rig("provider-above")
    _ = rig.mounted("js.1", 0)
    var place = place_of("js.9", 0)
    var run_dir = String(place[byte = 0 : place.byte_length() - 2])
    _ = rig.provider.trees().create(small_tree(), at_one(fs_at(run_dir)), None, False, rig.provider.ticks().now)
    assert_equal(rig.mount_said(source("js.9", 0)), String("14 ", NOT_PREPARED_HERE))
    assert_equal(rig.release_said(source("js.9", 0)), "ok")
    assert_equal(rig.provider.sweep(AGENT, _one("js.1"), _no_attempts()), UInt32(0))
    assert_equal(len(rig.paths()), 2)


def test_a_release_the_store_cannot_make_is_unavailable() raises:
    """A provider over a tree store that does not hold its lock answers a
    Release of a placed source UNAVAILABLE `the placement was not released:
    this node does not hold the lock of its cache directory`, and a sweep
    the same. Catches a release answered as done when the tree is still
    there."""
    var rig = Rig("provider-release-read-only")
    _ = rig.mounted("js.1", 0)
    rig.restarted(owned=False)
    var why = "14 the placement was not released: this node does not hold the lock of its cache directory"
    assert_equal(rig.release_said(source("js.1", 0)), why)
    var swept = String("ok")
    try:
        _ = rig.provider.sweep(AGENT, _no_keep(), _no_attempts())
    except e:
        swept = String(e.code, " ", e.reason)
    assert_equal(swept, why)
    assert_equal(rig.provider.mount(source("js.1", 0)), path_of("js.1", 0))


def test_a_list_that_does_not_hash_to_its_key_is_refused() raises:
    """A version 1 list put at the key of other bytes is refused with the
    digest it was meant to have and the one it has; a version 2 list the
    same. Catches a tree placed under an id its list does not have."""
    var rig = Rig("provider-wrong-hash")
    var names = List[String]()
    names.append("a")
    var list = _empty_files(names)
    var claimed = TreeDigest.of("other".as_bytes())
    var key = String("cas/l/", claimed.hex())
    rig.provider.reader().plant(key, list.copy())
    var actual = TreeDigest.of(Span(list))
    var why = String(
        "9 tree list digest mismatch: expected ", claimed.hex(), ", the bytes hash to ", actual.hex()
    )
    assert_equal(_refusal(rig, "js.v1", key), why)
    var v2_key = String("cas/l/", TreeDigest.of("other v2".as_bytes()).hex())
    rig.provider.reader().plant(v2_key, rig.tree.list.copy())
    assert_equal(
        _refusal(rig, "js.v2", v2_key),
        String(
            "9 tree list digest mismatch: expected ",
            TreeDigest.of("other v2".as_bytes()).hex(),
            ", the bytes hash to ",
            rig.tree.id.hex(),
        ),
    )


def test_a_placement_whose_lease_ended_is_made_again() raises:
    """24 hours and a minute after the Mount the lease has ended: the
    placement is gone, a Mount is UNAVAILABLE `the tree is gone: it is being
    prepared again`, and the next Mount places it again. Catches a Mount
    that answers a directory that no longer holds the tree."""
    var rig = Rig("provider-lease")
    _ = rig.mounted("js.1", 0)
    rig.later(24 * HOUR_MS + 60_000)
    assert_false(Bool(rig.provider.trees().locate_fs(place_of("js.1", 0), rig.provider.ticks().now)))
    assert_equal(rig.mount_said(source("js.1", 0)), "14 the tree is gone: it is being prepared again")
    assert_equal(rig.provider.waiting(), 1)
    assert_equal(rig.provider.mount(source("js.1", 0)), path_of("js.1", 0))


def test_a_mount_renews_the_lease_to_the_longest() raises:
    """A Mount 20 hours after the placement moves its lease to 24 hours from
    the Mount, so that 30 hours after the placement the tree is still
    there. Catches a Mount that leaves the lease of its preparation, so a
    long run loses its tree."""
    var rig = Rig("provider-renew")
    _ = rig.mounted("js.1", 0)
    rig.later(20 * HOUR_MS)
    assert_equal(rig.provider.mount(source("js.1", 0)), path_of("js.1", 0))
    rig.later(10 * HOUR_MS)
    assert_true(Bool(rig.provider.trees().locate_fs(place_of("js.1", 0), rig.provider.ticks().now)))


def test_a_new_source_past_the_bound_of_the_table_is_unavailable_until_one_is_released() raises:
    """With room for two sources: a third is UNAVAILABLE `too many sources:
    sources: budget 2, held 2 (2 in use), needed 1: ...`; a Prepare again of
    a held source with its ref takes no room; once one is released the third
    is held. Catches a table that grows past its bound, or a second Prepare
    charged twice."""
    var rig = Rig("provider-sources", TreesConfig(), ProviderSettings(String(MOUNT), 2, UInt64(1 << 20)))
    assert_equal(rig.prepare_said(source("js.1", 0), rig.key.copy()), "ok")
    assert_equal(rig.prepare_said(source("js.2", 0), rig.key.copy()), "ok")
    assert_equal(rig.prepare_said(source("js.1", 0), rig.key.copy()), "ok")
    assert_equal(
        rig.prepare_said(source("js.3", 0), rig.key.copy()),
        String(
            "14 too many sources: sources: budget 2, held 2 (2 in use), needed 1: every item that holds it is in",
            " use (trees.max_sources): release one, or retry",
        ),
    )
    assert_equal(rig.release_said(source("js.1", 0)), "ok")
    assert_equal(rig.prepare_said(source("js.3", 0), rig.key.copy()), "ok")
    assert_equal(rig.provider.held(), 2)


def test_with_the_folder_objs_a_tree_under_objs_l_mounts() raises:
    """With the objects prefix `objs/l/`: a `cas/l/` ref is refused with the
    form `objs/l/ and 64 lowercase hex digits`; the ref `objs/l/<id>` mounts,
    its sidecar read at `objs/l2/<id>` once and nothing read under `cas/`.
    Catches a provider that reads under a folder of its own and not the
    node's."""
    var rig = Rig("provider-objs", TreesConfig(objects_prefix="objs/l/"))
    var id = rig.tree.id.hex()
    rig.provider.reader().plant(String("objs/l/", id), rig.tree.list.copy())
    rig.provider.reader().plant(String("objs/l2/", id), rig.tree.manifest.copy())
    assert_equal(
        rig.prepare_said(source("js.1", 0), rig.key.copy()),
        "3 the ref is not the key of a tree list: objs/l/ and 64 lowercase hex digits",
    )
    assert_equal(_refusal(rig, "js.1", String("objs/l/", id)), path_of("js.1", 0))
    assert_equal(rig.gets(String("objs/l2/", id)), 1)
    assert_equal(rig.gets(rig.sidecar), 0)
    assert_equal(rig.gets(rig.key), 0)


def test_a_provider_is_refused_a_prefix_that_is_not_of_lists_and_an_empty_table() raises:
    """A tree store whose objects prefix does not end in `l/` and a table of
    no source are refused at start, by name. Catches a provider that would
    read every list at the wrong key, or refuse every Prepare."""
    var root = scratch("provider-bad-start")
    var said = String("started")
    try:
        var trees = NodeTrees.open(String(root, "/a"), TreesConfig(objects_prefix="cas/objects/"), True, 0, AllHeld())
        _ = MountProvider[MemoryStore, VirtualTicks](MemoryStore(), trees^, VirtualTicks(0), ProviderSettings.defaults())
    except e:
        said = String(e)
    assert_equal(said, "the objects prefix cas/objects/ does not end in l/: it is not where a tree list is")
    said = String("started")
    try:
        var trees = NodeTrees.open(String(root, "/b"), TreesConfig(), True, 0, AllHeld())
        _ = MountProvider[MemoryStore, VirtualTicks](
            MemoryStore(), trees^, VirtualTicks(0), ProviderSettings(String(MOUNT), 0, UInt64(1))
        )
    except e:
        said = String(e)
    assert_equal(said, "max_sources is 0: it is at least 1")


def test_a_mountpoint_with_a_slash_at_its_end_answers_one_slash() raises:
    """A mountpoint `/mnt/trees/` answers `/mnt/trees/mount-provider/...`,
    with one slash. Catches a directory written with `//`."""
    var rig = Rig("provider-slash", TreesConfig(), ProviderSettings(String("/mnt/trees/"), 16, UInt64(1 << 20)))
    assert_equal(rig.mounted("js.1", 0), String("/mnt/trees/", place_of("js.1", 0)))


def main() raises:
    test_a_prepared_source_is_placed_at_its_path_and_no_file_is_read()
    test_work_runs_the_preparations_waiting_and_a_mount_then_reads_nothing()
    test_a_ref_the_provider_cannot_use_is_refused_with_its_reason()
    test_a_list_read_for_want_of_a_sidecar_over_the_bound_is_refused()
    test_a_tree_with_no_sidecar_is_placed_from_its_list()
    test_a_failed_preparation_is_begun_again_by_the_next_mount()
    test_a_failed_preparation_is_begun_again_by_the_next_prepare()
    test_a_failed_read_of_the_list_is_unavailable_and_tried_again()
    test_a_tree_the_node_cannot_make_now_is_unavailable()
    test_a_source_past_the_cap_of_placements_mounts_once_a_held_source_is_released()
    test_bad_sources_refs_and_modes_are_refused_by_name()
    test_prepare_is_idempotent_by_source_and_ref()
    test_a_refused_source_stays_refused_and_a_release_ends_it()
    test_release_removes_the_placement_and_is_idempotent()
    test_a_release_before_the_preparation_ran_reads_nothing()
    test_a_tree_two_sources_share_goes_with_the_last_release()
    test_a_sweep_releases_the_runs_not_kept_and_leaves_other_agents()
    test_a_sweep_releases_a_source_whose_preparation_has_not_run()
    test_after_a_restart_the_placements_are_found_by_their_paths()
    test_a_placement_above_a_sources_path_is_not_the_sources()
    test_a_release_the_store_cannot_make_is_unavailable()
    test_a_list_that_does_not_hash_to_its_key_is_refused()
    test_a_placement_whose_lease_ended_is_made_again()
    test_a_mount_renews_the_lease_to_the_longest()
    test_a_new_source_past_the_bound_of_the_table_is_unavailable_until_one_is_released()
    test_with_the_folder_objs_a_tree_under_objs_l_mounts()
    test_a_provider_is_refused_a_prefix_that_is_not_of_lists_and_an_empty_table()
    test_a_mountpoint_with_a_slash_at_its_end_answers_one_slash()
