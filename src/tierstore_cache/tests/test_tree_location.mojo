# =============================================================================
# test_tree_location.mojo: the rules of a location, of the table that finds
# the placement of a key, and of the id of a placement
# (crates/tierstore/src/server/local_cache/trees/location_tests.rs, and the id
# of the fixture of docs/stored-formats.md, "Tree store files").
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from crypto import hex_lower_array_32, sha256
from tstr_codec import TreeDigest

from tierstore_cache.tree_location import (
    Location,
    LocationError,
    LocationTable,
    PlacementId,
    is_valid_name,
    meets,
    under,
)

comptime FIXTURE_TREE: StaticString = "704da45d28e77b0205d40810455f478caa92ca0b7d31271b49c0794ae901d899"
# The id of that tree at [s3 build-cas rec/, fs rec], computed apart from this
# package from the layout of docs/stored-formats.md.
comptime FIXTURE_ID: StaticString = "1ea84a645b67ca2df9564c4d6b6401a8"

comptime BUCKET_TEXT: StaticString = "bad location: the bucket is empty or has a / or a NUL"
comptime PREFIX_TEXT: StaticString = "bad location: a prefix is not empty, begins not with /, ends in / and is at most 1024 bytes"
comptime PATH_TEXT: StaticString = "bad location: a path is names of the usual rules, none of trees, views or put first"


def _nul() -> String:
    return chr(0)


def _digest_of(text: String) -> TreeDigest:
    """The SHA-256 of the bytes of `text`, as a tree digest."""
    return TreeDigest.of(text.as_bytes())


def _s3(bucket: String, prefix: String) raises -> Location:
    return Location.s3(bucket, prefix)


def _fs(path: String) raises -> Location:
    return Location.fs(path)


def _s3_refusal(bucket: String, prefix: String) -> String:
    try:
        _ = Location.s3(bucket, prefix)
    except e:
        return String(e)
    return String("no refusal")


def _fs_refusal(path: String) -> String:
    try:
        _ = Location.fs(path)
    except e:
        return String(e)
    return String("no refusal")


def _table(names: List[String], locations: List[Location]) raises -> LocationTable:
    """A table with the placement `names[i]` at `locations[i]`."""
    var table = LocationTable(capacity=16)
    for i in range(len(names)):
        _ = table.insert(locations[i].key(), PlacementId(text=names[i]))
    return table^


def _held() raises -> LocationTable:
    var names = List[String]()
    var at = List[Location]()
    names.append("one")
    at.append(_s3("b", "jobs/1/"))
    names.append("two")
    at.append(_fs("jobs/2"))
    names.append("three")
    at.append(_s3("b", "deep/a/b/"))
    return _table(names, at)


def _meets(mut table: LocationTable, location: Location) raises -> String:
    """`equal <id>`, `overlaps <id>` or `none`."""
    var met = meets(table, location.key())
    if not met:
        return String("none")
    var m = met.take()
    return String("equal " if m.is_equal() else "overlaps ", m.placement.as_str())


def _under(table: LocationTable, scope: String, rest: String) -> String:
    """`<id> | <rest>` or `none`."""
    var found = under(table, scope, rest)
    if not found:
        return String("none")
    var f = found.take()
    return String(f.placement.as_str(), " | ", f.rest)


def test_an_s3_location_is_a_bucket_and_a_prefix_that_ends_in_a_slash() raises:
    """An S3 location keeps its bucket and prefix; a bucket that is empty or has
    a `/` or a NUL is refused as a bucket, and a prefix that is empty, has no
    closing `/`, begins with `/`, has a NUL or is over 1024 bytes as a prefix; a
    prefix of exactly 1024 bytes is kept.
    Catches: a refusal missing for one rule, or the length bound off by one."""
    var ok = _s3("b", "jobs/1/")
    assert_true(ok.is_s3())
    assert_equal(ok.bucket(), "b")
    assert_equal(ok.prefix(), "jobs/1/")
    assert_equal(_s3_refusal("", "p/"), String(BUCKET_TEXT))
    assert_equal(_s3_refusal("a/b", "p/"), String(BUCKET_TEXT))
    assert_equal(_s3_refusal(String("a", _nul(), "b"), "p/"), String(BUCKET_TEXT))
    assert_equal(_s3_refusal("b", ""), String(PREFIX_TEXT))
    assert_equal(_s3_refusal("b", "jobs"), String(PREFIX_TEXT))
    assert_equal(_s3_refusal("b", "/jobs/"), String(PREFIX_TEXT))
    assert_equal(_s3_refusal("b", String("jo", _nul(), "bs/")), String(PREFIX_TEXT))
    assert_equal(_s3_refusal("b", String(String("a") * 1024, "/")), String(PREFIX_TEXT))
    var longest = _s3("b", String(String("a") * 1023, "/"))
    assert_equal(longest.prefix().byte_length(), 1024)
    # The bucket is judged first.
    assert_equal(_s3_refusal("", ""), String(BUCKET_TEXT))


