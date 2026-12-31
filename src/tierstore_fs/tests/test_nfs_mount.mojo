# =============================================================================
# test_nfs_mount.mojo: the mount of the NFS front's export, its commands run
# by a fake runner (the Rust release's crates/tierstore/src/server/treefs/nfs/
# mount_tests.rs and resolve_tests.rs, and the tests of `one_line` and of the
# `fs.nfs` settings). The mount point is a scratch folder, owned by the user
# the test runs as.
# =============================================================================

from std.os import makedirs
from std.os.path import realpath
from std.testing import assert_equal, assert_true

from libc.path_calls import lstat
from libc.process_calls import geteuid
from tierstore_config import Settings
from tierstore_trees import LinesSpeaker
from tierstore_trees.testing import scratch, write_file

from tierstore_fs.nfs_mount import Mounter, mounted_from, one_line, record_mount
from tierstore_fs.nfs_settings import NfsSettings
from tierstore_fs.nfs_testing import FakeRunner, joined_calls

comptime TestMounter = Mounter[FakeRunner, LinesSpeaker]

comptime _PORT: UInt16 = 12049
comptime _LINE = "vers=3,tcp,ro,rdirplus,locallocks,actimeo=3600,hard,intr,mutejukebox"


def _settings(
    mountpoint: String,
    user: Optional[String] = None,
    wait_ms: Int = 30_000,
    retry_ms: Int = 500,
    dead_ms: Int = 90_000,
    limit_ms: Int = 20_000,
) -> NfsSettings:
    return NfsSettings(
        mountpoint, String(mountpoint, ".run"), "127.0.0.1:12049", True, user, wait_ms, retry_ms, 64, 64, 20_000, dead_ms, limit_ms
    )


def _point(name: String) raises -> String:
    """A mount point of the user the test runs as."""
    var point = String(scratch(name), "/mnt")
    makedirs(point, exist_ok=True)
    return point^


def _mounter(runner: FakeRunner, speaker: LinesSpeaker, settings: NfsSettings, euid: UInt32) -> TestMounter:
    return TestMounter(runner.copy(), speaker.copy(), settings, euid)


def _owner(path: String) raises -> UInt32:
    return lstat(path).value().uid


def _refusal(mut mounter: TestMounter, host: String = "127.0.0.1") -> String:
    """What `mount` raises, or `mounted`."""
    try:
        mounter.mount(host, _PORT)
    except e:
        return String(e)
    return String("mounted")


def _unmount_said(mut mounter: TestMounter) -> String:
    try:
        mounter.unmount()
    except e:
        return String(e)
    return String("unmounted")


def _mounted_line(point: String) -> String:
    return String("127.0.0.1:/ on ", point, " (nfs, nodev, read-only)\n")


def test_the_mount_command_is_exactly_the_documented_options() raises:
    """The command is `/sbin/mount_nfs -o vers=3,tcp,ro,rdirplus,locallocks,
    actimeo=3600,hard,intr,mutejukebox,deadtimeout=90,port=P,mountport=P
    127.0.0.1:/ <point>`, its options exactly these twelve (no `soft`); a
    dead timeout of 125 s is `deadtimeout=125`, of 90.5 s `deadtimeout=91`;
    a mount with no mount user runs that command alone. Catches: a soft
    mount (a job reads an error during a restart), a mount without a dead
    timeout (a dead server hangs the Mac), or one at another port."""
    var point = _point("nfs-mount-options")
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var mounter = _mounter(runner, speaker, _settings(point), geteuid())
    var command = mounter.mount_command("127.0.0.1", _PORT)
    assert_equal(len(command), 5)
    assert_equal(command[0], "/sbin/mount_nfs")
    assert_equal(command[1], "-o")
    assert_equal(command[2], String(_LINE, ",deadtimeout=90,port=12049,mountport=12049"))
    assert_equal(command[3], "127.0.0.1:/")
    assert_equal(command[4], point)
    var options = command[2].split(",")
    assert_equal(len(options), 12)
    for option in options:
        assert_true(String(option) != "soft")
    var slow = _mounter(runner, speaker, _settings(point, dead_ms=125_000), geteuid())
    var slow_command = slow.mount_command("127.0.0.1", 1)
    assert_true(slow_command[2].find("deadtimeout=125,").or_else(-1) >= 0)
    var half = _mounter(runner, speaker, _settings(point, dead_ms=90_500), geteuid())
    var half_command = half.mount_command("127.0.0.1", 1)
    assert_true(half_command[2].find("deadtimeout=91,").or_else(-1) >= 0)
    mounter.mount("127.0.0.1", 4321)
    var calls = joined_calls(runner.calls())
    assert_equal(len(calls), 1)
    assert_equal(calls[0], String("/sbin/mount_nfs -o ", _LINE, ",deadtimeout=90,port=4321,mountport=4321 127.0.0.1:/ ", point))


