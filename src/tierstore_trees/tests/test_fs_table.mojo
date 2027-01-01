# =============================================================================
# test_fs_table.mojo: the table of tree numbers, `<runtime dir>/trees` (the
# Rust release's crates/tierstore/src/server/treefs/table.rs and its tests,
# table_tests.rs).
#
# The fixture crates/tierstore/tests/stored_formats/fixtures/fs_trees_table.bin
# (80 bytes, SHA-256
# 0bee63acd8a79bb7b4c9679f4822b74663a36dd007b9f08330db60ef39630a89) is staged
# by BUCK's `test_data` under its path in this repository; it is the table
# of a FUSE mount that numbered the SHA-256 of `fixture one`, then that of
# `fixture two`.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache.tree_state import make_directory, read_file
from tstr_codec import TreeDigest

from tierstore_trees.fs_table import TableErrorKind, TreeTable
from tierstore_trees.fs_core import CoreSettings
from tierstore_trees.fs_testing import FIXTURE_NOW, FIXTURES, FsCore, OWNER_GID, OWNER_UID, PackFiles, store_over
from tierstore_trees.seams import VirtualTicks
from tierstore_trees.testing import scratch


def _sha(text: String) -> TreeDigest:
    return TreeDigest.of(text.as_bytes())


def test_a_table_numbers_trees_from_one_and_writes_the_fixture_bytes() raises:
    """A new table is the header alone (`tsfstree`, layout 1, epoch 0); the
    first two trees get 1 and 2, a tree asked again keeps its number, and the
    file then equals the fixture byte for byte. Catches: a header, a byte
    order or a record place that differs from the Rust release's, or a second
    number for a tree it has."""
    var dir = scratch("fs-table-fixture")
    var table = TreeTable.create(dir)
    var empty = read_file(table.path())
    assert_equal(len(empty), 16)
    var want = read_file(String(FIXTURES, "fs_trees_table.bin"))
    assert_true(empty == List[UInt8](want[0:16]))
    assert_equal(table.given(), 0)
    assert_equal(table.number_of(_sha("fixture one")), 1)
    assert_equal(table.number_of(_sha("fixture two")), 2)
    assert_equal(table.number_of(_sha("fixture one")), 1)
    assert_equal(table.given(), 2)
    assert_true(read_file(table.path()) == want)
    assert_equal(table.path(), String(dir, "/trees"))


def test_a_number_reads_back_its_digest_from_the_file() raises:
    """`digest_of` reads a given number's record back; 0 and a number past
    the last are none; `find` gives a tree's number only once it has one.
    Catches: a read of the wrong record, or a number read back before it is
    given."""
    var table = TreeTable.create(scratch("fs-table-read"))
    assert_false(Bool(table.find(_sha("a"))))
    _ = table.number_of(_sha("a"))
    _ = table.number_of(_sha("b"))
    assert_true(table.digest_of(1).value() == _sha("a"))
    assert_true(table.digest_of(2).value() == _sha("b"))
    assert_false(Bool(table.digest_of(0)))
    assert_false(Bool(table.digest_of(3)))
    assert_equal(table.find(_sha("b")).value(), 2)


def test_a_full_table_gives_no_number_and_keeps_the_ones_it_gave() raises:
    """A table that gives at most two numbers refuses a third tree, `the table
    of tree numbers is full`, and still has the two. Catches: a number past
    the most, which would run into the placed range."""
    var table = TreeTable.create(scratch("fs-table-full"), 2)
    _ = table.number_of(_sha("a"))
    _ = table.number_of(_sha("b"))
    var said = String("numbered")
    try:
        _ = table.number_of(_sha("c"))
    except e:
        assert_true(e.kind == TableErrorKind.FULL)
        said = String(e)
    assert_equal(said, "the table of tree numbers is full")
    assert_equal(table.number_of(_sha("b")), 2)
    assert_equal(table.given(), 2)


def test_a_table_that_cannot_be_made_or_read_is_an_io_error() raises:
    """A table in a directory that is not there is not made; a record cut
    short in the file is an IO error naming the record. Catches: a table that
    seems made and numbers nothing, or a short record read as a digest."""
    var missing = String(scratch("fs-table-io"), "/no/such/dir")
    var said = String("made")
    try:
        _ = TreeTable.create(missing)
    except e:
        assert_true(e.kind == TableErrorKind.IO)
        said = String(e)
    assert_true(said.startswith("the table of tree numbers: "), said)
    var table = TreeTable.create(scratch("fs-table-short"))
    _ = table.number_of(_sha("a"))
    var cut = read_file(table.path())
    var file = open(table.path(), "w")
    file.write_bytes(Span(cut)[0:40])
    file^.close()
    var read_said = String("read")
    try:
        _ = table.digest_of(1)
    except e:
        assert_true(e.kind == TableErrorKind.IO)
        read_said = String(e)
    assert_equal(read_said, "the table of tree numbers: record 1 ends after 24 of its 32 bytes")


def test_a_new_mount_starts_the_table_empty_and_a_digest_is_what_the_record_holds() raises:
    """A table made again over an old file has no number; a record whose
    bytes were changed in the file reads back as those bytes. Catches: a
    table that keeps numbers of an earlier mount, or one that answers from
    memory and not from the record the kernel's numbers stand for."""
    var dir = scratch("fs-table-again")
    var first = TreeTable.create(dir)
    _ = first.number_of(_sha("a"))
    var second = TreeTable.create(dir)
    assert_false(Bool(second.digest_of(1)))
    assert_equal(second.number_of(_sha("z")), 1)
    var bytes = read_file(second.path())
    for i in range(16, 48):
        bytes[i] = 0xAB
    var file = open(second.path(), "w")
    file.write_bytes(Span(bytes))
    file^.close()
    var hex = String()
    for _ in range(32):
        hex += "ab"
    assert_equal(second.digest_of(1).value().hex(), hex)


def test_a_core_over_a_runtime_directory_that_is_not_there_is_not_made() raises:
    """A core whose runtime directory is not there raises the table's words,
    `the table of tree numbers: ...`, instead of serving with no table.
    Catches: a core made over a table it cannot write."""
    var root = scratch("fs-core-no-run")
    var cache = String(root, "/cache")
    make_directory(cache)
    var settings = CoreSettings(OWNER_UID, OWNER_GID, String(root, "/no/such/dir"))
    var said = String("made")
    try:
        _ = FsCore(settings^, store_over(cache, FIXTURE_NOW), PackFiles(String(root, "/packs")), VirtualTicks(FIXTURE_NOW))
    except e:
        said = String(e)
    assert_true(said.startswith("the table of tree numbers: "), said)


def main() raises:
    test_a_table_numbers_trees_from_one_and_writes_the_fixture_bytes()
    test_a_number_reads_back_its_digest_from_the_file()
    test_a_full_table_gives_no_number_and_keeps_the_ones_it_gave()
    test_a_table_that_cannot_be_made_or_read_is_an_io_error()
    test_a_new_mount_starts_the_table_empty_and_a_digest_is_what_the_record_holds()
    test_a_core_over_a_runtime_directory_that_is_not_there_is_not_made()
