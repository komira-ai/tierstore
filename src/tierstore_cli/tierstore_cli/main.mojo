# =============================================================================
# main.mojo: the run of a command line (command.mojo says which part of the
# program it reaches) and the program.
#
# `run_with` gives back the exit status and both streams:
#
# - `--version`: 0, `tierstore <version>+<commit>`;
# - `--capabilities`: 0, the capabilities, none in this release;
# - `update-hook`: the hook on `BinaryArm`, which refuses every step (this
#   release has no ports of a real machine); its `install-binary` form, which
#   reads the units' line and puts no binary in place (exit 1);
# - `config-hook`: the hook on `ConfigArm`;
# - `tree`: `tierstore tree`, which writes to the process's own streams, so
#   its run gives back its status alone;
# - a verb of the Rust release this release does not have: 2, named;
# - a check: `check_config_run` on the host `host_of` reads, and only then;
# - a start: refused, 2, by `check_config_run`'s words, before any file or
#   the host is read: this release serves no node yet.
#
# `tierstore_main` runs a command line on this process, writes both streams
# and answers the status; bin/tierstore.mojo hands it the arguments, the
# version and commit of the build, and the reader of this host.
# =============================================================================

from std.io import FileDescriptor

from tierstore_config import HostFacts, check_config_run
from tierstore_hook.install_binary import run_install_binary
from tierstore_hook.verb import BinaryArm, ConfigArm, VerbRun, run_config_hook, run_update_hook
from tierstore_trees import tree_main

from .command import Command
from .release import Release, capabilities, capabilities_text, version_text


struct Run(Copyable, Movable):
    """How a run ended: its exit status and what it wrote."""

    var code: Int
    """The exit status."""
    var out: String
    """Standard output."""
    var err: String
    """Standard error."""

    def __init__(out self, code: Int, var out_text: String, var err_text: String):
        self.code = code
        self.out = out_text^
        self.err = err_text^


def _of(verb: VerbRun) -> Run:
    return Run(verb.code, verb.out, verb.err)


def run_with(argv: List[String], release: Release, host_of: def () thin -> HostFacts) -> Run:
    """Runs `argv` (the program's name first) as the program of `release`
    would, a check on the host `host_of` reads (the module header)."""
    var command: Command
    try:
        command = Command.parse(argv)
    except refusal:
        return Run(2, String(), refusal.text)
    if command.kind == Command.VERSION:
        return Run(0, version_text(release.version, release.commit), String())
    if command.kind == Command.CAPABILITIES:
        return Run(0, capabilities_text(capabilities()), String())
    if command.kind == Command.UPDATE_HOOK:
        var arm = BinaryArm()
        return _of(run_update_hook(argv, arm))
    if command.kind == Command.INSTALL_BINARY:
        return _of(run_install_binary(argv))
    if command.kind == Command.CONFIG_HOOK:
        var arm = ConfigArm()
        return _of(run_config_hook(argv, arm))
    if command.kind == Command.TREE:
        return Run(tree_main(argv), String(), String())
    if command.kind == Command.NOT_HERE:
        return Run(2, String(), String("tierstore: ", command.verb, " is not in this release of the Mojo tierstore\n"))
    var rest = List[String]()
    for i in range(1, len(argv)):
        rest.append(argv[i])
    var host = HostFacts(euid=0, memory_bytes=0)
    if command.kind == Command.CHECK and command.run.config:
        host = host_of()
    var checked = check_config_run(rest, host)
    return Run(checked.status, checked.stdout, checked.stderr)


def tierstore_main(argv: List[String], release: Release, host_of: def () thin -> HostFacts) -> Int:
    """The program: runs `argv` (the program's name first) as `run_with`
    does, writes what it says to standard output and standard error, and
    answers the exit status."""
    var run = run_with(argv, release, host_of)
    if run.out.byte_length() > 0:
        print(run.out, end="", file=FileDescriptor(1), flush=True)
    if run.err.byte_length() > 0:
        print(run.err, end="", file=FileDescriptor(2), flush=True)
    return run.code
