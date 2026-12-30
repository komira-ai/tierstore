# =============================================================================
# test_open_read.mojo: OPEN, READ and RELEASE answered on a fake channel (the
# Rust release's crates/tierstore/src/server/treefs/node_fs_tests.rs:
# `open_keeps_the_cache_only_once_vouched`, `read_answers_the_bytes`,
# `a_closed_handle_reads_einval`, `open_refusals_leave_no_handle`, and the
# pages of pages.rs), and a file read across the end of its span in its pack
# and after its tree was swapped.
# =============================================================================

from std.memory import ArcPointer
from std.testing import assert_equal, assert_false, assert_true

from fuse import FOPEN_KEEP_CACHE, FuseDevice, OpenIn, OpenOut, Opcode, ReadIn, ReleaseIn
from libc.owned_fd import OwnedFd
from tierstore_trees.fs_testing import at_paths, bytes_of_text, place
from tierstore_trees.testing import write_file
from tstr_codec import BlobSource, NewEntry, TreeDigest, TreeLimits, build_tree

from tierstore_fs.pages import inval_attrs
from tierstore_fs.testing import BIG_LEN, CC_LEN, Reply, Rig, pattern, reply_of


def _open(mut rig: Rig, ino: UInt64, flags: UInt32 = 0) raises -> List[List[UInt8]]:
    return rig.deliver(Opcode.OPEN.code(), ino, OpenIn(flags=flags).encode())


def _read(mut rig: Rig, ino: UInt64, fh: UInt64, offset: UInt64, size: Int) raises -> Reply:
    return rig.ask(Opcode.READ.code(), ino, ReadIn(fh=fh, offset=offset, size=UInt32(size)).encode())


def _opened(message: List[UInt8]) raises -> OpenOut:
    var reply = reply_of(message)
    assert_equal(reply.errno, 0)
    return OpenOut.decode(reply.body)


def test_the_first_open_drops_the_attributes_and_the_next_keeps_the_cache() raises:
    """The first OPEN of a file in a process writes the kernel's INVAL_INODE
    of its attributes, then the answer, without `FOPEN_KEEP_CACHE`; a second
    OPEN writes only the answer, with it, and a handle of its own. Catches:
    pages a process before kept being trusted (bytes of an older tree read
    after a restart), or a cache dropped on every open."""
    var rig = Rig("tsfs-open-keep")
    var big = rig.ino("files/big.bin")
    var first = _open(rig, big)
    assert_equal(len(first), 2)
    assert_true(first[0] == inval_attrs(big))
    var one = _opened(first[1])
    assert_equal(one.open_flags, 0)
    assert_true(rig.fs.pages().keeps(big))
    var second = _open(rig, big)
    assert_equal(len(second), 1)
    var two = _opened(second[0])
    assert_equal(two.open_flags, FOPEN_KEEP_CACHE)
    assert_true(one.fh != two.fh)
    assert_equal(rig.fs.core().open_files(), 2)


def test_read_answers_exactly_the_bytes_asked_and_fewer_only_at_the_end() raises:
    """A READ of 4096 bytes at 1000 answers those bytes of the file; one that
    reaches past the end answers the bytes up to it; one past the end
    answers none. Catches: bytes of another offset, or a short answer inside
    the file, which the kernel keeps as the file's end."""
    var rig = Rig("tsfs-read")
    var big = rig.ino("files/big.bin")
    var fh = _opened(_open(rig, big)[1]).fh
    var all = pattern(BIG_LEN, 251)
    var reply = _read(rig, big, fh, 1000, 4096)
    assert_equal(reply.errno, 0)
    var expected = List[UInt8]()
    expected.extend(Span(all)[1000:5096])
    assert_true(reply.body == expected)
    reply = _read(rig, big, fh, UInt64(BIG_LEN - 100), 4096)
    expected = List[UInt8]()
    expected.extend(Span(all)[BIG_LEN - 100 :])
    assert_true(reply.body == expected)
    reply = _read(rig, big, fh, UInt64(BIG_LEN), 4096)
    assert_equal(reply.errno, 0)
    assert_equal(len(reply.body), 0)


def test_a_read_across_the_end_of_a_file_s_span_answers_only_the_file_s_bytes() raises:
    """`bin/cc` is the 3000 bytes at 300000 of the pack `pk`, between the
    bytes of `big.bin` and those of `bin/tool`. A READ of 4096 bytes at 1000
    crosses the end of its span in the pack: it
    answers bytes 1000 to 3000 of `bin/cc`, byte for byte, and none of
    `bin/tool`'s after them; a READ of the whole file starts at the span, not
    at the pack's first byte. (A file of the tree is one span of one pack:
    there is no boundary between two packs inside a file.) Catches: a file
    read from the start of its pack (the bytes of `big.bin`), or on past its
    span into the next file's bytes."""
    var rig = Rig("tsfs-read-span")
    var cc = rig.ino("files/bin/cc")
    var fh = _opened(_open(rig, cc)[1]).fh
    var all = pattern(CC_LEN, 241)
    var reply = _read(rig, cc, fh, 1000, 4096)
    assert_equal(reply.errno, 0)
    var expected = List[UInt8]()
    expected.extend(Span(all)[1000:])
    assert_equal(len(reply.body), CC_LEN - 1000)
    assert_true(reply.body == expected)
    reply = _read(rig, cc, fh, 0, CC_LEN)
    assert_equal(reply.errno, 0)
    assert_true(reply.body == all)
    reply = _read(rig, cc, fh, UInt64(CC_LEN - 1), 2)
    assert_equal(len(reply.body), 1)
    assert_equal(reply.body[0], all[CC_LEN - 1])


