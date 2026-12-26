# =============================================================================
# test_tree_files.mojo: the layouts of the files of the tree store: the
# records file, the sources file and the placement's JSON, what each reads
# back and what each refuses (crates/tierstore/src/server/local_cache/trees/
# files_tests.rs, and docs/stored-formats.md, "Tree store files").
#
# The Rust cases are ported whole; the cases added hold the Mojo reader to the
# same refusals: a records file cut at every length, each invalid form of
# UTF-8 in a pack key, the placement JSON of serde_json's escaping and of its
# typing of the layout.
# =============================================================================

from std.os import getenv, listdir, makedirs
from std.testing import assert_equal, assert_false, assert_true

from tstr_codec import (
    BlobSource,
    BuiltFile,
    BuiltRecord,
    BuiltTree,
    NewEntry,
    TreeDigest,
    TreeLimits,
    build_tree,
)

from tierstore_cache.tree_files import (
    At,
    Corrupt,
    PlacementFile,
    Place,
    Source,
    SourceFile,
    Sources,
    decode_placement,
    encode_placement,
    encode_records,
    image_path,
    parse_records,
    placement_file,
    placements_dir,
    sources_of,
    tree_dir,
    trees_dir,
    write_new,
)
from tierstore_cache.tree_location import Location, PlacementId

comptime PLACEMENT_ERROR: StaticString = "PlacementFileError: "


