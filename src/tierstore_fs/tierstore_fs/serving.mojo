# =============================================================================
# serving.mojo: the node's mount served (the Rust release's crates/tierstore/
# src/server/treefs/serving.rs, the part of it this step needs).
#
# The mount is `tierstore-fs` (its source and its subtype, so the mount table
# shows `tierstore-fs ... fuse.tierstore-fs`), read-write as the Rust mount is
# (its put directory is below its root; every request that would change a
# tree is still answered `EROFS`), `nosuid`, `nodev`, `default_permissions`
# (the kernel checks the modes the core reports), and `allow_other` only where
# the jobs run as a user other than the node's own (`lets_others_in`): a user
# other than root gets that only through the system's FUSE configuration.
# The mount point is made if it is not there, as a fresh start of the Rust
# release makes it.
#
# The readers (`Readers`): `fs.threads` threads (from 1 to 252, 16 unless the
# file says), each reading a descriptor of its own of the one connection: the
# mount's, and clones of it (`FUSE_DEV_IOC_CLONE`), each with its own queue of
# requests being processed, so each reader answers on the descriptor it read
# from (docs/design/mojo-tierstore.md, section 3.2). The threads are made at
# start and never more; each has its buffer, made at start too. A thread
# that cannot be started has the connection ended (`ConnectionEnd`: for a
# mount, `MountEnd` unmounts it, or aborts it where it is busy), which ends
# every read of the readers started before it; they are joined, and then the
# failure raised. Where the connection cannot be ended, the readers started
# read on (their threads detached, so the caller is not held) and the
# failure says so.
#
# Stopping (`FsMount.stop`): the mount is unmounted, which ends every read,
# and the readers are joined. A mount whose INIT or readers fail is
# unmounted lazily, so no dead mount is left behind; where a reader could not
# be started, that comes after `MountEnd` has ended the connection (above).
#
# Not here yet: the mount lock and the hand-over of a live connection (step
# T20), the put directory (T14), the descriptor kept by the service manager,
# and the lines and metrics of the start.
# =============================================================================

from std.builtin.swap import swap
from std.memory import ArcPointer
from std.os import makedirs

from async_rt.runtime.named_thread import NamedThread, ThreadBody
from containers.slab import Slab
from fuse import FuseDevice, InitConfig, Mount, MountOptions, Mounted, Mounter
from libc.owned_fd import OwnedFd
from libc.process_calls import geteuid
from tierstore_config import Settings
from tierstore_trees import PackSpans, Ticks, TreeCore

from .node_fs import NodeFs
from .session import ReaderEnd, Shared, answer_init, max_read, read_buffer_len, serve_reader

comptime FS_NAME = "tierstore-fs"
"""The source and the subtype of the mount."""

comptime MOST_THREADS = 252
"""The most readers of one connection: the descriptors a hand-over passes in
one message, less one."""


@fieldwise_init
struct FsSettings(Copyable, Movable):
    """What the mount is served with, from the node file's fs interface."""

    var mountpoint: String
    var runtime_dir: String
    var threads: Int
    var uid: UInt32
    var gid: UInt32

    @staticmethod
    def of(settings: Settings) raises -> FsSettings:
        """The fs interface's settings of a node file `src/tierstore_config`
        loaded: `fs.mountpoint`, `fs.runtime_dir`, `fs.threads` and the owner
        of every entry, `fs.owner` (`uid:gid`)."""
        var owner = settings.text("fs.owner")
        var parts = owner.split(":")
        if len(parts) != 2:
            raise Error(String("tierstore fs: fs.owner is ", owner, ", not uid:gid"))
        return FsSettings(
            settings.text("fs.mountpoint"),
            settings.text("fs.runtime_dir"),
            Int(settings.number("fs.threads")),
            UInt32(atol(String(parts[0]))),
            UInt32(atol(String(parts[1]))),
        )


def lets_others_in(owner_uid: UInt32, own_uid: UInt32) -> Bool:
    """Whether the mount asks for `allow_other`: only where the jobs, whose
    files the mount shows as `owner_uid`'s, run as a user other than the one
    that mounts (`own_uid`)."""
    return owner_uid != own_uid


def mount_options(allow_other: Bool) -> MountOptions:
    """The options of the node's mount (the module header)."""
    return MountOptions(
        read_only=False,
        nosuid=True,
        nodev=True,
        default_permissions=True,
        allow_other=allow_other,
        fsname=String(FS_NAME),
        subtype=Optional(String(FS_NAME)),
    )


def init_config() -> InitConfig:
    """The INIT terms the node's mount asks for: komira's `put` terms, as the
    Rust node's mount does."""
    return InitConfig.put()


# ---- the readers -------------------------------------------------------------


