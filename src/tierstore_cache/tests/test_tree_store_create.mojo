# =============================================================================
# test_tree_store_create.mojo: making a tree and its placement: what a create
# writes, the refresh of one that is there, each refusal with its text, and
# the lookup of a key or a path.
#
# It ports, for the cases that need no cache, pins or holds, the tests of
# crates/tierstore/src/server/local_cache/trees/create_tests.rs,
# image_create_tests.rs and placements_tests.rs (the bound of the placements).
# The time is an argument of every call, so no test reads a clock.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache.tree_files import (
    IMAGE,
    READY,
    RECORDS,
    SOURCES,
    encode_placement,
    encode_records,
    placement_file,
    placements_dir,
    sources_of,
    tree_dir,
    trees_dir,
)
from tierstore_cache.tree_location import Location, PlacementId
from tierstore_cache.tree_state import (
    TreesConfig,
    names_in,
    path_exists,
    remove_path,
    write_file,
)
from tierstore_cache.tree_store import ErrorKind, TreeStore
from tierstore_cache.tree_store_testing import (
    HOUR,
    AllHeld,
    at_one,
    at_two,
    bytes_of,
    dir_tree,
    fs_at,
    image_bytes,
    image_refusal,
    open_store,
    open_with,
    put,
    refusal,
    s3_at,
    scratch,
    small_tree,
    text_of,
    tree_over,
)
from tstr_codec import TreeDigest


def _text_file(path: String) raises -> String:
    var bytes = bytes_of(path)
    return String(unsafe_from_utf8=Span(bytes))


def test_a_create_writes_the_tree_and_its_placement_and_nothing_else() raises:
    """A create of the small tree at an S3 prefix and a path answers the tree's
    digest, the placement named by the tree and locations, its 4 files, 6000
    bytes and 1 pack, and a lease of the default 4 hours; the tree's directory
    holds exactly `records` and `sources` with the bytes the encoders give, the
    placement file holds the JSON the encoder gives, and no staging directory
    or `ready` marker is left. Catches: a create that leaves its staging
    directory, writes another file, writes different bytes or a wrong lease."""
    var root = scratch("tree-create-writes")
    var store = open_store(root)
    var built = small_tree()
    var at = at_two(s3_at("jobs/1/root/"), fs_at("jobs/1/root"))
    var made = put(store, built, at)
    assert_true(made.tree == built.root)
    assert_true(made.placement == PlacementId.of(built.root, at))
    assert_true(made.created)
    assert_true(made.new_tree)
    assert_equal(made.files, UInt64(4))
    assert_equal(made.bytes, UInt64(6000))
    assert_equal(made.packs, 1)
    assert_equal(made.expires_ms, UInt64(4) * HOUR)

    var dir = tree_dir(root, built.root)
    var names = names_in(dir)
    assert_equal(len(names), 2)
    assert_equal(names[0], "records")
    assert_equal(names[1], "sources")
    assert_true(bytes_of(String(dir, "/", RECORDS)) == encode_records(built.records).bytes)
    var sources = sources_of("cas/l/", built.files)
    assert_true(bytes_of(String(dir, "/", SOURCES)) == sources.encode())
    assert_equal(len(sources.packs), 1)
    assert_equal(sources.packs[0], "cas/pack/one")
    # The empty file has no source.
    assert_equal(len(sources.files), 3)
    assert_equal(
        _text_file(placement_file(root, made.placement)),
        encode_placement(built.root, at, 0, UInt64(4) * HOUR),
    )

    var trees = names_in(trees_dir(root))
    assert_equal(len(trees), 1)
    assert_equal(trees[0], built.root.hex())
    var placements = names_in(placements_dir(root))
    assert_equal(len(placements), 1)
    assert_equal(placements[0], made.placement.as_str())
    assert_equal(store.placement_count(), 1)
    assert_equal(store.tree_count(), 1)
    assert_true(not store.is_ready(built.root))


