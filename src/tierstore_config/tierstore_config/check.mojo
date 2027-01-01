# =============================================================================
# check.mojo: the run `tierstore --config <file> --check-config`, as a
# function the program calls with its arguments (src/tierstore_cli).
#
# The run loads the file (load.mojo), then makes the checks the Rust release
# makes of loaded settings before it starts (keys.mojo), and ends:
#
# - exit 0, nothing on standard output, and on standard error only the notes
#   of the load (a key no release knows, an ignored setting), when the file
#   is one this release starts with;
# - exit 2 and one line on standard error, `tierstore: ` and the refusal,
#   after the notes found before it, when it is not.
#
# The flags are the Rust release's that bear on a check: `--config <file>`
# (or `--config=<file>`), `--check-config`, and the drain flags of the
# release before, `--drain-lb-wait` and `--drain-deadline`; `parse_run_args`
# reads them, for this run and for the program, which tells a check from a
# start by them. A start is the serving node's (tierstore_node), so a run
# without `--check-config` is refused here.
#
# `load_checked` is the same load and the same checks for a start
# (tierstore_service): it raises the line a refusal prints after
# `tierstore: `, and keeps the notes of a file it loads.
# =============================================================================

from std.collections import Optional

from .host import HostFacts
from .keys import check_server
from .load import Loaded, load_text, read_text
from .server import RunFlags
from .units import parse_duration_ms, quoted


@fieldwise_init
struct CheckRun(Copyable, Movable):
    """How a run ended: its exit status and what it printed."""

    var status: Int
    var stdout: String
    var stderr: String


def _refused(var notes: List[String], line: String) -> CheckRun:
    notes.append(String("tierstore: ", line))
    var text = String()
    for note in notes:
        text += note + "\n"
    return CheckRun(2, String(), text^)


def _drain_flag(flag: String, text: String) raises -> UInt64:
    var ms = parse_duration_ms(text)
    if not ms:
        raise Error(
            String(flag, ": ", quoted(text), " is not a duration; use a number and ms, s, m or h, as in 15m")
        )
    return ms.value()


@fieldwise_init
struct RunArgs(Copyable, Movable):
    """The arguments of a run, read and not yet acted on: the file `--config`
    names, whether `--check-config` was given, and the drain flags."""

    var config: Optional[String]
    var check: Bool
    var flags: RunFlags


def parse_run_args(args: List[String]) raises -> RunArgs:
    """Reads `args` (the arguments after the program's name) as a run reads
    them: `--config <file>` or `--config=<file>`, `--check-config`, and the
    drain flags in both spellings. Raises the line a refusal prints after
    `tierstore: ` for any other argument, a flag with no value and a drain
    flag that is not a duration. It reads no file."""
    var config = Optional[String](None)
    var check = False
    var flags = RunFlags.none()
    var i = 0
    while i < len(args):
        var arg = args[i]
        var name = arg
        var value = Optional[String](None)
        var eq = arg.find("=").or_else(-1)
        if arg.startswith("--") and eq > 0:
            name = String(arg[byte=0:eq])
            value = String(arg[byte = eq + 1 :])
        if name == "--check-config" and not value:
            check = True
            i += 1
            continue
        if name != "--config" and name != "--drain-lb-wait" and name != "--drain-deadline":
            raise Error(String("unexpected argument ", quoted(arg)))
        if not value:
            if i + 1 >= len(args):
                raise Error(String(name, " needs a value"))
            value = args[i + 1]
            i += 1
        if name == "--config":
            config = value
        elif name == "--drain-lb-wait":
            flags.drain_lb_wait_ms = _drain_flag(name, value.value())
        else:
            flags.drain_deadline_ms = _drain_flag(name, value.value())
        i += 1
    return RunArgs(config^, check, flags^)


def check_config_run(args: List[String], host: HostFacts) -> CheckRun:
    """The run `tierstore <args>` (the arguments after the program's name)
    on `host`."""
    var run: RunArgs
    try:
        run = parse_run_args(args)
    except e:
        return _refused(List[String](), String(e))
    var config = run.config.copy()
    var check = run.check
    var flags = run.flags.copy()
    if not config:
        if check:
            return _refused(List[String](), "--check-config checks the file that --config names; give --config")
        return _refused(
            List[String](),
            "--config is needed: the settings are in a file (docs/configuration.md), and tierstore takes no flag for them",
        )
    if not check:
        return _refused(
            List[String](), "a check needs --check-config: a start is the serving node's (tierstore_node), not this run's"
        )
    var path = config.value()
    var loaded = Loaded()
    try:
        var text = read_text(path)
        try:
            load_text(text, host, flags, loaded)
        except e:
            return _refused(loaded.notes.copy(), String("config file ", path, ": ", e))
        var notes = check_server(loaded.settings, host)
        loaded.notes.extend(notes^)
    except e:
        return _refused(loaded.notes.copy(), String(e))
    var text = String()
    for note in loaded.notes:
        text += note + "\n"
    return CheckRun(0, String(), text^)


def load_checked(path: String, host: HostFacts, flags: RunFlags) raises -> Loaded:
    """The file at `path`, loaded and checked as `--check-config` loads and
    checks it, for a start, with the text it read. A refusal raises the
    line `check_config_run` prints after `tierstore: `."""
    var loaded = Loaded()
    var text = read_text(path)
    loaded.text = text.copy()
    try:
        load_text(text, host, flags, loaded)
    except e:
        raise Error(String("config file ", path, ": ", e))
    var notes = check_server(loaded.settings, host)
    loaded.notes.extend(notes^)
    return loaded^
