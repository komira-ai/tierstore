# =============================================================================
# mount_system.mojo: what `tierstore mount` asks of the system to show a tree
# at a path (the Rust release's crates/tierstore/src/server/verbs/
# mount_system.rs): the `Mounter`, which binds a directory at a path, removes
# what it bound, and says whether a path is mounted.
#
# `Way` says how a mounter shows a tree, for the verb checks the path by it: a
# bind needs a directory, a link a path where nothing is.
#
#   - `BindMounter` (Linux, with CAP_SYS_ADMIN): a read-only, nosuid, nodev
#     bind of the tree's directory, made with komira's `libc.mount_calls`: the
#     directory is opened, `open_tree_clone` makes a detached copy of it,
#     `mount_setattr` makes the copy read-only (and private, nosuid, nodev, as
#     it always does), and only then `move_mount` attaches it at the path. A
#     refusal at any step leaves nothing attached, so no writable bind is ever
#     there. An unmount detaches the mount (`MNT_DETACH`): komira's fuse
#     package owns the one public `umount2`.
#   - `LinkMounter` (macOS, and Linux without CAP_SYS_ADMIN): a symbolic link
#     to the tree's directory, made where nothing is (the system refuses a
#     path that exists) and removed only if it is a link. It is ordinary file
#     code.
#   - `SystemMounter` is one or the other, chosen by `mounter_of` from this
#     process's `/proc/self/status` (`admin`: `CapEff:` has bit 21, and a
#     status that cannot be read, or has no such line, is a yes, so the bind
#     is tried and its refusal said); on macOS it is the link.
#
# Whether a path is a mount is read from the process's mount table
# (`/proc/self/mountinfo`, `mount_points`), never by a look at the path, which
# would ask the node's file system and wait on it if that does not answer; for
# a link, from the path itself (`lstat`, which does not follow the link).
#
# Where it differs from the Rust release: the bind is the new mount API's
# clone, set read-only, then attached, not `mount(2)` MS_BIND followed by a
# remount (so a bind whose remount fails, which the Rust release detaches
# again, cannot exist); the unmount is komira's fuse `Mount.unmount(lazy)`;
# the clone is recursive (komira's `open_tree_clone` passes AT_RECURSIVE), so a
# mount below the tree's directory is bound with it, where Rust's MS_BIND
# binds the directory alone (a placed tree's directory holds no mount); a
# mount point of the table whose bytes are not UTF-8 is read with U+FFFD in
# place of them (it equals no path a person gives), where Rust compares the
# raw bytes; and the errors are komira's words (`EEXIST (errno 17)`), not
# Rust's `io::Error`. The bind itself needs root: only the Rust release's ignored
# integration test runs it, and no unit test here does.
# =============================================================================

from std.collections import Optional
from std.sys.info import CompilationTarget

from fuse import Mount as FuseMount, MountMethod, Mounter as FuseMounter
from libc.at_calls import OpenFlags, at_cwd, openat, symlinkat, unlinkat
from libc.mount_calls import MountAttrs, mount_setattr, move_mount, open_tree_clone
from libc.path_calls import FileKind, lstat

comptime CAP_SYS_ADMIN_BIT = 21
"""The bit of CAP_SYS_ADMIN in a capability set (`linux/capability.h`)."""

comptime MOUNT_TABLE = "/proc/self/mountinfo"
comptime PROCESS_STATUS = "/proc/self/status"


struct Way(Equatable, ImplicitlyCopyable, Movable):
    """How a `Mounter` shows a tree at a path: `BIND`, a bind mount at an
    empty directory, or `LINK`, a symbolic link made where nothing is."""

    var _value: Int

    comptime BIND = Way(0)
    comptime LINK = Way(1)

    def __init__(out self, value: Int):
        self._value = value

    def __eq__(self, other: Self) -> Bool:
        return self._value == other._value

    def __ne__(self, other: Self) -> Bool:
        return self._value != other._value


trait Mounter(Copyable, Deinitable, Movable):
    """The mounts `tierstore mount` makes at a path. A failure raises the
    system's error."""

    def way(self) -> Way:
        """How this mounter shows a tree."""
        ...

    def bind(mut self, from_dir: String, at: String) raises:
        """Shows the directory `from_dir` at `at`: a bind at the directory
        `at`, read-only, nosuid and nodev, or a link made at `at`. Nothing is
        left mounted at `at` when it raises."""
        ...

    def unmount(mut self, at: String) raises:
        """Removes the mount (or the link) at `at`."""
        ...

    def mounted(mut self, at: String) raises -> Bool:
        """Whether something is mounted at `at` (for a link, whether `at` is
        a link). Raises when the mount table cannot be read."""
        ...


# ---- the mount table --------------------------------------------------------


def mount_points(table: String) -> List[String]:
    """The mount points of the mount table `table`, in the format of
    `/proc/<pid>/mountinfo`: the fifth field of each line, its octal escapes
    (`\\040` for a space, `\\011`, `\\012`, `\\134`) undone. A line with fewer
    than five fields has no mount point and is skipped."""
    var out = List[String]()
    for line in table.split("\n"):
        var fields = line.split(" ")
        if len(fields) > 4:
            out.append(_unescaped(String(fields[4])))
    return out^


def _is_octal(b: UInt8) -> Bool:
    return b >= 48 and b <= 55