def test_the_ready_marker_is_written_only_when_the_caller_says_ready() raises:
    """A tree made not ready has no `ready` marker; a create of the same tree
    at other locations that says ready is a new placement of the tree the node
    has (not a new tree) and writes the marker; a tree made ready at its first
    create has the marker at once, and a refresh that says ready again writes
    nothing new. Catches: a marker written for a tree not said to be ready, a
    ready create that leaves the marker out, or one that marks the wrong
    tree."""
    var root = scratch("tree-create-ready")
    var store = open_store(root)
    var built = small_tree()
    var first = put(store, built, at_one(fs_at("a")))
    var dir = tree_dir(root, built.root)
    assert_true(not path_exists(String(dir, "/", READY)))
    assert_true(not store.is_ready(built.root))

    var again = store.create(built, at_one(fs_at("b")), None, True, 0)
    assert_true(again.created)
    assert_true(not again.new_tree)
    assert_true(path_exists(String(dir, "/", READY)))
    assert_true(store.is_ready(built.root))
    var info = store.placement(again.placement, 0)
    assert_true(Bool(info))
    assert_true(info.value().ready)

    var refreshed = store.create(built, at_one(fs_at("b")), None, True, 0)
    assert_true(not refreshed.created)

    var other = dir_tree("only/a/dir")
    var made = store.create(other, at_one(fs_at("c")), None, True, 0)
    assert_true(made.new_tree)
    assert_true(path_exists(String(tree_dir(root, other.root), "/", READY)))
    assert_true(first.placement != again.placement)


def test_the_same_tree_at_the_same_locations_refreshes_and_at_others_places_again() raises:
    """A create of a tree at the locations it is placed at is one placement:
    the answer says it was not made and not a new tree, the lease moves to the
    new time and ttl, the placement file is written with the same creation time
    and the new lease, and no tree or placement is added; the same tree at
    other locations is a second placement and the tree is written once.
    Catches: a refresh that adds a placement, moves the creation time, keeps
    the old lease, or writes the tree twice."""
    var root = scratch("tree-create-refresh")
    var store = open_store(root)
    var built = small_tree()
    var first = put(store, built, at_one(fs_at("a")))
    var again = store.create(built, at_one(fs_at("a")), UInt64(60_000), False, 1000)
    assert_true(again.placement == first.placement)
    assert_true(not again.created)
    assert_true(not again.new_tree)
    assert_equal(again.expires_ms, UInt64(61_000))
    var info = store.placement(first.placement, 1000)
    assert_equal(info.value().expires_ms, UInt64(61_000))
    assert_equal(info.value().created_ms, UInt64(0))
    assert_equal(
        _text_file(placement_file(root, first.placement)),
        encode_placement(built.root, at_one(fs_at("a")), 0, 61_000),
    )
    assert_equal(store.placement_count(), 1)
    assert_equal(store.tree_count(), 1)

    var other = put(store, built, at_one(fs_at("b")), 1000)
    assert_true(other.created)
    assert_true(not other.new_tree)
    assert_true(other.placement != first.placement)
    assert_equal(store.placement_count(), 2)
    assert_equal(store.tree_count(), 1)
    assert_equal(len(names_in(trees_dir(root))), 1)
    assert_equal(len(names_in(placements_dir(root))), 2)


def test_the_ttl_is_defaulted_capped_at_the_most_and_the_lease_saturates() raises:
    """A create with no ttl lasts the configured ttl, one with a ttl over
    `ttl_max_ms` lasts `ttl_max_ms`, one under it lasts what it asks, and a
    lease that would pass the largest millisecond count is that count. Catches:
    a ttl taken uncapped, a default that is not the configured one, or a lease
    that wraps."""
    var root = scratch("tree-create-ttl")
    var store = open_store(root)
    var built = small_tree()
    var by_default = store.create(built, at_one(fs_at("a")), None, False, 0)
    assert_equal(by_default.expires_ms, UInt64(4) * HOUR)
    var capped = store.create(dir_tree("x"), at_one(fs_at("b")), UInt64(1000) * HOUR, False, 0)
    assert_equal(capped.expires_ms, UInt64(24) * HOUR)
    var asked = store.create(dir_tree("y"), at_one(fs_at("c")), UInt64(60_000), False, 0)
    assert_equal(asked.expires_ms, UInt64(60_000))

    var roomy = open_with(scratch("tree-create-ttl-wide"), TreesConfig(ttl_max_ms=UInt64.MAX))
    var late = UInt64.MAX - 5
    var saturated = roomy.create(built, at_one(fs_at("a")), UInt64(100), False, late)
    assert_equal(saturated.expires_ms, UInt64.MAX)
    var configured = open_with(
        scratch("tree-create-ttl-config"), TreesConfig(ttl_ms=UInt64(7000), ttl_max_ms=UInt64(9000))
    )
    assert_equal(configured.create(built, at_one(fs_at("a")), None, False, 0).expires_ms, UInt64(7000))
    assert_equal(configured.create(dir_tree("x"), at_one(fs_at("b")), UInt64(10_000), False, 0).expires_ms, UInt64(9000))


