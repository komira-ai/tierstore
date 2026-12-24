# =============================================================================
# test_boot_id.mojo: the boot id of the cache journal.
#
# The boot id (the kernel's per-boot UUID) tells a recovery whether the
# machine ran since a journal was written. This file proves the parsing of the
# kernel's text, the read of an id from a file, and the rule that only two
# known and equal ids are the same boot. It ports
# crates/tierstore-journal/tests/boot.rs.
#
# Catches: a boot id parsed from text that is not a UUID (wrong groups, a
# non-hex digit, no dashes); a trailing newline not accepted; a missing file
# reported as an id; an unknown boot id on either side treated as the same
# boot.
# =============================================================================

from std.os import getenv, makedirs
from std.testing import assert_equal, assert_true, assert_false

from tierstore_cache import BootId, same_boot

comptime TEXT = "3f2a1b0c-9d8e-4f7a-b6c5-d4e3f2a1b0c9"
comptime TEXT_UPPER = "3F2A1B0C-9D8E-4F7A-B6C5-D4E3F2A1B0C9"


def _assert_bytes(got: List[UInt8], want: List[UInt8], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": length"))
    for i in range(len(want)):
        assert_equal(got[i], want[i], String(what, ": byte ", i))


def _expected_bytes() -> List[UInt8]:
    var want = List[UInt8]()
    want.append(UInt8(0x3F))
    want.append(UInt8(0x2A))
    want.append(UInt8(0x1B))
    want.append(UInt8(0x0C))
    want.append(UInt8(0x9D))
    want.append(UInt8(0x8E))
    want.append(UInt8(0x4F))
    want.append(UInt8(0x7A))
    want.append(UInt8(0xB6))
    want.append(UInt8(0xC5))
    want.append(UInt8(0xD4))
    want.append(UInt8(0xE3))
    want.append(UInt8(0xF2))
    want.append(UInt8(0xA1))
    want.append(UInt8(0xB0))
    want.append(UInt8(0xC9))
    return want^


def _parse_error(text: String) raises -> String:
    """The error text of parsing `text`, or `parsed` when it parsed."""
    try:
        _ = BootId.parse(text)
    except e:
        return String(e)
    return String("parsed")


def _read_error(path: String) raises -> String:
    """The error text of reading the boot id at `path`, or `read` when it read."""
    try:
        _ = BootId.read(path)
    except e:
        return String(e)
    return String("read")


def _scratch_dir() raises -> String:
    var tmp = getenv("TEST_TMPDIR", "")
    assert_true(tmp.byte_length() > 0, "TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/boot-id")
    makedirs(dir, exist_ok=True)
    return dir


def _expect_malformed(bad: String, shown: String) raises:
    var got = _parse_error(bad)
    assert_equal(
        got,
        String('BootIdError: boot id "', shown, '" is not a UUID'),
        String("parse of ", repr(bad)),
    )


def test_the_kernels_text_parses_and_prints_back() raises:
    """The kernel's text with its newline parses to its 16 bytes and prints
    back as the lowercase text; the same text without a newline, and in
    uppercase hex, parses to the same id."""
    var id = BootId.parse(String(TEXT, "\n"))
    _assert_bytes(id.bytes(), _expected_bytes(), "bytes of the parsed id")
    assert_equal(String(id), String(TEXT), "the id printed back")
    assert_true(BootId.parse(String(TEXT)) == id, "no newline")
    assert_true(BootId.parse(String(TEXT_UPPER)) == id, "uppercase hex")
    assert_equal(String(BootId.parse(String(TEXT_UPPER))), String(TEXT), "uppercase prints lowercase")


def test_text_that_is_not_a_uuid_is_malformed() raises:
    """Each text that is not a 8-4-4-4-12 UUID is refused, the error naming
    the text without its one trailing newline."""
    _expect_malformed("", "")
    _expect_malformed("\n", "")
    _expect_malformed("3f2a1b0c9d8e4f7ab6c5d4e3f2a1b0c9", "3f2a1b0c9d8e4f7ab6c5d4e3f2a1b0c9")
    _expect_malformed(
        "3f2a1b0c-9d8e-4f7a-b6c5-d4e3f2a1b0c", "3f2a1b0c-9d8e-4f7a-b6c5-d4e3f2a1b0c"
    )
    _expect_malformed(
        "3f2a1b0c-9d8e-4f7a-b6c5-d4e3f2a1b0c9-", "3f2a1b0c-9d8e-4f7a-b6c5-d4e3f2a1b0c9-"
    )
    _expect_malformed(
        "3f2a1b0c-9d8e-4f7a-b6c5d-4e3f2a1b0c9", "3f2a1b0c-9d8e-4f7a-b6c5d-4e3f2a1b0c9"
    )
    _expect_malformed(
        "3f2a1bg0-9d8e-4f7a-b6c5-d4e3f2a1b0c9", "3f2a1bg0-9d8e-4f7a-b6c5-d4e3f2a1b0c9"
    )
    _expect_malformed(
        "3f2a1b0c-9d8e-4f7a-b6c5-d4e3f2a1b0cz", "3f2a1b0c-9d8e-4f7a-b6c5-d4e3f2a1b0cz"
    )
    _expect_malformed(
        "3f2a1b0c-9d8e-4f7a-b6c5-d4e3f2a1b0c9\n\n",
        "3f2a1b0c-9d8e-4f7a-b6c5-d4e3f2a1b0c9\n",
    )


def test_the_id_is_read_from_a_file_and_a_missing_file_is_an_error() raises:
    """An id is read from a file holding the kernel's text; a file that is
    absent is an error naming the path; a file holding something else is
    refused as not a UUID; the Linux path is the kernel's."""
    var dir = _scratch_dir()
    var path = String(dir, "/boot_id")
    with open(path, "w") as f:
        f.write(String(TEXT, "\n"))
    assert_equal(String(BootId.read(path)), String(TEXT), "the id read from the file")

    var missing = String(dir, "/missing")
    var prefix = String("BootIdError: read ", missing, ": ")
    var err = _read_error(missing)
    assert_true(err.startswith(prefix), String("a missing file: ", err))
    assert_true(err.byte_length() > prefix.byte_length(), String("the cause is named: ", err))

    with open(path, "w") as f:
        f.write("not an id")
    assert_equal(
        _read_error(path),
        String('BootIdError: boot id "not an id" is not a UUID'),
        "a file that holds no id",
    )
    assert_equal(String(BootId.LINUX_PATH), "/proc/sys/kernel/random/boot_id", "the Linux path")


def test_only_two_known_equal_ids_are_the_same_boot() raises:
    """Two known equal ids are the same boot; two known different ids, and
    an unknown id on either or both sides, are not."""
    var a = Optional[BootId](BootId.filled(UInt8(1)))
    var b = Optional[BootId](BootId.filled(UInt8(2)))
    var none = Optional[BootId]()
    assert_true(same_boot(a, a), "known and equal")
    assert_false(same_boot(a, b), "known and different")
    assert_false(same_boot(a, none), "now unknown")
    assert_false(same_boot(none, a), "written unknown")
    assert_false(same_boot(none, none), "both unknown")


def main() raises:
    test_the_kernels_text_parses_and_prints_back()
    test_text_that_is_not_a_uuid_is_malformed()
    test_the_id_is_read_from_a_file_and_a_missing_file_is_an_error()
    test_only_two_known_equal_ids_are_the_same_boot()
    print("test_boot_id: PASS")