def test_a_mount_as_another_user_goes_through_sudo_only_for_root() raises:
    """With `mount_user` builder, root runs a command as `sudo -n -u builder
    -- <command>`; a process that is that user runs it as it is; so does a
    process with no mount user; a process of uid 9 for a builder of uid 501
    is refused, saying who is who. `id -u builder` is asked once. Catches: a
    mount made as root that the jobs' user cannot read, or one a
    non-root process tries as another user."""
    var point = _point("nfs-mount-user")
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var root = _mounter(runner, speaker, _settings(point, user=String("builder")), 0)
    runner.answer("/usr/bin/id", True, stdout="501\n")
    assert_equal(root.user_id(), 501)
    assert_equal(root.user_id(), 501)
    assert_equal(len(runner.calls()), 1)
    assert_equal(joined_calls(runner.calls())[0], "/usr/bin/id -u builder")
    var argv: List[String] = [String("/sbin/umount"), String("/x")]
    var through = root.as_user(501, argv.copy())
    assert_equal(len(through), 7)
    var shown = String()
    for i in range(len(through)):
        if i > 0:
            shown += " "
        shown += through[i]
    assert_equal(shown, "/usr/bin/sudo -n -u builder -- /sbin/umount /x")
    assert_equal(len(root.as_user(0, argv.copy())), 2)
    var plain = _mounter(runner, speaker, _settings(point), 0)
    assert_equal(len(plain.as_user(501, argv.copy())), 2)
    var other = _mounter(runner, speaker, _settings(point, user=String("builder")), 9)
    try:
        _ = other.as_user(501, argv.copy())
        raise Error("a process of uid 9 ran as builder")
    except e:
        assert_equal(
            String(e),
            "this process is uid 9 and fs.nfs.mount_user builder is uid 501: only root runs a mount as another user",
        )


def test_a_mount_user_the_machine_lacks_is_refused() raises:
    """`id -u ghost` that fails is `fs.nfs.mount_user ghost: <its stderr>`;
    a number with a failure is refused with its stderr; an answer that is no
    number is refused, saying what it printed; an `id` that cannot be run is `running /usr/bin/id
    -u ghost: ...`; one killed at its limit says so. Catches: a mount made
    as the wrong user, or a start that goes on without knowing the user."""
    var point = _point("nfs-mount-ghost")
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var cases = [
        (False, String(""), String("id: ghost: no such user\n"), False, String("fs.nfs.mount_user ghost: id: ghost: no such user")),
        (False, String("501\n"), String("boom\n"), False, String("fs.nfs.mount_user ghost: boom")),
        (True, String("ghost\n"), String(""), False, String('fs.nfs.mount_user ghost: id printed "ghost", not a user id')),
        (False, String(""), String(""), True, String("fs.nfs.mount_user ghost: did not end in 20000ms and was killed")),
    ]
    for i in range(len(cases)):
        var mounter = _mounter(runner, speaker, _settings(point, user=String("ghost")), 0)
        runner.answer("/usr/bin/id", cases[i][0], stdout=cases[i][1], stderr=cases[i][2], timed_out=cases[i][3])
        try:
            _ = mounter.user_id()
            raise Error("ghost was taken")
        except e:
            assert_equal(String(e), cases[i][4], String("case ", i))
    runner.cannot_run("/usr/bin/id")
    var unrunnable = _mounter(runner, speaker, _settings(point, user=String("ghost")), 0)
    try:
        _ = unrunnable.user_id()
        raise Error("ghost was taken")
    except e:
        assert_equal(String(e), "running /usr/bin/id -u ghost: no such program")