def test_a_file_open_when_its_tree_is_swapped_reads_the_tree_it_was_opened_in() raises:
    """`bin/tool` is opened; the placement of `files` is then released and
    another tree placed there, whose `bin/tool` has other bytes of the same
    length in another pack. A READ of the handle opened before still answers
    the bytes of the tree it was opened in (a handle holds the pack and span
    it was opened on, and a READ asks no tree); the name now finds the new
    tree's file, a new inode, whose open reads the new bytes.
    The Rust release does the same: its `Core::read`
    (crates/tierstore/src/server/treefs/core.rs) reads only the bytes its
    handle holds, and core/placed_tests.rs
    `a_released_placement_stops_resolving_but_an_open_file_reads` reads an
    open file after its placement is released. A new placement's file has
    its own inode there because the tree key holds the placement id
    (`key_of`, core/placed.rs), which
    `one_tree_in_two_placements_has_two_roots_with_their_own_parents` tests
    at two locations; no Rust test places a second tree at the same one.
    Catches: an open file whose bytes change under a running job when its
    tree is swapped, or a name that still finds the tree swapped out."""
    var rig = Rig("tsfs-read-swap")
    var tool = rig.ino("files/bin/tool")
    var fh = _opened(_open(rig, tool)[1]).fh
    var now = rig.fs.core().ticks().now
    var id = rig.fs.core().trees().locate_fs("files", now).value().placement.copy()
    rig.fs.core().trees().release(id, now)
    var newer = bytes_of_text("newer tool")
    rig.fs.core().spans().put("pk2", 0, newer)
    var entries = List[NewEntry]()
    entries.append(NewEntry.file("bin/tool", TreeDigest.of(Span(newer)), 10, source=BlobSource("pk2", 0)))
    _ = place(rig.fs.core(), build_tree(None, entries, TreeLimits()), at_paths("files"))
    var swapped = rig.ino("files/bin/tool")
    assert_true(swapped != tool)
    var reply = _read(rig, tool, fh, 0, 4096)
    assert_equal(reply.errno, 0)
    assert_true(reply.body == bytes_of_text("tool bytes"))
    var fresh = _opened(_open(rig, swapped)[1]).fh
    reply = _read(rig, swapped, fresh, 0, 4096)
    assert_equal(reply.errno, 0)
    assert_true(reply.body == newer)


def test_a_read_of_the_whole_buffer_is_answered_and_one_byte_more_is_eio() raises:
    """With a buffer of 8192 bytes a READ of 8192 is answered with 8192
    bytes and a READ of 8193 is `EIO`, the core not asked. Catches: a READ
    larger than the buffer fixed at start answered by growing it, or cut
    short (a short answer the kernel would keep as the end)."""
    var rig = Rig("tsfs-read-buffer", max_read=8192)
    assert_equal(rig.fs.max_read(), 8192)
    var big = rig.ino("files/big.bin")
    var fh = _opened(_open(rig, big)[1]).fh
    var reply = _read(rig, big, fh, 0, 8192)
    assert_equal(reply.errno, 0)
    assert_equal(len(reply.body), 8192)
    reply = _read(rig, big, fh, 0, 8193)
    assert_equal(reply.errno, 5)
    assert_equal(len(reply.body), 0)
    assert_equal(rig.fs.max_read(), 8192)


def test_an_empty_file_reads_nothing_and_a_released_handle_reads_einval() raises:
    """`empty.h` opens and reads no bytes; RELEASE answers success and frees
    the handle, which then reads `EINVAL`. Catches: a handle kept after
    RELEASE (open files that grow with every compile), or a closed handle
    reading another file."""
    var rig = Rig("tsfs-release")
    var empty = rig.ino("files/empty.h")
    var fh = _opened(_open(rig, empty)[1]).fh
    var reply = _read(rig, empty, fh, 0, 4096)
    assert_equal(reply.errno, 0)
    assert_equal(len(reply.body), 0)
    assert_equal(rig.fs.core().open_files(), 1)
    reply = rig.ask(Opcode.RELEASE.code(), empty, ReleaseIn(fh=fh).encode())
    assert_equal(reply.errno, 0)
    assert_equal(len(reply.body), 0)
    assert_equal(rig.fs.core().open_files(), 0)
    reply = _read(rig, empty, fh, 0, 4096)
    assert_equal(reply.errno, 22)