def test_a_location_that_meets_another_is_refused_and_nothing_is_made() raises:
    """Refused by kind and text, naming the location, and making nothing: no
    location at all, the same location twice in a request, one inside another
    of the request, one around another of the request, a location equal to a
    placement's, one inside it, one around it, and a request that shares one
    location with a placement of the same tree (not a refresh); other buckets
    and the other interface are other places. Catches: a clash judged against
    the table only, a refusal that leaves a tree or a placement behind, or one
    that names the wrong location."""
    var root = scratch("tree-create-locations")
    var store = open_store(root)
    var built = small_tree()
    var none = refusal(store, built, List[Location](), None, False, 0)
    assert_true(none.value().kind == ErrorKind.NO_LOCATION)
    assert_equal(text_of(none), "a tree needs at least one location")
    var twice = refusal(store, built, at_two(fs_at("a"), fs_at("a")), None, False, 0)
    assert_true(twice.value().kind == ErrorKind.TAKEN)
    assert_equal(text_of(twice), "location taken: fs a")
    var nested = refusal(store, built, at_two(s3_at("a/"), s3_at("a/b/")), None, False, 0)
    assert_true(nested.value().kind == ErrorKind.OVERLAPS)
    assert_equal(text_of(nested), "location overlaps: s3 build-cas/a/b/")
    var around = refusal(store, built, at_two(s3_at("a/b/"), s3_at("a/")), None, False, 0)
    assert_equal(text_of(around), "location overlaps: s3 build-cas/a/")
    assert_equal(store.placement_count(), 0)
    assert_equal(store.tree_count(), 0)
    assert_equal(len(names_in(trees_dir(root))), 0)
    assert_equal(len(names_in(placements_dir(root))), 0)

    var held = put(store, built, at_two(s3_at("jobs/1/"), fs_at("j/1")))
    var x = dir_tree("x")
    var taken = refusal(store, x, at_one(s3_at("jobs/1/")), None, False, 0)
    assert_true(taken.value().kind == ErrorKind.TAKEN)
    assert_equal(text_of(taken), "location taken: s3 build-cas/jobs/1/")
    var inside = refusal(store, x, at_one(fs_at("j/1/x")), None, False, 0)
    assert_true(inside.value().kind == ErrorKind.OVERLAPS)
    assert_equal(text_of(inside), "location overlaps: fs j/1/x")
    var over = refusal(store, x, at_one(s3_at("jobs/")), None, False, 0)
    assert_equal(text_of(over), "location overlaps: s3 build-cas/jobs/")
    # The same tree at a set that shares one location with the held placement is not a refresh.
    var shared = refusal(store, built, at_two(fs_at("j/1"), fs_at("k")), None, False, 0)
    assert_equal(text_of(shared), "location taken: fs j/1")
    assert_equal(store.placement_count(), 1)
    assert_equal(store.tree_count(), 1)
    assert_true(Bool(store.placement(held.placement, 0)))
    assert_equal(len(names_in(trees_dir(root))), 1)

    var elsewhere = Location.s3("other", "jobs/1/")
    var made = store.create(x, at_two(elsewhere, fs_at("jobs/1")), None, False, 0)
    assert_true(made.created)
    assert_equal(store.placement_count(), 2)