trait ConnectionEnd(Movable, Deinitable):
    """How the connection of a set of readers is ended when not all of them
    could be started."""

    def end(mut self) raises:
        """Ends the connection: every read of its descriptors, those blocked
        now included, returns. Raises when it cannot."""
        ...


struct MountEnd(ConnectionEnd):
    """The connection of a mount, ended by unmounting the mount, or, where
    the mount is busy (or the unmount fails otherwise), by aborting the
    connection."""

    var _mount: Mount

    def __init__(out self, var mount: Mount):
        self._mount = mount^

    def end(mut self) raises:
        """Unmounts the mount, or else aborts its connection; raises both
        failures when neither can be done."""
        try:
            self._mount.unmount(False)
        except e:
            var unmount = String(e)
            try:
                self._mount.abort()
            except aborting:
                raise Error(
                    String("tierstore fs: the connection was not ended: the unmount: ", unmount, "; the abort: ", aborting)
                )


struct _Reader[P: PackSpans, T: Ticks](ThreadBody):
    """One reader: its descriptor, its buffer, and why it stopped."""

    var shared: ArcPointer[Shared[Self.P, Self.T]]
    var device: ArcPointer[FuseDevice]
    var buffer: List[UInt8]
    var end: ReaderEnd

    def __init__(out self, shared: ArcPointer[Shared[Self.P, Self.T]], device: ArcPointer[FuseDevice], length: Int):
        self.shared = ArcPointer[Shared[Self.P, Self.T]](copy=shared)
        self.device = ArcPointer[FuseDevice](copy=device)
        self.buffer = List[UInt8](length=length, fill=UInt8(0))
        self.end = ReaderEnd.UNMOUNTED

    def run(mut self) raises:
        var shared = ArcPointer[Shared[Self.P, Self.T]](copy=self.shared)
        var device = ArcPointer[FuseDevice](copy=self.device)
        var buffer = List[UInt8]()
        swap(buffer, self.buffer)
        self.end = serve_reader(shared, device, buffer)
        swap(buffer, self.buffer)


struct Readers[P: PackSpans, T: Ticks](Movable):
    """The readers of one connection, each a thread of its own reading one of
    its descriptors, sharing one adapter."""

    var _shared: ArcPointer[Shared[Self.P, Self.T]]
    var _threads: Slab[NamedThread[_Reader[Self.P, Self.T]]]

    def __init__[
        E: ConnectionEnd
    ](
        out self,
        var fs: NodeFs[Self.P, Self.T],
        devices: List[ArcPointer[FuseDevice]],
        buffer: Int,
        var end: E,
        _start_at_most: Int = Int.MAX,
    ) raises:
        """Starts one reader for each of `devices`, each with a buffer of
        `buffer` bytes, all answering through `fs`. When a thread cannot be
        started, `end` ends the connection, the readers started before it
        are joined, and the failure is raised; if `end` raises, those
        readers read on, not waited for, and both failures are raised.
        `_start_at_most` refuses every reader past that many as a thread
        that cannot be started: how the tests make a start fail at a
        chosen reader, as no hermetic test can make the system refuse a
        thread."""
        var shared = ArcPointer(Shared[Self.P, Self.T](fs^))
        var threads = Slab[NamedThread[_Reader[Self.P, Self.T]]].with_capacity(len(devices))
        var failure = String()
        for i in range(len(devices)):
            try:
                if i >= _start_at_most:
                    raise Error(String("refused: at most ", _start_at_most, " readers start"))
                var body = _Reader[Self.P, Self.T](shared, devices[i], buffer)
                threads.append(NamedThread[_Reader[Self.P, Self.T]](String("tsfs-reader-", i), body^))
            except e:
                failure = String("tierstore fs: reader ", i, " could not be started: ", e)
                break
        if failure.byte_length() > 0:
            _end_started(threads, end, failure)
        self._shared = shared^
        self._threads = threads^

    def count(self) -> Int:
        """How many readers were started."""
        return len(self._threads)

    def join(mut self) raises -> List[ReaderEnd]:
        """Waits for every reader to stop; why each did, the last started
        first. Raises the first failure of a reader, after waiting for all."""
        var ends = List[ReaderEnd]()
        var failure = String()
        while True:
            var next = self._threads.pop()
            if not next:
                break
            var thread = next.take()
            try:
                ends.append(thread.join().end)
            except e:
                if failure.byte_length() == 0:
                    failure = String(e)
        if failure.byte_length() > 0:
            raise Error(failure)
        return ends^


