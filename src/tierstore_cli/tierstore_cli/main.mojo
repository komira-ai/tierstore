# =============================================================================
# main.mojo: the run of a command line (command.mojo says which part of the
# program it reaches) and the program.
#
# `run_with` gives back the exit status and both streams:
#
# - `--version` or `-V`: 0, `tierstore <version>+<commit>`;
# - `--help` or `-h`: 0, the Rust release's help (help.mojo);
# - `--capabilities`: 0, the capabilities, none in this release;
# - `update-hook`: the hook on the systemd arm over this machine's ports
#   (tierstore_hook's `run_update_hook_here`); its `install-binary` form on
#   this machine (`run_install_binary_here`);
# - `config-hook`: the hook on `ConfigArm`;
# - `tree`: `tierstore tree`, which writes to the process's own streams, so
#   its run gives back its status alone;
# - a verb of the Rust release this release does not have: 2, named;
# - a check: `check_config_run` on the host `host_of` reads, and only then;
# - a run with no `--config`: `check_config_run`'s refusal, the Rust
#   release's words (no host is read);
# - a start of a file: the serving node (tierstore_node's `serve_node`) on the host
#   `host_of` reads, with the CPUs komira's `host_probe` counts for this
#   process, the system's mount and the system's waits (SIGTERM and SIGINT),
#   telling the service manager at `notify_socket` it is ready. A start writes
#   to the process's own streams as it runs, so its run gives back its status
#   alone.
#
# `tierstore_main` runs a command line on this process, writes both streams
# and answers the status; bin/tierstore.mojo hands it the arguments, the
# version and commit of the build, the reader of this host and the value of
# `NOTIFY_SOCKET`.
# =============================================================================

from std.sys import stderr, stdout

from host_probe.service_workers import service_worker_count
from tierstore_config import HostFacts, check_config_run
from tierstore_hook.here import run_install_binary_here, run_update_hook_here
from tierstore_hook.verb import ConfigArm, VerbRun, run_config_hook
from tierstore_node import SystemMounting, serve_node
from tierstore_service import BuildInfo, ServiceHost
from tierstore_trees import SystemWaits, tree_main

from .command import Command
from .help import help_text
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


def _cpus() -> Int:
    """The CPUs this process may use, as komira's `host_probe` counts them:
    at least 1."""
    var count = 1
    try:
        count = service_worker_count()
    except:
        pass  # only a count given and below 1 is refused; none is given
    return count


def run_with(
    argv: List[String], release: Release, host_of: def () thin -> HostFacts, notify_socket: String = ""
) -> Run:
    """Runs `argv` (the program's name first) as the program of `release`
    would, a check or a start on the host `host_of` reads, a start telling
    the service manager at `notify_socket` it is ready (the module
    header)."""
    var command: Command
    try:
        command = Command.parse(argv)
    except refusal:
        return Run(2, String(), refusal.text)
    if command.kind == Command.VERSION:
        return Run(0, version_text(release.version, release.commit), String())
    if command.kind == Command.HELP:
        return Run(0, help_text(), String())
    if command.kind == Command.CAPABILITIES:
        return Run(0, capabilities_text(capabilities()), String())
    if command.kind == Command.UPDATE_HOOK:
        return _of(run_update_hook_here(argv))
    if command.kind == Command.INSTALL_BINARY:
        return _of(run_install_binary_here(argv))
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
    if command.kind == Command.SERVE and command.run.config:
        var code = serve_node(
            rest,
            ServiceHost(host_of(), _cpus()),
            BuildInfo(release.version, release.commit),
            notify_socket,
            SystemMounting(),
            SystemWaits(),
        )
        return Run(code, String(), String())
    var host = HostFacts(euid=0, memory_bytes=0)
    if command.kind == Command.CHECK and command.run.config:
        host = host_of()
    var checked = check_config_run(rest, host)
    return Run(checked.status, checked.stdout, checked.stderr)


def tierstore_main(
    argv: List[String], release: Release, host_of: def () thin -> HostFacts, notify_socket: String = ""
) -> Int:
    """The program: runs `argv` (the program's name first) as `run_with`
    does, writes what it says to standard output and standard error, and
    answers the exit status."""
    var run = run_with(argv, release, host_of, notify_socket)
    if run.out.byte_length() > 0:
        print(run.out, end="", file=stdout, flush=True)
    if run.err.byte_length() > 0:
        print(run.err, end="", file=stderr, flush=True)
    return run.code