def test_a_mount_point_of_another_owner_is_refused_before_mount_nfs_runs() raises:
    """A mount point owned by another uid than the mount user's is refused,
    `fs.mountpoint <point> is owned by uid <owner>, not by the mount user
    (uid <user>); give it to that user`, and `mount_nfs` is not run; a
    mount point that is not there is `running stat <point>: ...`. Catches:
    a mount the mount user's jobs cannot see, made over a point it does not
    own."""
    var point = _point("nfs-mount-owner")
    var owner = _owner(point)
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var mounter = _mounter(runner, speaker, _settings(point), owner + 1)
    assert_equal(
        _refusal(mounter),
        String("fs.mountpoint ", point, " is owned by uid ", owner, ", not by the mount user (uid ", owner + 1, "); give it to that user"),
    )
    assert_equal(len(runner.calls()), 0)
    var missing = String(point, "/nothing")
    var nowhere = _mounter(runner, speaker, _settings(missing), owner)
    assert_equal(_refusal(nowhere), String("running stat ", missing, ": no such file or directory"))
    assert_equal(len(runner.calls()), 0)


def test_a_refused_mount_is_tried_again_until_it_succeeds_then_stops() raises:
    """With a wait of 3 s and a retry of 1 s, a mount refused twice runs a
    third time after two pauses of 1 s and succeeds; refused three times it
    is `mounting <point> did not succeed in 3 tries: <what the last said>`;
    killed at its limit three times it says that; a wait shorter than the
    retry still tries once, and a refusal said on stdout alone is said. Catches: a start that gives up while the
    server is still coming up, or one that never stops trying."""
    var point = _point("nfs-mount-retry")
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var mounter = _mounter(runner, speaker, _settings(point, wait_ms=3000, retry_ms=1000), geteuid())
    runner.answer("/sbin/mount_nfs", False, stderr="mount_nfs: can't mount: Connection refused\n")
    runner.answer("/sbin/mount_nfs", False, stderr="mount_nfs: can't mount: Connection refused\n")
    mounter.mount("127.0.0.1", _PORT)
    assert_equal(len(runner.calls()), 3)
    var pauses = runner.pauses()
    assert_equal(len(pauses), 2)
    assert_equal(pauses[0], 1000)
    assert_equal(pauses[1], 1000)
    for _ in range(3):
        runner.answer("/sbin/mount_nfs", False, stderr="mount_nfs: can't mount: Connection refused\n")
    assert_equal(
        _refusal(mounter),
        String("mounting ", point, " did not succeed in 3 tries: mount_nfs: can't mount: Connection refused"),
    )
    for _ in range(3):
        runner.answer("/sbin/mount_nfs", False, timed_out=True)
    assert_equal(
        _refusal(mounter),
        String("mounting ", point, " did not succeed in 3 tries: did not end in 20000ms and was killed"),
    )
    var once_runner = FakeRunner()
    var once = _mounter(once_runner, speaker, _settings(point, wait_ms=1000, retry_ms=60_000), geteuid())
    once_runner.answer("/sbin/mount_nfs", False, stdout="refused on stdout\n")
    assert_equal(_refusal(once), String("mounting ", point, " did not succeed in 1 tries: refused on stdout"))
    assert_equal(len(once_runner.calls()), 1)


def test_an_unmount_lists_the_mounts_then_runs_umount() raises:
    """With the export listed at the mount point, an unmount runs `mount`
    then `umount <point>`, and says `tierstore fs: /sbin/umount <point>:
    unmounted`; with nothing listed it runs only the listing and says
    `nothing is mounted at <point>`. Catches: an umount of a point that
    holds no mount, or a mount left behind at a stop."""
    var point = _point("nfs-unmount")
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var mounter = _mounter(runner, speaker, _settings(point), geteuid())
    runner.answer("/sbin/mount", True, stdout=_mounted_line(point))
    mounter.unmount()
    var calls = joined_calls(runner.calls())
    assert_equal(len(calls), 2)
    assert_equal(calls[0], "/sbin/mount")
    assert_equal(calls[1], String("/sbin/umount ", point))
    var lines = speaker.err_lines()
    assert_equal(lines[len(lines) - 1], String("tierstore fs: /sbin/umount ", point, ": unmounted"))
    mounter.unmount()
    assert_equal(len(runner.calls()), 3)
    lines = speaker.err_lines()
    assert_equal(lines[len(lines) - 1], String("tierstore fs: nothing is mounted at ", point))