def test_an_fs_location_is_names_and_never_a_directory_of_the_mount() raises:
    """An fs location keeps its path; `trees`, `views` and `put` are refused as
    the first name and kept below another name; an empty path, a leading or
    trailing `/`, an empty name, `.` and `..` names and a NUL are refused.
    Catches: a mount directory served as a tree's name, or a bad name let in."""
    var ok = _fs("jobs/1f3a/root")
    assert_false(ok.is_s3())
    assert_equal(ok.path(), "jobs/1f3a/root")
    _ = _fs("jobs/trees")
    _ = _fs("jobs/.wh.x")
    _ = _fs("trees2")
    var bad = List[String]()
    bad.append("")
    bad.append("/a")
    bad.append("a/")
    bad.append("a//b")
    bad.append("a/./b")
    bad.append("a/../b")
    bad.append(String("a", _nul()))
    bad.append("trees")
    bad.append("views/x")
    bad.append("put")
    for i in range(len(bad)):
        assert_equal(_fs_refusal(bad[i]), String(PATH_TEXT))


def test_a_name_is_valid_by_the_rules_of_a_tree_path() raises:
    """`is_valid_name` refuses an empty name, `.`, `..`, and a name with a `/`
    or a NUL, and takes any other, a dot-prefixed one and non-ASCII text
    included.
    Catches: a name rule that differs from tree_manifest.rs `is_valid_name`."""
    assert_false(is_valid_name(String("").as_bytes()))
    assert_false(is_valid_name(String(".").as_bytes()))
    assert_false(is_valid_name(String("..").as_bytes()))
    assert_false(is_valid_name(String("a/b").as_bytes()))
    assert_false(is_valid_name(String("a", _nul()).as_bytes()))
    assert_true(is_valid_name(String("...").as_bytes()))
    assert_true(is_valid_name(String(".hidden").as_bytes()))
    assert_true(is_valid_name(String("é").as_bytes()))


def test_locations_and_their_refusals_are_shown() raises:
    """A location writes as its interface and place (`s3 b/p/`, `fs a/b`); the
    table key of an S3 location is `s3\\0<bucket>\\0<prefix>` and of an fs one
    `fs\\0\\0<path>/`; locations compare by their parts.
    Catches: a Display or key text that differs from the Rust release's, which
    would change every placement id."""
    assert_equal(String(_s3("b", "p/")), "s3 b/p/")
    assert_equal(String(_fs("a/b")), "fs a/b")
    assert_equal(_s3("b", "p/").key(), String("s3", _nul(), "b", _nul(), "p/"))
    assert_equal(_fs("a/b").key(), String("fs", _nul(), _nul(), "a/b/"))
    assert_true(_s3("b", "p/") == _s3("b", "p/"))
    assert_true(_s3("b", "p/") != _s3("c", "p/"))
    assert_true(_fs("x") != _s3("b", "x/"))
    assert_true(LocationError.bucket() != LocationError.prefix())
    assert_true(LocationError.path() == LocationError.path())


def test_the_id_of_a_placement_is_of_its_tree_and_its_locations_in_any_order() raises:
    """A placement's id is the same for the same tree and locations in either
    order, differs with the tree, with the set of locations and with the
    interface or bucket of one, is thirty-two hex digits, and `parse` takes it
    back and refuses a text that is not one.
    Catches: an id that depends on the order, or that ignores the tree or a
    location."""
    var tree = _digest_of("a")
    var one = _s3("b", "x/")
    var two = _fs("x")
    var forward = List[Location]()
    forward.append(one.copy())
    forward.append(two.copy())
    var backward = List[Location]()
    backward.append(two.copy())
    backward.append(one.copy())
    var both = PlacementId.of(tree, forward)
    assert_true(both == PlacementId.of(tree, backward))
    assert_true(both != PlacementId.of(_digest_of("b"), forward))
    var only_one = List[Location]()
    only_one.append(one.copy())
    assert_true(both != PlacementId.of(tree, only_one))
    var other_bucket = List[Location]()
    other_bucket.append(_s3("c", "x/"))
    assert_true(PlacementId.of(tree, only_one) != PlacementId.of(tree, other_bucket))
    assert_equal(both.as_str().byte_length(), 32)
    var back = PlacementId.parse(both.as_str())
    assert_true(Bool(back))
    assert_true(back.value() == both)
    assert_equal(String(both), both.as_str())
    var refused = List[String]()
    refused.append("")
    refused.append("abc")
    refused.append(String("A") * 32)
    refused.append(String("g") * 32)
    refused.append(String("a") * 33)
    refused.append(String("a") * 31)
    for i in range(len(refused)):
        assert_false(Bool(PlacementId.parse(refused[i])))
    assert_true(Bool(PlacementId.parse("0123456789abcdef0123456789abcdef")))


