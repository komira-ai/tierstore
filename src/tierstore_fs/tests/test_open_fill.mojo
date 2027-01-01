# =============================================================================
# test_open_fill.mojo: an OPEN whose file the cache must fill first is
# answered by the session without the tree core's lock held for the fill (the
# Rust release's crates/tierstore/src/server/treefs/node_fs_tests.rs, the
# opens that wait on a fill). The readers are threads over the fake kernel
# (testing.mojo), behind a fill that does not answer until the test opens its
# gate (`FillGate`); a reply is waited for at most `GATE_WAIT_MS` polls, so
# an OPEN or a request that is never answered fails the test instead of
# hanging it.
# =============================================================================

from std.memory import ArcPointer
from std.testing import assert_equal, assert_false, assert_true
from std.time import sleep

from fuse import FuseDevice, GetattrIn, OpenIn, OpenOut, Opcode, ReadIn, parse_request
from tierstore_trees.fs_testing import GATE_WAIT_MS, FillGate, bytes_of_text, walk

from tierstore_fs.session import ReaderEnd, route
from tierstore_fs.testing import (
    FakeKernel,
    FsAdapter,
    FsReaders,
    FsShared,
    KernelEnd,
    Reply,
    name_body,
    reply_of,
    sample_core,
)

comptime EIO = 5
comptime EISDIR = 21
comptime EROFS = 30


def _await(wire: FakeKernel, mut got: List[Reply], count: Int) raises:
    """Reads the answers the readers write until `count` are in `got`
    (notifications, which have no request, are left out). Raises when they
    do not come."""
    for _ in range(GATE_WAIT_MS):
        var messages = wire.messages()
        for i in range(len(messages)):
            var reply = reply_of(messages[i])
            if reply.unique != 0:
                got.append(reply^)
        if len(got) >= count:
            return
        sleep(0.001)
    raise Error(String("only ", len(got), " answers came, not ", count))


def _of(got: List[Reply], unique: UInt64) raises -> Reply:
    """The answer to request `unique`; raises if there is none."""
    for i in range(len(got)):
        if got[i].unique == unique:
            return got[i].copy()
    raise Error(String("no answer to request ", unique))


def _read_args(fh: UInt64) -> List[UInt8]:
    return ReadIn(fh=fh, offset=0, size=100).encode()


def _stop(mut wire: FakeKernel, mut readers: FsReaders, count: Int) raises:
    """Sends a DESTROY for each of `count` readers, and joins them."""
    for _ in range(count):
        _ = wire.send(Opcode.DESTROY.code(), 0, List[UInt8]())
    var ends = readers.join()
    assert_equal(len(ends), count)
    for i in range(count):
        assert_true(ends[i] == ReaderEnd.DESTROYED)


def _deliver(mut fs: FsAdapter, mut wire: FakeKernel, opcode: UInt32, nodeid: UInt64, body: List[UInt8]) raises:
    """Has the adapter answer a request on the fake kernel's device, without
    a reader: the open made before the readers start."""
    _ = wire.send(opcode, nodeid, body)
    var buffer = List[UInt8](length=8192, fill=0)
    var n = wire.device[].read_frame(Span(buffer))
    fs.handle(parse_request(Span(buffer)[0:n]), wire.device)