def _scratch(name: String) raises -> String:
    """A directory for one test under $TEST_TMPDIR, which the test runner makes
    private to this run."""
    var tmp = getenv("TEST_TMPDIR", "")
    assert_true(tmp.byte_length() > 0, "TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(dir, exist_ok=True)
    return dir^


def _digest_of(text: String) -> TreeDigest:
    return TreeDigest.of(text.as_bytes())


def _filled(byte: UInt8) -> TreeDigest:
    """The digest of 32 bytes all `byte`."""
    var raw = List[UInt8](length=32, fill=byte)
    return TreeDigest.from_bytes(Span(raw)).value()


def _two_dirs() raises -> BuiltTree:
    """A tree of the files `a/one` and `two`: two directories, so two
    records."""
    var entries = List[NewEntry]()
    entries.append(NewEntry.file(String("a/one"), _digest_of("1"), UInt64(1)))
    entries.append(NewEntry.file(String("two"), _digest_of("22"), UInt64(2)))
    return build_tree(None, entries, TreeLimits())


def _set_u32(mut bytes: List[UInt8], at: Int, value: UInt32):
    for i in range(4):
        bytes[at + i] = UInt8((value >> UInt32(24 - 8 * i)) & 0xFF)


def _records_refusal(bytes: Span[UInt8, _]) -> String:
    try:
        _ = parse_records(bytes)
    except e:
        return String(e)
    return String("no refusal")


def _sources_refusal(bytes: Span[UInt8, _]) -> String:
    try:
        _ = Sources.parse(bytes)
    except e:
        return String(e)
    return String("no refusal")


# ---- the records file -------------------------------------------------------


def test_the_records_file_gives_each_record_by_digest_and_place() raises:
    """The records file lists each record under its digest with where its bytes
    are; those bytes, cut out of the file, are the encoding of the record; a
    file of no records reads as none.
    Catches: an index that names a wrong digest, offset or length, so a record
    read back is not the record written."""
    var tree = _two_dirs()
    var made = encode_records(tree.records)
    assert_equal(len(made.places), 2)
    var read = parse_records(Span(made.bytes))
    assert_equal(len(read), 2)
    for i in range(len(read)):
        assert_true(read[i] == made.places[i])
    for i in range(len(made.places)):
        assert_true(made.places[i].digest == tree.records[i].digest)
        var start = Int(made.places[i].place.offset)
        var stop = start + Int(made.places[i].place.len)
        var cut = List[UInt8]()
        cut.extend(Span(made.bytes)[start:stop])
        assert_true(cut == tree.records[i].record.encode())
    var empty = encode_records(List[BuiltRecord]())
    assert_equal(len(empty.places), 0)
    assert_equal(len(parse_records(Span(empty.bytes))), 0)
    assert_equal(len(empty.bytes), 9)


def test_the_records_file_starts_with_its_magic_version_and_count() raises:
    """The first nine bytes of a records file are `TSRS`, the version byte 1 and
    the count as a big-endian u32; the index follows with 36 bytes a record
    (32 of digest, 4 of length), and the first body begins right after it.
    Catches: a header that is not the one docs/stored-formats.md names, which
    the Rust release would refuse."""
    var tree = _two_dirs()
    var made = encode_records(tree.records)
    var b = made.bytes.copy()
    assert_equal(Int(b[0]), 84)
    assert_equal(Int(b[1]), 83)
    assert_equal(Int(b[2]), 82)
    assert_equal(Int(b[3]), 83)
    assert_equal(Int(b[4]), 1)
    assert_equal(Int(b[5]) + Int(b[6]) + Int(b[7]), 0)
    assert_equal(Int(b[8]), 2)
    assert_equal(Int(made.places[0].place.offset), 9 + 2 * 36)
    assert_equal(Int(made.places[1].place.offset), 9 + 2 * 36 + Int(made.places[0].place.len))
    var length = (Int(b[9 + 32]) << 24) | (Int(b[9 + 33]) << 16) | (Int(b[9 + 34]) << 8) | Int(b[9 + 35])
    assert_equal(length, Int(made.places[0].place.len))


def test_a_records_file_that_does_not_read_is_refused() raises:
    """A records file is refused for another magic or version, a cut inside its
    header or its count, a count the file cannot hold (before any list is made),
    a body cut short, and a byte too many, each with the Rust release's reason.
    Catches: a refusal missing, or a reason text or check order that differs."""
    var good = encode_records(_two_dirs().records).bytes.copy()
    var magic = good.copy()
    magic[0] = 88
    assert_equal(_records_refusal(Span(magic)), "bad magic")
    var version = good.copy()
    version[4] = 2
    assert_equal(_records_refusal(Span(version)), "unsupported version")
    assert_equal(_records_refusal(Span(good)[0:6]), "truncated")
    assert_equal(_records_refusal(Span(good)[0:2]), "truncated")
    assert_equal(_records_refusal(Span(good)[0:0]), "truncated")
    var many = good.copy()
    _set_u32(many, 5, UInt32.MAX)
    assert_equal(_records_refusal(Span(many)), "truncated")
    var short = Span(good)[0 : len(good) - 1]
    assert_equal(_records_refusal(short), "the records are not the length the index says")
    var long = good.copy()
    long.append(0)
    assert_equal(_records_refusal(Span(long)), "the records are not the length the index says")


def test_a_records_file_cut_at_every_length_is_refused() raises:
    """Every strict prefix of a records file, from empty to one byte short,
    is refused, and only the whole file reads.
    Catches: a cut file read as shorter records, which a crash that left a file
    short would turn into a tree that serves wrong records."""
    var good = encode_records(_two_dirs().records).bytes.copy()
    for cut in range(len(good)):
        assert_true(_records_refusal(Span(good)[0:cut]) != "no refusal")
    assert_equal(_records_refusal(Span(good)), "no refusal")


# ---- the sources file -------------------------------------------------------


def _sources() -> Sources:
    var packs = List[String]()
    packs.append("cas/pack/a")
    packs.append("cas/pack/b")
    var files = List[SourceFile]()
    files.append(SourceFile(_filled(1), Source(UInt64(10), UInt32(1), UInt64(100))))
    files.append(SourceFile(_filled(2), Source(UInt64(20), UInt32(0), UInt64(0))))
    return Sources(packs^, files^)


def test_the_sources_file_reads_back_as_written() raises:
    """A sources file reads back as written, empty or not, with its sources
    found by digest, and it is the same bytes every time.
    Catches: a field lost or reordered in the encoding or the reading."""
    var made = _sources()
    var back = Sources.parse(Span(made.encode()))
    assert_true(back == made)
    assert_true(made.encode() == _sources().encode())
    assert_equal(len(made.encode()), 145)
    var found = made.get(_filled(1))
    assert_true(Bool(found))
    assert_true(found.value() == Source(UInt64(10), UInt32(1), UInt64(100)))
    assert_true(Bool(made.get(_filled(2))))
    assert_false(Bool(made.get(_filled(3))))
    var empty = Sources()
    assert_true(Sources.parse(Span(empty.encode())) == empty)
    assert_equal(len(empty.encode()), 13)
    assert_true(back != empty)


def test_a_sources_file_that_does_not_read_is_refused() raises:
    """A sources file is refused for another magic or version, a cut anywhere
    in it, a pack key that is not UTF-8, digests not strictly ascending (lower,
    then equal), a source that names a pack the file does not list, and bytes
    after the last source, each with the Rust release's reason.
    Catches: a check dropped or reordered, so a corrupt sources file is read."""
    var good = _sources().encode()
    var magic = good.copy()
    magic[1] = 88
    assert_equal(_sources_refusal(Span(magic)), "bad magic")
    var version = good.copy()
    version[4] = 9
    assert_equal(_sources_refusal(Span(version)), "unsupported version")
    var cuts = List[Int]()
    cuts.append(3)
    cuts.append(8)
    cuts.append(12)
    cuts.append(20)
    cuts.append(len(good) - 1)
    for i in range(len(cuts)):
        assert_equal(_sources_refusal(Span(good)[0 : cuts[i]]), "truncated")
    var utf8 = good.copy()
    utf8[13] = 0xFF
    assert_equal(_sources_refusal(Span(utf8)), "a pack key that is not UTF-8")
    # The two digests, at 41 and 93: swapped, so the second is lower.
    var unordered = good.copy()
    for i in range(32):
        unordered[41 + i] = 2
        unordered[93 + i] = 1
    assert_equal(_sources_refusal(Span(unordered)), "the digests are not in order")
    var equal = good.copy()
    for i in range(32):
        equal[93 + i] = equal[41 + i]
    assert_equal(_sources_refusal(Span(equal)), "the digests are not in order")
    # The pack index of the second source, at 133: 2 of two packs.
    var pack = good.copy()
    _set_u32(pack, 133, UInt32(2))
    assert_equal(_sources_refusal(Span(pack)), "a source names a pack that is not listed")
    var trailing = good.copy()
    trailing.append(0)
    assert_equal(_sources_refusal(Span(trailing)), "bytes after the last source")
    assert_equal(_sources_refusal(Span(good)), "no refusal")


def _octets(a: Int, b: Int = -1, c: Int = -1, d: Int = -1) -> List[UInt8]:
    var out = List[UInt8]()
    out.append(UInt8(a))
    if b >= 0:
        out.append(UInt8(b))
    if c >= 0:
        out.append(UInt8(c))
    if d >= 0:
        out.append(UInt8(d))
    return out^


def _sources_with_key(key: List[UInt8]) -> List[UInt8]:
    """A sources file of one pack named by the bytes `key` and no files."""
    var out = List[UInt8]()
    out.extend(String("TSSR").as_bytes())
    out.append(1)
    out.extend(_octets(0, 0, 0, 1))
    var length = List[UInt8](length=4, fill=0)
    _set_u32(length, 0, UInt32(len(key)))
    out.extend(Span(length))
    out.extend(Span(key))
    out.extend(_octets(0, 0, 0, 0))
    return out^


def test_a_pack_key_is_refused_for_each_form_of_invalid_utf8() raises:
    """A pack key of a lone continuation byte, bytes that are never UTF-8
    (0xC0, 0xC1, 0xF5, 0xFF), an overlong form of two, three and four bytes, a
    surrogate (U+D800), a code point past U+10FFFF, and a sequence cut short at
    two, three and four bytes is refused; keys of one to four valid bytes (a
    two-byte letter, U+D7FF, U+1F600 and U+10FFFF) read.
    Catches: a UTF-8 check looser than Rust's `str::from_utf8`, so a key the
    Rust release drops is served here, or a valid key refused."""
    var bad = List[List[UInt8]]()
    bad.append(_octets(0x80))
    bad.append(_octets(0xBF))
    bad.append(_octets(0xC0, 0x80))
    bad.append(_octets(0xC1, 0xBF))
    bad.append(_octets(0xC2))
    bad.append(_octets(0xC2, 0x20))
    bad.append(_octets(0xE0, 0x80, 0x80))
    bad.append(_octets(0xE0, 0x9F, 0xBF))
    bad.append(_octets(0xE2, 0x82))
    bad.append(_octets(0xE2, 0x82, 0x20))
    bad.append(_octets(0xED, 0xA0, 0x80))
    bad.append(_octets(0xED, 0xBF, 0xBF))
    bad.append(_octets(0xF0, 0x80, 0x80, 0x80))
    bad.append(_octets(0xF0, 0x8F, 0xBF, 0xBF))
    bad.append(_octets(0xF0, 0x9F, 0x98))
    bad.append(_octets(0xF4, 0x90, 0x80, 0x80))
    bad.append(_octets(0xF5, 0x80, 0x80, 0x80))
    bad.append(_octets(0xFF))
    for i in range(len(bad)):
        var file = _sources_with_key(bad[i])
        assert_equal(_sources_refusal(Span(file)), "a pack key that is not UTF-8")
    var good = List[List[UInt8]]()
    good.append(_octets(0x61))
    good.append(_octets(0xC3, 0xA9))
    good.append(_octets(0xED, 0x9F, 0xBF))
    good.append(_octets(0xF0, 0x9F, 0x98, 0x80))
    good.append(_octets(0xF4, 0x8F, 0xBF, 0xBF))
    for i in range(len(good)):
        var file = _sources_with_key(good[i])
        var read = Sources.parse(Span(file))
        assert_equal(len(read.packs), 1)
        assert_equal(read.packs[0].byte_length(), len(good[i]))


def _file(path: String, text: String, size: UInt64, source: Optional[BlobSource]) -> BuiltFile:
    return BuiltFile(path, _digest_of(text), size, source)


def test_sources_of_names_the_whole_object_of_a_file_with_no_source() raises:
    """A file with no source is the whole object `<prefix><sha256 hex>` at
    offset 0; a file of size 0 is left out; a file with a source keeps its key
    and offset.
    Catches: a file of no bytes given a source to fetch, or the object key of
    a whole file built wrong."""
    var files = List[BuiltFile]()
    files.append(_file("bin/a", "abc", UInt64(3), None))
    files.append(_file("empty.h", "", UInt64(0), None))
    files.append(_file("su", "x", UInt64(16), BlobSource(String("cas/d/n7"), UInt64(524288))))
    var made = sources_of("cas/l/", files)
    assert_equal(len(made.packs), 2)
    assert_equal(made.packs[0], String("cas/l/", _digest_of("abc").hex()))
    assert_equal(made.packs[1], "cas/d/n7")
    assert_equal(len(made.files), 2)
    assert_true(made.get(_digest_of("abc")).value() == Source(UInt64(3), UInt32(0), UInt64(0)))
    assert_true(made.get(_digest_of("x")).value() == Source(UInt64(16), UInt32(1), UInt64(524288)))
    assert_false(Bool(made.get(_digest_of(""))))


def test_sources_of_numbers_packs_by_first_appearance_and_the_first_source_wins() raises:
    """Packs are numbered in the order their keys first appear; a key that
    appears again keeps its number; two files of one digest make one source,
    the first's, though the second's pack is still listed; the files are in
    ascending digest order whatever the order given.
    Catches: pack numbers that move with the digest order, a later source
    replacing the first, or a duplicate digest listed twice (which the reader
    refuses as out of order)."""
    var files = List[BuiltFile]()
    files.append(_file("a", "one", UInt64(1), BlobSource(String("pack/x"), UInt64(10))))
    files.append(_file("b", "two", UInt64(2), BlobSource(String("pack/y"), UInt64(20))))
    files.append(_file("c", "three", UInt64(3), BlobSource(String("pack/x"), UInt64(30))))
    files.append(_file("d", "one", UInt64(1), BlobSource(String("pack/z"), UInt64(40))))
    var made = sources_of("cas/l/", files)
    assert_equal(len(made.packs), 3)
    assert_equal(made.packs[0], "pack/x")
    assert_equal(made.packs[1], "pack/y")
    assert_equal(made.packs[2], "pack/z")
    assert_equal(len(made.files), 3)
    assert_true(made.get(_digest_of("one")).value() == Source(UInt64(1), UInt32(0), UInt64(10)))
    assert_true(made.get(_digest_of("two")).value() == Source(UInt64(2), UInt32(1), UInt64(20)))
    assert_true(made.get(_digest_of("three")).value() == Source(UInt64(3), UInt32(0), UInt64(30)))
    for i in range(1, len(made.files)):
        var before = made.files[i - 1].sha256
        var after = made.files[i].sha256
        var ordered = False
        for k in range(32):
            if before.byte(k) != after.byte(k):
                ordered = before.byte(k) < after.byte(k)
                break
        assert_true(ordered)
    # What it made is a file that reads back.
    assert_true(Sources.parse(Span(made.encode())) == made)
    assert_equal(len(sources_of("cas/l/", List[BuiltFile]()).packs), 0)


# ---- the placement's JSON ---------------------------------------------------


def _locations() raises -> List[Location]:
    var at = List[Location]()
    at.append(Location.s3("build-cas", "jobs/1/"))
    at.append(Location.fs("jobs/1"))
    return at^


def test_the_json_of_a_placement_is_the_compact_json_serde_writes() raises:
    """A placement file is the compact JSON with its members in the order `v`,
    `tree`, `at`, `created_ms`, `expires_ms`, an S3 entry as `interface`,
    `bucket`, `prefix` and an fs entry as `interface`, `path`, the locations in
    the order given; an empty `at` is `[]`; a time of UInt64.MAX is written
    whole.
    Catches: a member out of order, a space, or a number written short, any of
    which makes the file differ from the Rust release's bytes."""
    var zero = TreeDigest()
    var text = encode_placement(zero, _locations(), UInt64(5), UInt64(9))
    var want = String(
        '{"v":1,"tree":"',
        String("00") * 32,
        '","at":[{"interface":"s3","bucket":"build-cas","prefix":"jobs/1/"},{"interface":"fs","path":"jobs/1"}],"created_ms":5,"expires_ms":9}',
    )
    assert_equal(text, want)
    assert_equal(
        encode_placement(zero, List[Location](), UInt64(0), UInt64(1)),
        String('{"v":1,"tree":"', String("00") * 32, '","at":[],"created_ms":0,"expires_ms":1}'),
    )
    var top = encode_placement(zero, List[Location](), UInt64.MAX, UInt64.MAX)
    assert_true(top.endswith('"created_ms":18446744073709551615,"expires_ms":18446744073709551615}'))


def test_strings_of_a_placement_are_escaped_as_serde_json_escapes_them() raises:
    """In a placement's JSON `"` and `\\` get a backslash, backspace, form feed,
    newline, carriage return and tab their two-character escapes, any other
    byte below 0x20 `\\u00xx` in lower-case hex, and DEL and non-ASCII text
    pass through as they are.
    Catches: an escape that differs from serde_json's, so the same placement
    is two different files."""
    var bs = String("\\")
    var bucket = String(
        "q",
        '"',
        "b",
        bs,
        chr(8),
        chr(12),
        chr(10),
        chr(13),
        chr(9),
        chr(1),
        chr(0x1F),
        chr(0x7F),
        "é",
    )
    var escaped = String(
        "q",
        bs,
        '"',
        "b",
        bs,
        bs,
        bs,
        "b",
        bs,
        "f",
        bs,
        "n",
        bs,
        "r",
        bs,
        "t",
        bs,
        "u0001",
        bs,
        "u001f",
        chr(0x7F),
        "é",
    )
    var at = List[Location]()
    at.append(Location.s3(bucket, "p/"))
    var text = encode_placement(TreeDigest(), at, UInt64(1), UInt64(2))
    assert_true(String('"bucket":"', escaped, '","prefix":"p/"') in text)
    # And it reads back to the same bucket.
    var read = decode_placement(text.as_bytes())
    assert_true(Bool(read))
    assert_equal(read.value().at[0].bucket, bucket)
    var fs_at = List[Location]()
    fs_at.append(Location.fs(String("a", bs, "b")))
    var fs_text = encode_placement(TreeDigest(), fs_at, UInt64(1), UInt64(2))
    assert_true(String('{"interface":"fs","path":"a', bs, bs, 'b"}') in fs_text)


def test_a_placement_file_reads_back_with_its_locations() raises:
    """A placement file reads back with its version, tree text, locations
    (both interfaces, in order, each a location again) and times; a member a
    later release adds, at the top or in an entry, is ignored, even given twice.
    Catches: a location lost or changed in the round trip, or an unknown member
    that makes a newer file unreadable."""
    var tree = _digest_of("tree")
    var text = encode_placement(tree, _locations(), UInt64(5), UInt64(9))
    var read = _read(text)
    assert_equal(Int(read.v), 1)
    assert_equal(read.tree, tree.hex())
    assert_equal(read.created_ms, UInt64(5))
    assert_equal(read.expires_ms, UInt64(9))
    assert_equal(len(read.at), 2)
    var locations = _locations()
    for i in range(2):
        assert_true(read.at[i].location() == locations[i])
    var newer = text.replace('"v":1', '"v":1,"owner":"x","owner":"y"')
    var newer_read = decode_placement(newer.as_bytes())
    assert_true(Bool(newer_read))
    var inside = text.replace('"interface":"fs"', '"interface":"fs","extra":1,"extra":2,"bucket":3')
    var inside_read = decode_placement(inside.as_bytes())
    assert_true(Bool(inside_read))
    assert_equal(inside_read.value().at[1].path, "jobs/1")
    var on_s3 = text.replace('"interface":"s3"', '"interface":"s3","path":7,"path":8')
    assert_true(Bool(decode_placement(on_s3.as_bytes())))


def test_a_location_written_that_is_not_a_location_is_refused() raises:
    """An entry of the JSON that names a path of the mount's own directory, or an
    S3 prefix with no closing `/`, reads as an entry but is refused when it
    becomes a location, with the location's text.
    Catches: a written place that no location rule has checked being kept."""
    var bad_fs = At(String("fs"), String(), String(), String("trees"))
    var bad_s3 = At(String("s3"), String("b"), String("no-slash"), String())
    var failed = 0
    try:
        _ = bad_fs.location()
    except e:
        failed += 1
        assert_true(String(e).startswith("bad location: a path"))
    try:
        _ = bad_s3.location()
    except e:
        failed += 1
        assert_true(String(e).startswith("bad location: a prefix"))
    assert_equal(failed, 2)
    var made = At.of(Location.s3("b", "p/"))
    assert_equal(made.interface, "s3")
    assert_equal(made.bucket, "b")
    assert_equal(made.prefix, "p/")
    var made_fs = At.of(Location.fs("x/y"))
    assert_equal(made_fs.interface, "fs")
    assert_equal(made_fs.path, "x/y")


comptime GOOD = '{"v":1,"tree":"t","at":[{"interface":"s3","bucket":"b","prefix":"p/"},{"interface":"fs","path":"x"}],"created_ms":5,"expires_ms":9}'


def _read(text: String) raises -> PlacementFile:
    """The placement file `text` reads as: it must read."""
    var got = decode_placement(text.as_bytes())
    assert_true(Bool(got))
    return got.take()


def _outcome(text: String) -> String:
    """`read`, `none` (typed but not version 1), or the error text."""
    try:
        var got = decode_placement(text.as_bytes())
        if not got:
            return String("none")
        return String("read")
    except e:
        return String(e)


def _refused(text: String, needle: String) -> Bool:
    """Whether the file is refused by an error that starts with the fixed
    prefix and mentions `needle`."""
    var out = _outcome(text)
    return out.startswith(String(PLACEMENT_ERROR)) and needle in out


def test_a_placement_file_missing_a_member_is_refused() raises:
    """A placement file without `v`, `tree`, `at`, `created_ms` or
    `expires_ms`, or with an `at` entry without its `interface`, or without
    `bucket` or `prefix` (S3) or `path` (fs), is refused by an error that
    starts `PlacementFileError:` and names the member.
    Catches: a default taken for a missing member, which would keep a placement
    the Rust release drops."""
    assert_equal(_outcome(String(GOOD)), "read")
    assert_true(_refused(String(GOOD).replace('"v":1,', ""), "`v`"))
    assert_true(_refused(String(GOOD).replace('"tree":"t",', ""), "`tree`"))
    assert_true(_refused(String(GOOD).replace('"created_ms":5,', ""), "`created_ms`"))
    assert_true(_refused(String(GOOD).replace(',"expires_ms":9', ""), "`expires_ms`"))
    assert_true(_refused('{"v":1,"tree":"t","created_ms":5,"expires_ms":9}', "`at`"))
    assert_true(_refused(String(GOOD).replace('"interface":"fs",', ""), "`interface`"))
    assert_true(_refused(String(GOOD).replace('"bucket":"b",', ""), "`bucket`"))
    assert_true(_refused(String(GOOD).replace(',"prefix":"p/"', ""), "`prefix`"))
    assert_true(_refused(String(GOOD).replace('"path":"x"', '"other":"x"'), "`path`"))
    assert_true(_refused("{}", "`v`"))


def test_a_placement_file_with_a_member_of_the_wrong_type_is_refused() raises:
    """A `v` that is a string, a negative, a fraction or an exponent number; a
    `tree` that is a number; an `at` that is not an array or holds a non-object;
    an `interface` that is not a string; a `bucket` that is a number; and a
    time that is a string, a negative, a fraction or past UInt64.MAX, are each
    refused.
    Catches: a member of another type coerced (a number read from a string, a
    fraction truncated), which serde does not do."""
    var g = String(GOOD)
    assert_true(_refused(g.replace('"v":1', '"v":"1"'), "`v`"))
    assert_true(_refused(g.replace('"v":1', '"v":-1'), "`v`"))
    assert_true(_refused(g.replace('"v":1', '"v":1.0'), "`v`"))
    assert_true(_refused(g.replace('"v":1', '"v":1e0'), "`v`"))
    assert_true(_refused(g.replace('"v":1', '"v":null'), "`v`"))
    assert_true(_refused(g.replace('"tree":"t"', '"tree":5'), "`tree`"))
    assert_true(_refused(g.replace('"tree":"t"', '"tree":null'), "`tree`"))
    assert_true(_refused(g.replace('"at":[{"interface":"s3","bucket":"b","prefix":"p/"},{"interface":"fs","path":"x"}]', '"at":{}'), "`at`"))
    assert_true(_refused(g.replace('{"interface":"fs","path":"x"}', "7"), "at[1]"))
    assert_true(_refused(g.replace('"interface":"s3"', '"interface":3'), "`interface`"))
    assert_true(_refused(g.replace('"bucket":"b"', '"bucket":3'), "`bucket`"))
    assert_true(_refused(g.replace('"prefix":"p/"', '"prefix":null'), "`prefix`"))
    assert_true(_refused(g.replace('"path":"x"', '"path":["x"]'), "`path`"))
    assert_true(_refused(g.replace('"created_ms":5', '"created_ms":"5"'), "`created_ms`"))
    assert_true(_refused(g.replace('"created_ms":5', '"created_ms":-5'), "`created_ms`"))
    assert_true(_refused(g.replace('"created_ms":5', '"created_ms":5.5'), "`created_ms`"))
    assert_true(_refused(g.replace('"expires_ms":9', '"expires_ms":1e3'), "`expires_ms`"))
    assert_true(_refused(g.replace('"expires_ms":9', '"expires_ms":18446744073709551616'), "`expires_ms`"))


def test_a_placement_file_with_a_member_given_twice_is_refused() raises:
    """A top-level member the layout names, given twice, is refused as a
    duplicate; so is `interface`, or a member the entry's interface names;
    a member the entry's interface does not name may repeat.
    Catches: the second value taken for the first, which serde refuses and
    which would let two releases keep different placements."""
    var g = String(GOOD)
    assert_true(_refused(g.replace('"v":1', '"v":1,"v":1'), "duplicate"))
    assert_true(_refused(g.replace('"tree":"t"', '"tree":"t","tree":"u"'), "duplicate"))
    assert_true(_refused(g.replace('"created_ms":5', '"created_ms":5,"created_ms":6'), "duplicate"))
    assert_true(_refused(g.replace('"expires_ms":9', '"expires_ms":9,"expires_ms":9'), "duplicate"))
    assert_true(_refused(g.replace('"at":[', '"at":[],"at":['), "duplicate"))
    assert_true(_refused(g.replace('"interface":"s3"', '"interface":"s3","interface":"s3"'), "duplicate"))
    assert_true(_refused(g.replace('"bucket":"b"', '"bucket":"b","bucket":"c"'), "duplicate"))
    assert_true(_refused(g.replace('"path":"x"', '"path":"x","path":"y"'), "duplicate"))
    assert_equal(_outcome(g.replace('"prefix":"p/"', '"prefix":"p/","path":"a","path":"b"')), "read")


def test_a_placement_of_another_version_is_left_where_it_is_if_it_types() raises:
    """A file of `v` 2 whose members all type is none (not read, not an error);
    one of `v` 2 that does not type (a missing `tree`, an `at` entry of an
    unknown interface) is an error; `v` past UInt32.MAX is an error, and
    UInt32.MAX itself is none.
    Catches: a newer file dropped as corrupt (the reader would delete a
    placement a later release owns), or an untyped file left as a newer one."""
    var g = String(GOOD)
    assert_equal(_outcome(g.replace('"v":1', '"v":2')), "none")
    assert_equal(_outcome(g.replace('"v":1', '"v":0')), "none")
    assert_equal(_outcome(g.replace('"v":1', '"v":4294967295')), "none")
    assert_true(_refused(g.replace('"v":1', '"v":4294967296'), "`v`"))
    assert_true(_refused(g.replace('"v":1', '"v":2').replace('"tree":"t",', ""), "`tree`"))
    assert_true(_refused(g.replace('"v":1', '"v":2').replace('"interface":"fs"', '"interface":"nfs"'), "interface"))
    assert_equal(_outcome(g.replace('"v":1', '"v":2,"future":{"a":[1,2]}')), "none")


def test_a_placement_file_reads_times_up_to_the_largest_u64() raises:
    """`created_ms` and `expires_ms` of 18446744073709551615 read exactly and
    0 reads; the unknown-interface, non-array `at` and top level that is not an
    object are refused.
    Catches: a u64 boundary that wraps or is refused, and a top level that is
    an array (serde would read it positionally; this reader refuses it)."""
    var g = String(GOOD)
    var top = g.replace('"created_ms":5', '"created_ms":18446744073709551615').replace(
        '"expires_ms":9', '"expires_ms":18446744073709551615'
    )
    var read = _read(top)
    assert_equal(read.created_ms, UInt64.MAX)
    assert_equal(read.expires_ms, UInt64.MAX)
    var zero = g.replace('"created_ms":5', '"created_ms":0')
    assert_equal(_read(zero).created_ms, UInt64(0))
    assert_true(_refused(g.replace('"interface":"fs"', '"interface":"nfs"'), "interface"))
    assert_true(_refused(g.replace('"interface":"fs"', '"interface":"S3"'), "interface"))
    assert_true(_refused('[1,"t",[],5,9]', "object"))
    assert_true(_refused("5", "object"))
    assert_true(_refused('"x"', "object"))
    assert_true(_refused("null", "object"))
    assert_true(_refused("", "not JSON"))
    assert_true(_refused('{"v":1', "not JSON"))
    assert_true(_refused(g + "x", "not JSON"))


# ---- the paths and `write_new` ----------------------------------------------


def test_the_paths_of_the_store_are_under_the_cache_directory() raises:
    """The `trees` and `placements` directories, a tree's directory and image,
    and a placement's file are at the names of docs/stored-formats.md.
    Catches: a name or a separator that differs from the Rust release's layout,
    which would leave the two releases blind to each other's trees."""
    var tree = TreeDigest()
    var hex = String("00") * 32
    assert_equal(trees_dir("/c"), "/c/trees")
    assert_equal(placements_dir("/c"), "/c/placements")
    assert_equal(tree_dir("/c", tree), String("/c/trees/", hex))
    assert_equal(image_path("/c", tree), String("/c/trees/", hex, "/image"))
    var id = PlacementId(text="0123456789abcdef0123456789abcdef")
    assert_equal(placement_file("/c", id), "/c/placements/0123456789abcdef0123456789abcdef")


def test_a_file_is_written_beside_its_name_and_renamed() raises:
    """A file written by `write_new` is there whole under its name with every
    byte (a NUL and 0xFF included) and nothing beside it, replaces one that
    was there, and a name in a directory that is not there is an error that
    starts `TreeFilesError:` and names the path.
    Catches: a partial file under the final name, a `.new` left behind, or an
    error that does not say which file."""
    var dir = _scratch("tree_files_write_new")
    var path = String(dir, "/x")
    var first = List[UInt8]()
    first.append(0)
    first.append(255)
    first.append(1)
    write_new(path, Span(first))
    var second = String("two")
    write_new(path, second.as_bytes())
    var back = List[UInt8]()
    with open(path, "r") as file:
        back = file.read_bytes()
    assert_equal(len(back), 3)
    assert_equal(Int(back[0]), 116)
    assert_equal(Int(back[1]), 119)
    assert_equal(Int(back[2]), 111)
    var names = listdir(dir)
    assert_equal(len(names), 1)
    assert_equal(names[0], "x")
    var missing = String(dir, "/none/x")
    var message = String()
    try:
        write_new(missing, Span(first))
    except e:
        message = String(e)
    assert_true(message.startswith("TreeFilesError: "), message)
    assert_true(missing in message, message)


def main() raises:
    test_the_records_file_gives_each_record_by_digest_and_place()
    test_the_records_file_starts_with_its_magic_version_and_count()
    test_a_records_file_that_does_not_read_is_refused()
    test_a_records_file_cut_at_every_length_is_refused()
    test_the_sources_file_reads_back_as_written()
    test_a_sources_file_that_does_not_read_is_refused()
    test_a_pack_key_is_refused_for_each_form_of_invalid_utf8()
    test_sources_of_names_the_whole_object_of_a_file_with_no_source()
    test_sources_of_numbers_packs_by_first_appearance_and_the_first_source_wins()
    test_the_json_of_a_placement_is_the_compact_json_serde_writes()
    test_strings_of_a_placement_are_escaped_as_serde_json_escapes_them()
    test_a_placement_file_reads_back_with_its_locations()
    test_a_location_written_that_is_not_a_location_is_refused()
    test_a_placement_file_missing_a_member_is_refused()
    test_a_placement_file_with_a_member_of_the_wrong_type_is_refused()
    test_a_placement_file_with_a_member_given_twice_is_refused()
    test_a_placement_of_another_version_is_left_where_it_is_if_it_types()
    test_a_placement_file_reads_times_up_to_the_largest_u64()
    test_the_paths_of_the_store_are_under_the_cache_directory()
    test_a_file_is_written_beside_its_name_and_renamed()
    print("test_tree_files: PASS")
