# =============================================================================
# test_session.mojo: the INIT conversation, the session's own opcodes and the
# readers, on a fake channel (the Rust release's crates/tsfuse/src/session.rs
# tests and crates/tierstore/src/server/treefs/node_fs_tests.rs,
# `init_asks_for_no_passthrough`).
# =============================================================================

from std.builtin.swap import swap
from std.memory import ArcPointer
from std.testing import assert_equal, assert_false, assert_raises, assert_true

from fuse import FuseDevice, GetattrIn, InHeader, InitFlags, InitIn, InitOut, Opcode
from libc.owned_fd import OwnedFd
from libc.unix_socket import SocketKind, unix_socketpair

from tierstore_fs.serving import init_config
from tierstore_fs.session import ReaderEnd, answer_init, max_read, read_buffer_len, route, serve_reader
from tierstore_fs.testing import FakeKernel, FsAdapter, FsReaders, FsShared, KernelEnd, reply_of, sample_core, zeros


def _offer() -> InitFlags:
    """Every flag the put terms ask for, and `PASSTHROUGH`."""
    return init_config().kind.required().union(InitFlags.INIT_EXT).union(InitFlags.PASSTHROUGH)


def _init(major: UInt32, minor: UInt32, flags: InitFlags) -> List[UInt8]:
    return InitIn(major=major, minor=minor, max_readahead=1 << 20, flags=flags.low(), flags2=flags.high()).encode()


def _shared(name: String) raises -> ArcPointer[FsShared]:
    return ArcPointer(FsShared(FsAdapter(sample_core(name), 1 << 20)))


def _ended_device() raises -> ArcPointer[FuseDevice]:
    """A device whose other end is closed: every read answers 0, as the
    device does once the mount is gone."""
    var pair = unix_socketpair(SocketKind.STREAM)
    var mine = OwnedFd(Int32(-1))
    swap(mine, pair.first)
    _ = pair^
    return ArcPointer(FuseDevice.from_fd(mine^))


def test_init_agrees_the_put_terms_and_asks_for_no_passthrough() raises:
    """A 7.45 kernel offering every flag is answered 7.45 with `max_write` 1
    MiB, 1024 background requests and 256 pages, and not granted
    `PASSTHROUGH`; the reader's buffer is `max_write` and 80 bytes, a READ at
    most 256 pages. Catches: passthrough granted (the kernel would read the
    backing files around the adapter), or a buffer too small for the largest
    request the terms let the kernel send."""
    var wire = FakeKernel()
    _ = wire.send(Opcode.INIT.code(), 0, _init(7, 45, _offer()))
    var terms = answer_init(wire.device, init_config())
    var reply = wire.reply()
    assert_equal(reply.errno, 0)
    var out = InitOut.decode(reply.body)
    assert_equal(out.major, 7)
    assert_equal(out.minor, 45)
    assert_equal(out.max_write, 1 << 20)
    assert_equal(out.max_background, 1024)
    assert_equal(out.max_pages, 256)
    var granted = InitFlags(UInt64(out.flags) | (UInt64(out.flags2) << 32))
    assert_false(granted.contains(InitFlags.PASSTHROUGH))
    assert_true(granted.contains(InitFlags.MAX_PAGES))
    assert_equal(terms.minor, 45)
    assert_equal(read_buffer_len(terms), (1 << 20) + 80)
    assert_equal(max_read(terms), 256 * 4096)


def test_without_max_pages_a_read_is_at_most_32_pages() raises:
    """A kernel that does not offer `MAX_PAGES` sends READs of at most its
    default of 32 pages, and the buffer still holds the largest WRITE.
    Catches: a READ buffer sized by pages the kernel never granted (no
    larger READ comes, but a page count of 0 would give a buffer of none)."""
    var wire = FakeKernel()
    _ = wire.send(Opcode.INIT.code(), 0, _init(7, 31, InitFlags.ASYNC_READ))
    var terms = answer_init(wire.device, init_config())
    assert_equal(InitOut.decode(wire.reply().body).max_pages, 0)
    assert_equal(max_read(terms), 32 * 4096)
    assert_equal(read_buffer_len(terms), (1 << 20) + 80)


