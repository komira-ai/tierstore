# =============================================================================
# test_mount_integration.mojo: a served mount stopped (the Rust release's
# crates/tierstore/src/server/treefs/serving.rs, `stop`), with `true`
# standing in for `fusermount3`, as komira's
# src/fuse/tests/test_helper_integration.mojo does.
#
# An integration target: it runs `true`, found on PATH as `fusermount3` is.
# A test whose program is not on PATH says so and does not run. The
# connection is a stream socket pair in place of `/dev/fuse`. Closing the
# kernel's end makes the reader's next read answer 0, as the kernel ends every
# read once the mount is gone.
# =============================================================================

from std.builtin.swap import swap
from std.testing import assert_equal, assert_true

from fuse import FuseDevice, InitFlags, InitIn, InitOut, Mount, MountMethod, MountRefusal, Mounted, Mounter, Opcode
from libc.owned_fd import OwnedFd
from libc.unix_socket import SocketKind, recv_frame, send_frame, unix_socketpair
from tierstore_trees.testing import scratch

from tierstore_fs.serving import init_config
from tierstore_fs.session import ReaderEnd
from tierstore_fs.testing import FakeKernel, FsServed, reply_of, sample_core


def _true_tools(root: String) -> Mounter:
    """Tools whose unmount helper is `true`: every unmount succeeds."""
    return Mounter(device=String(root, "/no-fuse"), fusermount="true", connections=String(root, "/none"))


def _true_is_there(root: String) raises -> Bool:
    """Whether `true` runs; when it is not on PATH, says so."""
    try:
        Mount(String(root, "/probe"), MountMethod.FUSERMOUNT, _true_tools(root)).unmount(False)
    except e:
        if e.refusal == MountRefusal.SPAWN and e.errno == 2:
            print("skipped: true is not on PATH")
            return False
        raise Error(String(e))
    return True


def test_a_stop_unmounts_and_returns_how_each_reader_ended() raises:
    """A mount served on a connection answers INIT; when the kernel's end
    closes, its reader stops as unmounted; `stop` unmounts (the helper exits
    0) and returns each reader's end. Catches: a stop that does not wait for
    its readers, or that reports an end other than the one the reader saw."""
    var root = scratch("tsfs-stop")
    if not _true_is_there(root):
        return
    var pair = unix_socketpair(SocketKind.STREAM)
    var mine = OwnedFd(Int32(-1))
    var kernel = OwnedFd(Int32(-1))
    swap(mine, pair.first)
    swap(kernel, pair.second)
    var offer = init_config().kind.required().union(InitFlags.INIT_EXT)
    var frames = FakeKernel()
    var init = frames.frame(
        Opcode.INIT.code(), 0, InitIn(major=7, minor=45, flags=offer.low(), flags2=offer.high()).encode()
    )
    _ = send_frame(kernel.raw(), Span(init))
    var mounted = Mounted(
        FuseDevice.from_fd(mine^), Mount(String(root, "/mnt"), MountMethod.FUSERMOUNT, _true_tools(root))
    )
    var served = FsServed.serve(mounted^, 1, String(root, "/no-fuse"), sample_core("tsfs-stop-core"))
    assert_equal(served.readers().count(), 1)
    var buffer = List[UInt8](length=4096, fill=0)
    var count = recv_frame(kernel.raw(), Span(buffer)).byte_count
    var message = List[UInt8]()
    message.extend(Span(buffer)[0:count])
    var reply = reply_of(message)
    assert_equal(reply.errno, 0)
    assert_equal(InitOut.decode(reply.body).minor, 45)
    _ = kernel^  # the mount gone: the reader's next read answers 0
    var ends = served^.stop()
    assert_equal(len(ends), 1)
    assert_true(ends[0] == ReaderEnd.UNMOUNTED)


def main() raises:
    test_a_stop_unmounts_and_returns_how_each_reader_ended()
