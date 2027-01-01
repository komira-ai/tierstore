# =============================================================================
# test_fs_read.mojo: opens, reads and releases of the files of placed trees
# (the Rust release's crates/tierstore/src/server/treefs/core_tests.rs,
# `an_open_is_refused_for_writing_and_for_what_is_not_a_file`,
# `an_open_fills_the_blob_and_reads_its_bytes`,
# `a_read_that_the_system_fails_is_an_io_error`, core/placed_tests.rs and
# core/read_tests.rs), and an open in its two halves (`span_of`, then
# `open_held` or `open_empty`). The bytes of a file are a span of a pack the
# node's cache holds: here `PackFiles`, files of the test's scratch
# directory.
# =============================================================================

from std.os import remove
from std.testing import assert_equal, assert_false, assert_true

from tstr_codec import BlobSource, BuiltTree, NewEntry, TreeDigest, TreeLimits, build_tree

from tierstore_trees.fs_core import FsErrno
from tierstore_trees.fs_ino import ROOT, TREES, ino_of
from tierstore_trees.fs_placed import dir_ino
from tierstore_trees.fs_testing import (
    FillGate,
    FsCore,
    at_paths,
    bytes_of_text,
    empty_core,
    found,
    lookup_said,
    open_said,
    opendir_said,
    place,
)
from tierstore_trees.testing import fixture_bytes

comptime BIG = 70_000


def _sha(bytes: List[UInt8]) -> TreeDigest:
    return TreeDigest.of(Span(bytes))


def _tree() raises -> BuiltTree:
    """`hello.txt` (11 bytes at 5 of the pack `pk`), `big` (70000 bytes at
    100 of `pk`), `zero` (empty), `bad` (4 bytes of `pk` that do not hash to
    its digest), `gone` (a byte of a pack the cache does not have), `short`
    (8 bytes of the pack `tail`), the directory `d` and the link `l`."""
    var entries = List[NewEntry]()
    entries.append(NewEntry.file("hello.txt", _sha(bytes_of_text("hello world")), 11, source=BlobSource("pk", 5)))
    entries.append(NewEntry.file("big", _sha(fixture_bytes(7, BIG)), BIG, source=BlobSource("pk", 100)))
    entries.append(NewEntry.file("zero", _sha(List[UInt8]()), 0))
    entries.append(NewEntry.file("bad", _sha(bytes_of_text("abcd")), 4, source=BlobSource("pk", 0)))
    entries.append(NewEntry.file("gone", _sha(bytes_of_text("x")), 1, source=BlobSource("absent", 0)))
    entries.append(NewEntry.file("short", _sha(bytes_of_text("12345678")), 8, source=BlobSource("tail", 0)))
    entries.append(NewEntry.dir("d"))
    entries.append(NewEntry.symlink("l", "hello.txt"))
    return build_tree(None, entries, TreeLimits())


def _core(name: String) raises -> FsCore:
    """A core with `_tree` placed at `files`, whose packs hold the bytes of
    its files."""
    var core = empty_core(name)
    _ = place(core, _tree(), at_paths("files"))
    core.spans().put("pk", 5, bytes_of_text("hello world"))
    core.spans().put("pk", 100, fixture_bytes(7, BIG))
    core.spans().put("tail", 0, bytes_of_text("12345678"))
    return core^


def _ino(mut core: FsCore, name: String) raises -> UInt64:
    return found(core, found(core, ROOT, "files").attr.ino, name).attr.ino


def _read(mut core: FsCore, fh: UInt64, offset: UInt64, size: Int) raises -> List[UInt8]:
    """What a read of `size` bytes at `offset` of `fh` gives."""
    var buffer = List[UInt8](length=size, fill=UInt8(0))
    var n = core.read(fh, offset, Span(buffer))
    return List[UInt8](buffer[0:n])


def _read_said(mut core: FsCore, fh: UInt64, offset: UInt64) -> String:
    """The errno a read of `fh` is refused with, or `read`."""
    try:
        _ = _read(core, fh, offset, 16)
    except e:
        return String(e)
    return String("read")


def test_an_open_fills_the_span_and_reads_its_bytes() raises:
    """`hello.txt` opens through one ask of the cache for its span, and reads
    whole, in the middle, clipped at its end, and as nothing at or past its
    end; `big` reads its own bytes across a large middle; the handles are
    told apart. Catches: a read at the pack's offset instead of the file's,
    a read past a file into the next one of the pack, or a handle that reads
    another file."""
    var core = _core("fs-read")
    var hello = core.open(_ino(core, "hello.txt"), False)
    assert_equal(core.spans().asks, 1)
    assert_true(_read(core, hello, 0, 64) == bytes_of_text("hello world"))
    assert_true(_read(core, hello, 6, 3) == bytes_of_text("wor"))
    assert_true(_read(core, hello, 8, 10) == bytes_of_text("rld"))
    assert_equal(len(_read(core, hello, 11, 10)), 0)
    assert_equal(len(_read(core, hello, 20, 10)), 0)
    var big = core.open(_ino(core, "big"), False)
    assert_true(big != hello)
    var want = fixture_bytes(7, BIG)
    assert_true(_read(core, big, 65_000, 10_000) == List[UInt8](want[65_000:BIG]))
    assert_true(_read(core, big, 0, BIG) == want)
    assert_equal(core.open_files(), 2)


