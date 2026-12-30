# =============================================================================
# test_nfs_handle.mojo: the handles of the NFS front and the epoch they carry
# (the Rust release's crates/tierstore/src/server/treefs/nfs/handle_tests.rs,
# boot_tests.rs and boot.rs's tests of `epoch_of`).
# =============================================================================

from std.collections import Dict
from std.testing import assert_equal, assert_true

from nfs3_server import NfsStatus
from tierstore_trees.fs_ino import ROOT, ino_of
from tierstore_trees.fs_testing import bytes_of_text
from tierstore_trees.testing import scratch, write_file

from tierstore_fs.nfs_handle import LENGTH, NAMED, SPREAD, BootSource, epoch, epoch_of, handle_of, ino_of as ino_in, mix
from tierstore_fs.nfs_testing import EPOCH, FakeRunner


def _failed(handle: List[UInt8], epoch: UInt32) -> UInt32:
    """The status `ino_in` refuses `handle` with, or 0."""
    try:
        _ = ino_in(handle, epoch)
    except e:
        return e.status.value
    return 0


def _le(value: UInt64, count: Int) -> List[UInt8]:
    var out = List[UInt8]()
    for i in range(count):
        out.append(UInt8((value >> UInt64(8 * i)) & 0xFF))
    return out^


def _sum(handle: List[UInt8], count: Int) -> Int:
    var total = 0
    for i in range(count):
        total += Int(handle[i])
    return total


def test_a_handle_is_the_ino_the_epoch_and_the_spread() raises:
    """A handle is the eight bytes of the inode number and the four of the
    epoch, little-endian, then fifty-two bytes: 255s, one byte of the rest,
    then 0s, sixty-four in all; it reads back as the inode number, and the
    same inode and epoch give the same bytes. The spread of the inode 1 of
    `EPOCH` sums to 13132, of the inode 0 of epoch 1 to 4676 (the SplitMix64
    finalizer's 3956197108058833544 and 15573649723082471743, modulo 13261).
    Catches: a handle longer than NFSv3 allows, a byte order the release
    before does not read, or a spread the Rust release does not give, which
    would make every handle a client holds across the port stale."""
    assert_equal(LENGTH, 64)
    assert_equal(NAMED, 12)
    assert_equal(SPREAD, 52)
    var id = ino_of(3, 77)
    var handle = handle_of(id, EPOCH)
    assert_equal(len(handle), 64)
    var head = _le(id, 8)
    head.extend(Span(_le(UInt64(EPOCH), 4)))
    for i in range(12):
        assert_equal(handle[i], head[i])
    var full = 0
    while full < SPREAD and handle[12 + full] == 255:
        full += 1
    for i in range(12 + full + 1, 64):
        assert_equal(handle[i], 0, "the spread ends in zeros")
    assert_equal(_sum(handle, 64), 2051)
    assert_equal(ino_in(handle, EPOCH), id)
    assert_equal(handle_of(id, EPOCH) == handle, True)
    assert_equal(mix(1 ^ (UInt64(EPOCH) << 32)), 3956197108058833544)
    assert_equal(_sum(handle_of(1, EPOCH), 64) - _sum(handle_of(1, EPOCH), 12), 13132)
    assert_equal(mix(0 ^ (UInt64(1) << 32)), 15573649723082471743)
    assert_equal(_sum(handle_of(0, 1), 64) - _sum(handle_of(0, 1), 12), 4676)


def test_a_handle_of_the_release_before_names_the_same_inode() raises:
    """The twelve bytes alone, as a release before gave out, name the same
    inode; they are stale for another epoch, as a handle of sixty-four bytes
    is. Catches: a mount of the release before whose every handle is
    refused after an update."""
    var id = ino_of(5, 1234)
    var before = _le(id, 8)
    before.extend(Span(_le(UInt64(EPOCH), 4)))
    assert_equal(ino_in(before, EPOCH), id)
    assert_equal(_failed(before, EPOCH ^ 1), NfsStatus.STALE.value)
    assert_equal(_failed(handle_of(id, EPOCH), EPOCH ^ 1), NfsStatus.STALE.value)
    assert_equal(_failed(handle_of(ROOT, EPOCH ^ 1), EPOCH), NfsStatus.STALE.value)


