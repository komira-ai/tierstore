# =============================================================================
# test_put_names.mojo: the names of the put directory, its errors and the
# hash of a staged file (the Rust release's
# crates/tierstore/src/server/treefs/put/names_tests.rs, error_tests.rs and
# hasher_tests.rs).
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tstr_codec import TreeDigest

from tierstore_fs.put_error import (
    EBADF,
    EBADMSG,
    EBUSY,
    EDQUOT,
    EEXIST,
    EFBIG,
    EINVAL,
    EIO,
    ENAMETOOLONG,
    ENOENT,
    ENOSPC,
    EPERM,
    OpenError,
    PutError,
)
from tierstore_fs.put_hasher import InlineHash
from tierstore_fs.put_replay import Entry, Replayed
from tierstore_fs.put_store import DirUse, Gauge, Orphan, SweepReport
from tierstore_fs.put_names import PutDir, check_component, check_prefixes, expected_digest, is_component, is_part
from tierstore_fs.put_stage import stage_id, stage_name
from tierstore_fs.put_testing import bytes_of, sha_hex

comptime HEX = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"


def _prefixes() -> List[String]:
    var prefixes = List[String]()
    prefixes.append("cas/b/")
    prefixes.append("out/")
    return prefixes^


def _refusal(name: String) -> Optional[PutError]:
    try:
        check_component(name)
        return None
    except e:
        return Optional(e^)


def _repeat(text: String, n: Int) -> String:
    var out = String()
    for _ in range(n):
        out += text
    return out^


def test_a_component_is_one_name_of_1_to_255_bytes() raises:
    """A name of 1 to 255 bytes, non-ASCII ones of 2, 3 and 4 bytes a
    letter and `..x` included, is a name; empty, `.`, `..`, a `/`, a NUL,
    each kind of white space (Unicode's too) and each control character is
    `EINVAL` with its reason, and 256 bytes `ENAMETOOLONG`. Catches: a name a
    put request could not carry, or a valid one refused."""
    var good = List[String]()
    good.append("a")
    good.append("..x")
    good.append("é")
    good.append("名前")
    good.append("🙂.part")
    good.append(_repeat("x", 255))
    for name in good:
        assert_true(is_component(name), name)
    var bad = List[String]()
    bad.append("")
    bad.append(".")
    bad.append("..")
    for name in bad:
        assert_equal(String(_refusal(name).value()), "not a name of the put directory: an empty name, `.` or `..`")
    assert_equal(String(_refusal("a/b").value()), "not a name of the put directory: a name with `/` or NUL in it")
    assert_equal(_refusal(String("a", chr(0), "b")).value().errno(), EINVAL)
    var spaces = List[Int]()
    for c in [0x20, 0x09, 0x0A, 0x0D, 0x7F, 0x85, 0xA0, 0x1680, 0x2000, 0x200A, 0x2028, 0x2029, 0x202F, 0x205F, 0x3000]:
        spaces.append(c)
    for c in spaces:
        var refused = _refusal(String("a", chr(c), "b"))
        assert_equal(
            String(refused.value()),
            "not a name of the put directory: a name with white space or a control character in it",
            String(c),
        )
    for c in [0x200B, 0x2030, 0x3001, 0x1681, 0xA1]:
        assert_true(is_component(String("a", chr(c), "b")), String(c))
    assert_equal(_refusal(_repeat("x", 256)).value().errno(), ENAMETOOLONG)


def test_a_directory_is_taken_only_at_or_under_an_allowed_prefix() raises:
    """A directory at or under `cas/b/` or `out/` is taken; one above them,
    beside them or only sharing their letters is `EPERM`; a bad component,
    an empty one and 33 components are `EINVAL`, 32 are taken. Catches: a
    job writing keys outside the prefixes the node may write."""
    var prefixes = _prefixes()
    assert_equal(PutDir.under("cas/b", prefixes).as_str(), "cas/b")
    assert_equal(PutDir.under("cas/b/1/n", prefixes).as_str(), "cas/b/1/n")
    assert_equal(String(PutDir.under("out", prefixes)), "out")
    for path in ["cas", "cas/bb", "other/b"]:
        var refused = False
        try:
            _ = PutDir.under(path, prefixes)
        except e:
            refused = e.errno() == EPERM and String(e) == "the directory is under none of the prefixes of the put directory"
        assert_true(refused, path)
    for path in ["cas//b", "cas/b/", "/cas/b", "cas/b/a b"]:
        var refused = False
        try:
            _ = PutDir.parse(path)
        except e:
            refused = e.errno() == EINVAL
        assert_true(refused, path)
    var deep = String("d")
    for _ in range(31):
        deep += "/d"
    _ = PutDir.parse(deep)
    var refused = False
    try:
        _ = PutDir.parse(String(deep, "/d"))
    except e:
        refused = String(e) == "not a name of the put directory: a directory deeper than the limit"
    assert_true(refused)
    assert_true(PutDir.parse("a/b") == PutDir.parse("a/b"))
    assert_true(PutDir.parse("a/b") != PutDir.parse("a/c"))