def test_an_open_that_waits_on_its_fill_holds_up_no_other_reader() raises:
    """While one reader's OPEN of `bin/tool` waits on its gated fill, a
    LOOKUP, a GETATTR and a READ of an open file (`a.h`) are answered, and the
    OPEN is not; once the gate opens the OPEN is answered with its handle and
    the file reads its bytes, the fill asked once. Catches: a fill that holds
    the core's lock for its length, which holds every reader of the mount
    behind it."""
    var core = sample_core("tsfs-open-fill-wait")
    var tool = walk(core, "files/bin/tool").attr.ino
    var header = walk(core, "files/include/a.h").attr.ino
    var files = walk(core, "files").attr.ino
    var fs = FsAdapter(core^, 1 << 20)
    var wire = FakeKernel()
    _deliver(fs, wire, Opcode.OPEN.code(), header, OpenIn().encode())
    var pre = wire.messages()
    var opened = OpenOut.decode(reply_of(pre[len(pre) - 1]).body)
    var gate = FillGate()
    fs.core().spans().gate = gate.copy()
    var devices = List[ArcPointer[FuseDevice]]()
    devices.append(wire.device)
    devices.append(wire.another_device())
    devices.append(wire.another_device())
    var readers = FsReaders(fs^, devices, 8192, KernelEnd.none())
    var waiting = wire.send(Opcode.OPEN.code(), tool, OpenIn().encode())
    gate.wait_entered(1)
    var looked = wire.send(Opcode.LOOKUP.code(), files, name_body("bin"))
    var attr = wire.send(Opcode.GETATTR.code(), files, GetattrIn().encode())
    var read = wire.send(Opcode.READ.code(), header, _read_args(opened.fh))
    var got = List[Reply]()
    _await(wire, got, 3)
    assert_equal(len(got), 3, "the OPEN is not answered while its fill waits")
    assert_equal(_of(got, looked).errno, 0, "a LOOKUP while the fill waits")
    assert_equal(_of(got, attr).errno, 0, "a GETATTR while the fill waits")
    var bytes = _of(got, read)
    assert_equal(bytes.errno, 0, "a READ while the fill waits")
    assert_equal(String(from_utf8=Span(bytes.body)), "int a;")
    gate.open()
    _await(wire, got, 4)
    var answer = _of(got, waiting)
    assert_equal(answer.errno, 0, "the OPEN once the fill lands")
    var tool_fh = OpenOut.decode(answer.body).fh
    assert_true(tool_fh != opened.fh)
    var after = wire.send(Opcode.READ.code(), tool, _read_args(tool_fh))
    _await(wire, got, 5)
    assert_equal(String(from_utf8=Span(_of(got, after).body)), "tool bytes")
    assert_equal(gate.entered(), 1, "the fill was asked once")
    _stop(wire, readers, 3)


def test_two_opens_that_need_fills_are_both_answered() raises:
    """With two OPENs, of `bin/tool` and `include/a.h`, each needing a fill
    behind one gate, the second is filled after the first (the gate sees one
    ask until it opens); once it opens both are answered with handles of
    their own, and each file reads its bytes. Catches: an OPEN lost or left
    waiting behind another fill."""
    var core = sample_core("tsfs-open-fill-two")
    var tool = walk(core, "files/bin/tool").attr.ino
    var header = walk(core, "files/include/a.h").attr.ino
    var gate = FillGate()
    core.spans().gate = gate.copy()
    var wire = FakeKernel()
    var devices = List[ArcPointer[FuseDevice]]()
    devices.append(wire.device)
    devices.append(wire.another_device())
    var readers = FsReaders(FsAdapter(core^, 1 << 20), devices, 8192, KernelEnd.none())
    var first = wire.send(Opcode.OPEN.code(), tool, OpenIn().encode())
    var second = wire.send(Opcode.OPEN.code(), header, OpenIn().encode())
    gate.wait_entered(1)
    gate.open()
    var got = List[Reply]()
    _await(wire, got, 2)
    var one = _of(got, first)
    var two = _of(got, second)
    assert_equal(one.errno, 0)
    assert_equal(two.errno, 0)
    var tool_fh = OpenOut.decode(one.body).fh
    var header_fh = OpenOut.decode(two.body).fh
    assert_true(tool_fh != header_fh)
    var read_tool = wire.send(Opcode.READ.code(), tool, _read_args(tool_fh))
    var read_header = wire.send(Opcode.READ.code(), header, _read_args(header_fh))
    _await(wire, got, 4)
    assert_equal(String(from_utf8=Span(_of(got, read_tool).body)), "tool bytes")
    assert_equal(String(from_utf8=Span(_of(got, read_header).body)), "int a;")
    assert_equal(gate.entered(), 2, "each file was filled once")
    _stop(wire, readers, 2)


def _shared(name: String) raises -> ArcPointer[FsShared]:
    return ArcPointer(FsShared(FsAdapter(sample_core(name), 1 << 20)))


