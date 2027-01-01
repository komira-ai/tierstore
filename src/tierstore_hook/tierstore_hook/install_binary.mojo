# =============================================================================
# install_binary.mojo: `tierstore update-hook install-binary`, the form a
# unit runs before it starts the service (the Rust release's
# crates/tierstore/src/server/update_hook/install_binary.rs).
#
# The units of the archive package run `SERVICE_BINARY`, a copy of the binary of
# the release `current` names (hostkeeper keeps the release closed to every user
# but root). The hook puts that copy in place before it starts an instance, but a
# start the hook does not drive (a restart after a crash, a boot, a force of
# hostkeeper) must run the binary `current` names all the same. So the unit
# template's `ExecStartPre` runs this form as root, and it puts the binary of a
# release at `SERVICE_BINARY`: the one `--release` names, or, without it, the
# release whose `bin/tierstore` runs the form (the unit runs it through
# `current`, so that is the release `current` names when the start begins). The
# link `current`, or a version directory, is resolved to the directory it names,
# and the binary is checked and copied as the hook copies it (`Machine.
# install_binary`: root's, not writable by a group or others, no links, renamed
# over the old copy so that a running instance keeps what it runs). A release of
# a native package, with nothing at `bin/tierstore`, has no binary to put. The
# form takes no params file, opens no record and takes no lock of the record:
# the hook holds that lock while `cutover` starts a unit, whose `ExecStartPre`
# runs this.
#
# With `--run-as <account> -- <program> <args>...` the form, once the binary is
# in place, looks the account up in `etc/passwd` and executes the program as
# that account's user and primary group, dropping the groups of root, in the
# same process: the pid stays. It refuses unless it runs as root. A program named
# with no `/` is looked for in `/usr/sbin`, `/usr/bin`, `/sbin` and `/bin`.
#
# The form is chosen by the word right after the verb. Its command line is
# `InstallBinary` (args.mojo). Exit status 0: the binary is in place (and nothing
# else was asked). 1: the reason is on standard error (a refused release, an
# unreadable link, a missing account, a program that cannot be executed); a start
# that failed, which the service manager starts again. 2: the command line was
# refused, with the usage on standard error. Nothing is written to standard
# output.
# =============================================================================

from std.collections import Optional

from libc.path_calls import readlink
from libc.process_calls import execv, geteuid, setgid, setgroups, setuid

from .args import InstallBinary
from .machine import Machine, MachineConfig
from .machine_binary import account_ids, version_dir
from .machine_files import program_path
from .plain import join_path
from .ports import SystemdPorts
from .report import Done
from .runner import Ids, Runner, SystemRunner
from .verb import UPDATE_HOOK_VERB, VerbRun

comptime INSTALL_BINARY_WORD = "install-binary"
"""The word after the verb that selects this form."""
comptime INSTALL_BINARY_USAGE = "usage: tierstore update-hook install-binary [--release <dir>] [--run-as <account> -- <program> [<args>...]]"
"""What the command line looks like, written after a refusal of it."""
comptime _OWN_PROGRAM = "/proc/self/exe"


def selects_install_binary(args: List[String]) -> Bool:
    """Whether `args` (the program name and the verb first) ask for this
    form."""
    return len(args) > 2 and args[2] == INSTALL_BINARY_WORD


trait Execer(Movable, Deinitable):
    """What executes the program of `--run-as`: in place of this process, as
    the account's ids. A fake in a test records the call."""

    def exec(mut self, ids: Ids, program: String, args: List[String]) -> String:
        """Executes `program` with `args` as `ids`, in place of this process;
        returns only when that failed, with the words that say why."""
        ...


struct SystemExec(Execer):
    """Executes the program in place of this process: the groups of root are
    dropped, then the group id and the user id are set, then the program is
    executed with this process's environment."""

    def __init__(out self):
        pass

    def exec(mut self, ids: Ids, program: String, args: List[String]) -> String:
        """Executes the program; returns only the words of why it could not."""
        try:
            var none = List[UInt32]()
            setgroups(Span(none))
            setgid(ids.gid)
            setuid(ids.uid)
            var argv = List[String]()
            argv.append(program)
            argv.extend(args.copy())
            execv(program, argv)
        except e:
            return String(e)
        return String("the program returned")