def test_a_handle_whose_spread_is_not_its_own_is_badhandle() raises:
    """A handle whose last byte changed, or that carries the tail of another
    inode's handle, is NFS3ERR_BADHANDLE, though its first twelve bytes are
    right. Catches: a handle read by its first bytes alone, which would let
    a damaged handle name a file."""
    var id = ino_of(3, 77)
    var changed = handle_of(id, EPOCH)
    changed[63] ^= 1
    assert_equal(_failed(changed, EPOCH), NfsStatus.BADHANDLE.value)
    var swapped = handle_of(id, EPOCH)
    var other = handle_of(ino_of(3, 78), EPOCH)
    for i in range(12, 64):
        swapped[i] = other[i]
    assert_equal(swapped == handle_of(id, EPOCH), False)
    assert_equal(_failed(swapped, EPOCH), NfsStatus.BADHANDLE.value)


def test_a_handle_of_another_length_is_badhandle() raises:
    """Handles of 0, 7, 8, 9, 11, 13, 16, 63 and 65 bytes are
    NFS3ERR_BADHANDLE, checked before the epoch. Catches: a short handle
    read past its end, or one of a wrong length called stale."""
    for length in [0, 7, 8, 9, 11, 13, 16, 63, 65]:
        var handle = List[UInt8](length=length, fill=UInt8(1))
        assert_equal(_failed(handle, EPOCH), NfsStatus.BADHANDLE.value, String(length, " bytes"))


def test_the_sums_of_the_handles_spread_over_thousands_of_values() raises:
    """The sums of the bytes of the handles of sixteen trees of 16384 entries
    each take more than 10000 values, none shared by more than 100 handles,
    where the twelve bytes alone sum to fewer than 1000 values, one shared
    by more than 1000. Catches: a spread that keeps the macOS client's
    chains of nodes long."""
    var spread = Dict[Int, Int]()
    var named = Dict[Int, Int]()
    for tree in range(1, 17):
        for index in range(16384):
            var handle = handle_of(ino_of(UInt64(tree), UInt32(index)), EPOCH)
            var all = _sum(handle, 64)
            var head = _sum(handle, 12)
            spread[all] = spread.get(all, 0) + 1
            named[head] = named.get(head, 0) + 1
    var most_spread = 0
    for count in spread.values():
        most_spread = max(most_spread, count)
    var most_named = 0
    for count in named.values():
        most_named = max(most_named, count)
    assert_true(len(spread) > 10_000, String(len(spread)))
    assert_true(most_spread <= 100, String(most_spread))
    assert_true(len(named) < 1000, String(len(named)))
    assert_true(most_named > 1000, String(most_named))


def test_the_epoch_is_the_fnv_hash_of_the_boot_identity_and_never_zero() raises:
    """`epoch_of` is FNV-1a over the identity's bytes: `aaaa-bbbb`
    0x5e1044f4, `cccc-dddd` 0x219973ac, `boot-7` 0x6d16908d, `boot-1`
    0x6716871b, `a` 0xe40c292c, the empty identity the offset basis
    0x811c9dc5; `3u25abs`, whose hash is 0, is 1, and `3u25abt`, one bit
    from it, its own hash 0x07000b05. Catches: an epoch that changes across
    releases within one boot, which would make every handle of a mount stale
    at an update, or an epoch of 0, the epoch of a table that has none."""
    assert_equal(epoch_of("aaaa-bbbb"), 0x5E1044F4)
    assert_equal(epoch_of("cccc-dddd"), 0x219973AC)
    assert_equal(epoch_of("boot-7"), 0x6D16908D)
    assert_equal(epoch_of("boot-1"), 0x6716871B)
    assert_equal(epoch_of("a"), 0xE40C292C)
    assert_equal(epoch_of(""), 0x811C9DC5)
    assert_equal(epoch_of("3u25abs"), 1)
    assert_equal(epoch_of("3u25abt"), 0x07000B05)


