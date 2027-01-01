# =============================================================================
# runner.mojo: running a program: the argument vector, the user and group it
# runs as, and a time limit (the Rust release's
# crates/tierstore/src/server/update_hook/machine/runner.rs).
#
# The ports of the real machine run programs only through a `Runner`, an
# argument vector and never a shell, so that a test gives them a fake. The real
# runner, `SystemRunner`, starts the program as the leader of a process group of
# its own, with no input (an empty one), an environment of its own (a fixed
# `PATH` and `LC_ALL=C`, so that the words of its messages do not depend on the
# host's locale), and, when the call says so, as another user and group. The
# group is killed, and the child reaped, on a timeout and when the child has
# ended (what it left running goes too), and at most 1 MiB of each of its output
# streams is kept; the rest is read and dropped, so that a program that writes
# more than a pipe holds is never stuck.
#
# The program is run by the path it is given (no search of a `PATH`). Nothing
# here reads an environment variable.
# =============================================================================

from std.collections import Optional

from clock import now_ns
from supervisor import ChildSpec, ExitInfo, SIGKILL
from supervisor.launch import ChildIds, ChildStdio, Launch, LaunchedChild
from supervisor.proc_ffi import (
    proc_close,
    proc_kill_group,
    proc_pipe,
    proc_read_avail,
    proc_reap,
    proc_set_nonblocking,
    proc_wait_readable,
)

comptime MAX_OUTPUT = 1048576
"""The most of each of a program's output streams that is kept: 1 MiB."""
comptime STDERR_SHOWN = 300
"""The most characters of a program's standard error that go into a message."""
comptime SEARCH_PATH = "PATH=/usr/sbin:/usr/bin:/sbin:/bin"
"""The `PATH` of every child: the environment of the hook is not handed on."""
comptime LOCALE = "LC_ALL=C"
"""The locale of every child."""
comptime _CHUNK = 65536
comptime _TICK_MS = 5


struct Ids(Copyable, Equatable, ImplicitlyCopyable, Movable):
    """The user and group ids a program runs as."""

    var uid: UInt32
    var gid: UInt32

    def __init__(out self, uid: UInt32, gid: UInt32):
        self.uid = uid
        self.gid = gid

    def __eq__(self, other: Ids) -> Bool:
        return self.uid == other.uid and self.gid == other.gid

    def __ne__(self, other: Ids) -> Bool:
        return not (self == other)


struct Call(Copyable, Movable):
    """One program to run."""

    var program: String
    """The program, by path."""
    var args: List[String]
    """Its arguments, one element each."""
    var timeout_ms: Int
    """How long it may run before it is killed."""
    var ids: Optional[Ids]
    """The user and group ids it runs as; none is the user the caller runs
    as."""

    def __init__(out self, program: String, args: List[String], timeout_ms: Int):
        self.program = program
        self.args = args.copy()
        self.timeout_ms = timeout_ms
        self.ids = None

    def running_as(var self, ids: Ids) -> Call:
        """The same call, run as `ids`."""
        self.ids = Optional(ids)
        return self^

    def describe(self) -> String:
        """The command line as words, for a message."""
        var words = self.program.copy()
        for arg in self.args:
            words += String(" ", arg)
        return words^


struct Output(Copyable, Movable):
    """What a program that ran to its end left."""

    var code: Optional[Int]
    """The exit status; none when a signal ended it."""
    var stdout: String
    """What it wrote on standard output, up to `MAX_OUTPUT` bytes."""
    var stderr: String
    """What it wrote on standard error, up to `MAX_OUTPUT` bytes."""

    def __init__(out self, code: Optional[Int], var stdout: String, var stderr: String):
        self.code = code
        self.stdout = stdout^
        self.stderr = stderr^

    def stderr_text(self) -> String:
        """The start of standard error as text, for a message: trimmed, and at
        most `STDERR_SHOWN` characters."""
        var text = self.stderr.strip()
        var bytes = text.as_bytes()
        var chars = 0
        var end = len(bytes)
        for i in range(len(bytes)):
            if (bytes[i] & 0xC0) != 0x80:
                if chars == STDERR_SHOWN:
                    end = i
                    break
                chars += 1
        return String(text[byte=0:end])


struct RunFailed(Copyable, Movable, Writable):
    """Why a program did not run to its end: it could not be started or waited
    for, or it was still running when its time was up and was killed."""

    var timed_out: Bool
    """Whether the time was up."""
    var message: String
    """`cannot run: <why>`, or `no end after <time>, killed`."""

    def __init__(out self, timed_out: Bool, var message: String):
        self.timed_out = timed_out
        self.message = message^

    @staticmethod
    def spawn(why: String) -> RunFailed:
        """A program that could not be started or waited for."""
        return RunFailed(False, String("cannot run: ", why))

    @staticmethod
    def timeout(limit_ms: Int) -> RunFailed:
        """A program that was killed at its time limit of `limit_ms`."""
        return RunFailed(True, String("no end after ", duration_text(limit_ms), ", killed"))

    def write_to[W: Writer](self, mut writer: W):
        """The message."""
        writer.write(self.message)