def test_trees_off_and_a_store_without_the_lock_refuse_and_make_nothing() raises:
    """A store opened with trees off refuses a create and an image create with
    `trees are off on this node` and makes no directory; a store that does not
    hold the lock of its directory refuses both with `this node does not hold
    the lock of its cache directory`, makes no directory and no file. Catches:
    a disabled store that makes `trees/`, a read-only store that writes, or a
    refusal text that differs."""
    var off_root = scratch("tree-create-off")
    var off = open_with(off_root, TreesConfig(enabled=False))
    var built = small_tree()
    var denied = refusal(off, built, at_one(fs_at("a")), None, False, 0)
    assert_true(denied.value().kind == ErrorKind.DISABLED)
    assert_equal(text_of(denied), "trees are off on this node")
    var image = image_bytes()
    var image_digest = TreeDigest.of(Span(image))
    assert_equal(text_of(image_refusal(off, image^, image_digest, at_one(fs_at("a")), 0)), "trees are off on this node")
    assert_equal(len(names_in(off_root)), 0)

    var root = scratch("tree-create-readonly")
    var reader = TreeStore.open(root, TreesConfig(), False, 0, AllHeld())
    var locked = refusal(reader, built, at_one(fs_at("a")), None, False, 0)
    assert_true(locked.value().kind == ErrorKind.READ_ONLY)
    assert_equal(text_of(locked), "this node does not hold the lock of its cache directory")
    var second = image_bytes()
    assert_equal(
        text_of(image_refusal(reader, second^, image_digest, at_one(fs_at("a")), 0)),
        "this node does not hold the lock of its cache directory",
    )
    assert_equal(len(names_in(root)), 0)
    assert_equal(reader.placement_count(), 0)


def test_a_tree_of_more_bytes_than_the_limit_is_refused_by_one_byte() raises:
    """With `max_bytes` 6000 the small tree (6000 bytes of files) is made; with
    5999 it is refused `tree too large: 6000 bytes of files, at most 5999` and
    nothing is made. Catches: a limit off by one, or a refusal made after the
    tree is written."""
    var built = small_tree()
    var fits = open_with(scratch("tree-create-large-fits"), TreesConfig(max_bytes=UInt64(6000)))
    assert_true(put(fits, built, at_one(fs_at("a"))).created)

    var root = scratch("tree-create-large")
    var store = open_with(root, TreesConfig(max_bytes=UInt64(5999)))
    var too_large = refusal(store, built, at_one(fs_at("a")), None, False, 0)
    assert_true(too_large.value().kind == ErrorKind.TOO_LARGE)
    assert_equal(text_of(too_large), "tree too large: 6000 bytes of files, at most 5999")
    assert_equal(store.tree_count(), 0)
    assert_equal(len(names_in(trees_dir(root))), 0)


def test_a_child_that_is_not_kept_is_refused_and_an_image_is_not_a_child() raises:
    """A tree that holds a tree by digest the node does not have is refused
    `unknown child tree <digest>`; one that names a tree the node has as an
    image is refused the same, for an image has no records to hold; one that
    names a kept tree of records is made. Catches: a child that is not checked,
    or an image taken for a tree of records."""
    var root = scratch("tree-create-child")
    var store = open_store(root)
    var missing = dir_tree("gone").root
    var lost = refusal(store, tree_over("sub", missing), at_one(fs_at("a")), None, False, 0)
    assert_true(lost.value().kind == ErrorKind.UNKNOWN_CHILD)
    assert_equal(text_of(lost), String("unknown child tree ", missing))
    assert_equal(store.tree_count(), 0)

    var image = image_bytes()
    var image_digest = TreeDigest.of(Span(image))
    var made = store.create_image(image^, image_digest, at_one(fs_at("img")), None, False, 0)
    var as_child = refusal(store, tree_over("sub", image_digest), at_one(fs_at("b")), None, False, 0)
    assert_true(as_child.value().kind == ErrorKind.UNKNOWN_CHILD)
    assert_equal(text_of(as_child), String("unknown child tree ", image_digest))
    assert_equal(store.tree_count(), 1)

    var base = dir_tree("base")
    _ = put(store, base, at_one(fs_at("base")))
    var over = put(store, tree_over("tc", base.root), at_one(fs_at("mid")))
    assert_true(over.new_tree)
    assert_equal(store.tree_count(), 3)
    assert_true(made.new_tree)