def test_a_newer_kernel_is_told_this_version_and_asked_again() raises:
    """An INIT of 8.0 is answered 7.45 with no terms, and the INIT of 7.40
    that follows is agreed at 7.40. Catches: a newer kernel refused, or
    terms of a version neither side speaks."""
    var wire = FakeKernel()
    _ = wire.send(Opcode.INIT.code(), 0, _init(8, 0, _offer()))
    _ = wire.send(Opcode.INIT.code(), 0, _init(7, 40, _offer()))
    var terms = answer_init(wire.device, init_config())
    var messages = wire.messages()
    assert_equal(len(messages), 2)
    var first = InitOut.decode(reply_of(messages[0]).body)
    assert_equal(first.major, 7)
    assert_equal(first.minor, 45)
    assert_equal(first.max_write, 0)
    assert_equal(InitOut.decode(reply_of(messages[1]).body).minor, 40)
    assert_equal(terms.minor, 40)


def test_a_kernel_older_than_7_23_is_eproto() raises:
    """An INIT of 7.22 is answered `EPROTO` and the connection is not
    served. Catches: a kernel whose structs are shorter served with the
    newer layout."""
    var wire = FakeKernel()
    _ = wire.send(Opcode.INIT.code(), 0, _init(7, 22, _offer()))
    with assert_raises(contains="older"):
        _ = answer_init(wire.device, init_config())
    assert_equal(wire.reply().errno, 71)


def test_a_first_request_that_is_not_a_readable_init_is_eio() raises:
    """A GETATTR before INIT, and an INIT whose body is 8 bytes, are each
    answered `EIO` and not served; a frame of 10 bytes, too short to hold a
    unique, is not answered and not served. Catches: requests served on a
    connection with no terms."""
    var wire = FakeKernel()
    var unique = wire.send(Opcode.GETATTR.code(), 1, GetattrIn().encode())
    with assert_raises(contains="not INIT"):
        _ = answer_init(wire.device, init_config())
    var reply = wire.reply()
    assert_equal(reply.unique, unique)
    assert_equal(reply.errno, 5)
    _ = wire.send(Opcode.INIT.code(), 0, zeros(8))
    with assert_raises(contains="refused"):
        _ = answer_init(wire.device, init_config())
    assert_equal(wire.reply().errno, 5)
    wire.write(zeros(10))
    with assert_raises(contains="does not read"):
        _ = answer_init(wire.device, init_config())
    assert_equal(len(wire.messages()), 0)


def test_an_init_whose_answer_is_not_taken_is_not_served() raises:
    """An INIT read, whose answer the kernel's end no longer takes, fails
    the start. Catches: a connection served with terms the kernel never
    received."""
    var wire = FakeKernel()
    _ = wire.send(Opcode.INIT.code(), 0, _init(7, 45, _offer()))
    wire.close_kernel()
    with assert_raises(contains="not taken"):
        _ = answer_init(wire.device, init_config())


def test_the_session_s_answers_not_taken_change_nothing() raises:
    """INIT once serving and DESTROY, answered on a descriptor that takes no
    write, are let be: DESTROY still ends the reader. Catches: a reader that
    fails, or serves on, when the kernel has gone."""
    var shared = _shared("tsfs-route-dead")
    var wire = FakeKernel()
    var dead = ArcPointer(FuseDevice.from_fd(OwnedFd(Int32(-1))))
    assert_false(route(shared, Span(wire.frame(Opcode.INIT.code(), 0, _init(7, 45, _offer()))), dead))
    assert_true(route(shared, Span(wire.frame(Opcode.DESTROY.code(), 0, List[UInt8]())), dead))