def test_a_key_is_the_directory_and_the_name_up_to_1024_bytes() raises:
    """A key is `<dir>/<name>`, taken up to 1024 bytes and `ENAMETOOLONG`
    past them. Catches: a key the upstream refuses after the upload."""
    var dir = PutDir.parse(String(_repeat("d", 200), "/", _repeat("e", 200), "/", _repeat("f", 200), "/", _repeat("g", 200)))
    var fits = _repeat("n", 1024 - 803 - 1)
    assert_equal(dir.key(fits).byte_length(), 1024)
    var refused = False
    try:
        _ = dir.key(String(fits, "x"))
    except e:
        refused = e.errno() == ENAMETOOLONG
    assert_true(refused)


def test_each_prefix_is_a_directory_and_a_slash() raises:
    """Prefixes that are directories ending in `/` pass; the first one that
    is not (no slash, a bare slash, an empty component) is told. Catches: a
    setting that would let a job write at the root of the bucket."""
    assert_false(Bool(check_prefixes(_prefixes())))
    for bad in ["cas/b", "/", "cas//", "a b/"]:
        var prefixes = _prefixes()
        prefixes.append(bad)
        assert_equal(check_prefixes(prefixes).value(), bad)


def test_a_part_name_carries_the_digest_of_its_sha256_suffix() raises:
    """A `.part` name ending in `.sha256-<64 lower-case hex>.part` expects
    that digest, the last mark counting; a mark with no stem counts; upper
    case, a short digest, no mark or no `.part` expect none. Catches: a
    digest read from the wrong mark, so a good file is refused."""
    assert_true(is_part(".part"))
    assert_false(is_part("a.par"))
    assert_equal(expected_digest(String("a.sha256-", HEX, ".part")).value().hex(), HEX)
    assert_equal(expected_digest(String("a.sha256-x.sha256-", HEX, ".part")).value().hex(), HEX)
    assert_equal(expected_digest(String(".sha256-", HEX, ".part")).value().hex(), HEX)
    assert_false(Bool(expected_digest(String("a.sha256-", String(HEX).upper(), ".part"))))
    assert_false(Bool(expected_digest(String("a.sha256-", String(HEX)[byte=0:63], ".part"))))
    assert_false(Bool(expected_digest(String("a.", HEX, ".part"))))
    assert_false(Bool(expected_digest(String("a.sha256-", HEX))))


def test_a_staged_file_is_named_by_its_number_in_20_digits() raises:
    """A number is named in 20 digits and `.stage` and read back, up to the
    largest; a name with another length, a letter, no `.stage` or a number
    past the largest is no staged file. Catches: a staged file of the stage
    taken for another's, or a file of the stage removed as one."""
    assert_equal(stage_name(7), "00000000000000000007.stage")
    assert_equal(stage_name(UInt64.MAX), "18446744073709551615.stage")
    assert_equal(stage_id("00000000000000000007.stage").value(), 7)
    assert_equal(stage_id("18446744073709551615.stage").value(), UInt64.MAX)
    assert_false(Bool(stage_id("18446744073709551616.stage")))
    assert_false(Bool(stage_id("0000000000000000007.stage")))
    assert_false(Bool(stage_id("0000000000000000000a.stage")))
    assert_false(Bool(stage_id("00000000000000000007.stagf")))
    assert_false(Bool(stage_id("journal")))


def test_each_refusal_has_its_errno_and_says_its_values() raises:
    """Each refusal has the errno of the Rust release and its message; the
    stage's errno is kept, and is `EIO` when there is none. Catches: a
    refusal a job's tool reads as another (a quota read as a missing
    file)."""
    assert_equal(PutError.invalid_name("x").errno(), EINVAL)
    assert_equal(PutError.name_too_long().errno(), ENAMETOOLONG)
    assert_equal(String(PutError.name_too_long()), "a name of more than 255 bytes, or a key of more than 1024")
    assert_equal(PutError.not_under_prefix().errno(), EPERM)
    assert_equal(PutError.not_permitted("x").errno(), EPERM)
    assert_equal(PutError.not_found().errno(), ENOENT)
    assert_equal(String(PutError.not_found()), "no such file")
    assert_equal(PutError.exists().errno(), EEXIST)
    assert_equal(String(PutError.exists()), "the name exists")
    assert_equal(PutError.exists_different().errno(), EEXIST)
    assert_equal(String(PutError.exists_different()), "the key exists upstream with other bytes")
    assert_equal(PutError.bad_handle().errno(), EBADF)
    assert_equal(String(PutError.bad_handle()), "the handle is not open")
    assert_equal(PutError.no_space(1, 2).errno(), ENOSPC)
    assert_equal(PutError.quota("files").errno(), EDQUOT)
    assert_equal(PutError.budget("x").errno(), EDQUOT)
    assert_equal(PutError.too_large().errno(), EFBIG)
    assert_equal(String(PutError.too_large()), "the object is over the largest one the put directory takes")
    assert_equal(PutError.busy("x").errno(), EBUSY)
    assert_equal(PutError.digest_mismatch("a", "b").errno(), EBADMSG)
    assert_equal(PutError.checksum().errno(), EBADMSG)
    assert_equal(String(PutError.checksum()), "the upstream refused the bytes for their checksum")
    assert_equal(PutError.upstream().errno(), EIO)
    assert_equal(String(PutError.upstream()), "the upload did not finish")
    assert_equal(PutError.io(28, "full").errno(), ENOSPC)
    assert_equal(PutError.io(0, "other").errno(), EIO)
    assert_equal(String(PutError.io(0, "other")), "the stage: other")
    assert_true(PutError.exists() == PutError.exists())
    assert_true(PutError.exists() != PutError.not_found())
    assert_equal(
        String(OpenError.other_volume("/s", "/c")), "the stage directory /s is not on the volume of the cache /c"
    )