def test_an_unmount_umount_refuses_is_forced_by_diskutil_with_one_warning() raises:
    """An umount that fails (`Resource busy`) is followed by `diskutil
    unmount force <point>`; its success unmounts, each step is said, and
    one warning says umount failed and what forced it; as root with a mount
    user, diskutil runs through sudo too. Catches: a busy mount that a stop
    leaves behind, so the next start mounts over it."""
    var point = _point("nfs-unmount-forced")
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var mounter = _mounter(runner, speaker, _settings(point), geteuid())
    runner.answer("/sbin/mount", True, stdout=_mounted_line(point))
    runner.answer("/sbin/umount", False, stderr=String("umount: unmount(", point, "): Resource busy\n"))
    mounter.unmount()
    var calls = joined_calls(runner.calls())
    assert_equal(len(calls), 3)
    assert_equal(calls[2], String("/usr/sbin/diskutil unmount force ", point))
    var lines = speaker.err_lines()
    assert_equal(len(lines), 3)
    assert_equal(lines[0], String("tierstore fs: /sbin/umount ", point, ": umount: unmount(", point, "): Resource busy"))
    assert_equal(lines[1], String("tierstore fs: /usr/sbin/diskutil unmount force ", point, ": unmounted"))
    assert_equal(
        lines[2],
        String(
            "tierstore fs: umount of ",
            point,
            " failed (umount: unmount(",
            point,
            "): Resource busy); unmounted by diskutil unmount force, so what still reads the mount gets an error, not a wait",
        ),
    )
    var as_root = FakeRunner()
    var root = _mounter(as_root, speaker, _settings(point, user=String("builder")), 0)
    as_root.answer("/usr/bin/id", True, stdout="501\n")
    as_root.answer("/sbin/mount", True, stdout=_mounted_line(point))
    as_root.answer("/usr/bin/sudo", False, stderr="busy")
    root.unmount()
    var rooted = joined_calls(as_root.calls())
    assert_equal(len(rooted), 4)
    assert_equal(rooted[3], String("/usr/bin/sudo -n -u builder -- /usr/sbin/diskutil unmount force ", point))


def test_when_both_steps_fail_the_unmount_says_so_and_the_leave_tries_again() raises:
    """When umount and diskutil both fail, the unmount is `unmounting
    <point>: <umount's words>; diskutil unmount force: <diskutil's words>`;
    `unmount_or_retry` says it goes on serving and tries again in 10 s,
    pausing 10 s each time, until a round unmounts. Catches: a stop that
    gives up and closes the socket under a live mount, which would hang
    every reader of it."""
    var point = _point("nfs-unmount-fails")
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var mounter = _mounter(runner, speaker, _settings(point), geteuid())
    var umount_said = String("umount: unmount(", point, "): Operation not permitted")
    var diskutil_said = String("Unmount failed for ", point)
    runner.answer("/sbin/mount", True, stdout=_mounted_line(point))
    runner.answer("/sbin/umount", False, stderr=umount_said)
    runner.answer("/usr/sbin/diskutil", False, stderr=diskutil_said)
    var said = _unmount_said(mounter)
    assert_equal(said, String("unmounting ", point, ": ", umount_said, "; diskutil unmount force: ", diskutil_said))
    var leave = FakeRunner()
    var leave_speaker = LinesSpeaker()
    var leaving = _mounter(leave, leave_speaker, _settings(point), geteuid())
    for _ in range(2):
        leave.answer("/sbin/mount", True, stdout=_mounted_line(point))
        leave.answer("/sbin/umount", False, stderr=umount_said)
        leave.answer("/usr/sbin/diskutil", False, stderr=diskutil_said)
    leave.answer("/sbin/mount", True, stdout=_mounted_line(point))
    leaving.unmount_or_retry()
    var pauses = leave.pauses()
    assert_equal(len(pauses), 2)
    assert_equal(pauses[0], 10_000)
    assert_equal(pauses[1], 10_000)
    assert_equal(len(leave.calls()), 3 + 3 + 2)
    var errors = 0
    for line in leave_speaker.err_lines():
        if line.endswith("; the process goes on serving the mount and tries again in 10s"):
            errors += 1
            assert_equal(line, String("tierstore fs: ", said, "; the process goes on serving the mount and tries again in 10s"))
    assert_equal(errors, 2)


def test_a_step_that_cannot_be_run_is_a_failed_step_and_the_next_runs() raises:
    """An umount that cannot be run is a failed step: diskutil runs next, and
    when it cannot be run either the unmount says both. Catches: a stop that
    ends at the first program missing from the machine."""
    var point = _point("nfs-unmount-unrunnable")
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var mounter = _mounter(runner, speaker, _settings(point), geteuid())
    runner.answer("/sbin/mount", True, stdout=_mounted_line(point))
    runner.cannot_run("/sbin/umount")
    runner.cannot_run("/usr/sbin/diskutil")
    assert_equal(
        _unmount_said(mounter),
        String(
            "unmounting ",
            point,
            ": running /sbin/umount ",
            point,
            ": no such program; diskutil unmount force: running /usr/sbin/diskutil unmount force ",
            point,
            ": no such program",
        ),
    )