def test_a_tree_held_by_digest_stays_while_the_tree_that_holds_it_is_placed() raises:
    """A tree that another holds by digest is kept after its own placement's
    lease ended, as long as the holder's placement lives; once the holder's
    ended too, both go with their directories. Catches: a purge that drops a
    tree a live placement still reaches through a child, or one that keeps a
    tree nothing reaches."""
    var root = scratch("tree-create-closure")
    var store = open_store(root)
    var base = dir_tree("base")
    var top = tree_over("tc", base.root)
    _ = store.create(base, at_one(fs_at("base")), UInt64(HOUR), False, 0)
    _ = store.create(top, at_one(fs_at("top")), UInt64(3) * HOUR, False, 0)
    assert_equal(store.tree_count(), 2)

    # The base's placement ended at 1 hour; creating something else purges it.
    _ = put(store, dir_tree("unrelated"), at_one(fs_at("other")), HOUR + 1)
    assert_equal(store.placement_count(), 2)
    assert_equal(store.tree_count(), 3)
    assert_true(path_exists(tree_dir(root, base.root)))
    assert_true(not store.locate_fs("base", HOUR + 1))
    assert_true(Bool(store.locate_fs("top", HOUR + 1)))

    _ = put(store, dir_tree("last"), at_one(fs_at("last")), UInt64(3) * HOUR)
    assert_true(not path_exists(tree_dir(root, base.root)))
    assert_true(not path_exists(tree_dir(root, top.root)))
    assert_equal(store.tree_count(), 2)


def test_the_bound_of_the_placements_is_refused_with_its_numbers_and_a_lease_that_ended_frees_a_slot() raises:
    """At a budget of 2 the third placement is refused `too many placements:
    placements: budget 2, held 2 (2 in use), needed 1: every item that holds it
    is in use` and nothing is made; the same tree at the same locations again is
    a refresh and is not refused; once a lease has ended a create purges it and
    is made (its locations and tree go with it); a table of locations that
    cannot hold the request is refused `too many locations`. Catches: a bound
    judged after the write, a refresh counted as a new placement, an expired
    placement that keeps its slot, or a refusal text that differs."""
    var root = scratch("tree-create-bound")
    var store = open_with(root, TreesConfig(max_placements=2))
    var one = store.create(dir_tree("a"), at_one(fs_at("one")), UInt64(1000), False, 0)
    _ = put(store, dir_tree("b"), at_one(fs_at("two")))
    var third = refusal(store, dir_tree("c"), at_one(fs_at("three")), None, False, 999)
    assert_true(third.value().kind == ErrorKind.TOO_MANY)
    assert_equal(
        text_of(third),
        "too many placements: placements: budget 2, held 2 (2 in use), needed 1: every item that holds it is in use",
    )
    assert_equal(store.placement_count(), 2)
    assert_equal(store.tree_count(), 2)
    assert_true(not store.locate_fs("three", 999))
    assert_true(not store.create(dir_tree("b"), at_one(fs_at("two")), None, False, 999).created)

    var made = store.create(dir_tree("c"), at_one(fs_at("three")), None, False, 1000)
    assert_true(made.created)
    assert_true(not store.locate_fs("one", 1000))
    assert_true(Bool(store.locate_fs("three", 1000)))
    assert_true(not path_exists(placement_file(root, one.placement)))
    assert_true(not path_exists(tree_dir(root, one.tree)))
    assert_equal(store.placement_count(), 2)

    var narrow = open_with(scratch("tree-create-table"), TreesConfig(max_locations=2))
    var many = refusal(
        narrow,
        small_tree(),
        at_two(fs_at("a"), fs_at("b")),
        None,
        False,
        0,
    )
    assert_true(not many)
    var full = refusal(narrow, dir_tree("x"), at_one(fs_at("c")), None, False, 0)
    assert_true(full.value().kind == ErrorKind.TOO_MANY)
    assert_equal(text_of(full), "too many locations: the table holds at most 2 locations")
    assert_equal(narrow.tree_count(), 1)


