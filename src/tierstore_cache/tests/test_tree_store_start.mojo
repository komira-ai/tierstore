# =============================================================================
# test_tree_store_start.mojo: reading the directory back: what survives a
# restart, what is dropped and why, and what a store that does not own the
# directory leaves alone.
#
# It ports, for the cases that need no cache, pins or holds, the tests of
# crates/tierstore/src/server/local_cache/trees/start_tests.rs. The cache is a
# fake that says which ranges it holds (`HeldSpans`, `AllHeld`, `NoneHeld`);
# the time is an argument of `open`.
# =============================================================================

from std.testing import assert_equal, assert_true

from tstr_codec import BlobSource, BuiltRecord, NewEntry, TreeDigest

from tierstore_cache.tree_files import (
    IMAGE,
    RECORDS,
    SOURCES,
    encode_placement,
    encode_records,
    placement_file,
    placements_dir,
    tree_dir,
    trees_dir,
)
from tierstore_cache.tree_location import PlacementId
from tierstore_cache.tree_state import (
    TreesConfig,
    make_directory,
    names_in,
    path_exists,
    remove_path,
    sort_strings,
    write_file,
)
from tierstore_cache.tree_store import TreeStore
from tierstore_cache.tree_store_testing import (
    HOUR,
    PACK,
    AllHeld,
    HeldRange,
    HeldSpans,
    NoneHeld,
    at_one,
    at_two,
    blob_digest,
    built_of,
    bytes_of,
    dir_tree,
    fs_at,
    image_bytes,
    open_store,
    put,
    s3_at,
    scratch,
    small_tree,
    tree_over,
)


def _why(store: TreeStore, name: String, placement: Bool) -> String:
    """The reason the read dropped `name`, or `not dropped`."""
    var dropped = store.dropped()
    for i in range(len(dropped)):
        if dropped[i].name == name and dropped[i].placement == placement:
            return dropped[i].why.copy()
    return String("not dropped")


def _be32(mut out: List[UInt8], value: Int):
    for i in range(4):
        out.append(UInt8((value >> (24 - 8 * i)) & 0xFF))


def _rep(digit: String, count: Int) -> String:
    var out = String()
    for _ in range(count):
        out += digit
    return out^


def _small_ranges() -> List[HeldRange]:
    """The three ranges of the small tree's files."""
    var out = List[HeldRange]()
    out.append(HeldRange(String(PACK), 0, 1000))
    out.append(HeldRange(String(PACK), 1000, 2000))
    out.append(HeldRange(String(PACK), 3000, 3000))
    return out^


def _open_with(root: String, now_ms: UInt64, owned: Bool = True) raises -> TreeStore:
    return TreeStore.open(root, TreesConfig(), owned, now_ms, AllHeld())