def test_an_empty_file_opens_with_no_ask_and_reads_nothing() raises:
    """`zero` opens without asking the cache and reads no bytes. Catches: an
    empty file sent to a fill it has no pack for."""
    var core = _core("fs-read-empty")
    var fh = core.open(_ino(core, "zero"), False)
    assert_equal(core.spans().asks, 0)
    assert_equal(len(_read(core, fh, 0, 10)), 0)


def test_an_open_is_refused_for_writing_and_for_what_is_not_a_file() raises:
    """An open for writing is `EROFS`, before anything else; a directory, the
    root, `trees/` and a directory above a location are `EISDIR`; a link is
    `EINVAL`; an index past the tree is `ENOENT`. None asks the cache.
    Catches: a write that reaches a tree, or a directory opened as a file."""
    var core = _core("fs-open-refused")
    assert_equal(open_said(core, _ino(core, "hello.txt"), True), "EROFS")
    assert_equal(open_said(core, ROOT, True), "EROFS")
    assert_equal(open_said(core, _ino(core, "d")), "EISDIR")
    assert_equal(open_said(core, found(core, ROOT, "files").attr.ino), "EISDIR")
    assert_equal(open_said(core, ROOT), "EISDIR")
    assert_equal(open_said(core, TREES), "EISDIR")
    assert_equal(open_said(core, dir_ino("x")), "EISDIR")
    assert_equal(open_said(core, _ino(core, "l")), "EINVAL")
    assert_equal(open_said(core, ino_of(1, 99)), "ENOENT")
    assert_equal(core.spans().asks, 0)
    assert_equal(core.open_files(), 0)


def test_a_file_whose_bytes_cannot_be_had_fails_its_open() raises:
    """Bytes of the pack that do not hash to the file's digest, a pack the
    cache does not have, and a cache that fails every ask are `EIO`, and
    leave no open file. Catches: a file served with bytes that are not its
    own."""
    var core = _core("fs-open-unfilled")
    assert_equal(open_said(core, _ino(core, "bad")), "EIO")
    assert_equal(open_said(core, _ino(core, "gone")), "EIO")
    core.spans().fail = String("the cache is read-only")
    assert_equal(open_said(core, _ino(core, "hello.txt")), "EIO")
    assert_equal(core.open_files(), 0)


def test_a_read_that_the_system_fails_is_an_io_error() raises:
    """A pack file cut short after the open is `EIO` for a read that needs
    the bytes it lost, and still reads the bytes it has; a pack file gone is
    `EIO`. Catches: a short file answered with fewer bytes than the size the
    kernel was told, which a reader takes for the file's end."""
    var core = _core("fs-read-short")
    var fh = core.open(_ino(core, "short"), False)
    var path = core.spans().path_of("tail")
    var file = open(path, "w")
    file.write_bytes(Span(bytes_of_text("1234")))
    file^.close()
    assert_true(_read(core, fh, 0, 4) == bytes_of_text("1234"))
    assert_equal(_read_said(core, fh, 0), "EIO")
    assert_equal(_read_said(core, fh, 4), "EIO")
    var hello = core.open(_ino(core, "hello.txt"), False)
    remove(core.spans().path_of("pk"))
    assert_equal(_read_said(core, hello, 0), "EIO")


def test_a_release_closes_the_file_and_a_handle_that_is_not_open_is_refused() raises:
    """A read of a released handle, and of one never given, is `EINVAL`; a
    second release is let be. Catches: a handle that reads after its
    release, which a reused number would then read through."""
    var core = _core("fs-release")
    var fh = core.open(_ino(core, "hello.txt"), False)
    core.release(fh)
    assert_equal(core.open_files(), 0)
    assert_equal(_read_said(core, fh, 0), "EINVAL")
    core.release(fh)
    assert_equal(_read_said(core, 12345, 0), "EINVAL")


def test_a_released_placement_stops_resolving_but_an_open_file_reads() raises:
    """After the placement of `files` is released, `files` is not found, but
    a file opened before reads its bytes. Catches: an open file cut off by a
    release, which would fail a running job's read."""
    var core = _core("fs-release-placement")
    var fh = core.open(_ino(core, "hello.txt"), False)
    var id = core.trees().locate_fs("files", core.ticks().now).value().placement.copy()
    core.trees().release(id, core.ticks().now)
    assert_equal(lookup_said(core, ROOT, "files"), "ENOENT")
    assert_true(_read(core, fh, 0, 11) == bytes_of_text("hello world"))