def test_a_fill_that_fails_is_eio_and_the_next_open_fills_again() raises:
    """An OPEN whose fill fails is answered `EIO` and leaves no handle; the
    same OPEN once the fill works is answered with a handle that reads the
    file, the cache having been asked twice. Catches: a failed fill kept as
    the file's answer, or a handle left behind by the failed open."""
    var wire = FakeKernel()
    var shared = _shared("tsfs-open-fill-fail")
    var tool = walk(shared[].fs.core(), "files/bin/tool").attr.ino
    shared[].fs.core().spans().fail = "fill: upstream down"
    assert_false(route(shared, Span(wire.frame(Opcode.OPEN.code(), tool, OpenIn().encode())), wire.device))
    assert_equal(wire.reply().errno, EIO)
    assert_equal(shared[].fs.core().open_files(), 0)
    assert_equal(shared[].fs.core().spans().asks, 1)
    shared[].fs.core().spans().fail = String()
    assert_false(route(shared, Span(wire.frame(Opcode.OPEN.code(), tool, OpenIn().encode())), wire.device))
    var messages = wire.messages()
    var answer = reply_of(messages[len(messages) - 1])
    assert_equal(answer.errno, 0)
    assert_equal(shared[].fs.core().spans().asks, 2)
    assert_equal(shared[].fs.core().open_files(), 1)
    var fh = OpenOut.decode(answer.body).fh
    assert_false(route(shared, Span(wire.frame(Opcode.READ.code(), tool, _read_args(fh))), wire.device))
    assert_equal(String(from_utf8=Span(wire.reply().body)), "tool bytes")


def test_an_open_that_needs_no_fill_asks_the_cache_for_none() raises:
    """An OPEN of the empty file `empty.h` is answered with a handle that
    reads nothing; an OPEN for writing is `EROFS` and one of a directory
    `EISDIR`; none asks the cache for a span. Catches: a fill asked for a
    file of no bytes, or for an open that is refused."""
    var wire = FakeKernel()
    var shared = _shared("tsfs-open-nofill")
    var empty = walk(shared[].fs.core(), "files/empty.h").attr.ino
    var tool = walk(shared[].fs.core(), "files/bin/tool").attr.ino
    var files = walk(shared[].fs.core(), "files").attr.ino
    assert_false(route(shared, Span(wire.frame(Opcode.OPEN.code(), empty, OpenIn().encode())), wire.device))
    var messages = wire.messages()
    var answer = reply_of(messages[len(messages) - 1])
    assert_equal(answer.errno, 0)
    var fh = OpenOut.decode(answer.body).fh
    assert_false(route(shared, Span(wire.frame(Opcode.READ.code(), empty, _read_args(fh))), wire.device))
    assert_equal(len(wire.reply().body), 0)
    assert_false(route(shared, Span(wire.frame(Opcode.OPEN.code(), tool, OpenIn(flags=1).encode())), wire.device))
    assert_equal(wire.reply().errno, EROFS)
    assert_false(route(shared, Span(wire.frame(Opcode.OPEN.code(), files, OpenIn().encode())), wire.device))
    assert_equal(wire.reply().errno, EISDIR)
    assert_equal(shared[].fs.core().spans().asks, 0)


def test_a_filled_open_the_kernel_does_not_take_is_released() raises:
    """An OPEN whose fill lands but whose answer the kernel does not take (its
    end is closed) leaves no open file, and the vouch it made is taken back.
    Catches: a handle leaked for every open the kernel abandons."""
    var wire = FakeKernel()
    var shared = _shared("tsfs-open-fill-gone")
    var tool = walk(shared[].fs.core(), "files/bin/tool").attr.ino
    var frame = wire.frame(Opcode.OPEN.code(), tool, OpenIn().encode())
    wire.close_kernel()
    assert_false(route(shared, Span(frame), wire.device))
    assert_equal(shared[].fs.core().spans().asks, 1)
    assert_equal(shared[].fs.core().open_files(), 0)
    assert_false(shared[].fs.pages().keeps(tool))


def test_an_open_with_a_body_too_short_is_eio_and_asks_for_no_fill() raises:
    """An OPEN whose body is shorter than the open arguments is answered
    `EIO` (the kernel never sends one), leaves no open file and asks the
    cache for nothing. Catches: a short body read as flags, or a request left
    with no answer."""
    var wire = FakeKernel()
    var shared = _shared("tsfs-open-short")
    var tool = walk(shared[].fs.core(), "files/bin/tool").attr.ino
    assert_false(route(shared, Span(wire.frame(Opcode.OPEN.code(), tool, List[UInt8]())), wire.device))
    assert_equal(wire.reply().errno, EIO)
    assert_equal(shared[].fs.core().open_files(), 0)
    assert_equal(shared[].fs.core().spans().asks, 0)


def main() raises:
    test_an_open_that_waits_on_its_fill_holds_up_no_other_reader()
    test_two_opens_that_need_fills_are_both_answered()
    test_a_fill_that_fails_is_eio_and_the_next_open_fills_again()
    test_an_open_that_needs_no_fill_asks_the_cache_for_none()
    test_a_filled_open_the_kernel_does_not_take_is_released()
    test_an_open_with_a_body_too_short_is_eio_and_asks_for_no_fill()
