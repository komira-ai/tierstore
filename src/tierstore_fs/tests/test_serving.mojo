# =============================================================================
# test_serving.mojo: what the mount is made with and served by (the Rust
# release's crates/tierstore/src/server/treefs/node_fs_tests.rs,
# `the_mount_lets_others_in_only_for_another_owner`,
# `mount_options_and_init_terms`, and serving.rs's start).
# =============================================================================

from std.builtin.swap import swap
from std.memory import ArcPointer
from std.os.path import isdir
from std.testing import assert_equal, assert_false, assert_raises, assert_true

from fuse import FuseDevice, GetattrIn, InitFlags, InitIn, Mount, MountMethod, Mounted, Mounter, Opcode
from libc.owned_fd import OwnedFd
from libc.unix_socket import SocketKind, unix_socketpair
from tierstore_config import Settings
from tierstore_trees.testing import scratch, write_file

from tierstore_fs.serving import (
    FS_NAME,
    FsSettings,
    MOST_THREADS,
    MountEnd,
    clones,
    init_config,
    lets_others_in,
    mount_options,
    serve_connection,
)
from tierstore_fs.session import ReaderEnd
from tierstore_fs.testing import (
    RIG_MAX_READ,
    FakeKernel,
    FsAdapter,
    FsReaders,
    FsServed,
    KernelEnd,
    own,
    reply_of,
    sample_core,
)


def _settings(root: String, owner: String, threads: UInt64) -> Settings:
    var settings = Settings()
    settings.put("fs.mountpoint", String(root, "/fs"))
    settings.put("fs.runtime_dir", String(root, "/run"))
    settings.put_number("fs.threads", threads)
    settings.put("fs.owner", owner)
    return settings^


def test_the_mount_lets_others_in_only_for_another_owner() raises:
    """`allow_other` is asked only when the jobs' user is not the user that
    mounts. Catches: a mount every user of the host can read where none
    needs to, or one the jobs cannot open."""
    assert_false(lets_others_in(1000, 1000))
    assert_true(lets_others_in(1000, 0))
    assert_true(lets_others_in(0, 1000))


def test_the_mount_is_tierstore_fs_read_write_nosuid_nodev_and_checked_by_the_kernel() raises:
    """The options handed to `fusermount3` are `nosuid,nodev,
    default_permissions`, then `allow_other` where asked, and the source and
    subtype `tierstore-fs`; the mount is not read-only (its put directory is
    below its root) and its type is `fuse.tierstore-fs`. Catches: set-id
    files of a tree run with their owner's rights, permissions the kernel
    does not check, or a mount the hand-over cannot find by its name."""
    var closed = mount_options(False)
    assert_equal(
        closed.fusermount_options(), "nosuid,nodev,default_permissions,fsname=tierstore-fs,subtype=tierstore-fs"
    )
    assert_false(closed.read_only)
    assert_equal(closed.fstype(), "fuse.tierstore-fs")
    assert_equal(
        mount_options(True).fusermount_options(),
        "nosuid,nodev,default_permissions,allow_other,fsname=tierstore-fs,subtype=tierstore-fs",
    )
    assert_equal(FS_NAME, "tierstore-fs")


def test_init_asks_for_the_put_terms() raises:
    """The INIT terms are komira's put terms: `max_write` 1 MiB and 1024
    background requests. Catches: the tree terms (a `max_write` of 4096,
    which the put directory's writes would be cut to)."""
    var config = init_config()
    assert_equal(config.max_write, 1 << 20)
    assert_equal(config.max_background, 1024)
    assert_equal(config.max_pages, 256)