def test_a_store_opened_over_what_another_wrote_keeps_every_tree_and_placement() raises:
    """A store reopened over a directory that holds a ready tree of records at
    two locations, a tree that is not ready and an image keeps all three trees
    and placements, drops nothing, finds the same keys and paths, and reads
    back each placement's tree, locations, times and ready flag. Catches: a
    read that loses a placement, a tree, a location or a lease time, or marks
    a tree ready that was not."""
    var root = scratch("tree-start-keeps")
    var store = open_store(root)
    var built = small_tree()
    var at = at_two(fs_at("jobs/1"), s3_at("jobs/1/"))
    var made = store.create(built, at, None, True, 0)
    var lazy = dir_tree("only/a/dir")
    var lazy_made = put(store, lazy, at_one(fs_at("lazy")))
    var image = image_bytes()
    var image_digest = TreeDigest.of(Span(image))
    var image_made = store.create_image(image^, image_digest, at_one(fs_at("img")), None, False, 0)

    var again = open_store(root)
    assert_equal(len(again.dropped()), 0)
    assert_equal(again.placement_count(), 3)
    assert_equal(again.tree_count(), 3)
    var mine = store.trees()
    var theirs = again.trees()
    for i in range(len(mine)):
        assert_true(mine[i] == theirs[i])
    var tool = again.locate_s3("build-cas", "jobs/1/bin/tool", 0)
    assert_true(tool.value().placement == made.placement)
    assert_equal(tool.value().path, "bin/tool")
    assert_equal(again.locate_fs("jobs/1/lib/deep/data", 0).value().path, "lib/deep/data")
    assert_equal(again.locate_fs("img/bin/tool", 0).value().path, "bin/tool")
    assert_true(again.locate_fs("lazy", 0).value().tree == lazy.root)
    var info = again.placement(made.placement, 0)
    assert_true(info.value().tree == built.root)
    assert_true(info.value().ready)
    assert_equal(info.value().created_ms, UInt64(0))
    assert_equal(info.value().expires_ms, UInt64(4) * HOUR)
    assert_equal(len(info.value().locations), 2)
    assert_true(info.value().locations[0] == fs_at("jobs/1"))
    assert_true(info.value().locations[1] == s3_at("jobs/1/"))
    assert_true(not again.placement(lazy_made.placement, 0).value().ready)
    assert_true(not again.is_ready(lazy.root))
    assert_true(not again.is_ready(image_digest))
    assert_true(Bool(again.placement(image_made.placement, 0)))


def test_a_ready_tree_whose_range_the_cache_lost_is_dropped_with_its_placement() raises:
    """A tree that was ready is kept when the cache holds every range of its
    files and dropped when it lacks one (with its placement, its directory and
    its placement file removed, and the reasons `the cache lost some of its
    bytes` and `its tree is gone` reported), and a tree that was never ready
    is kept whatever the cache holds. Catches: a ready tree served over bytes
    the cache lost, a tree dropped for a range the cache holds, or a tree that
    was never ready dropped."""
    var root = scratch("tree-start-lost")
    var store = open_store(root)
    var built = small_tree()
    var ready = store.create(built, at_one(fs_at("ready")), None, True, 0)
    var entries = List[NewEntry]()
    entries.append(NewEntry.file("f", blob_digest(5), 10, source=BlobSource(String(PACK), 5000)))
    var lazy = built_of(entries)
    var lazy_made = put(store, lazy, at_one(fs_at("lazy")))

    var held = TreeStore.open(root, TreesConfig(), True, 0, HeldSpans(_small_ranges()))
    assert_equal(held.placement_count(), 2)
    assert_equal(len(held.dropped()), 0)

    var partial = _small_ranges()
    _ = partial.pop()
    var lost = TreeStore.open(root, TreesConfig(), True, 0, HeldSpans(partial^))
    assert_equal(lost.placement_count(), 1)
    assert_equal(lost.tree_count(), 1)
    assert_equal(_why(lost, built.root.hex(), False), "the cache lost some of its bytes")
    assert_equal(_why(lost, ready.placement.as_str(), True), "its tree is gone")
    assert_true(not path_exists(tree_dir(root, built.root)))
    assert_true(not path_exists(placement_file(root, ready.placement)))
    assert_true(Bool(lost.placement(lazy_made.placement, 0)))
    assert_true(path_exists(tree_dir(root, lazy.root)))