def test_an_image_create_writes_the_image_alone_and_reports_its_files() raises:
    """A create of a version 2 tree list names the tree by the digest it is
    given, writes `image` with the bytes as they are and no `records` or
    `sources`, reports the list's 4 files, 6000 bytes and 1 pack, writes the
    `ready` marker only when ready, and places the tree. Catches: an image
    written as records, bytes changed on the way to the file, or counts taken
    from the wrong list."""
    var root = scratch("tree-create-image")
    var store = open_store(root)
    var bytes = image_bytes()
    var digest = TreeDigest.of(Span(bytes))
    var at = at_one(fs_at("img"))
    var made = store.create_image(bytes.copy(), digest, at, None, False, 0)
    assert_true(made.tree == digest)
    assert_true(made.placement == PlacementId.of(digest, at))
    assert_true(made.created)
    assert_true(made.new_tree)
    assert_equal(made.files, UInt64(4))
    assert_equal(made.bytes, UInt64(6000))
    assert_equal(made.packs, 1)
    assert_equal(made.expires_ms, UInt64(4) * HOUR)
    var names = names_in(tree_dir(root, digest))
    assert_equal(len(names), 1)
    assert_equal(names[0], String(IMAGE))
    assert_true(bytes_of(String(tree_dir(root, digest), "/", IMAGE)) == bytes)
    assert_equal(
        _text_file(placement_file(root, made.placement)),
        encode_placement(digest, at, 0, UInt64(4) * HOUR),
    )
    assert_true(not store.is_ready(digest))

    var ready_root = scratch("tree-create-image-ready")
    var ready_store = open_store(ready_root)
    var ready = ready_store.create_image(bytes.copy(), digest, at, None, True, 0)
    assert_true(ready.new_tree)
    assert_true(path_exists(String(tree_dir(ready_root, digest), "/", READY)))
    assert_true(ready_store.is_ready(digest))
    var found = ready_store.locate_fs("img/bin/tool", 0)
    assert_equal(found.value().path, "bin/tool")


def test_bytes_that_are_not_a_tree_list_are_refused_and_nothing_is_made() raises:
    """Bytes that are not a version 2 tree list are refused (`BAD_IMAGE`) with
    a text that starts `the image is not a version 2 tree list: `, and no
    directory or placement is made. Catches: an image written without being
    opened, leaving a tree no reader can serve."""
    var root = scratch("tree-create-image-bad")
    var store = open_store(root)
    var junk = List[UInt8]()
    for i in range(40):
        junk.append(UInt8(i))
    var digest = TreeDigest.of(Span(junk))
    var refused = image_refusal(store, junk^, digest, at_one(fs_at("img")), 0)
    assert_true(refused.value().kind == ErrorKind.BAD_IMAGE)
    assert_true(text_of(refused).startswith("the image is not a version 2 tree list: "), text_of(refused))
    assert_equal(store.placement_count(), 0)
    assert_equal(len(names_in(trees_dir(root))), 0)
    assert_equal(len(names_in(placements_dir(root))), 0)


def test_a_tree_that_cannot_be_written_raises_io_and_leaves_no_staging_or_placement() raises:
    """With `trees` replaced by a file the create is refused `writing the tree:
    ...` (kind `IO`) and no placement file or tree is made. With `placements`
    replaced by a file the tree is written, the placement cannot be, and the
    tree this create made goes again: no staging directory, no tree, no
    placement, and the error says `writing the tree:`. Catches: a failed write
    that leaves a staging directory, a tree no placement reaches, or a
    placement of a tree that is not there."""
    var root = scratch("tree-create-io-trees")
    var store = open_store(root)
    assert_true(not remove_path(trees_dir(root)))
    var empty = List[UInt8]()
    write_file(trees_dir(root), Span(empty))
    var failed = refusal(store, small_tree(), at_one(fs_at("a")), None, False, 0)
    assert_true(failed.value().kind == ErrorKind.IO)
    assert_true(text_of(failed).startswith("writing the tree: "), text_of(failed))
    assert_equal(len(names_in(placements_dir(root))), 0)
    assert_equal(store.placement_count(), 0)
    assert_equal(store.tree_count(), 0)

    var other = scratch("tree-create-io-placements")
    var second = open_store(other)
    assert_true(not remove_path(placements_dir(other)))
    write_file(placements_dir(other), Span(empty))
    var built = small_tree()
    var lost = refusal(second, built, at_one(fs_at("a")), None, False, 0)
    assert_true(lost.value().kind == ErrorKind.IO)
    assert_true(text_of(lost).startswith("writing the tree: "), text_of(lost))
    assert_equal(len(names_in(trees_dir(other))), 0)
    assert_true(not path_exists(tree_dir(other, built.root)))
    assert_equal(second.placement_count(), 0)
    assert_equal(second.tree_count(), 0)
    assert_true(not second.locate_fs("a", 0))