def _unescaped(field: String) -> String:
    """`field` with each `\\` and three octal digits replaced by the byte they
    name (a value above 255 is 255, as the Rust release reads it); bytes that
    are not UTF-8 are read as U+FFFD."""
    var bytes = field.as_bytes()
    var out = List[UInt8]()
    var at = 0
    while at < len(bytes):
        if bytes[at] == 92 and at + 3 < len(bytes) and _is_octal(bytes[at + 1]) and _is_octal(bytes[at + 2]) and _is_octal(bytes[at + 3]):
            var value = (Int(bytes[at + 1] - 48) * 8 + Int(bytes[at + 2] - 48)) * 8 + Int(bytes[at + 3] - 48)
            if value > 255:
                value = 255
            out.append(UInt8(value))
            at += 4
        else:
            out.append(bytes[at])
            at += 1
    return String(from_utf8_lossy=Span(out))


def _read_text(path: String) raises -> String:
    var text = String()
    with open(path, "r") as f:
        text = f.read()
    return text^


# ---- which mounter ----------------------------------------------------------


def _hex_value(text: String) -> Optional[UInt64]:
    """`text` as a hex number of at most 16 digits, none if it is not one."""
    var bytes = text.as_bytes()
    if len(bytes) == 0 or len(bytes) > 16:
        return None
    var value = UInt64(0)
    for b in bytes:
        var digit: UInt64
        if b >= 48 and b <= 57:
            digit = UInt64(b - 48)
        elif b >= 97 and b <= 102:
            digit = UInt64(b - 97 + 10)
        elif b >= 65 and b <= 70:
            digit = UInt64(b - 65 + 10)
        else:
            return None
        value = value * 16 + digit
    return value


def admin(status: Optional[String]) -> Bool:
    """Whether a process whose `/proc/<pid>/status` is `status` (none when it
    could not be read) may bind: its effective set (`CapEff:`, in hex) has
    CAP_SYS_ADMIN. A status that cannot be read, or has no such line or a
    value that is not hex, is taken as a yes, so the bind is tried and its
    refusal said."""
    if not status:
        return True
    for line in status.value().split("\n"):
        var text = String(line)
        if text.startswith("CapEff:"):
            var digits = String(String(text[byte=7:]).strip())
            var caps = _hex_value(digits)
            if not caps:
                return True
            return (caps.value() >> UInt64(CAP_SYS_ADMIN_BIT)) & 1 == 1
    return True


# ---- the mounters -----------------------------------------------------------


struct LinkMounter(Mounter):
    """A symbolic link at the path to the tree's directory, in place of a bind
    mount: on macOS, and on Linux for a process without CAP_SYS_ADMIN."""

    def __init__(out self):
        pass

    def way(self) -> Way:
        return Way.LINK

    def bind(mut self, from_dir: String, at: String) raises:
        symlinkat(from_dir, at_cwd(), at)

    def unmount(mut self, at: String) raises:
        if self.mounted(at):
            unlinkat(at_cwd(), at, False)
        else:
            raise Error("not a link")

    def mounted(mut self, at: String) raises -> Bool:
        var found = lstat(at)
        if not found:
            return False
        return found.value().kind == FileKind.SYMLINK


struct BindMounter(Mounter):
    """The read-only bind mounts of Linux, for a process with CAP_SYS_ADMIN."""

    def __init__(out self):
        pass

    def way(self) -> Way:
        return Way.BIND

    def bind(mut self, from_dir: String, at: String) raises:
        var dir = openat(at_cwd(), from_dir, OpenFlags.DIRECTORY | OpenFlags.PATH)
        var tree = open_tree_clone(dir.raw())
        mount_setattr(tree.raw(), MountAttrs(True, False))
        move_mount(tree.raw(), at)

    def unmount(mut self, at: String) raises:
        FuseMount.adopt(at, MountMethod.SYSCALL, FuseMounter()).unmount(True)

    def mounted(mut self, at: String) raises -> Bool:
        var points = mount_points(_read_text(MOUNT_TABLE))
        for point in points:
            if point == at:
                return True
        return False


struct SystemMounter(Mounter):
    """The mounter of this process: the bind, or the link."""

    var _link: Bool

    def __init__(out self, link: Bool):
        self._link = link

    def way(self) -> Way:
        if self._link:
            return Way.LINK
        return Way.BIND

    def bind(mut self, from_dir: String, at: String) raises:
        if self._link:
            var link = LinkMounter()
            link.bind(from_dir, at)
        else:
            var bind = BindMounter()
            bind.bind(from_dir, at)

    def unmount(mut self, at: String) raises:
        if self._link:
            var link = LinkMounter()
            link.unmount(at)
        else:
            var bind = BindMounter()
            bind.unmount(at)

    def mounted(mut self, at: String) raises -> Bool:
        if self._link:
            var link = LinkMounter()
            return link.mounted(at)
        var bind = BindMounter()
        return bind.mounted(at)


def mounter_of(status: Optional[String]) -> SystemMounter:
    """The mounter of a process whose `/proc/<pid>/status` is `status` (none
    when unreadable): the bind mounts with CAP_SYS_ADMIN, links without it;
    on macOS, which has no bind mounts, links."""
    comptime if CompilationTarget.is_macos():
        return SystemMounter(True)
    else:
        return SystemMounter(not admin(status))


def system_mounter() -> SystemMounter:
    """The mounter of this process, by its own capabilities."""
    var status = Optional[String]()
    try:
        status = _read_text(PROCESS_STATUS)
    except:
        pass
    return mounter_of(status)