def _damage(kind: Int, dir: String) raises:
    """Breaks the directory `dir` of the small tree in the way `kind` says."""
    var records = String(dir, "/", RECORDS)
    if kind == 0:
        var bytes = bytes_of(records)
        bytes[len(bytes) - 1] = bytes[len(bytes) - 1] ^ 1
        write_file(records, Span(bytes))
    elif kind == 1:
        var body = String("not a record")
        var digest = TreeDigest.of(body.as_bytes())
        var out = List[UInt8]()
        out.extend(String("TSRS").as_bytes())
        out.append(1)
        _be32(out, 1)
        out.extend(digest.to_bytes())
        _be32(out, body.byte_length())
        out.extend(body.as_bytes())
        write_file(records, Span(out))
    elif kind == 2:
        var bytes = bytes_of(records)
        var cut = List[UInt8]()
        for i in range(len(bytes) - 3):
            cut.append(bytes[i])
        write_file(records, Span(cut))
    elif kind == 3:
        var one = dir_tree("a")
        var twice = List[BuiltRecord]()
        twice.append(one.records[0].copy())
        twice.append(one.records[0].copy())
        var encoded = encode_records(twice)
        write_file(records, Span(encoded.bytes))
    elif kind == 4:
        var other = dir_tree("other/dir")
        var only = List[BuiltRecord]()
        only.append(other.records[0].copy())
        var encoded = encode_records(only)
        write_file(records, Span(encoded.bytes))
    elif kind == 5:
        assert_true(not remove_path(String(dir, "/", SOURCES)))
    elif kind == 6:
        var junk = String("junk")
        write_file(String(dir, "/", SOURCES), junk.as_bytes())
    else:
        assert_true(not remove_path(dir))
        var text = String("a file")
        write_file(dir, text.as_bytes())


def _expected(kind: Int) -> String:
    """The reason (or the start of it) the damage `kind` is dropped for."""
    if kind == 0:
        return "a record does not hash to its name"
    if kind == 1:
        return "a record: "
    if kind == 2:
        return "records: the records are not the length the index says"
    if kind == 3:
        return "a record is listed twice"
    if kind == 4:
        return "the root's record is not there"
    if kind == 5:
        return "sources: "
    if kind == 6:
        return "sources: bad magic"
    return "records: "


def test_a_tree_directory_that_does_not_hold_up_is_dropped_and_removed() raises:
    """Each way a tree's directory can be wrong is a reason to drop it, with
    its placement, and the directory is removed: a record that does not hash to
    its name, one that hashes and does not parse, a records file cut short, a
    record listed twice, no record of the root, a missing sources file, a
    garbled one, and a file where the directory should be; a name that is no
    digest is dropped with its reason, and a staging directory a crash left is
    removed without one. Catches: a damaged tree kept, a reason that differs,
    a directory left behind, or a staging directory taken for a tree."""
    for kind in range(8):
        var root = scratch(String("tree-start-damaged-", kind))
        var store = open_store(root)
        var built = small_tree()
        var made = put(store, built, at_one(fs_at("jobs/1")))
        var dir = tree_dir(root, built.root)
        _damage(kind, dir)
        make_directory(String(trees_dir(root), "/not-a-digest"))
        make_directory(String(trees_dir(root), "/.new-7"))
        var again = open_store(root)
        var reason = _why(again, built.root.hex(), False)
        var label = String("kind ", kind, ": ", reason)
        if kind == 0 or kind == 2 or kind == 3 or kind == 4 or kind == 6:
            assert_equal(reason, _expected(kind), label)
        else:
            assert_true(reason.startswith(_expected(kind)), label)
        assert_equal(_why(again, "not-a-digest", False), "not a digest")
        assert_equal(_why(again, ".new-7", False), "not dropped")
        assert_equal(_why(again, made.placement.as_str(), True), "its tree is gone", label)
        assert_equal(again.placement_count(), 0, label)
        assert_equal(again.tree_count(), 0, label)
        assert_true(not path_exists(dir), label)
        assert_true(not path_exists(placement_file(root, made.placement)), label)
        assert_equal(len(names_in(trees_dir(root))), 0, label)