def test_a_listing_that_times_out_is_an_error_and_the_unmount_tries_all_the_same() raises:
    """A listing killed at its limit is `running /sbin/mount: did not end in
    20000ms and was killed`, and one that cannot be run says so; an unmount
    after such a listing says it unmounts all the same, and runs umount.
    Catches: a stop that leaves a mount because the listing hung."""
    var point = _point("nfs-listing-timeout")
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var mounter = _mounter(runner, speaker, _settings(point), geteuid())
    runner.answer("/sbin/mount", False, timed_out=True)
    try:
        _ = mounter.is_mounted()
        raise Error("a listing that timed out was read")
    except e:
        assert_equal(String(e), "running /sbin/mount: did not end in 20000ms and was killed")
    runner.answer("/sbin/mount", False, timed_out=True)
    mounter.unmount()
    var calls = joined_calls(runner.calls())
    assert_equal(len(calls), 3)
    assert_equal(calls[2], String("/sbin/umount ", point))
    assert_equal(
        speaker.err_lines()[0],
        String("tierstore fs: running /sbin/mount: did not end in 20000ms and was killed; unmounting ", point, " all the same"),
    )
    runner.cannot_run("/sbin/mount")
    try:
        _ = mounter.is_mounted()
        raise Error("a listing that cannot run was read")
    except e:
        assert_equal(String(e), "running /sbin/mount: no such program")


def test_a_mount_at_the_mount_point_is_found_in_the_listing_and_no_other() raises:
    """The export is found in the listing by the mount point as written, and
    by the path it resolves to (`<root>/./mnt` listed as `<root>/mnt`); a
    line of `/` is not, nor one of the point with `2` after it; a point that
    is not there is compared as written. Catches: a mount of a point whose
    name another begins with taken for this one, or a mount missed because
    the system lists the resolved path."""
    var root = scratch("nfs-listing")
    var point = String(root, "/mnt")
    makedirs(point, exist_ok=True)
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var mounter = _mounter(runner, speaker, _settings(point), geteuid())
    runner.answer("/sbin/mount", True, stdout=String("/dev/disk1s1 on / (apfs, local)\n", _mounted_line(point)))
    assert_true(mounter.is_mounted())
    runner.answer("/sbin/mount", True, stdout=String("/dev/disk1s1 on / (apfs, local)\n"))
    assert_true(not mounter.is_mounted())
    runner.answer("/sbin/mount", True, stdout=_mounted_line(String(point, "2")))
    assert_true(not mounter.is_mounted())
    var dotted = _mounter(runner, speaker, _settings(String(root, "/./mnt")), geteuid())
    runner.answer("/sbin/mount", True, stdout=_mounted_line(realpath(point)))
    assert_true(dotted.is_mounted(), "found by the resolved path")
    var absent = String(root, "/./absent")
    var later = _mounter(runner, speaker, _settings(absent), geteuid())
    runner.answer("/sbin/mount", True, stdout=_mounted_line(absent))
    assert_true(later.is_mounted(), "compared as written")


def test_every_command_runs_within_the_unmount_wait() raises:
    """With an unmount wait of 7 s, `mount_nfs`, the listing, umount and
    diskutil each run within 7000 ms. Catches: a command of the mount that
    can hang a start or a stop without end."""
    var point = _point("nfs-limits")
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var mounter = _mounter(runner, speaker, _settings(point, limit_ms=7000), geteuid())
    mounter.mount("127.0.0.1", _PORT)
    runner.answer("/sbin/mount", True, stdout=_mounted_line(point))
    runner.answer("/sbin/umount", False, stderr="busy")
    mounter.unmount()
    var programs = runner.programs()
    assert_equal(len(programs), 4)
    assert_equal(programs[0], "/sbin/mount_nfs")
    assert_equal(programs[1], "/sbin/mount")
    assert_equal(programs[2], "/sbin/umount")
    assert_equal(programs[3], "/usr/sbin/diskutil")
    for limit in runner.limits():
        assert_equal(limit, 7000)