def test_sequential_writes_give_the_digest_of_the_whole() raises:
    """Writes each starting where the last ended, with empty ones between,
    give the digest of the whole, and only for that size. Catches: a commit
    that reads the file again when the writes came in order, or a digest of
    part of it."""
    var hash = InlineHash()
    hash.wrote(0, Span(bytes_of("he")))
    hash.wrote(9, Span(List[UInt8]()))
    hash.wrote(2, Span(bytes_of("llo")))
    assert_true(hash.is_known())
    assert_false(Bool(hash.digest(4)))
    assert_equal(hash.digest(5).value().hex(), sha_hex("hello"))
    assert_equal(hash.digest(5).value().hex(), sha_hex("hello"))
    var empty = InlineHash()
    assert_equal(empty.digest(0).value().hex(), sha_hex(""))


def test_any_other_write_makes_the_digest_unknown_for_good() raises:
    """A write that skips ahead, goes back or rewrites makes the digest
    unknown, and later writes in order do not bring it back; a hash opened
    again after a restart is unknown, and one forgotten after a failed
    write. Catches: a digest of the writes, not of the file, given for a
    file written out of order."""
    var ahead = InlineHash()
    ahead.wrote(1, Span(bytes_of("x")))
    assert_false(ahead.is_known())
    ahead.wrote(0, Span(bytes_of("y")))
    assert_false(Bool(ahead.digest(1)))
    var back = InlineHash()
    back.wrote(0, Span(bytes_of("ab")))
    back.wrote(1, Span(bytes_of("b")))
    assert_false(Bool(back.digest(2)))
    assert_false(InlineHash.unknown().is_known())
    var forgotten = InlineHash()
    forgotten.forget()
    assert_false(Bool(forgotten.digest(0)))


def test_the_values_of_the_store_say_themselves() raises:
    """An entry (staged and committed), what a start found, what a
    directory holds, what a sweep removed and a bound each write their
    values; entries differ by directory and by being committed. Catches: a
    failed assertion of the tests that prints nothing to read."""
    var digest = TreeDigest.from_hex(HEX)
    assert_equal(String(Entry("d", "a.part", 1, 2)), "d/a.part ms 1 size 2")
    assert_equal(String(Entry("d", "a", 1, 2, digest)), String("d/a ms 1 size 2 committed ", HEX))
    assert_true(Entry("d", "a", 1, 2) != Entry("e", "a", 1, 2))
    assert_true(Entry("d", "a", 1, 2) != Entry("d", "a", 1, 2, digest))
    assert_true(Entry("d", "a", 1, 2, digest) == Entry("d", "a", 1, 2, digest))
    assert_equal(String(Replayed(1, 2, 3, 4, 5)), "Replayed{staged 1, committed 2, dropped 3, orphans 4, skipped 5}")
    assert_true(Replayed(1, 2, 3, 4, 5) != Replayed.none())
    assert_equal(String(DirUse(1, 2)), "DirUse{files 1, bytes 2}")
    assert_true(DirUse(1, 2) != DirUse(1, 3))
    assert_equal(String(SweepReport(1, 2, 3, 4)), "SweepReport{parts 1, committed 2, orphans 3, trimmed 4}")
    assert_true(SweepReport(1, 2, 3, 4) != SweepReport(0, 0, 0, 0))
    assert_equal(String(Gauge(1, 2, 3)), "Gauge{held 1, limit 2, refused 3}")
    assert_true(Gauge(1, 2, 3) != Gauge(1, 2, 4))
    assert_true(Orphan(1, 2) != Orphan(1, 3))


def main() raises:
    test_a_component_is_one_name_of_1_to_255_bytes()
    test_a_directory_is_taken_only_at_or_under_an_allowed_prefix()
    test_a_key_is_the_directory_and_the_name_up_to_1024_bytes()
    test_each_prefix_is_a_directory_and_a_slash()
    test_a_part_name_carries_the_digest_of_its_sha256_suffix()
    test_a_staged_file_is_named_by_its_number_in_20_digits()
    test_each_refusal_has_its_errno_and_says_its_values()
    test_sequential_writes_give_the_digest_of_the_whole()
    test_any_other_write_makes_the_digest_unknown_for_good()
    test_the_values_of_the_store_say_themselves()