def test_a_tree_whose_child_is_dropped_is_dropped_down_the_chain() raises:
    """A tree that holds a tree by digest is kept with it. When the cache loses
    the bytes of the ready tree at the bottom of a chain of three, each tree
    above it is dropped in turn (`a tree it holds is gone`) with its placement,
    while a tree that shares nothing with it stays. Catches: an orphan kept
    over a tree that is gone, a chain cut after one step, or a tree that shares
    nothing dropped with the others."""
    var root = scratch("tree-start-chain")
    var store = open_store(root)
    var base = small_tree()
    var base_made = store.create(base, at_one(fs_at("base")), None, True, 0)
    var middle = tree_over("tc", base.root)
    var middle_made = put(store, middle, at_one(fs_at("mid")))
    var top = tree_over("up", middle.root)
    var top_made = put(store, top, at_one(fs_at("top")))
    var alone = dir_tree("x")
    var alone_made = put(store, alone, at_one(fs_at("alone")))
    assert_equal(store.tree_count(), 4)

    var kept = open_store(root)
    assert_equal(kept.placement_count(), 4)
    assert_equal(kept.tree_count(), 4)
    assert_equal(len(kept.dropped()), 0)

    var lost = TreeStore.open(root, TreesConfig(), True, 0, NoneHeld())
    assert_equal(lost.placement_count(), 1)
    assert_equal(lost.tree_count(), 1)
    assert_equal(_why(lost, base.root.hex(), False), "the cache lost some of its bytes")
    assert_equal(_why(lost, middle.root.hex(), False), "a tree it holds is gone")
    assert_equal(_why(lost, top.root.hex(), False), "a tree it holds is gone")
    assert_true(Bool(lost.placement(alone_made.placement, 0)))
    var gone = List[PlacementId]()
    gone.append(base_made.placement.copy())
    gone.append(middle_made.placement.copy())
    gone.append(top_made.placement.copy())
    for i in range(len(gone)):
        assert_equal(_why(lost, gone[i].as_str(), True), "its tree is gone")
        assert_true(not path_exists(placement_file(root, gone[i])))
    assert_true(not path_exists(tree_dir(root, base.root)))
    assert_true(not path_exists(tree_dir(root, middle.root)))
    assert_true(not path_exists(tree_dir(root, top.root)))
    assert_true(path_exists(tree_dir(root, alone.root)))


def test_an_image_that_does_not_hold_up_is_dropped_and_one_that_does_is_kept() raises:
    """An image tree is kept when it hashes to its name and is a version 2 tree
    list, and found by its paths; one whose bytes changed is dropped (`the
    image does not hash to its name`), one that hashes and is not a tree list
    is dropped (`image: ...`); a ready image is dropped when the cache lacks a span of one
    of its files and kept when it holds them all. Catches: an image served
    without being checked against its name or its shape, or a ready image kept
    over a lost span."""
    var root = scratch("tree-start-image")
    var store = open_store(root)
    var bytes = image_bytes()
    var digest = TreeDigest.of(Span(bytes))
    _ = store.create_image(bytes.copy(), digest, at_one(fs_at("img")), None, False, 0)
    var again = open_store(root)
    assert_equal(again.tree_count(), 1)
    assert_true(again.locate_fs("img/bin/other", 0).value().tree == digest)

    var changed_root = scratch("tree-start-image-changed")
    var changed = open_store(changed_root)
    var made = changed.create_image(bytes.copy(), digest, at_one(fs_at("img")), None, False, 0)
    var path = String(tree_dir(changed_root, digest), "/", IMAGE)
    var flipped = bytes_of(path)
    flipped[len(flipped) - 1] = flipped[len(flipped) - 1] ^ 1
    write_file(path, Span(flipped))
    var after = open_store(changed_root)
    assert_equal(_why(after, digest.hex(), False), "the image does not hash to its name")
    assert_equal(_why(after, made.placement.as_str(), True), "its tree is gone")
    assert_equal(after.tree_count(), 0)
    assert_true(not path_exists(tree_dir(changed_root, digest)))

    var other = scratch("tree-start-image-junk")
    var junk = List[UInt8]()
    for i in range(64):
        junk.append(UInt8(i))
    var junk_digest = TreeDigest.of(Span(junk))
    make_directory(tree_dir(other, junk_digest))
    write_file(String(tree_dir(other, junk_digest), "/", IMAGE), Span(junk))
    var junked = open_store(other)
    assert_true(_why(junked, junk_digest.hex(), False).startswith("image: "))
    assert_equal(junked.tree_count(), 0)
    assert_equal(len(names_in(trees_dir(other))), 0)

    var ready_root = scratch("tree-start-image-ready")
    var ready_store = open_store(ready_root)
    _ = ready_store.create_image(bytes^, digest, at_one(fs_at("img")), None, True, 0)
    var holds = TreeStore.open(ready_root, TreesConfig(), True, 0, HeldSpans(_small_ranges()))
    assert_equal(holds.tree_count(), 1)
    assert_true(holds.is_ready(digest))
    var partial = _small_ranges()
    _ = partial.pop(0)
    var lacks = TreeStore.open(ready_root, TreesConfig(), True, 0, HeldSpans(partial^))
    assert_equal(lacks.tree_count(), 0)
    assert_equal(_why(lacks, digest.hex(), False), "the cache lost some of its bytes")