def test_the_fs_settings_are_read_from_the_node_file() raises:
    """`FsSettings.of` reads the mount point, the runtime directory, the
    readers and the owner `uid:gid`; an owner without its colon is refused.
    Catches: the uid and gid swapped (every file shown as another user's),
    or an owner of one number taken for both."""
    var root = scratch("tsfs-settings")
    var got = FsSettings.of(_settings(root, "1000:1001", 4))
    assert_equal(got.mountpoint, String(root, "/fs"))
    assert_equal(got.runtime_dir, String(root, "/run"))
    assert_equal(got.threads, 4)
    assert_equal(got.uid, 1000)
    assert_equal(got.gid, 1001)
    with assert_raises(contains="not uid:gid"):
        _ = FsSettings.of(_settings(root, "1000", 4))
    with assert_raises(contains="not uid:gid"):
        _ = FsSettings.of(_settings(root, "1:2:3", 4))


def test_one_reader_needs_no_clone_and_a_clone_with_no_fuse_device_raises() raises:
    """One reader (or none asked) reads the mount's own descriptor alone;
    a second reader clones it, which fails here (no FUSE device at the path
    given). Catches: more descriptors than readers, or a failed clone
    taken for a reader."""
    var wire = FakeKernel()
    var nothing = String(scratch("tsfs-clones"), "/no-fuse")
    assert_equal(len(clones(wire.device, 1, nothing)), 0)
    assert_equal(len(clones(wire.device, 0, nothing)), 0)
    with assert_raises():
        _ = clones(wire.device, 2, nothing)
    assert_equal(MOST_THREADS, 252)


def test_a_connection_is_served_from_init_to_destroy() raises:
    """`serve_connection` answers INIT, then its two readers (the device and
    one more descriptor of it) answer the requests that follow and stop at a
    DESTROY each. Catches: requests read before INIT is answered, or a
    reader buffer smaller than the terms' largest request."""
    var wire = FakeKernel()
    _ = wire.send(Opcode.INIT.code(), 0, _init_frame_body())
    var asked = wire.send(Opcode.GETATTR.code(), 1, GetattrIn().encode())
    _ = wire.send(Opcode.DESTROY.code(), 0, List[UInt8]())
    _ = wire.send(Opcode.DESTROY.code(), 0, List[UInt8]())
    var more = List[ArcPointer[FuseDevice]]()
    more.append(wire.another_device())
    var readers = serve_connection(sample_core("tsfs-serve"), wire.device, more, KernelEnd.none())
    assert_equal(readers.count(), 2)
    var ends = readers.join()
    assert_equal(len(ends), 2)
    assert_true(ends[0] == ReaderEnd.DESTROYED)
    assert_true(ends[1] == ReaderEnd.DESTROYED)
    var messages = wire.messages()
    assert_equal(len(messages), 4)
    assert_equal(reply_of(messages[0]).errno, 0)
    var answered = 0
    for i in range(1, len(messages)):
        var reply = reply_of(messages[i])
        assert_equal(reply.errno, 0)
        if reply.unique == asked:
            answered += 1
    assert_equal(answered, 1)


def _init_frame_body() -> List[UInt8]:
    var offer = init_config().kind.required().union(InitFlags.INIT_EXT)
    return InitIn(major=7, minor=45, flags=offer.low(), flags2=offer.high()).encode()


def _unmountable(root: String) -> Mount:
    """A mount made by a helper that is not there: unmounting it fails."""
    var nothing = Mounter(
        device=String(root, "/no-fuse"), fusermount=String(root, "/no-fusermount"), connections=String(root, "/none")
    )
    return Mount(String(root, "/mnt"), MountMethod.FUSERMOUNT, nothing)


def _mounted(wire: FakeKernel, root: String) raises -> Mounted:
    """A mount just made whose connection is the fake kernel's (a copy of
    its device's descriptor), and that cannot be unmounted."""
    return Mounted(FuseDevice.from_fd(own(wire.device[].raw())), _unmountable(root))