def test_refused_opens_leave_no_handle_and_vouch_for_nothing() raises:
    """OPEN for writing (O_WRONLY, O_RDWR) is `EROFS`, of a directory
    `EISDIR`, of a link `EINVAL`; none leaves a handle open or a file vouched
    for, and none writes a notification. Catches: a write open let through
    on a mount of fixed trees, or a refused open leaking a handle."""
    var rig = Rig("tsfs-open-refused")
    var cc = rig.ino("files/bin/cc")
    var cases = List[Tuple[UInt64, UInt32, Int32]]()
    cases.append((cc, UInt32(1), Int32(30)))
    cases.append((cc, UInt32(2), Int32(30)))
    cases.append((rig.ino("files/bin"), UInt32(0), Int32(21)))
    cases.append((rig.ino("files/lib"), UInt32(0), Int32(22)))
    for i in range(len(cases)):
        var messages = _open(rig, cases[i][0], cases[i][1])
        assert_equal(len(messages), 1)
        assert_equal(reply_of(messages[0]).errno, cases[i][2])
        assert_false(rig.fs.pages().keeps(cases[i][0]))
    assert_equal(rig.fs.core().open_files(), 0)


def test_an_open_whose_answer_the_kernel_did_not_take_is_undone() raises:
    """An OPEN answered on a descriptor that takes no write leaves no handle
    open and the file not vouched for, so the next OPEN drops its attributes
    again. Catches: a handle no RELEASE will ever close, or a file vouched
    for whose pages were never dropped."""
    var rig = Rig("tsfs-open-untaken")
    var tool = rig.ino("files/bin/tool")
    var dead = ArcPointer(FuseDevice.from_fd(OwnedFd(Int32(-1))))
    rig.deliver_on(Opcode.OPEN.code(), tool, OpenIn().encode(), dead)
    assert_equal(rig.fs.core().open_files(), 0)
    assert_false(rig.fs.pages().keeps(tool))
    var messages = _open(rig, tool)
    assert_equal(len(messages), 2)
    assert_equal(_opened(messages[1]).open_flags, 0)
    # A refusal the kernel does not take leaves nothing to undo.
    rig.deliver_on(Opcode.READ.code(), tool, ReadIn(fh=999, size=16).encode(), dead)
    assert_true(rig.fs.pages().keeps(tool))
    # Taken by the kernel once vouched, a later lost answer keeps the vouch.
    rig.deliver_on(Opcode.OPEN.code(), tool, OpenIn().encode(), dead)
    assert_true(rig.fs.pages().keeps(tool))
    assert_equal(rig.fs.core().open_files(), 1)


def test_an_eio_open_or_read_has_the_next_open_drop_the_pages_again() raises:
    """An OPEN the cache cannot give the span of is `EIO`, and so is a READ
    of a cache file cut short; after either, the file is no longer vouched
    for and the next OPEN drops its attributes and keeps no cache. Catches:
    pages kept by the kernel from a read that failed, served again."""
    var rig = Rig("tsfs-doubt")
    var big = rig.ino("files/big.bin")
    var fh = _opened(_open(rig, big)[1]).fh
    assert_true(rig.fs.pages().keeps(big))
    rig.fs.core().spans().fail = "the cache is gone"
    var messages = _open(rig, big)
    assert_equal(len(messages), 1)
    assert_equal(reply_of(messages[0]).errno, 5)
    assert_false(rig.fs.pages().keeps(big))
    rig.fs.core().spans().fail = String()
    messages = _open(rig, big)
    assert_equal(len(messages), 2)
    assert_equal(_opened(messages[1]).open_flags, 0)
    assert_true(rig.fs.pages().keeps(big))
    # The pack file cut to its first 10 bytes: a read of the file fails.
    var short = pattern(10, 251)
    write_file(rig.fs.core().spans().path_of("pk"), short, 0o644)
    var reply = _read(rig, big, fh, 1000, 4096)
    assert_equal(reply.errno, 5)
    assert_false(rig.fs.pages().keeps(big))


def main() raises:
    test_the_first_open_drops_the_attributes_and_the_next_keeps_the_cache()
    test_read_answers_exactly_the_bytes_asked_and_fewer_only_at_the_end()
    test_a_read_across_the_end_of_a_file_s_span_answers_only_the_file_s_bytes()
    test_a_file_open_when_its_tree_is_swapped_reads_the_tree_it_was_opened_in()
    test_a_read_of_the_whole_buffer_is_answered_and_one_byte_more_is_eio()
    test_an_empty_file_reads_nothing_and_a_released_handle_reads_einval()
    test_refused_opens_leave_no_handle_and_vouch_for_nothing()
    test_an_open_whose_answer_the_kernel_did_not_take_is_undone()
    test_an_eio_open_or_read_has_the_next_open_drop_the_pages_again()