def _placement_json(tree: String, at: String, expires: UInt64, version: Int = 1) -> String:
    return String(
        '{"v":', version, ',"tree":"', tree, '","at":', at, ',"created_ms":1,"expires_ms":', expires, "}"
    )


def _fs_json(path: String) -> String:
    return String('{"interface":"fs","path":"', path, '"}')


def _put_text(path: String, text: String) raises:
    write_file(path, text.as_bytes())


def test_a_placement_file_that_does_not_hold_up_is_dropped_and_removed() raises:
    """A start keeps the placement files that hold up and removes each other
    (the name is no id: silently; the JSON does not read; the tree is no digest
    or is not there; a location is not one; the location set is empty; the id
    is not of what the file holds; a location is the same twice; the lease is
    over), each with its reason, and leaves a file of a later version where it
    is and unread; of two placements whose locations meet, the lower id is
    kept. Catches: a placement kept that names the wrong tree or id, a reason
    that differs, a later version removed or read, or the higher id of two that
    meet kept."""
    var root = scratch("tree-start-placements")
    var store = open_store(root)
    var kept = store.create(small_tree(), at_one(fs_at("kept/1")), None, False, 0)
    var tree = kept.tree
    var tree_hex = tree.hex()
    var dir = placements_dir(root)
    var two_hours = UInt64(2) * HOUR
    var nine = UInt64(9) * HOUR

    _put_text(String(dir, "/readme"), "not a placement")
    _put_text(String(dir, "/abc.new"), "")
    var bad_json = _rep("1", 32)
    _put_text(String(dir, "/", bad_json), "{ not json")
    var no_digest = _rep("2", 32)
    _put_text(String(dir, "/", no_digest), _placement_json("zz", String("[", _fs_json("two"), "]"), nine))
    var no_tree = _rep("3", 32)
    var gone = TreeDigest.of(String("gone").as_bytes()).hex()
    _put_text(String(dir, "/", no_tree), _placement_json(gone, String("[", _fs_json("three"), "]"), nine))
    var bad_location = _rep("4", 32)
    _put_text(String(dir, "/", bad_location), _placement_json(tree_hex, String("[", _fs_json("trees"), "]"), nine))
    var empty_at = _rep("5", 32)
    _put_text(String(dir, "/", empty_at), _placement_json(tree_hex, "[]", nine))
    var wrong_name = _rep("6", 32)
    _put_text(String(dir, "/", wrong_name), _placement_json(tree_hex, String("[", _fs_json("six"), "]"), nine))
    var twice = at_two(fs_at("twice"), fs_at("twice"))
    var twice_id = PlacementId.of(tree, twice)
    _put_text(
        placement_file(root, twice_id),
        _placement_json(tree_hex, String("[", _fs_json("twice"), ",", _fs_json("twice"), "]"), nine),
    )
    var expired = at_one(fs_at("expired"))
    var expired_id = PlacementId.of(tree, expired)
    _put_text(
        placement_file(root, expired_id), _placement_json(tree_hex, String("[", _fs_json("expired"), "]"), HOUR)
    )
    var later = at_one(fs_at("later"))
    var later_id = PlacementId.of(tree, later)
    _put_text(
        placement_file(root, later_id), _placement_json(tree_hex, String("[", _fs_json("later"), "]"), nine, 2)
    )
    var a = at_one(fs_at("pair/inside"))
    var b = at_one(fs_at("pair/inside/deeper"))
    var low = a.copy()
    var high = b.copy()
    if PlacementId.of(tree, b) < PlacementId.of(tree, a):
        low = b.copy()
        high = a.copy()
    var low_id = PlacementId.of(tree, low)
    var high_id = PlacementId.of(tree, high)
    write_file(placement_file(root, low_id), encode_placement(tree, low, 1, nine).as_bytes())
    write_file(placement_file(root, high_id), encode_placement(tree, high, 1, nine).as_bytes())
    var fresh = at_one(fs_at("fresh"))
    var fresh_id = PlacementId.of(tree, fresh)
    write_file(placement_file(root, fresh_id), encode_placement(tree, fresh, 1, nine).as_bytes())

    var again = _open_with(root, two_hours)
    var want = List[String]()
    want.append(kept.placement.as_str())
    want.append(fresh_id.as_str())
    want.append(low_id.as_str())
    want.append(later_id.as_str())
    sort_strings(want)
    var have = names_in(dir)
    assert_equal(len(have), len(want))
    for i in range(len(want)):
        assert_equal(have[i], want[i])
    assert_true(Bool(again.placement(kept.placement, two_hours)))
    assert_true(Bool(again.placement(fresh_id, two_hours)))
    assert_true(Bool(again.placement(low_id, two_hours)))
    assert_true(not again.placement(high_id, two_hours))
    assert_true(not again.placement(later_id, two_hours))
    assert_equal(again.placement_count(), 3)
    assert_equal(again.tree_count(), 1)

    assert_true(_why(again, bad_json, True).startswith("PlacementFileError: "))
    assert_equal(_why(again, no_digest, True), "the tree is not a digest")
    assert_equal(_why(again, no_tree, True), "its tree is gone")
    assert_equal(
        _why(again, bad_location, True),
        "bad location: a path is names of the usual rules, none of trees, views or put first",
    )
    assert_equal(_why(again, empty_at, True), "it is not named by what it holds")
    assert_equal(_why(again, wrong_name, True), "it is not named by what it holds")
    assert_equal(_why(again, twice_id.as_str(), True), "a location is taken")
    assert_equal(_why(again, expired_id.as_str(), True), "its lease ended")
    assert_equal(_why(again, high_id.as_str(), True), "a location is taken")
    assert_equal(_why(again, later_id.as_str(), True), "not dropped")
    assert_equal(_why(again, "readme", True), "not dropped")


