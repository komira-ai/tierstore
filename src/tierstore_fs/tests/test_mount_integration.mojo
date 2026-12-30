# =============================================================================
# test_mount_integration.mojo: a served mount stopped (the Rust release's
# crates/tierstore/src/server/treefs/serving.rs, `stop`), with `true`
# standing in for `fusermount3`, as komira's
# src/fuse/tests/test_helper_integration.mojo does.
#
# An integration target: it runs `true`, found on PATH as `fusermount3` is,
# and a helper the test writes, which `/bin/sh` runs.
# Where `true` is not on PATH the tests fail (the unmount cannot be spawned):
# none is skipped. The connection is a stream socket pair in place of
# `/dev/fuse`. Closing the kernel's end makes the reader's next read answer 0,
# as the kernel ends every read once the mount is gone.
# =============================================================================

from std.builtin.swap import swap
from std.pathlib import Path
from std.testing import assert_equal, assert_true

from fuse import FuseDevice, InitFlags, InitIn, InitOut, Mount, MountMethod, Mounted, Mounter, Opcode
from libc.owned_fd import OwnedFd
from libc.unix_socket import SocketKind, recv_frame, send_frame, unix_socketpair
from tierstore_trees.testing import scratch, write_file

from tierstore_fs.serving import MountEnd, init_config
from tierstore_fs.session import ReaderEnd
from tierstore_fs.testing import FakeKernel, FsServed, reply_of, sample_core


def _true_tools(root: String) -> Mounter:
    """Tools whose unmount helper is `true`: every unmount succeeds."""
    return Mounter(device=String(root, "/no-fuse"), fusermount="true", connections=String(root, "/none"))


def test_a_stop_unmounts_and_returns_how_each_reader_ended() raises:
    """A mount served on a connection answers INIT; when the kernel's end
    closes, its reader stops as unmounted; `stop` unmounts (the helper exits
    0) and returns each reader's end. Catches: a stop that does not wait for
    its readers, or that reports an end other than the one the reader saw."""
    var root = scratch("tsfs-stop")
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


def test_a_mount_end_unmounts_its_mount_point_and_raises_nothing() raises:
    """`MountEnd` ends a mount's connection by unmounting it: its unmount
    helper is run once, with `-u -q -- <mount point>` (a plain unmount, not
    `-z`), and the end raises nothing, although an abort would fail here
    (there is no connection to name). The helper is a script the test
    writes, which records its arguments and exits 0. Catches: an end that
    does not unmount (the readers' reads never end), a lazy unmount in its
    place, another mount point unmounted, or an end that raises although
    the unmount succeeded."""
    var root = scratch("tsfs-mount-end-helper")
    var said = String(root, "/unmount-args")
    var helper = String(root, "/fusermount3")
    var script = String("#!/bin/sh\nprintf '%s\\n' \"$@\" >> '", said, "'\n")
    var bytes = List[UInt8]()
    bytes.extend(script.as_bytes())
    write_file(helper, bytes, 0o755)
    var tools = Mounter(device=String(root, "/no-fuse"), fusermount=helper, connections=String(root, "/none"))
    var end = MountEnd(Mount(String(root, "/mnt"), MountMethod.FUSERMOUNT, tools))
    end.end()
    assert_equal(Path(said).read_text(), String("-u\n-q\n--\n", root, "/mnt\n"))


def main() raises:
    test_a_stop_unmounts_and_returns_how_each_reader_ended()
    test_a_mount_end_unmounts_its_mount_point_and_raises_nothing()
