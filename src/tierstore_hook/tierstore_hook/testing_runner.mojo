# =============================================================================
# testing_runner.mojo: the fake of the programs of a machine, for the tests of
# the real ports (`Machine`): a `Runner` that answers a call from a script and
# keeps every call it was given (the Rust release's `Scripted` of
# crates/tierstore/src/server/update_hook/machine/testing.rs).
#
# A script is a prefix of the command line (`describe`) and what that call does:
# ends with a status and two streams, never ends (the time limit kills it), or
# cannot be started. Calls are matched in the order the scripts were given; a
# script made with `times` is used up after that many calls and then the next
# one that matches answers. A call no script matches cannot be started (as a
# program that is not there).
#
# The scratch helpers (`scratch_root`, `make_dir`, `put_file`, `make_release`,
# `scratch_machine`) make a root directory of a test run with a release's files
# and a `Machine` over it.
# =============================================================================

from std.collections import Optional
from std.os import makedirs

from libc.at_calls import at_cwd, fchmodat
from libc.process_calls import geteuid
from runtime_paths import test_tmpdir

from .machine import Machine, MachineConfig
from .runner import Call, Output, RunFailed, Runner


struct Script(Copyable, Movable):
    """What the fake does for the calls whose command line starts with
    `prefix`."""

    var prefix: String
    var left: Int
    """How many calls it still answers; -1 is any number."""
    var code: Optional[Int]
    var stdout: String
    var stderr: String
    var timeout: Bool
    var cannot_start: Bool

    def __init__(
        out self,
        var prefix: String,
        left: Int,
        code: Optional[Int],
        var stdout: String,
        var stderr: String,
        timeout: Bool,
        cannot_start: Bool,
    ):
        self.prefix = prefix^
        self.left = left
        self.code = code
        self.stdout = stdout^
        self.stderr = stderr^
        self.timeout = timeout
        self.cannot_start = cannot_start


struct FakeRunner(Runner):
    """A `Runner` that runs nothing."""

    var calls: List[Call]
    """Every call, in order."""
    var scripts: List[Script]

    def __init__(out self):
        self.calls = List[Call]()
        self.scripts = List[Script]()

    def ends(mut self, prefix: String, code: Int, stdout: String = "", stderr: String = "", times: Int = -1):
        """Calls that start with `prefix` end with status `code` and the
        streams."""
        self.scripts.append(Script(prefix, times, Optional(code), stdout, stderr, False, False))

    def ends_by_signal(mut self, prefix: String, times: Int = -1):
        """Calls that start with `prefix` are ended by a signal."""
        self.scripts.append(Script(prefix, times, Optional[Int](), "", "", False, False))

    def never_ends(mut self, prefix: String, times: Int = -1):
        """Calls that start with `prefix` are still running at their time
        limit, and are killed."""
        self.scripts.append(Script(prefix, times, Optional[Int](), "", "", True, False))

    def cannot_run(mut self, prefix: String, times: Int = -1):
        """Calls that start with `prefix` cannot be started."""
        self.scripts.append(Script(prefix, times, Optional[Int](), "", "", False, True))

    def reset(mut self):
        """Forgets every script: the calls kept so far stay."""
        self.scripts = List[Script]()

    def lines(self) -> List[String]:
        """Every call as its command line."""
        var out = List[String]()
        for call in self.calls:
            out.append(call.describe())
        return out^

    def run(mut self, call: Call) raises RunFailed -> Output:
        """Keeps the call and answers it from the first script that matches."""
        self.calls.append(call.copy())
        var line = call.describe()
        for i in range(len(self.scripts)):
            if self.scripts[i].left == 0 or not line.startswith(self.scripts[i].prefix):
                continue
            if self.scripts[i].left > 0:
                self.scripts[i].left -= 1
            if self.scripts[i].cannot_start:
                raise RunFailed.spawn(String(call.program, ": errno 2"))
            if self.scripts[i].timeout:
                raise RunFailed.timeout(call.timeout_ms)
            return Output(self.scripts[i].code, self.scripts[i].stdout.copy(), self.scripts[i].stderr.copy())
        raise RunFailed.spawn(String(call.program, ": errno 2"))


# ----------------------------------------------------------- the scratch machine

comptime TEST_HOOK_UID = 1000
"""The user id the hook runs as in a test that does not say otherwise: not
root, whoever runs the test, so that no check of the node's file looks for the
service account."""


def scratch_root(name: String) raises -> String:
    """A directory of this test run for the test `name`, made and empty, that
    a `Machine` takes as its root."""
    var path = String(test_tmpdir(), "/hook_machine_", name)
    makedirs(path, exist_ok=True)
    return path^


def make_dir(path: String, mode: Int = 0o755) raises:
    """Makes `path` and the directories above it, `path` with mode `mode`
    whatever the umask."""
    makedirs(path, exist_ok=True)
    fchmodat(at_cwd(), path, mode)


def put_file(path: String, text: String, mode: Int = 0o644) raises:
    """Writes `text` to the file `path`, made with mode `mode` whatever the
    umask, in a directory that is made when it is absent."""
    var bytes = path.as_bytes()
    var slash = 0
    for i in range(len(bytes)):
        if bytes[i] == 47:
            slash = i
    makedirs(String(path[byte=0:slash]), exist_ok=True)
    with open(path, "w") as file:
        file.write(text)
    fchmodat(at_cwd(), path, mode)


def scratch_machine(root: String) -> Machine[FakeRunner]:
    """A `Machine` over `root` and a fake runner: the files are the test
    user's own, and so are the staged releases and the copy the units run; the
    hook is a user that is not root."""
    var uid = geteuid()
    return Machine(MachineConfig(root, uid, uid, UInt32(TEST_HOOK_UID)), FakeRunner())


def make_release(root: String, release: String, body: String, package: Bool = False) raises -> String:
    """A staged release `release` (a path on the host) under `root`, with a
    binary whose bytes are `body`: the archive's `bin/tierstore`, or with
    `package` the Debian or RPM package's `tree/usr/libexec/tierstore/
    tierstore`. The binary and its directory are the test user's own, mode 0755
    and 0755. Returns the binary's path under `root`."""
    var dir = String(root, release, "/bin")
    var binary = String(dir, "/tierstore")
    if package:
        dir = String(root, release, "/tree/usr/libexec/tierstore")
        binary = String(dir, "/tierstore")
    make_dir(dir, 0o755)
    put_file(binary, body, 0o755)
    return binary^