def test_a_lease_that_ends_at_the_time_of_the_read_is_dropped_and_one_a_millisecond_short_is_kept() raises:
    """A placement whose lease ends at 1000 is kept by a read at 999 and
    dropped by a read at 1000 (`its lease ended`), with its file and the tree
    only it reached removed. Catches: a lease judged ended a millisecond early
    or late, or a tree left behind when its last placement ended."""
    var root = scratch("tree-start-lease")
    var store = open_store(root)
    var built = small_tree()
    var made = store.create(built, at_one(fs_at("x")), UInt64(1000), False, 0)
    assert_equal(made.expires_ms, UInt64(1000))
    var before = _open_with(root, 999)
    assert_equal(before.placement_count(), 1)
    assert_true(path_exists(placement_file(root, made.placement)))
    assert_true(path_exists(tree_dir(root, built.root)))
    var at = _open_with(root, 1000)
    assert_equal(at.placement_count(), 0)
    assert_equal(at.tree_count(), 0)
    assert_equal(_why(at, made.placement.as_str(), True), "its lease ended")
    assert_true(not path_exists(placement_file(root, made.placement)))
    assert_true(not path_exists(tree_dir(root, built.root)))


def test_of_two_placement_files_whose_locations_meet_the_lower_id_is_kept() raises:
    """Two placement files of one tree whose locations are one inside the
    other: a read keeps the one with the lower id (found by its location), and
    drops the other with `a location is taken` and removes its file. Catches: a
    conflict resolved by the order of the files in time or by the higher id,
    which would make two nodes keep different placements."""
    var root = scratch("tree-start-conflict")
    var store = open_store(root)
    var made = put(store, dir_tree("d"), at_one(fs_at("seed")))
    var tree = made.tree
    var a = at_one(fs_at("pair/inside"))
    var b = at_one(fs_at("pair/inside/deeper"))
    var a_id = PlacementId.of(tree, a)
    var b_id = PlacementId.of(tree, b)
    write_file(placement_file(root, a_id), encode_placement(tree, a, 1, UInt64(9) * HOUR).as_bytes())
    write_file(placement_file(root, b_id), encode_placement(tree, b, 1, UInt64(9) * HOUR).as_bytes())
    var again = open_store(root)
    if a_id < b_id:
        assert_true(Bool(again.placement(a_id, 0)))
        assert_true(not again.placement(b_id, 0))
        assert_equal(_why(again, b_id.as_str(), True), "a location is taken")
        assert_true(not path_exists(placement_file(root, b_id)))
        assert_true(Bool(again.locate_fs("pair/inside/deeper/x", 0)))
        assert_true(again.locate_fs("pair/inside/deeper/x", 0).value().placement == a_id)
    else:
        assert_true(Bool(again.placement(b_id, 0)))
        assert_true(not again.placement(a_id, 0))
        assert_equal(_why(again, a_id.as_str(), True), "a location is taken")
        assert_true(not path_exists(placement_file(root, a_id)))
        assert_true(again.locate_fs("pair/inside/deeper/x", 0).value().placement == b_id)