def test_the_epoch_follows_the_boot_identity_in_the_file() raises:
    """The identity is the file's, without its trailing newline: the same
    identity gives the same epoch, another another, and the program is not
    run. Catches: a newline hashed into the epoch, or a program run where
    the file answers."""
    var root = scratch("nfs-boot-file")
    var file = String(root, "/boot_id")
    write_file(file, bytes_of_text("aaaa-bbbb\n"), 0o644)
    var runner = FakeRunner()
    var source = BootSource(file, [String("/bin/false")])
    assert_equal(epoch(source, runner, 1000), epoch_of("aaaa-bbbb"))
    write_file(file, bytes_of_text("cccc-dddd\n"), 0o644)
    assert_equal(epoch(source, runner, 1000), epoch_of("cccc-dddd"))
    assert_equal(len(runner.calls()), 0)


def test_without_the_file_the_epoch_is_what_the_program_prints() raises:
    """With no file the identity is what the program prints, run within the
    limit given; the system's source is Linux's file, then `sysctl -n
    kern.bootsessionuuid`. Catches: a macOS boot, which has no such file,
    whose every handle is refused."""
    var runner = FakeRunner()
    runner.answer("/usr/bin/echo", True, stdout="boot-7")
    var source = BootSource(String(scratch("nfs-boot-none"), "/nothing"), [String("/usr/bin/echo"), String("boot-7")])
    assert_equal(epoch(source, runner, 1234), epoch_of("boot-7"))
    assert_equal(runner.limits()[0], 1234)
    var system = BootSource.system()
    assert_equal(system.file, "/proc/sys/kernel/random/boot_id")
    assert_equal(len(system.program), 3)
    assert_equal(system.program[0], "/usr/sbin/sysctl")
    assert_equal(system.program[1], "-n")
    assert_equal(system.program[2], "kern.bootsessionuuid")


def test_an_identity_that_cannot_be_read_says_why() raises:
    """An empty identity is `the identity of this boot: the boot's identity
    is empty`; a program that fails, or cannot be run, says so after the
    same words. Catches: an epoch made of nothing, the same on every boot,
    which would keep handles of a boot that is gone."""
    var nothing = String(scratch("nfs-boot-empty"), "/nothing")
    var runner = FakeRunner()
    runner.answer("/usr/bin/echo", True, stdout="  \n")
    try:
        _ = epoch(BootSource(nothing, [String("/usr/bin/echo")]), runner, 1000)
        raise Error("an empty identity was taken")
    except e:
        assert_equal(String(e), "the identity of this boot: the boot's identity is empty")
    runner.answer("/usr/sbin/sysctl", False, stderr="unknown oid\n")
    try:
        _ = epoch(BootSource(nothing, [String("/usr/sbin/sysctl"), String("-n"), String("x")]), runner, 1000)
        raise Error("a failed program was taken")
    except e:
        assert_equal(String(e), "the identity of this boot: /usr/sbin/sysctl -n x: unknown oid")
    runner.cannot_run("/usr/sbin/sysctl")
    try:
        _ = epoch(BootSource(nothing, [String("/usr/sbin/sysctl")]), runner, 1000)
        raise Error("a program that cannot run was taken")
    except e:
        assert_equal(String(e), "the identity of this boot: no such program")


def main() raises:
    test_a_handle_is_the_ino_the_epoch_and_the_spread()
    test_a_handle_of_the_release_before_names_the_same_inode()
    test_a_handle_whose_spread_is_not_its_own_is_badhandle()
    test_a_handle_of_another_length_is_badhandle()
    test_the_sums_of_the_handles_spread_over_thousands_of_values()
    test_the_epoch_is_the_fnv_hash_of_the_boot_identity_and_never_zero()
    test_the_epoch_follows_the_boot_identity_in_the_file()
    test_without_the_file_the_epoch_is_what_the_program_prints()
    test_an_identity_that_cannot_be_read_says_why()