def _put_key(mut buf: List[UInt8], key: String):
    """The length of `key` as a u64 in big-endian, then its bytes, written by
    hand."""
    for _ in range(7):
        buf.append(0)
    buf.append(UInt8(key.byte_length()))
    buf.extend(key.as_bytes())


def test_the_id_is_the_first_16_bytes_of_the_sha256_of_the_tree_and_the_sorted_keys() raises:
    """The id of a tree at an s3 and an fs location equals the first 32 hex
    digits of the SHA-256 of the tree's 32 bytes, then for each key in bytewise
    order (`fs` before `s3`) its length as 8 big-endian bytes and the key,
    built here by hand, whichever order the locations were given.
    Catches: a changed layout of the hashed bytes (length width or byte order,
    key order, bytes taken), which would orphan every stored placement."""
    var tree = _digest_of("a")
    var buf = tree.to_bytes()
    _put_key(buf, String("fs", _nul(), _nul(), "x/"))
    _put_key(buf, String("s3", _nul(), "b", _nul(), "x/"))
    var full = hex_lower_array_32(sha256(Span(buf)))
    var want = String(full[byte=0:32])
    var forward = List[Location]()
    forward.append(_s3("b", "x/"))
    forward.append(_fs("x"))
    var backward = List[Location]()
    backward.append(_fs("x"))
    backward.append(_s3("b", "x/"))
    assert_equal(PlacementId.of(tree, forward).as_str(), want)
    assert_equal(PlacementId.of(tree, backward).as_str(), want)
    # And a tree at no location: the tree's bytes alone.
    var none = List[Location]()
    var tree_bytes = tree.to_bytes()
    var bare_full = hex_lower_array_32(sha256(Span(tree_bytes)))
    var bare = String(bare_full[byte=0:32])
    assert_equal(PlacementId.of(tree, none).as_str(), bare)


def test_the_fixture_tree_at_its_two_locations_has_the_fixture_id() raises:
    """The tree 704da45d... at [s3 build-cas rec/, fs rec], in either order, has
    the id 1ea84a64... that the fixture files of docs/stored-formats.md name (a
    value computed apart from this package, in Python).
    Catches: an id that differs from the Rust release's for the same
    placement, so a placement file one release wrote is not found by the
    other."""
    var tree = TreeDigest.from_hex(String(FIXTURE_TREE))
    var forward = List[Location]()
    forward.append(_s3("build-cas", "rec/"))
    forward.append(_fs("rec"))
    var backward = List[Location]()
    backward.append(_fs("rec"))
    backward.append(_s3("build-cas", "rec/"))
    assert_equal(PlacementId.of(tree, forward).as_str(), String(FIXTURE_ID))
    assert_equal(PlacementId.of(tree, backward).as_str(), String(FIXTURE_ID))
    var other_tree = _digest_of("a")
    assert_true(PlacementId.of(other_tree, forward).as_str() != String(FIXTURE_ID))
    var one = List[Location]()
    one.append(_s3("build-cas", "rec/"))
    assert_true(PlacementId.of(tree, one).as_str() != String(FIXTURE_ID))


def test_placement_ids_are_ordered_by_their_text() raises:
    """Ids compare by their text: `a < b`, `<=`, `>`, `>=` and `==`.
    Catches: an order that is not the text's, which fixes which placement
    keeps a contested location at a start."""
    var a = PlacementId(text="aaaa")
    var b = PlacementId(text="aaab")
    assert_true(a < b)
    assert_true(a <= b)
    assert_true(a <= a)
    assert_true(b > a)
    assert_true(b >= a)
    assert_true(a >= a)
    assert_false(b < a)
    assert_false(a < a)
    assert_true(a != b)


