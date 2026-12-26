# =============================================================================
# test_saved_index_fixture.mojo: the saved index of the Rust release's
# fixtures, read, loaded into an index, and held to the stamp of `.stage/`.
#
# The fixtures are the ones crates/tierstore/tests/stored_formats/
# cache_index.rs holds the Rust release to (`cache_index.jsonl` and
# `cache_index_newer.jsonl`, staged at their path in the repository by BUCK's
# `test_data`). The cases port, for the read side only:
#
#   - this_release_loads_the_fixture and
#     this_release_loads_a_file_with_lines_and_fields_it_does_not_know
#     (cache_index.rs): both files read, and what they hold is the two
#     objects of 13 and 7 bytes in order;
#   - a_holder_loads_the_file_only_with_the_stamp_of_the_stage
#     (crates/tierstore/src/server/local_cache/saved_index_tests.rs): the
#     file loads for the stamp it says and for no other, with the reasons of
#     none, another stamp and no stamp;
#   - a_read_says_whether_there_is_a_file (saved_index_tests.rs): none for no
#     file.
#
# The Rust test re-stamps the fixture header and makes the end line again
# before it loads the file; so do these, with the stamp of a scratch `.stage/`.
# =============================================================================

from std.os import getenv, makedirs
from std.testing import assert_equal, assert_true

from crypto import hex_lower_array_32, sha256
from libc.path_calls import lstat

from tierstore_cache.obj_index import ObjEntry
from tierstore_cache.saved_index import (
    DirStamp,
    decode_saved_index,
    index_of,
    load_held,
    read_saved_index,
    stage_stamp,
)
from tierstore_cache.sidecar import Origin

comptime FIXTURES = "crates/tierstore/tests/stored_formats/fixtures/"
comptime HEX_A = "bad625a3890ea33470a191b8cf197639d3565ab738e4d040304dbf4c1707d7af"
comptime HEX_B = "5b01284624fce1a0d6579b3cf26f3ea3e678034f66789da9e20fedbc858cc472"
comptime FIXTURE_STAMP = '"stage":[1,1,1,1]'
comptime GENEROUS = UInt64(1 << 30)


def _read(name: String) raises -> String:
    var text = String()
    with open(String(FIXTURES) + name, "r") as f:
        text = f.read()
    # An empty read would make every comparison below vacuous.
    assert_true(text.byte_length() > 0, String("fixture is empty: ") + name)
    return text


