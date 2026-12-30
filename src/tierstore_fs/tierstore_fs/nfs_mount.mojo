# =============================================================================
# nfs_mount.mojo: the mount of the NFS front's export on macOS (the Rust
# release's crates/tierstore/src/server/treefs/nfs/mount.rs).
#
# Every command runs through a `Runner`, within `fs.nfs.unmount_wait`: the
# system's (`SystemRunner`, komira's `supervisor`, which kills a command at
# its limit with its whole process group) or a test's.
#
# The mount (`Mounter.mount`): `mount_nfs -o vers=3,tcp,ro,rdirplus,
# locallocks,actimeo=3600,hard,intr,mutejukebox,deadtimeout=<s>,port=<p>,
# mountport=<p> <host>:/ <mount point>`. A hard mount, so a client waits for
# a server that restarts, which `deadtimeout` (fs.nfs.dead_timeout, whole
# seconds rounded up) ends when it never comes back; `mutejukebox` keeps the
# client quiet about NFS3ERR_JUKEBOX; `locallocks` since the server has no
# lock manager. It is made as `fs.nfs.mount_user` (the process's own user
# when it is not given), through `sudo -n -u <user> --` when the process is
# root; another user than root cannot mount as someone else, and is refused.
# The mount point must be the mount user's. A refused mount is tried again
# every `fs.nfs.mount_retry` for `fs.nfs.mount_wait`.
#
# The unmount (`Mounter.unmount`): nothing is done when the listing of the
# mounts (`/sbin/mount`) has nothing at the mount point; otherwise
# `umount <point>`, then `diskutil unmount force <point>`, each as the mount
# user, each step said in a line, and an unmount that needed force said once
# more as a warning. The Rust release has a third step, its own unmount(2)
# with MNT_FORCE; komira's libc offers no unmount(2) on macOS, so this front
# stops at the second, and an unmount neither step made is an error that
# says what both said. `unmount_or_retry` tries again every ten seconds,
# while the front still serves, until it unmounts.
#
# The address the export was mounted from is noted in
# `fs.runtime_dir/nfs-mounted` (`record_mount`, `mounted_from`).
#
# Not here: the watch of the mount, which mounts it again when it is gone and
# sets aside a busy mount point, and the hand-over of the mount to the next
# image, which come with the process (docs/design/mojo-tierstore.md, steps
# T19 and T20).
# =============================================================================

from std.os.path import realpath
from std.time import sleep

from libc.path_calls import lstat
from supervisor import ChildSpec, run_with_timeout
from tierstore_trees import Speaker

from .nfs_settings import NfsSettings

comptime MOUNT_NFS = "/sbin/mount_nfs"
comptime UMOUNT = "/sbin/umount"
comptime DISKUTIL = "/usr/sbin/diskutil"
comptime MOUNT = "/sbin/mount"
comptime ID = "/usr/bin/id"
comptime SUDO = "/usr/bin/sudo"

comptime OPTIONS = "vers=3,tcp,ro,rdirplus,locallocks,actimeo=3600,hard,intr,mutejukebox"
"""The options of the mount before its dead timeout and ports."""

comptime MOUNTED = "nfs-mounted"
"""The file of `fs.runtime_dir` the address of the mount is noted in."""

comptime LEAVE_RETRY_MS = 10_000
"""How long `unmount_or_retry` waits before it tries again."""

comptime MAX_OUTPUT = 1 << 20
"""The most bytes of each stream of a command that are kept."""


@fieldwise_init
struct Ran(Copyable, Movable):
    """What a command did: whether it succeeded, what it printed, and
    whether it was killed at its limit."""

    var success: Bool
    var stdout: String
    var stderr: String
    var timed_out: Bool

    def said(self, limit_ms: Int) -> String:
        """What it said: that it was killed at `limit_ms`, else its stderr,
        else its stdout, trimmed."""
        if self.timed_out:
            return String("did not end in ", limit_ms, "ms and was killed")
        var error = String(self.stderr.strip())
        if error.byte_length() > 0:
            return error^
        return String(self.stdout.strip())


trait Runner(Deinitable, Movable):
    """Where the commands of the mount run."""

    def run(mut self, argv: List[String], limit_ms: Int) raises -> Ran:
        """Runs `argv` to its end, killed at `limit_ms`. Raises when the
        program cannot be run."""
        ...

    def pause(mut self, ms: Int):
        """Waits `ms` milliseconds."""
        ...