struct _Stream(Movable):
    """A connection whose kernel's end is a stream socket (`KernelEnd`), and
    three descriptors of its device's end, for three readers."""

    var devices: List[ArcPointer[FuseDevice]]
    var kernel: OwnedFd

    def __init__(out self) raises:
        var pair = unix_socketpair(SocketKind.STREAM)
        var mine = OwnedFd(Int32(-1))
        var theirs = OwnedFd(Int32(-1))
        swap(mine, pair.first)
        swap(theirs, pair.second)
        self.devices = List[ArcPointer[FuseDevice]]()
        self.devices.append(ArcPointer(FuseDevice.from_fd(mine^)))
        self.devices.append(ArcPointer(FuseDevice.from_fd(own(self.devices[0][].raw()))))
        self.devices.append(ArcPointer(FuseDevice.from_fd(own(self.devices[0][].raw()))))
        self.kernel = theirs^

    def take_kernel(mut self) -> OwnedFd:
        """The kernel's end, which this no longer holds."""
        var out = OwnedFd(Int32(-1))
        swap(out, self.kernel)
        return out^


comptime _REFUSED = "tierstore fs: reader 2 could not be started: refused: at most 2 readers start"
"""The failure of the third of three readers when two may start."""


def test_a_reader_that_cannot_start_ends_the_connection_and_joins_those_started() raises:
    """Of three readers, the third cannot be started: `Readers` ends the
    connection (the kernel's end closed, so the first reader's blocked read
    answers 0), waits for the two started, the second of which failed on
    its own (a descriptor of none), and raises the third's failure, not the
    second's, with no reader left holding a descriptor. The test ends by
    itself: were the readers not ended, the wait would never return.
    Catches: readers left blocked in their reads after the start failed,
    which hold the caller before its unmount or serve a mount reported as
    not served."""
    var stream = _Stream()
    var devices = List[ArcPointer[FuseDevice]]()
    devices.append(stream.devices[0])
    devices.append(ArcPointer(FuseDevice.from_fd(OwnedFd(Int32(-1)))))
    devices.append(stream.devices[2])
    var said = String()
    try:
        _ = FsReaders(
            FsAdapter(sample_core("tsfs-start-fail"), RIG_MAX_READ),
            devices,
            8192,
            KernelEnd(stream.take_kernel()),
            _start_at_most=2,
        )
    except e:
        said = String(e)
    assert_equal(said, _REFUSED)
    _ = stream^
    for i in range(len(devices)):
        assert_equal(devices[i].count(), 1)


def test_readers_whose_connection_cannot_be_ended_are_let_go_and_both_failures_raised() raises:
    """Of three readers, the third cannot be started and the connection
    cannot be ended: `Readers` raises the start's failure and the end's at
    once, without waiting for the two started, which still read (each still
    holds its descriptor) until the kernel's end closes. Catches: a start
    failure that waits forever on readers nothing can end, or an end's
    failure dropped."""
    var stream = _Stream()
    var devices = stream.devices.copy()
    with assert_raises(
        contains=String(_REFUSED, "; the readers started read on: the fake connection has no kernel's end to close")
    ):
        _ = FsReaders(
            FsAdapter(sample_core("tsfs-start-fail-stays"), RIG_MAX_READ),
            devices,
            8192,
            KernelEnd.none(),
            _start_at_most=2,
        )
    # Each list holds a copy of every descriptor; a reader still reading
    # holds one more.
    assert_equal(devices[2].count(), 2)
    assert_true(devices[0].count() > 2)
    assert_true(devices[1].count() > 2)
    # Last: closing the kernel's end lets the detached readers end, on their
    # own; nothing waits for them, and nothing after this reads them.
    _ = stream^


def test_a_mount_end_that_can_neither_unmount_nor_abort_raises_both() raises:
    """`MountEnd` of a mount whose unmount helper is not there tries the
    abort next, which fails too (no connection to name), and raises both
    failures. Catches: a connection reported ended while its readers still
    block, or the abort never tried after a failed unmount."""
    var end = MountEnd(_unmountable(scratch("tsfs-mount-end")))
    var said = String()
    try:
        end.end()
    except e:
        said = String(e)
    assert_true(said.startswith("tierstore fs: the connection was not ended: the unmount: "), said)
    assert_true("no-fusermount" in said, said)
    assert_true("; the abort: " in said, said)