def release_of_binary(exe: String) raises -> String:
    """The release directory of the binary at `exe`: the directory above its
    `bin`, as a release of the archive package lays it out
    (`<release>/bin/tierstore`)."""
    var bytes = exe.as_bytes()
    var last = -1
    var before = -1
    for i in range(len(bytes)):
        if bytes[i] == 47:
            before = last
            last = i
    if before < 0:
        raise Error(
            String("the release of this binary cannot be told (", exe, "): it is not in the bin directory of a release")
        )
    if before == 0:
        return "/"
    return String(exe[byte=0:before])


def _own_release() raises -> String:
    """The release of the binary that runs this form."""
    var exe = String()
    try:
        exe = readlink(_OWN_PROGRAM)
    except e:
        raise Error(String("the release of this binary cannot be told (this process's program): ", e))
    return release_of_binary(exe)


def _put[R: Runner, X: Execer](
    parsed: InstallBinary, mut machine: Machine[R], own: Optional[String], mut execer: X
) raises Error -> Optional[String]:
    """Puts the binary, and executes the program when one was asked for. Returns
    the words of why it did not: none when nothing was asked of the program."""
    if parsed.run_as and machine.settings.hook_uid != 0:
        raise Error(
            String(
                "--run-as needs a process that runs as root, and this one runs as user ",
                Int(machine.settings.hook_uid),
            )
        )
    var named = String()
    if parsed.release:
        named = parsed.release.value()
    elif own:
        named = own.value()
    else:
        named = _own_release()
    var release = String()
    try:
        release = version_dir(machine.settings.root, named)
    except e:
        raise Error(String("host: ", e))
    try:
        machine.install_binary(release)
    except done:
        raise Error(String(done.detail_text()))
    if not parsed.run_as:
        return None
    ref run_as = parsed.run_as.value()
    var ids = Ids(UInt32(0), UInt32(0))
    try:
        ids = account_ids(machine.settings.root, run_as.account)
    except e:
        raise Error(String("host: ", e))
    var program = run_as.program
    if program.find("/").or_else(-1) < 0:
        var found = program_path(machine.settings.root, program)
        if found:
            program = found.value()
    var why = execer.exec(ids, program, run_as.args)
    return Optional(String(program, " cannot be executed: ", why))


def run_install_binary_over[R: Runner, X: Execer](
    args: List[String], mut machine: Machine[R], own: Optional[String], mut execer: X
) -> VerbRun:
    """Runs the form on `args` (the program name, the verb and the word of the
    form first) over `machine`: its exit status and standard error. `own` is the
    directory of the release whose binary runs the form, asked for only when no
    `--release` was given and none is given here (it is then read from
    `/proc/self/exe`). `execer` executes the program of `--run-as`."""
    var rest = List[String]()
    for i in range(3, len(args)):
        rest.append(args[i])
    var said = String("tierstore ", UPDATE_HOOK_VERB, " ", INSTALL_BINARY_WORD, ": ")
    var parsed: InstallBinary
    try:
        parsed = InstallBinary.parse(rest)
    except e:
        return VerbRun(2, String(), String(said, e, "\n", INSTALL_BINARY_USAGE, "\n"))
    try:
        var why = _put(parsed, machine, own, execer)
        if not why:
            return VerbRun(0, String(), String())
        return VerbRun(1, String(), String(said, why.value(), "\n"))
    except e:
        return VerbRun(1, String(), String(said, e, "\n"))


def run_install_binary(args: List[String]) -> VerbRun:
    """Runs the form on `args` (the program name, the verb and the word of the
    form first) on this machine: the host's files under `/`, `systemctl` and
    the release's binary run as child processes. Its exit status and standard
    error."""
    var machine = Machine(MachineConfig.system(), SystemRunner())
    var execer = SystemExec()
    return run_install_binary_over(args, machine, Optional[String](), execer)