def test_a_key_or_a_path_finds_the_placement_it_falls_under_until_the_lease_ends() raises:
    """A key of the bucket under the prefix, or a path under the mount, finds
    the placement, the tree and the path below the root (empty for the prefix
    itself); the prefix without its `/`, a key that only begins with the
    prefix's letters, another bucket and a path above the placement find
    nothing; a lookup at the time the lease ends (and after) finds nothing, one
    a millisecond before finds it. Catches: a lookup that matches a prefix by
    letters, ignores the bucket, or serves a placement whose lease ended."""
    var root = scratch("tree-create-locate")
    var store = open_store(root)
    var built = small_tree()
    var made = put(store, built, at_two(s3_at("jobs/1/root/"), fs_at("jobs/1/root")))

    var tool = store.locate_s3("build-cas", "jobs/1/root/bin/tool", 0)
    assert_true(tool.value().placement == made.placement)
    assert_true(tool.value().tree == built.root)
    assert_equal(tool.value().path, "bin/tool")
    assert_equal(store.locate_s3("build-cas", "jobs/1/root/lib/deep/data", 0).value().path, "lib/deep/data")
    assert_equal(store.locate_s3("build-cas", "jobs/1/root/", 0).value().path, "")
    assert_true(not store.locate_s3("build-cas", "jobs/1/root", 0))
    assert_true(not store.locate_s3("build-cas", "jobs/1/rootx/a", 0))
    assert_true(not store.locate_s3("build-cas", "jobs/1/other", 0))
    assert_true(not store.locate_s3("other", "jobs/1/root/bin/tool", 0))

    var at_root = store.locate_fs("jobs/1/root", 0)
    assert_true(at_root.value().placement == made.placement)
    assert_equal(at_root.value().path, "")
    assert_equal(store.locate_fs("jobs/1/root/bin/tool", 0).value().path, "bin/tool")
    assert_true(not store.locate_fs("jobs/1/rootx", 0))
    assert_true(not store.locate_fs("jobs/1", 0))
    assert_true(not store.locate_fs("jobs", 0))

    var end = UInt64(4) * HOUR
    assert_true(Bool(store.locate_fs("jobs/1/root", end - 1)))
    assert_true(Bool(store.locate_s3("build-cas", "jobs/1/root/a", end - 1)))
    assert_true(not store.locate_fs("jobs/1/root", end))
    assert_true(not store.locate_s3("build-cas", "jobs/1/root/a", end))
    assert_true(Bool(store.placement(made.placement, end - 1)))
    assert_true(not store.placement(made.placement, end))


def main() raises:
    test_a_create_writes_the_tree_and_its_placement_and_nothing_else()
    test_the_ready_marker_is_written_only_when_the_caller_says_ready()
    test_the_same_tree_at_the_same_locations_refreshes_and_at_others_places_again()
    test_the_ttl_is_defaulted_capped_at_the_most_and_the_lease_saturates()
    test_a_location_that_meets_another_is_refused_and_nothing_is_made()
    test_trees_off_and_a_store_without_the_lock_refuse_and_make_nothing()
    test_a_tree_of_more_bytes_than_the_limit_is_refused_by_one_byte()
    test_a_child_that_is_not_kept_is_refused_and_an_image_is_not_a_child()
    test_a_tree_held_by_digest_stays_while_the_tree_that_holds_it_is_placed()
    test_the_bound_of_the_placements_is_refused_with_its_numbers_and_a_lease_that_ended_frees_a_slot()
    test_an_image_create_writes_the_image_alone_and_reports_its_files()
    test_bytes_that_are_not_a_tree_list_are_refused_and_nothing_is_made()
    test_a_tree_that_cannot_be_written_raises_io_and_leaves_no_staging_or_placement()
    test_a_key_or_a_path_finds_the_placement_it_falls_under_until_the_lease_ends()
    print("test_tree_store_create: PASS")