def test_a_connection_that_ends_before_init_is_not_served() raises:
    """A device that reads 0 before any INIT fails the start, as does one
    whose read fails. Catches: a start that waits for ever on an unmounted
    mount, or serves a dead descriptor."""
    with assert_raises(contains="ended before"):
        _ = answer_init(_ended_device(), init_config())
    with assert_raises():
        _ = answer_init(ArcPointer(FuseDevice.from_fd(OwnedFd(Int32(-1)))), init_config())


def test_the_session_answers_its_own_opcodes() raises:
    """FORGET, BATCH_FORGET and INTERRUPT write nothing; INIT once serving is
    `EIO`; DESTROY answers success with no payload and is the end; a frame
    whose header says 40 bytes but holds 20 is `EIO` for its unique, one of
    10 bytes is not answered; GETATTR is the adapter's. Catches: an answer
    to a FORGET (the kernel takes it as a reply to another request), or a
    DESTROY left unanswered, which hangs the unmount."""
    var wire = FakeKernel()
    var shared = _shared("tsfs-route")
    var cases: List[UInt32] = [Opcode.FORGET.code(), Opcode.BATCH_FORGET.code(), Opcode.INTERRUPT.code()]
    for i in range(len(cases)):
        assert_false(route(shared, Span(wire.frame(cases[i], 1, zeros(8))), wire.device))
    assert_equal(len(wire.messages()), 0)
    assert_false(route(shared, Span(wire.frame(Opcode.INIT.code(), 0, _init(7, 45, _offer()))), wire.device))
    var reply = wire.reply()
    assert_equal(reply.unique, wire.last_unique())
    assert_equal(reply.errno, 5)
    var cut = wire.frame(Opcode.GETATTR.code(), 1, GetattrIn().encode())
    var short = List[UInt8]()
    short.extend(Span(cut)[0:20])
    assert_false(route(shared, Span(short), wire.device))
    reply = wire.reply()
    assert_equal(reply.unique, wire.last_unique())
    assert_equal(reply.errno, 5)
    var tiny = List[UInt8]()
    tiny.extend(Span(cut)[0:10])
    assert_false(route(shared, Span(tiny), wire.device))
    assert_equal(len(wire.messages()), 0)
    assert_false(route(shared, Span(wire.frame(Opcode.GETATTR.code(), 1, GetattrIn().encode())), wire.device))
    assert_equal(wire.reply().errno, 0)
    assert_true(route(shared, Span(wire.frame(Opcode.DESTROY.code(), 0, List[UInt8]())), wire.device))
    reply = wire.reply()
    assert_equal(reply.errno, 0)
    assert_equal(len(reply.body), 0)


def test_a_reader_serves_until_destroy_or_the_end_and_raises_a_failed_read() raises:
    """A reader answers each request in order until DESTROY; one whose device
    reads 0 stops as unmounted; one whose read fails raises. Catches: a
    reader that stops at the first request, or spins on a dead device."""
    var wire = FakeKernel()
    var shared = _shared("tsfs-reader")
    var first = wire.send(Opcode.GETATTR.code(), 1, GetattrIn().encode())
    _ = wire.send(Opcode.FORGET.code(), 1, zeros(8))
    var last = wire.send(Opcode.DESTROY.code(), 0, List[UInt8]())
    var buffer = List[UInt8](length=8192, fill=0)
    assert_true(serve_reader(shared, wire.device, buffer) == ReaderEnd.DESTROYED)
    var messages = wire.messages()
    assert_equal(len(messages), 2)
    assert_equal(reply_of(messages[0]).unique, first)
    assert_equal(reply_of(messages[1]).unique, last)
    assert_true(serve_reader(shared, _ended_device(), buffer) == ReaderEnd.UNMOUNTED)
    with assert_raises():
        _ = serve_reader(shared, ArcPointer(FuseDevice.from_fd(OwnedFd(Int32(-1)))), buffer)