def duration_text(ms: Int) -> String:
    """`ms` milliseconds as Rust's `{:?}` writes a `Duration`: `120s`, `2.5s`,
    `500ms`."""
    if ms % 1000 == 0:
        return String(ms // 1000, "s")
    if ms < 1000:
        return String(ms, "ms")
    var frac = String(ms % 1000)
    while frac.byte_length() < 3:
        frac = String("0", frac)
    var bytes = frac.as_bytes()
    var end = len(bytes)
    while end > 0 and bytes[end - 1] == 48:
        end -= 1
    return String(ms // 1000, ".", String(frac[byte=0:end]), "s")


trait Runner(Movable, Deinitable):
    """Runs programs. A fake in a test answers from a script."""

    def run(mut self, call: Call) raises RunFailed -> Output:
        """Runs `call` to its end. Raises when it could not be started, or ran
        past its time."""
        ...


struct _Capped(Movable):
    """One capture pipe: the bytes kept (at most `MAX_OUTPUT`), and whether the
    pipe has reached its end."""

    var fd: Int32
    var kept: List[UInt8]
    var done: Bool

    def __init__(out self, fd: Int32):
        self.fd = fd
        self.kept = List[UInt8]()
        self.done = False

    def read_once(mut self, mut buf: List[UInt8]) -> Bool:
        """One non-blocking read: whether it made progress (read bytes, or
        reached the end). A read error ends the pipe."""
        if self.done:
            return False
        var r = proc_read_avail(self.fd, buf, _CHUNK)
        if r.bytes > 0:
            var room = MAX_OUTPUT - len(self.kept)
            if room > 0:
                self.kept.extend(Span[UInt8](buf)[0 : min(room, r.bytes)])
            return True
        if r.would_block:
            return False
        self.done = True
        return True

    def text(self) -> String:
        """The bytes kept."""
        return String(unsafe_from_utf8=Span(self.kept))


def _now_ms() -> Int:
    return Int(now_ns() // UInt64(1_000_000))


def _pipe() raises RunFailed -> Tuple[Int32, Int32]:
    """A pipe: its read end and its write end."""
    var r = Int32(-1)
    var w = Int32(-1)
    var rc = proc_pipe(r, w)
    if rc != Int32(0):
        raise RunFailed.spawn(String("pipe: errno ", -Int(rc)))
    return (r, w)


struct SystemRunner(Runner):
    """Runs the program as a child process of this one."""

    def __init__(out self):
        pass

    def run(mut self, call: Call) raises RunFailed -> Output:
        """Runs `call` as the struct's header says. A program that cannot be
        started (the path and the errno are named) and one that does not end
        by its time are `RunFailed`."""
        var spec = ChildSpec(call.program)
        for arg in call.args:
            spec.with_arg(arg)
        var env: List[String] = [String(SEARCH_PATH), String(LOCALE)]
        spec.set_env(env^)
        spec.set_own_process_group()
        var input = _pipe()
        var out_pipe = _pipe()
        var err_pipe = _pipe()
        var launch = Launch(ChildStdio(input[0], out_pipe[1], err_pipe[1]))
        if call.ids:
            launch.set_ids(ChildIds(call.ids.value().uid, call.ids.value().gid, List[UInt32]()))
        var child = LaunchedChild()
        var deadline = _now_ms() + call.timeout_ms
        var pid = child.spawn(spec, launch)
        # The child has its copies; the program reads an empty input.
        proc_close(input[0])
        proc_close(input[1])
        proc_close(out_pipe[1])
        proc_close(err_pipe[1])
        if pid < Int32(0):
            proc_close(out_pipe[0])
            proc_close(err_pipe[0])
            raise RunFailed.spawn(String(call.program, ": errno ", -Int(pid)))
        _ = proc_set_nonblocking(out_pipe[0])
        _ = proc_set_nonblocking(err_pipe[0])
        var out = _Capped(out_pipe[0])
        var err = _Capped(err_pipe[0])
        var buf = List[UInt8](length=_CHUNK, fill=UInt8(0))
        var group = child.process_group()
        var exited = False
        var timed_out = False
        var info = ExitInfo(Int32(-1), Int32(-1), Int32(-1))
        while True:
            var progressed = out.read_once(buf)
            progressed = err.read_once(buf) or progressed
            if not exited:
                var reaped = proc_reap(pid, nohang=True)
                if reaped.collected:
                    info = ExitInfo.from_reap(reaped)
                    exited = True
                    progressed = True
                    # What it left running holds the pipes open: it goes now.
                    _ = proc_kill_group(group, SIGKILL)
            if exited and out.done and err.done:
                break
            var left = deadline - _now_ms()
            if left <= 0:
                timed_out = True
                break
            if not progressed:
                var wait_ms = min(left, _TICK_MS)
                var fd = out.fd if not out.done else (err.fd if not err.done else Int32(-1))
                if fd >= Int32(0):
                    _ = proc_wait_readable(fd, wait_ms)
        if timed_out and not exited:
            _ = proc_kill_group(group, SIGKILL)
            _ = child.signal(SIGKILL)
            var reaped = proc_reap(pid, nohang=False)
            info = ExitInfo.from_reap(reaped)
        proc_close(out.fd)
        proc_close(err.fd)
        if timed_out and not exited:
            raise RunFailed.timeout(call.timeout_ms)
        var code = Optional[Int]()
        if info.signal < Int32(0):
            code = Optional(Int(info.exit_code))
        return Output(code, out.text(), err.text())