def test_a_tree_no_placement_reaches_is_dropped_and_removed() raises:
    """A tree whose placement file is gone is dropped by the read and its
    directory removed, without a reason (nothing was wrong with it); a tree a
    placement reaches only through the tree that holds it is kept. Catches: a
    tree kept that nothing serves, or a child dropped that its holder
    needs."""
    var root = scratch("tree-start-unreached")
    var store = open_store(root)
    var lone = put(store, dir_tree("lone"), at_one(fs_at("lone")))
    var base = dir_tree("base")
    _ = put(store, base, at_one(fs_at("base")))
    var top = tree_over("tc", base.root)
    var top_made = put(store, top, at_one(fs_at("top")))
    assert_true(not remove_path(placement_file(root, lone.placement)))
    var base_id = PlacementId.of(base.root, at_one(fs_at("base")))
    assert_true(not remove_path(placement_file(root, base_id)))
    var again = open_store(root)
    assert_equal(again.tree_count(), 2)
    assert_equal(again.placement_count(), 1)
    assert_true(not path_exists(tree_dir(root, lone.tree)))
    assert_true(path_exists(tree_dir(root, base.root)))
    assert_true(Bool(again.placement(top_made.placement, 0)))
    assert_equal(len(again.dropped()), 0)


def test_a_store_that_does_not_own_the_directory_reads_and_removes_nothing() raises:
    """A store opened without the lock reads what is there and removes nothing:
    a tree whose sources are damaged is left in the directory and not served,
    its placement is left and not served, a stray file in `placements` and a
    staging directory are left, and what was dropped is reported all the same.
    Catches: a store without the lock that deletes files another process owns,
    or serves a damaged tree."""
    var root = scratch("tree-start-readonly")
    var store = open_store(root)
    var good = put(store, small_tree(), at_one(fs_at("good")))
    var other_tree = dir_tree("o")
    var other = put(store, other_tree, at_one(fs_at("other")))
    write_file(String(tree_dir(root, other.tree), "/", SOURCES), String("junk").as_bytes())
    _put_text(String(placements_dir(root), "/readme"), "x")
    make_directory(String(trees_dir(root), "/.new-1"))

    var reader = _open_with(root, 0, False)
    assert_equal(reader.placement_count(), 1)
    assert_equal(reader.tree_count(), 1)
    assert_true(Bool(reader.placement(good.placement, 0)))
    assert_true(not reader.placement(other.placement, 0))
    assert_equal(_why(reader, other.tree.hex(), False), "sources: bad magic")
    assert_equal(_why(reader, other.placement.as_str(), True), "its tree is gone")
    assert_true(path_exists(tree_dir(root, other.tree)))
    assert_true(path_exists(placement_file(root, other.placement)))
    assert_true(path_exists(String(placements_dir(root), "/readme")))
    assert_true(path_exists(String(trees_dir(root), "/.new-1")))


