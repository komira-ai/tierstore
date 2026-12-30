# =============================================================================
# nfs_handle.mojo: the file handles of the NFS front and the epoch they carry
# (the Rust release's crates/tierstore/src/server/treefs/nfs/handle.rs and
# nfs/boot.rs, and crates/tierstore/src/server/boot_source.rs).
#
# A handle is sixty-four bytes, NFSv3's largest: the inode number (8 bytes,
# little-endian), the epoch of the mount (4 bytes, little-endian), and
# fifty-two bytes that spread the sum of the handle's bytes. The macOS NFS
# client hashes a handle by the sum of its bytes; the twelve bytes alone sum
# to fewer than a thousand values over a large tree, so its chains of nodes
# grow long. The fifty-two bytes are a number below 13261 (52 * 255 + 1), from
# the SplitMix64 finalizer of the inode number and the epoch, written as
# 255s, one byte of the rest, then 0s: the sums of a tree's handles take
# thousands of values. A handle of the twelve bytes alone, as a release before
# gave out, is still read.
#
# A handle of another epoch is `NFS3ERR_STALE` (checked first: a handle of a
# boot that is gone is stale whatever its tail); one of another length, or
# whose tail is not its own, is `NFS3ERR_BADHANDLE`.
#
# The epoch is the 32-bit FNV-1a hash of the identity of the boot, never 0:
# the boot's identity from the file Linux keeps it in, or, where there is no
# such file (macOS), what `sysctl -n kern.bootsessionuuid` prints, run through
# the front's `Runner` (nfs_mount.mojo). The Rust release reads the macOS
# value in its own process with sysctlbyname(3); this front runs the program
# komira's `supervisor` starts, as it runs every other command of the mount.
# =============================================================================

from nfs3_server import NfsError, NfsStatus

from .nfs_mount import Ran, Runner, joined

comptime LENGTH = 64
"""The bytes of a handle."""
comptime NAMED = 12
"""The bytes that name the file: the inode number and the epoch."""
comptime SPREAD = 52
"""The bytes after them, which spread the sum of the handle's bytes."""

comptime _SPREAD_VALUES: UInt64 = 13261
"""The values the spread takes: every sum of `SPREAD` bytes."""

comptime BOOT_ID_FILE = "/proc/sys/kernel/random/boot_id"
"""Where Linux keeps the identity of the boot."""
comptime SYSCTL = "/usr/sbin/sysctl"
"""The program that prints a value of the kernel (macOS)."""
comptime BOOT_SESSION = "kern.bootsessionuuid"
"""The kernel's name for the boot session UUID of macOS."""

comptime _FNV_BASIS: UInt32 = 0x811C9DC5
comptime _FNV_PRIME: UInt32 = 0x01000193


def mix(x: UInt64) -> UInt64:
    """The SplitMix64 finalizer of `x`."""
    var y = (x ^ (x >> 30)) * 0xBF58476D1CE4E5B9
    y = (y ^ (y >> 27)) * 0x94D049BB133111EB
    return y ^ (y >> 31)


def _spread(ino: UInt64, epoch: UInt32, mut out: List[UInt8]):
    """Appends the `SPREAD` bytes of `ino` and `epoch`: 255s, one byte of the
    rest, then 0s, summing to their number below `_SPREAD_VALUES`."""
    var left = mix(ino ^ (UInt64(epoch) << 32)) % _SPREAD_VALUES
    for _ in range(SPREAD):
        var byte = min(left, UInt64(255))
        out.append(UInt8(byte))
        left -= byte


def _put_le(mut out: List[UInt8], value: UInt64, count: Int):
    for i in range(count):
        out.append(UInt8((value >> UInt64(8 * i)) & 0xFF))


def _le(handle: List[UInt8], at: Int, count: Int) -> UInt64:
    var value = UInt64(0)
    for i in range(count):
        value |= UInt64(handle[at + i]) << UInt64(8 * i)
    return value


def handle_of(ino: UInt64, epoch: UInt32) -> List[UInt8]:
    """The handle of the inode `ino` in the mount of `epoch`."""
    var out = List[UInt8](capacity=LENGTH)
    _put_le(out, ino, 8)
    _put_le(out, UInt64(epoch), 4)
    _spread(ino, epoch, out)
    return out^


def ino_of(handle: List[UInt8], epoch: UInt32) raises NfsError -> UInt64:
    """The inode number `handle` names in the mount of `epoch`:
    `NFS3ERR_BADHANDLE` for a handle of another length than `LENGTH` or
    `NAMED`, or whose tail is not its own; `NFS3ERR_STALE` for one of another
    epoch."""
    if len(handle) != LENGTH and len(handle) != NAMED:
        raise NfsError(NfsStatus.BADHANDLE, String("a handle of ", len(handle), " bytes"))
    var ino = _le(handle, 0, 8)
    if UInt32(_le(handle, 8, 4)) != epoch:
        raise NfsError(NfsStatus.STALE, "a handle of another boot")
    if len(handle) == LENGTH:
        var tail = List[UInt8](capacity=SPREAD)
        _spread(ino, epoch, tail)
        for i in range(SPREAD):
            if tail[i] != handle[NAMED + i]:
                raise NfsError(NfsStatus.BADHANDLE, "a handle whose tail is not its own")
    return ino


def epoch_of(identity: String) -> UInt32:
    """The epoch of the boot whose identity is `identity`: its 32-bit FNV-1a
    hash, and 1 where that is 0 (0 is the epoch of a table that has none)."""
    var hash = _FNV_BASIS
    for byte in identity.as_bytes():
        hash ^= UInt32(byte)
        hash *= _FNV_PRIME
    return max(hash, UInt32(1))


struct BootSource(Copyable, Movable):
    """Where the identity of the boot is read from: a file, or, where it
    cannot be read, what a program prints."""

    var file: String
    var program: List[String]

    def __init__(out self, var file: String, var program: List[String]):
        self.file = file^
        self.program = program^

    @staticmethod
    def system() -> BootSource:
        """The sources of this machine: Linux's file, else macOS's
        `kern.bootsessionuuid`."""
        return BootSource(String(BOOT_ID_FILE), [String(SYSCTL), String("-n"), String(BOOT_SESSION)])

    def identity[R: Runner](self, mut runner: R, limit_ms: Int) raises -> String:
        """The identity of this boot, without the white space around it.
        Raises `the identity of this boot: <why>` where the program could not
        be run or said it failed, or the identity is empty."""
        var text: String
        try:
            with open(self.file, "r") as file:
                text = file.read()
        except:
            text = self._printed(runner, limit_ms)
        var id = String(text.strip())
        if id.byte_length() == 0:
            raise Error("the identity of this boot: the boot's identity is empty")
        return id^

    def _printed[R: Runner](self, mut runner: R, limit_ms: Int) raises -> String:
        var ran: Ran
        try:
            ran = runner.run(self.program, limit_ms)
        except e:
            raise Error(String("the identity of this boot: ", e))
        if not ran.success:
            raise Error(String("the identity of this boot: ", joined(self.program), ": ", ran.said(limit_ms)))
        return ran.stdout.copy()


def epoch[R: Runner](source: BootSource, mut runner: R, limit_ms: Int) raises -> UInt32:
    """The epoch of this boot (`epoch_of` of the identity `source` gives)."""
    return epoch_of(source.identity(runner, limit_ms))