def test_readers_each_answer_on_their_own_descriptor_and_end_at_destroy() raises:
    """Three readers over three descriptors of one connection answer every
    request sent, each exactly once, and stop at the three DESTROYs; join
    gives why each stopped. Catches: a request answered twice or lost
    between readers, or a reader that does not stop."""
    var wire = FakeKernel()
    var devices = List[ArcPointer[FuseDevice]]()
    devices.append(wire.device)
    devices.append(wire.another_device())
    devices.append(wire.another_device())
    var sent = List[UInt64]()
    for _ in range(12):
        sent.append(wire.send(Opcode.GETATTR.code(), 1, GetattrIn().encode()))
    for _ in range(3):
        sent.append(wire.send(Opcode.DESTROY.code(), 0, List[UInt8]()))
    var readers = FsReaders(FsAdapter(sample_core("tsfs-readers"), 1 << 20), devices, 8192, KernelEnd.none())
    assert_equal(readers.count(), 3)
    var ends = readers.join()
    assert_equal(len(ends), 3)
    for i in range(3):
        assert_true(ends[i] == ReaderEnd.DESTROYED)
    var messages = wire.messages()
    assert_equal(len(messages), len(sent))
    var seen = List[Bool](length=len(sent) + 1, fill=False)
    for i in range(len(messages)):
        var reply = reply_of(messages[i])
        assert_equal(reply.errno, 0)
        assert_false(seen[Int(reply.unique)])
        seen[Int(reply.unique)] = True


def test_join_raises_a_reader_s_failure_after_waiting_for_all() raises:
    """A reader whose read fails makes `join` raise, once the reader beside
    it has stopped too. Catches: a failed reader taken for a clean stop, or
    a join that returns while a reader still runs."""
    var wire = FakeKernel()
    var devices = List[ArcPointer[FuseDevice]]()
    devices.append(wire.device)
    devices.append(ArcPointer(FuseDevice.from_fd(OwnedFd(Int32(-1)))))
    _ = wire.send(Opcode.DESTROY.code(), 0, List[UInt8]())
    var readers = FsReaders(FsAdapter(sample_core("tsfs-readers-fail"), 1 << 20), devices, 8192, KernelEnd.none())
    with assert_raises(contains="tierstore fs"):
        _ = readers.join()
    assert_equal(len(wire.messages()), 1)


def test_a_reader_s_end_writes_its_name() raises:
    """Each way a reader stops writes its name: `unmounted`, `aborted`,
    `destroyed`. Catches: a stop logged as another (an abort read as a clean
    unmount)."""
    assert_equal(String(ReaderEnd.UNMOUNTED), "unmounted")
    assert_equal(String(ReaderEnd.ABORTED), "aborted")
    assert_equal(String(ReaderEnd.DESTROYED), "destroyed")
    assert_true(ReaderEnd.ABORTED != ReaderEnd.UNMOUNTED)
    assert_false(ReaderEnd.ABORTED != ReaderEnd.ABORTED)


def main() raises:
    test_init_agrees_the_put_terms_and_asks_for_no_passthrough()
    test_without_max_pages_a_read_is_at_most_32_pages()
    test_a_newer_kernel_is_told_this_version_and_asked_again()
    test_a_kernel_older_than_7_23_is_eproto()
    test_a_first_request_that_is_not_a_readable_init_is_eio()
    test_an_init_whose_answer_is_not_taken_is_not_served()
    test_the_session_s_answers_not_taken_change_nothing()
    test_a_connection_that_ends_before_init_is_not_served()
    test_the_session_answers_its_own_opcodes()
    test_a_reader_serves_until_destroy_or_the_end_and_raises_a_failed_read()
    test_readers_each_answer_on_their_own_descriptor_and_end_at_destroy()
    test_join_raises_a_reader_s_failure_after_waiting_for_all()
    test_a_reader_s_end_writes_its_name()