def test_a_store_with_trees_off_reads_nothing_and_changes_nothing() raises:
    """A store opened with `enabled` false over a directory that holds a tree
    and a placement holds nothing, drops nothing and leaves every file where it
    is. Catches: a disabled store that still serves trees or removes files."""
    var root = scratch("tree-start-off")
    var store = open_store(root)
    var made = put(store, small_tree(), at_one(fs_at("a")))
    var off = TreeStore.open(root, TreesConfig(enabled=False), True, 0, AllHeld())
    assert_equal(off.placement_count(), 0)
    assert_equal(off.tree_count(), 0)
    assert_equal(len(off.dropped()), 0)
    assert_true(not off.locate_fs("a", 0))
    assert_true(path_exists(placement_file(root, made.placement)))
    assert_true(path_exists(tree_dir(root, made.tree)))


def test_the_directories_are_made_by_the_owner_and_a_trees_that_is_a_file_is_an_error() raises:
    """An owner that opens an empty cache directory makes `trees` and
    `placements` and holds nothing; one that finds `trees` is a file cannot
    open (the error starts `TreeStoreError: `), and a store that does not own
    the directory reads such a `trees` as empty and makes nothing. Catches: an
    owner that does not make the directories, one that opens over a `trees`
    that is not a directory, or a reader that makes or fails on it."""
    var root = scratch("tree-start-dirs")
    var store = open_store(root)
    assert_equal(store.tree_count(), 0)
    assert_true(path_exists(trees_dir(root)))
    assert_true(path_exists(placements_dir(root)))

    assert_true(not remove_path(trees_dir(root)))
    write_file(trees_dir(root), String("a file").as_bytes())
    var refused = String("opened")
    try:
        _ = TreeStore.open(root, TreesConfig(), True, 0, AllHeld())
    except e:
        refused = String(e)
    assert_true(refused.startswith("TreeStoreError: "), refused)
    var reader = _open_with(root, 0, False)
    assert_equal(reader.tree_count(), 0)
    assert_equal(reader.placement_count(), 0)


def main() raises:
    test_a_store_opened_over_what_another_wrote_keeps_every_tree_and_placement()
    test_a_ready_tree_whose_range_the_cache_lost_is_dropped_with_its_placement()
    test_a_tree_directory_that_does_not_hold_up_is_dropped_and_removed()
    test_a_tree_whose_child_is_dropped_is_dropped_down_the_chain()
    test_an_image_that_does_not_hold_up_is_dropped_and_one_that_does_is_kept()
    test_a_placement_file_that_does_not_hold_up_is_dropped_and_removed()
    test_a_lease_that_ends_at_the_time_of_the_read_is_dropped_and_one_a_millisecond_short_is_kept()
    test_of_two_placement_files_whose_locations_meet_the_lower_id_is_kept()
    test_a_tree_no_placement_reaches_is_dropped_and_removed()
    test_a_store_that_does_not_own_the_directory_reads_and_removes_nothing()
    test_a_store_with_trees_off_reads_nothing_and_changes_nothing()
    test_the_directories_are_made_by_the_owner_and_a_trees_that_is_a_file_is_an_error()
    print("test_tree_store_start: PASS")