def test_a_mount_just_made_is_served_and_its_stop_raises_an_unmount_that_fails() raises:
    """`FsMount.serve` answers INIT on the new connection and starts its
    reader, which answers until DESTROY; a stop whose unmount fails raises
    that failure. Catches: a served mount with no reader, or a stop that
    reports success while the mount stays."""
    var wire = FakeKernel()
    _ = wire.send(Opcode.INIT.code(), 0, _init_frame_body())
    _ = wire.send(Opcode.DESTROY.code(), 0, List[UInt8]())
    var root = scratch("tsfs-serve-mount")
    var served = FsServed.serve(_mounted(wire, root), 1, String(root, "/no-fuse"), sample_core("tsfs-serve-mount-core"))
    assert_equal(served.readers().count(), 1)
    with assert_raises():
        _ = served^.stop()
    var messages = wire.messages()
    assert_equal(len(messages), 2)
    assert_equal(reply_of(messages[1]).errno, 0)


def test_a_mount_whose_readers_cannot_start_is_not_served() raises:
    """With two readers asked and no FUSE device to clone the first from, `serve`
    raises (after unmounting, which here fails and is let be) and INIT is
    not read. Catches: a mount left served by fewer readers than asked, or
    the unmount's failure raised in place of the start's."""
    var wire = FakeKernel()
    _ = wire.send(Opcode.INIT.code(), 0, _init_frame_body())
    var root = scratch("tsfs-serve-fail")
    with assert_raises():
        _ = FsServed.serve(_mounted(wire, root), 2, String(root, "/no-fuse"), sample_core("tsfs-serve-fail-core"))
    var buffer = List[UInt8](length=8192, fill=0)
    assert_true(wire.device[].read_frame(Span(buffer)) > 0)


def test_a_start_whose_mount_fails_raises_and_makes_the_mount_point() raises:
    """A start through a device that is not there raises the mount's
    refusal, having made the mount point; a mount point that is a file is
    refused before any device is opened. Catches: a start that reports
    success with no mount, or a missing mount point left for the mount to
    refuse."""
    var root = scratch("tsfs-start")
    var nothing = Mounter(
        device=String(root, "/no-fuse"), fusermount=String(root, "/no-fusermount"), connections=String(root, "/none")
    )
    var at = String(root, "/mnt/fs")
    var settings = FsSettings(at, String(root, "/run"), 2, 1000, 1001)
    with assert_raises():
        _ = FsServed.start(settings, sample_core("tsfs-start-core"), nothing)
    assert_true(isdir(at))
    var file = String(root, "/a-file")
    write_file(file, List[UInt8](), 0o644)
    settings.mountpoint = file
    with assert_raises():
        _ = FsServed.start(settings, sample_core("tsfs-start-core-2"), nothing)


def main() raises:
    test_the_mount_lets_others_in_only_for_another_owner()
    test_the_mount_is_tierstore_fs_read_write_nosuid_nodev_and_checked_by_the_kernel()
    test_init_asks_for_the_put_terms()
    test_the_fs_settings_are_read_from_the_node_file()
    test_one_reader_needs_no_clone_and_a_clone_with_no_fuse_device_raises()
    test_a_connection_is_served_from_init_to_destroy()
    test_a_reader_that_cannot_start_ends_the_connection_and_joins_those_started()
    test_readers_whose_connection_cannot_be_ended_are_let_go_and_both_failures_raised()
    test_a_mount_end_that_can_neither_unmount_nor_abort_raises_both()
    test_a_mount_just_made_is_served_and_its_stop_raises_an_unmount_that_fails()
    test_a_mount_whose_readers_cannot_start_is_not_served()
    test_a_start_whose_mount_fails_raises_and_makes_the_mount_point()