def test_the_address_of_a_mount_is_noted_and_read() raises:
    """`record_mount` writes the address in `nfs-mounted` of the runtime
    folder and `mounted_from` reads it back; a folder with none gives none;
    one whose folder is a file says `writing the address of the mount: `.
    Catches: a restart that cannot tell its own mount from another's."""
    var dir = scratch("nfs-record")
    record_mount(dir, "127.0.0.1:12049")
    assert_equal(mounted_from(dir).value(), "127.0.0.1:12049")
    assert_true(not mounted_from(String(dir, "/none")))
    var not_a_folder = String(dir, "/a-file")
    write_file(not_a_folder, List[UInt8](), 0o644)
    var refused = String()
    try:
        record_mount(not_a_folder, "127.0.0.1:1")
    except e:
        refused = String(e)
    assert_true(refused.startswith("writing the address of the mount: "), refused)


def test_one_line_joins_the_lines_that_say_something() raises:
    """`one_line` trims each line, drops the empty ones and joins the rest
    with `; `. Catches: a refusal of mount_nfs over several lines that
    breaks the line it is said in."""
    assert_equal(one_line("mount_nfs: can't mount\n\n  / from x  \nbusy\n"), "mount_nfs: can't mount; / from x; busy")
    assert_equal(one_line("one"), "one")
    assert_equal(one_line(""), "")


def test_the_nfs_settings_are_read_from_the_node_file() raises:
    """`NfsSettings.of` reads the mount point, the runtime folder and every
    `fs.nfs` key src/tierstore_config put; a mount user not given is none.
    Catches: a setting of the node file the front does not follow."""
    var settings = Settings()
    settings.put("fs.mountpoint", "/Volumes/tierstore")
    settings.put("fs.runtime_dir", "/var/run/tierstore")
    settings.put("fs.nfs.listen", "127.0.0.2:9999")
    settings.put_flag("fs.nfs.mount", False)
    settings.put_number("fs.nfs.mount_wait", 120_000)
    settings.put_number("fs.nfs.mount_retry", 1000)
    settings.put_number("fs.nfs.fd_cache_shards", 8)
    settings.put_number("fs.nfs.fd_cache_per_shard", 9)
    settings.put_number("fs.nfs.jukebox_after", 750)
    settings.put_number("fs.nfs.dead_timeout", 90_000)
    settings.put_number("fs.nfs.unmount_wait", 5000)
    var got = NfsSettings.of(settings)
    assert_equal(got.mountpoint, "/Volumes/tierstore")
    assert_equal(got.runtime_dir, "/var/run/tierstore")
    assert_equal(got.listen, "127.0.0.2:9999")
    assert_true(not got.mount)
    assert_true(not got.mount_user)
    assert_equal(got.mount_wait_ms, 120_000)
    assert_equal(got.mount_retry_ms, 1000)
    assert_equal(got.fd_cache_shards, 8)
    assert_equal(got.fd_cache_per_shard, 9)
    assert_equal(got.jukebox_after_ms, 750)
    assert_equal(got.dead_timeout_ms, 90_000)
    assert_equal(got.unmount_wait_ms, 5000)
    settings.put("fs.nfs.mount_user", "build.user-1")
    assert_equal(NfsSettings.of(settings).mount_user.value(), "build.user-1")


def main() raises:
    test_the_mount_command_is_exactly_the_documented_options()
    test_a_mount_as_another_user_goes_through_sudo_only_for_root()
    test_a_mount_user_the_machine_lacks_is_refused()
    test_a_mount_point_of_another_owner_is_refused_before_mount_nfs_runs()
    test_a_refused_mount_is_tried_again_until_it_succeeds_then_stops()
    test_an_unmount_lists_the_mounts_then_runs_umount()
    test_an_unmount_umount_refuses_is_forced_by_diskutil_with_one_warning()
    test_when_both_steps_fail_the_unmount_says_so_and_the_leave_tries_again()
    test_a_step_that_cannot_be_run_is_a_failed_step_and_the_next_runs()
    test_a_listing_that_times_out_is_an_error_and_the_unmount_tries_all_the_same()
    test_a_mount_at_the_mount_point_is_found_in_the_listing_and_no_other()
    test_every_command_runs_within_the_unmount_wait()
    test_the_address_of_a_mount_is_noted_and_read()
    test_one_line_joins_the_lines_that_say_something()
    test_the_nfs_settings_are_read_from_the_node_file()