def _scratch(name: String) raises -> String:
    var tmp = getenv("TEST_TMPDIR", "")
    assert_true(tmp.byte_length() > 0, "TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(dir, exist_ok=True)
    return dir^


def _write(path: String, text: String) raises:
    with open(path, "w") as f:
        f.write(text)


def _lines(text: String) -> List[String]:
    """The lines of `text`, without their newlines."""
    var out = List[String]()
    var segment = List[UInt8]()
    var bytes = text.as_bytes()
    for i in range(len(bytes)):
        if bytes[i] == 10:
            out.append(String(unsafe_from_utf8=Span(segment)))
            segment.clear()
        else:
            segment.append(bytes[i])
    return out^


def _sealed(lines: List[String]) -> String:
    """`lines` (the header and the entries) each ended by a newline, and the
    end line that says their count and the SHA-256 of them."""
    var body = String()
    for i in range(len(lines)):
        body += lines[i]
        body += "\n"
    var sha = hex_lower_array_32(sha256(body.as_bytes()))
    var entries = len(lines) - 1
    return body + String('{"end":{"entries":', entries, ',"sha256":"', sha, '"}}\n')


def _restamped(fixture: String, stamp: String) -> String:
    """`fixture` with `stamp` (the text of a `"stage":...` member) in its
    header and its end line made again."""
    var lines = _lines(fixture)
    _ = lines.pop()
    lines[0] = lines[0].replace(FIXTURE_STAMP, stamp)
    return _sealed(lines)


def _stamp_text(stamp: DirStamp) -> String:
    return String('"stage":', stamp)


def _assert_the_fixture_wholes(wholes: List[ObjEntry]) raises:
    assert_equal(len(wholes), 2)
    assert_equal(wholes[0].hex, HEX_A)
    assert_equal(wholes[0].size, UInt64(13))
    assert_equal(wholes[0].tag, '"a1"')
    assert_equal(wholes[0].modified, UInt64(1790000000000))
    assert_true(wholes[0].origin == Origin.OBJECT)
    assert_equal(wholes[0].seed, UInt64(1790000000000))
    assert_true(not wholes[0].verified)
    assert_equal(wholes[1].hex, HEX_B)
    assert_equal(wholes[1].size, UInt64(7))
    assert_equal(wholes[1].tag, '"b1"')
    assert_equal(wholes[1].modified, UInt64(1790000000000))
    assert_true(wholes[1].origin == Origin.OBJECT)
    assert_equal(wholes[1].seed, UInt64(1790000000001))
    assert_true(not wholes[1].verified)


def _assert_the_fixture_stage(stage: Optional[DirStamp]) raises:
    assert_true(Bool(stage))
    assert_true(stage.value() == DirStamp(UInt64(1), UInt64(1), Int64(1), Int64(1)))


def test_the_fixture_decodes_to_its_stage_wholes_and_extents() raises:
    """`cache_index.jsonl` reads: the stage `[1,1,1,1]`, the two objects in
    order with every field, and one entry by extents counted and not kept."""
    var text = _read("cache_index.jsonl")
    var file = decode_saved_index(text.as_bytes())
    _assert_the_fixture_stage(file.stage)
    _assert_the_fixture_wholes(file.wholes)
    assert_equal(file.extents, 1)


def test_a_file_of_a_later_release_decodes_to_the_same() raises:
    """`cache_index_newer.jsonl` has a header field, a line kind and an entry
    field this reader does not know (and 4 entry lines to the fixture's 3): it
    reads to the fixture's stage, objects and one entry by extents."""
    var text = _read("cache_index_newer.jsonl")
    var file = decode_saved_index(text.as_bytes())
    _assert_the_fixture_stage(file.stage)
    _assert_the_fixture_wholes(file.wholes)
    assert_equal(file.extents, 1)


def test_the_fixtures_load_into_an_index_in_their_order() raises:
    """Each fixture's objects go into an `ObjIndex` in the file's order, least
    recently used first, holding the 20 bytes and 2 objects the file gives,
    each as the file left it (not verified)."""
    var names = [String("cache_index.jsonl"), String("cache_index_newer.jsonl")]
    for n in range(len(names)):
        var file = decode_saved_index(_read(names[n]).as_bytes())
        var index = index_of(file.wholes.copy(), GENEROUS, 100)
        assert_equal(len(index), 2)
        assert_equal(index.bytes(), UInt64(20))
        var held = index.oldest_first()
        assert_equal(len(held), 2)
        assert_equal(held[0].hex, HEX_A)
        assert_equal(held[1].hex, HEX_B)
        assert_equal(held[0].seed, UInt64(1790000000000))
        assert_true(not held[0].verified)
        assert_true(HEX_A in index)
        assert_true(HEX_B in index)


def test_stage_stamp_reads_the_stage_directory_and_none_without_one() raises:
    """The stamp of `<cache>/.stage` is its device, inode and change time as
    `lstat` gives them, the same on two reads of an untouched directory; a
    cache directory with no `.stage` has none."""
    var root = _scratch("saved-index-stamp")
    assert_true(not stage_stamp(root))
    makedirs(String(root, "/.stage"), exist_ok=True)
    var first = stage_stamp(root)
    assert_true(Bool(first))
    var facts = lstat(String(root, "/.stage")).value()
    assert_equal(first.value().inode, UInt64(facts.inode))
    assert_equal(first.value().device, UInt64(facts.device))
    assert_equal(Int(first.value().seconds) * 1_000_000_000 + Int(first.value().nanos), facts.mtime_ns)
    assert_true(first.value() == stage_stamp(root).value())
    assert_true(not stage_stamp(String(root, "/missing")))


def _held_with(name: String, fixture: String) raises -> String:
    """A cache directory whose `.stage/` exists and whose `index` is `fixture`
    stamped with it; its path."""
    var root = _scratch(name)
    makedirs(String(root, "/.stage"), exist_ok=True)
    var stamp = stage_stamp(root).value()
    _write(String(root, "/index"), _restamped(fixture, _stamp_text(stamp)))
    return root^


def test_a_holder_loads_each_fixture_with_the_stamp_of_its_stage() raises:
    """With the stamp of the scratch `.stage/` in the fixture's header and its
    end line made again, `load_held` of that stamp returns the fixture's two
    objects in order, for the fixture and for the later release's file."""
    var names = [String("cache_index.jsonl"), String("cache_index_newer.jsonl")]
    for n in range(len(names)):
        var root = _held_with(String("saved-index-held-", n), _read(names[n]))
        var stamp = stage_stamp(root)
        var wholes = load_held(root, stamp)
        _assert_the_fixture_wholes(wholes)
        var index = index_of(wholes^, GENEROUS, 100)
        assert_equal(len(index), 2)
        assert_equal(index.bytes(), UInt64(20))
        var found = read_saved_index(root)
        var file = found.take()
        assert_true(file.stage.value() == stamp.value())
        assert_equal(file.extents, 1)


def _held_refusal(root: String, stage: Optional[DirStamp]) -> String:
    try:
        _ = load_held(root, stage)
    except e:
        return String(e)
    return String("loaded")


def test_a_file_loads_only_with_the_stamp_it_says() raises:
    """A file stamped with `.stage/`'s stamp is refused with `a fill ran
    since it was written` for another stamp (each of the four numbers) and
    for no stamp; a file whose stage is `null` is refused so for every stamp
    and for none."""
    var root = _held_with("saved-index-stamp-refused", _read("cache_index.jsonl"))
    var now = stage_stamp(root).value()
    var ran = "SavedIndexError: a fill ran since it was written"
    assert_equal(_held_refusal(root, DirStamp(UInt64(1), UInt64(1), Int64(1), Int64(1))), ran)
    assert_equal(_held_refusal(root, DirStamp(now.device + 1, now.inode, now.seconds, now.nanos)), ran)
    assert_equal(_held_refusal(root, DirStamp(now.device, now.inode + 1, now.seconds, now.nanos)), ran)
    assert_equal(_held_refusal(root, DirStamp(now.device, now.inode, now.seconds + 1, now.nanos)), ran)
    assert_equal(_held_refusal(root, DirStamp(now.device, now.inode, now.seconds, now.nanos + 1)), ran)
    assert_equal(_held_refusal(root, None), ran)

    var null_root = _scratch("saved-index-stage-null")
    makedirs(String(null_root, "/.stage"), exist_ok=True)
    _write(String(null_root, "/index"), _restamped(_read("cache_index.jsonl"), '"stage":null'))
    var null_now = stage_stamp(null_root)
    assert_equal(_held_refusal(null_root, null_now), ran)
    assert_equal(_held_refusal(null_root, None), ran)
    var found = read_saved_index(null_root)
    var file = found.take()
    assert_true(not file.stage)


def test_no_file_is_none_to_read_and_none_to_load() raises:
    """A directory with no `index` reads to none; loading it says `there is
    none`."""
    var root = _scratch("saved-index-none")
    makedirs(String(root, "/.stage"), exist_ok=True)
    assert_true(not read_saved_index(root))
    assert_equal(_held_refusal(root, stage_stamp(root)), "SavedIndexError: there is none")
    assert_equal(_held_refusal(root, None), "SavedIndexError: there is none")


def test_a_file_that_does_not_read_is_refused_by_its_reason_when_loading() raises:
    """`load_held` says why a file does not read, whatever the stamp: a file
    of one byte `x` does not end with a whole line."""
    var root = _scratch("saved-index-damaged")
    makedirs(String(root, "/.stage"), exist_ok=True)
    _write(String(root, "/index"), "x")
    assert_equal(
        _held_refusal(root, stage_stamp(root)),
        "SavedIndexError: it does not end with a whole line",
    )


def main() raises:
    test_the_fixture_decodes_to_its_stage_wholes_and_extents()
    test_a_file_of_a_later_release_decodes_to_the_same()
    test_the_fixtures_load_into_an_index_in_their_order()
    test_stage_stamp_reads_the_stage_directory_and_none_without_one()
    test_a_holder_loads_each_fixture_with_the_stamp_of_its_stage()
    test_a_file_loads_only_with_the_stamp_it_says()
    test_no_file_is_none_to_read_and_none_to_load()
    test_a_file_that_does_not_read_is_refused_by_its_reason_when_loading()
    print("test_saved_index_fixture: PASS")