def _span_said(mut core: FsCore, ino: UInt64) -> String:
    """The errno `span_of` refuses `ino` with, `none`, or `span`."""
    try:
        return String("span") if core.span_of(ino) else String("none")
    except e:
        return String(e)


def test_an_open_in_halves_asks_the_cache_nothing_and_reads_what_it_gave() raises:
    """`span_of` gives the span of `hello.txt` (11 bytes at 5 of `pk`, its
    digest) and of `gone` (its pack is not in the cache: nothing is asked),
    none for `zero`, and refuses what an open refuses: a directory and the
    root `EISDIR`, a link `EINVAL`, an index past the tree `ENOENT`; none
    of it asks the cache or opens a file. `open_held` of the span the cache
    gives reads the file's bytes, and `open_empty` reads nothing. Catches: a
    `span_of` that fills, or halves that read other bytes than `open`."""
    var core = _core("fs-read-halves")
    var hello = _ino(core, "hello.txt")
    var span = core.span_of(hello)
    assert_true(span)
    assert_equal(span.value().size, 11)
    assert_equal(span.value().pack, "pk")
    assert_equal(span.value().offset, 5)
    assert_true(span.value().sha256 == _sha(bytes_of_text("hello world")))
    assert_equal(_span_said(core, _ino(core, "gone")), "span")
    assert_equal(_span_said(core, _ino(core, "zero")), "none")
    assert_equal(_span_said(core, _ino(core, "d")), "EISDIR")
    assert_equal(_span_said(core, ROOT), "EISDIR")
    assert_equal(_span_said(core, _ino(core, "l")), "EINVAL")
    assert_equal(_span_said(core, ino_of(1, 99)), "ENOENT")
    assert_equal(core.spans().asks, 0)
    assert_equal(core.open_files(), 0)
    var held = core.spans().span(span.value().sha256, span.value().size, span.value().pack, span.value().offset)
    var fh = core.open_held(span.value(), held)
    assert_true(_read(core, fh, 0, 64) == bytes_of_text("hello world"))
    assert_true(_read(core, fh, 6, 3) == bytes_of_text("wor"))
    var empty = core.open_empty()
    assert_true(empty != fh)
    assert_equal(len(_read(core, empty, 0, 10)), 0)
    assert_equal(core.open_files(), 2)


def _found_said(mut core: FsCore, parent: UInt64, name: String) -> String:
    """What `found` raises for `name` in `parent`, or `found`."""
    try:
        _ = found(core, parent, name)
    except e:
        return String(e)
    return String("found")


def test_an_open_that_passes_an_open_gate_asks_once_and_reads() raises:
    """With the fill gate open, an open of `hello.txt` is let through at its
    one ask, the gate having counted it, and answers `opened`; a directory
    opens for listing and says `opened`, and an errno with no name of its own
    is written `errno <code>`. Catches: a gate that holds an ask after it
    was opened."""
    var core = _core("fs-open-gate")
    var gate = FillGate()
    gate.open()
    core.spans().gate = gate.copy()
    assert_equal(open_said(core, _ino(core, "hello.txt")), "opened")
    assert_equal(gate.entered(), 1)
    assert_equal(opendir_said(core, _ino(core, "d")), "opened")
    assert_equal(String(FsErrno(99)), "errno 99")


def test_the_test_helper_that_finds_an_entry_says_why_it_cannot() raises:
    """`found` of a name in a directory that is not there says the lookup is
    refused with the errno, and of a name a directory has not says it is
    absent. Catches: a missing entry taken for an entry."""
    var core = _core("fs-found")
    assert_equal(_found_said(core, ino_of(0, 7), "x"), "the lookup of x is refused: ENOENT")
    assert_equal(_found_said(core, found(core, ROOT, "files").attr.ino, "zz"), "zz is absent")
    assert_equal(_found_said(core, found(core, ROOT, "files").attr.ino, "d"), "found")


def main() raises:
    test_an_open_fills_the_span_and_reads_its_bytes()
    test_an_empty_file_opens_with_no_ask_and_reads_nothing()
    test_an_open_is_refused_for_writing_and_for_what_is_not_a_file()
    test_a_file_whose_bytes_cannot_be_had_fails_its_open()
    test_an_open_in_halves_asks_the_cache_nothing_and_reads_what_it_gave()
    test_a_read_that_the_system_fails_is_an_io_error()
    test_a_release_closes_the_file_and_a_handle_that_is_not_open_is_refused()
    test_a_released_placement_stops_resolving_but_an_open_file_reads()
    test_an_open_that_passes_an_open_gate_asks_once_and_reads()
    test_the_test_helper_that_finds_an_entry_says_why_it_cannot()