def test_a_new_location_meets_the_placement_it_is_equal_to_inside_or_around() raises:
    """Against placements at s3 b jobs/1/, fs jobs/2 and s3 b deep/a/b/: a
    location equal to one is `equal`; one inside one (below it) or around one
    (a shorter prefix of it, at a `/`) overlaps it; a longer name that only
    shares letters, another bucket, the other interface and a name nothing
    holds meet nothing; an empty table is met by nothing; and the table is
    left as it was.
    Catches: a miss at the `/` boundary (`jobs/10/` taken for `jobs/1/`), or an
    overlap not found in one direction."""
    var held = _held()
    assert_equal(_meets(held, _s3("b", "jobs/1/")), "equal one")
    assert_equal(_meets(held, _fs("jobs/2")), "equal two")
    # Inside a placement.
    assert_equal(_meets(held, _s3("b", "jobs/1/x/")), "overlaps one")
    assert_equal(_meets(held, _fs("jobs/2/x/y")), "overlaps two")
    # Around a placement.
    assert_equal(_meets(held, _s3("b", "jobs/")), "overlaps one")
    assert_equal(_meets(held, _s3("b", "deep/")), "overlaps three")
    assert_equal(_meets(held, _fs("jobs")), "overlaps two")
    # Not a placement's place: a longer name, another bucket, the other
    # interface, a name nothing holds.
    assert_equal(_meets(held, _s3("b", "jobs/10/")), "none")
    assert_equal(_meets(held, _s3("c", "jobs/1/")), "none")
    assert_equal(_meets(held, _fs("jobs/1")), "none")
    assert_equal(_meets(held, _s3("b", "other/")), "none")
    var empty = LocationTable(capacity=2)
    assert_equal(_meets(empty, _fs("a")), "none")
    # A range was opened and closed on each call: the table still takes an
    # insert and a removal.
    _ = held.insert(String("zzz"), PlacementId(text="four"))
    assert_equal(len(held), 4)
    _ = held.remove(String("zzz"))
    assert_equal(len(held), 3)


def test_a_key_finds_the_placement_it_falls_under_and_the_path_below_it() raises:
    """With s3 b jobs/1/root/ and fs a/b held: a key below the prefix finds the
    placement and the rest after it; the prefix itself gives an empty rest; the
    prefix without its closing `/`, a longer name that begins with the prefix's
    letters, a shorter key, and another bucket find nothing; an fs path below
    the root keeps its trailing `/` in the rest.
    Catches: a key found at a position that is not a `/` boundary, or a wrong
    rest."""
    var names = List[String]()
    var at = List[Location]()
    names.append("one")
    at.append(_s3("b", "jobs/1/root/"))
    names.append("two")
    at.append(_fs("a/b"))
    var held = _table(names, at)
    var s3_scope = String("s3", _nul(), "b", _nul())
    var fs_scope = String("fs", _nul(), _nul())
    assert_equal(_under(held, s3_scope, "jobs/1/root/bin/cc"), "one | bin/cc")
    assert_equal(_under(held, s3_scope, "jobs/1/root/"), "one | ")
    assert_equal(_under(held, s3_scope, "jobs/1/root"), "none")
    assert_equal(_under(held, s3_scope, "jobs/1/rootx/a"), "none")
    assert_equal(_under(held, s3_scope, "jobs/1/"), "none")
    assert_equal(_under(held, String("s3", _nul(), "c", _nul()), "jobs/1/root/a"), "none")
    assert_equal(_under(held, fs_scope, "a/b/c/"), "two | c/")
    assert_equal(_under(held, fs_scope, "a/b/"), "two | ")


def main() raises:
    test_an_s3_location_is_a_bucket_and_a_prefix_that_ends_in_a_slash()
    test_an_fs_location_is_names_and_never_a_directory_of_the_mount()
    test_a_name_is_valid_by_the_rules_of_a_tree_path()
    test_locations_and_their_refusals_are_shown()
    test_the_id_of_a_placement_is_of_its_tree_and_its_locations_in_any_order()
    test_the_id_is_the_first_16_bytes_of_the_sha256_of_the_tree_and_the_sorted_keys()
    test_the_fixture_tree_at_its_two_locations_has_the_fixture_id()
    test_placement_ids_are_ordered_by_their_text()
    test_a_new_location_meets_the_placement_it_is_equal_to_inside_or_around()
    test_a_key_finds_the_placement_it_falls_under_and_the_path_below_it()
    print("test_tree_location: PASS")
