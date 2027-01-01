# =============================================================================
# serve.mojo: the run of `tierstore --config <file>`, a serving node, from its
# command line to its exit status (the Rust release's crates/tierstore/src/
# server/cli.rs, `main`, and cache_cli.rs, `serve_cache_until_signalled`).
#
# `serve_node` takes the arguments after the program's name:
#
#   - the arguments are read as a start reads them (tierstore_config's
#     `parse_run_args`): a refusal is exit 2, `tierstore: <refusal>`;
#   - the node file is loaded and checked as `--check-config` checks it
#     (`load_checked`): a refusal is exit 2, in the same words;
#   - SIGPIPE is ignored (a client that closes its connection ends a write
#     with EPIPE, not the process), and the node started (node.mojo): a
#     failure is exit 1, `tierstore: <why>`;
#   - the notes of the start go to standard error, the start line to
#     standard output (tierstore_node's `start_line`), and `READY=1` to the
#     service manager when `NOTIFY_SOCKET` names one (notify.mojo; a send
#     that fails is a warning on standard error);
#   - the node then serves until `waits` says a stop has come (the system's
#     waits: SIGTERM or SIGINT), copying the live gauges between its waits of
#     `SLICE_MS`; then it drains and stops (`Node.stop`): exit 0, or exit 1
#     with the words of each part that did not stop.
#
# The streams are written as the run goes (a node runs for days), not given
# back at its end.
# =============================================================================

from std.sys import stderr, stdout

from async_rt.reactor.graceful_shutdown import ignore_sigpipe
from tierstore_config import RunFlags, load_checked, parse_run_args
from tierstore_service import BuildInfo, ServiceHost
from tierstore_trees import Waits

from .mounting import Mounting
from .node import start_node
from .notify import notify_ready

comptime SLICE_MS: UInt64 = 100
"""The wait between two copies of the live gauges, and the longest a stop
waits to be seen."""


def _say(fd: Int, text: String):
    """Writes `text` to standard output (`fd` 1) or standard error."""
    if fd == 1:
        print(text, end="", file=stdout, flush=True)
    else:
        print(text, end="", file=stderr, flush=True)


def serve_node[
    M: Mounting, W: Waits
](
    args: List[String], host: ServiceHost, build: BuildInfo, notify_socket: String, var mounting: M, var waits: W
) -> Int:
    """The run of a serving node (module header): its exit status."""
    var path: String
    var flags: RunFlags
    try:
        var run = parse_run_args(args)
        if not run.config:
            _say(
                2,
                (
                    "tierstore: --config is needed: the settings are in a file (docs/configuration.md), and tierstore"
                    " takes no flag for them\n"
                ),
            )
            return 2
        path = run.config.value()
        flags = run.flags.copy()
        _ = load_checked(path, host.facts, flags)
    except refusal:
        _say(2, String("tierstore: ", refusal, "\n"))
        return 2
    _ = ignore_sigpipe()
    try:
        var node = start_node(path, host, flags, build, mounting^)
        for note in node.notes():
            _say(2, String(note, "\n"))
        _say(1, node.start_line())
        var warned = notify_ready(notify_socket)
        if warned:
            _say(2, String(warned.value(), "\n"))
        while not waits.sleep_ms(SLICE_MS):
            node.update_gauges()
        node^.stop()
    except e:
        _say(2, String("tierstore: ", e, "\n"))
        return 1
    return 0
