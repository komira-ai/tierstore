# =============================================================================
# mounting.mojo: how a serving node mounts its file system (the seam between
# the node and the kernel).
#
# `Mounting` is what a start asks for the mount of the `fs` interface: a
# connection to the kernel mounted at the mount point, with the options of the
# node's mount (tierstore_fs's `mount_options`), and the path of the device
# its other readers clone their descriptors from. `SystemMounting` is the
# system's: komira's `Mounter` (`/dev/fuse`, the mount syscall where the
# process may make it, else `fusermount3`), after the mount point is made if
# it is not there, as tierstore_fs's `FsMount.start` does. The tests' mounting
# (testing.mojo) hands a connection on a socket pair, whose kernel side it
# closes when told the node unmounts (`unmounting`), as the kernel ends the
# reads of a mount that is gone.
# =============================================================================

from std.os import makedirs

from fuse import MountOptions, Mounted, Mounter


trait Mounting(Movable, Deinitable):
    """What a start mounts its file system with (the module header)."""

    def mounted(mut self, mountpoint: String, options: MountOptions) raises -> Mounted:
        """A connection mounted at `mountpoint` with `options`."""
        ...

    def device_path(self) -> String:
        """The device the readers other than the first clone their
        descriptors from."""
        ...

    def unmounting(mut self):
        """Said just before the node unmounts. The system's does nothing:
        the unmount ends the connection, and with it every read."""
        ...


struct SystemMounting(Mounting):
    """The system's mounting: komira's `Mounter` with its defaults."""

    var _mounter: Mounter

    def __init__(out self):
        self._mounter = Mounter()

    def mounted(mut self, mountpoint: String, options: MountOptions) raises -> Mounted:
        makedirs(mountpoint, exist_ok=True)
        return self._mounter.mount(mountpoint, options)

    def device_path(self) -> String:
        return self._mounter.device

    def unmounting(mut self):
        pass