def _end_started[
    P: PackSpans, T: Ticks, E: ConnectionEnd
](mut threads: Slab[NamedThread[_Reader[P, T]]], mut end: E, failure: String) raises:
    """Ends the connection of `threads`, the readers started before one
    failed to, waits for each, and raises `failure`. Where the connection
    cannot be ended, raises at once: the readers, blocked in their reads,
    are let go (detached) when `threads` is dropped."""
    try:
        end.end()
    except e:
        raise Error(String(failure, "; the readers started read on: ", e))
    while True:
        var next = threads.pop()
        if not next:
            break
        var thread = next.take()
        try:
            _ = thread.join()
        except:
            pass  # the failure that matters is the start's
    raise Error(failure)


def clones(device: ArcPointer[FuseDevice], threads: Int, path: String) raises -> List[ArcPointer[FuseDevice]]:
    """The clones of `device` that, with it, make `threads` descriptors of
    its connection (at least one, at most `MOST_THREADS`), each a new open
    of the FUSE device `path` bound to the connection (`FUSE_DEV_IOC_CLONE`),
    with its own queue of requests being processed."""
    var devices = List[ArcPointer[FuseDevice]]()
    var most = min(max(threads, 1), MOST_THREADS)
    while len(devices) + 1 < most:
        devices.append(ArcPointer(device[].clone_reader(path)))
    return devices^


def serve_connection[P: PackSpans, T: Ticks, E: ConnectionEnd](
    var core: TreeCore[P, T], device: ArcPointer[FuseDevice], more: List[ArcPointer[FuseDevice]], var end: E
) raises -> Readers[P, T]:
    """Answers the kernel's INIT on `device` and starts a reader on it and on
    each of `more`, descriptors of the same connection, all answering through
    the adapter of `core`; `end` ends the connection if a reader cannot be
    started (`Readers`)."""
    var negotiated = answer_init(device, init_config())
    var devices = List[ArcPointer[FuseDevice]]()
    devices.append(ArcPointer[FuseDevice](copy=device))
    for i in range(len(more)):
        devices.append(ArcPointer[FuseDevice](copy=more[i]))
    return Readers[P, T](NodeFs[P, T](core^, max_read(negotiated)), devices, read_buffer_len(negotiated), end^)


struct FsMount[P: PackSpans, T: Ticks](Movable):
    """The node's mount, served."""

    var _mount: Mount
    var _readers: Readers[Self.P, Self.T]

    def __init__(out self, var mount: Mount, var readers: Readers[Self.P, Self.T]):
        self._mount = mount^
        self._readers = readers^

    @staticmethod
    def start(
        settings: FsSettings, var core: TreeCore[Self.P, Self.T], mounter: Mounter = Mounter()
    ) raises -> FsMount[Self.P, Self.T]:
        """Mounts at `settings.mountpoint` (made if it is not there) through
        `mounter` and serves the mount (`serve`)."""
        makedirs(settings.mountpoint, exist_ok=True)
        var options = mount_options(lets_others_in(settings.uid, geteuid()))
        return FsMount[Self.P, Self.T].serve(
            mounter.mount(settings.mountpoint, options), settings.threads, mounter.device, core^
        )

    @staticmethod
    def serve(
        var mounted: Mounted, threads: Int, device_path: String, var core: TreeCore[Self.P, Self.T]
    ) raises -> FsMount[Self.P, Self.T]:
        """Answers INIT on the connection of `mounted`, a mount just made, and
        starts `threads` readers over `core`, the others than the first on
        clones of its descriptor opened from `device_path`. A mount whose
        INIT or readers fail is unmounted lazily, and the failure raised;
        when a reader cannot be started, the mount is first unmounted (or
        its connection aborted) and the readers started joined (`Readers`)."""
        # `Mounted` hands neither field out: its device is swapped for one of
        # no descriptor, and its mount (a path and how it was made) copied.
        var taken = FuseDevice.from_fd(OwnedFd(Int32(-1)))
        swap(taken, mounted.device)
        var device = ArcPointer(taken^)
        var mount = mounted.mount.copy()
        var readers = Optional[Readers[Self.P, Self.T]](None)
        var failure = String()
        try:
            readers = serve_connection(core^, device, clones(device, threads, device_path), MountEnd(mount.copy()))
        except e:
            failure = String(e)
        if not readers:
            try:
                mount.unmount(True)
            except:
                pass  # the failure that matters is the start's
            raise Error(failure)
        return FsMount[Self.P, Self.T](mount^, readers.take())

    def readers(ref self) -> ref [self._readers] Readers[Self.P, Self.T]:
        """The readers."""
        return self._readers

    def stop(deinit self) raises -> List[ReaderEnd]:
        """Unmounts, which ends every read, and waits for the readers; why
        each stopped. A mount that cannot be unmounted is raised at once:
        its readers read on, so they are not waited for."""
        self._mount.unmount(False)
        return self._readers.join()