struct SystemRunner(Runner):
    """The system's: a command is started by komira's `supervisor`."""

    def __init__(out self):
        pass

    def run(mut self, argv: List[String], limit_ms: Int) raises -> Ran:
        if len(argv) == 0:
            raise Error("no program to run")
        var spec = ChildSpec(argv[0])
        for i in range(1, len(argv)):
            spec.with_arg(argv[i])
        var out = run_with_timeout(spec^, limit_ms, MAX_OUTPUT)
        var success = not out.timed_out and out.exit.exit_code == 0
        return Ran(success, out.stdout.copy(), out.stderr.copy(), out.timed_out)

    def pause(mut self, ms: Int):
        sleep(Float64(ms) / 1000.0)


def joined(argv: List[String]) -> String:
    """`argv` as a line: its words joined by spaces."""
    var out = String()
    for i in range(len(argv)):
        if i > 0:
            out += " "
        out += argv[i]
    return out^


def one_line(text: String) -> String:
    """`text` on one line: its lines trimmed, the empty ones dropped, joined
    by `; `."""
    var out = String()
    for line in text.split("\n"):
        var kept = String(line.strip())
        if kept.byte_length() == 0:
            continue
        if out.byte_length() > 0:
            out += "; "
        out += kept
    return out^


struct Mounter[R: Runner, S: Speaker](Movable):
    """The mount of the export at the mount point (the module header)."""

    var runner: Self.R
    var speaker: Self.S
    var mountpoint: String
    var user: Optional[String]
    var euid: UInt32
    var tries: Int
    var retry_ms: Int
    var limit_ms: Int
    var dead_after_s: Int
    var _uid: Optional[UInt32]
    var _real: Optional[String]

    def __init__(out self, var runner: Self.R, var speaker: Self.S, settings: NfsSettings, euid: UInt32):
        """The mount of `settings`, by a process of the user `euid`."""
        self.runner = runner^
        self.speaker = speaker^
        self.mountpoint = settings.mountpoint.copy()
        self.user = settings.mount_user.copy()
        self.euid = euid
        self.tries = max(1, settings.mount_wait_ms // max(1, settings.mount_retry_ms))
        self.retry_ms = settings.mount_retry_ms
        self.limit_ms = settings.unmount_wait_ms
        self.dead_after_s = (settings.dead_timeout_ms + 999) // 1000
        self._uid = None
        self._real = None

    def _said(self, ran: Ran) -> String:
        return ran.said(self.limit_ms)

    def _run(mut self, argv: List[String]) raises -> Ran:
        """Runs `argv` within the limit; `running <argv>: <why>` when it
        cannot be run."""
        try:
            return self.runner.run(argv, self.limit_ms)
        except e:
            raise Error(String("running ", joined(argv), ": ", e))

    def mount_command(self, host: String, port: UInt16) -> List[String]:
        """The command that mounts the export served at `host` and `port`."""
        var options = String(OPTIONS, ",deadtimeout=", self.dead_after_s, ",port=", port, ",mountport=", port)
        return [String(MOUNT_NFS), String("-o"), options^, String(host, ":/"), self.mountpoint.copy()]

    def user_id(mut self) raises -> UInt32:
        """The user id of the mount user: the process's when no user is
        named, asked of `id -u` once otherwise. Raises
        `fs.nfs.mount_user <user>: <why>` for a user the machine lacks."""
        if not self.user:
            return self.euid
        if self._uid:
            return self._uid.value()
        var user = self.user.value().copy()
        var ran = self._run([String(ID), String("-u"), user.copy()])
        var text = String(ran.stdout.strip())
        var number = Optional[UInt32](None)
        var bytes = text.as_bytes()
        if len(bytes) > 0 and len(bytes) <= 10:
            var value = UInt64(0)
            var digits = True
            for b in bytes:
                if b < 48 or b > 57:
                    digits = False
                else:
                    value = value * 10 + UInt64(b - 48)
            if digits and value <= UInt64(UInt32.MAX):
                number = UInt32(value)
        if ran.success and number:
            self._uid = number
            return number.value()
        var said = self._said(ran) if ran.timed_out else String(ran.stderr.strip())
        if ran.success:
            said = String('id printed "', text, '", not a user id')
        raise Error(String("fs.nfs.mount_user ", user, ": ", said))

    def as_user(self, uid: UInt32, var argv: List[String]) raises -> List[String]:
        """`argv` run as the mount user: as it is where the process is that
        user, through `sudo` where the process is root, refused
        otherwise."""
        if not self.user or uid == self.euid:
            return argv^
        if self.euid != 0:
            raise Error(
                String(
                    "this process is uid ",
                    self.euid,
                    " and fs.nfs.mount_user ",
                    self.user.value(),
                    " is uid ",
                    uid,
                    ": only root runs a mount as another user",
                )
            )
        var out: List[String] = [String(SUDO), String("-n"), String("-u"), self.user.value().copy(), String("--")]
        out.extend(argv^)
        return out^

    def mount(mut self, host: String, port: UInt16) raises:
        """Mounts the export served at `host` and `port`, as the mount user,
        tried `tries` times `retry_ms` apart. Raises for a mount user the
        machine lacks, a mount point that is not that user's, a command that
        cannot be run, and `mounting <point> did not succeed in <n> tries:
        <what the last said>`."""
        var uid = self.user_id()
        var stat = lstat(self.mountpoint)
        if not stat:
            raise Error(String("running stat ", self.mountpoint, ": no such file or directory"))
        var owner = stat.value().uid
        if owner != uid:
            raise Error(
                String(
                    "fs.mountpoint ",
                    self.mountpoint,
                    " is owned by uid ",
                    owner,
                    ", not by the mount user (uid ",
                    uid,
                    "); give it to that user",
                )
            )
        var command = self.as_user(uid, self.mount_command(host, port))
        var said = String()
        for attempt in range(self.tries):
            if attempt > 0:
                self.runner.pause(self.retry_ms)
            var ran = self._run(command)
            if ran.success:
                return
            said = self._said(ran)
        raise Error(String("mounting ", self.mountpoint, " did not succeed in ", self.tries, " tries: ", said))

    def line_at_point(mut self) raises -> Optional[String]:
        """The line of the listing of the mounts at the mount point (as
        written, or as it resolved once it was there), if there is one."""
        var listing = self._run([String(MOUNT)])
        if listing.timed_out:
            raise Error(String("running ", MOUNT, ": ", self._said(listing)))
        var real = self.mountpoint.copy()
        if self._real:
            real = self._real.value().copy()
        else:
            try:
                real = realpath(self.mountpoint)
                self._real = real.copy()
            except:
                pass  # not there yet: compared as written, resolved at the next look
        var as_written = String(" on ", self.mountpoint, " (")
        var resolved = String(" on ", real, " (")
        for line in listing.stdout.split("\n"):
            var text = String(line)
            if as_written in text or resolved in text:
                return text^
        return None

    def is_mounted(mut self) raises -> Bool:
        """Whether something is mounted at the mount point."""
        return Bool(self.line_at_point())

    def _step(mut self, uid: UInt32, var argv: List[String]) raises -> Optional[String]:
        """Runs one step of an unmount as the mount user: none when it
        unmounted, what it said otherwise; each said in a line."""
        var command = self.as_user(uid, argv^)
        var shown = joined(command)
        var said = Optional[String](None)
        try:
            var ran = self._run(command)
            if not ran.success:
                said = self._said(ran)
        except e:
            said = String(e)
        if said:
            self.speaker.print_err(String("tierstore fs: ", shown, ": ", said.value()))
        else:
            self.speaker.print_err(String("tierstore fs: ", shown, ": unmounted"))
        return said^

    def unmount(mut self) raises:
        """Unmounts the mount point (the module header). Raises
        `unmounting <point>: <what umount said>; diskutil unmount force:
        <what it said>` when neither step unmounted."""
        var path = self.mountpoint.copy()
        try:
            if not self.is_mounted():
                self.speaker.print_err(String("tierstore fs: nothing is mounted at ", path))
                return
        except e:
            self.speaker.print_err(String("tierstore fs: ", e, "; unmounting ", path, " all the same"))
        var uid = self.user_id()
        var plain = self._step(uid, [String(UMOUNT), path.copy()])
        if not plain:
            return
        var forced = self._step(uid, [String(DISKUTIL), String("unmount"), String("force"), path.copy()])
        if not forced:
            self.speaker.print_err(
                String(
                    "tierstore fs: umount of ",
                    path,
                    " failed (",
                    plain.value(),
                    "); unmounted by diskutil unmount force, so what still reads the mount gets an error, not a wait",
                )
            )
            return
        raise Error(String("unmounting ", path, ": ", plain.value(), "; diskutil unmount force: ", forced.value()))

    def unmount_or_retry(mut self):
        """Unmounts, and tries again every `LEAVE_RETRY_MS` until it has."""
        while True:
            try:
                self.unmount()
                return
            except e:
                self.speaker.print_err(
                    String("tierstore fs: ", e, "; the process goes on serving the mount and tries again in 10s")
                )
            self.runner.pause(LEAVE_RETRY_MS)


def record_mount(runtime_dir: String, address: String) raises:
    """Notes in `runtime_dir` the address the export was just mounted from,
    for the next start in this boot."""
    try:
        with open(String(runtime_dir, "/", MOUNTED), "w") as file:
            file.write(address)
    except e:
        raise Error(String("writing the address of the mount: ", e))


def mounted_from(runtime_dir: String) -> Optional[String]:
    """The address the mount at the mount point was made from, as
    `record_mount` noted it; none when it cannot be read."""
    try:
        with open(String(runtime_dir, "/", MOUNTED), "r") as file:
            return String(file.read().strip())
    except:
        return None
