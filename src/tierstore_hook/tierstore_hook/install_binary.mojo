# =============================================================================
# install_binary.mojo: `tierstore update-hook install-binary`, the form a
# unit runs before it starts the service (the Rust release's
# crates/tierstore/src/server/update_hook/install_binary.rs, its command line
# and its answers).
#
# The form is chosen by the word right after the verb. Its command line is
# `InstallBinary` (args.mojo). A line it refuses exits 2 with the refusal and
# the usage on standard error. This release of the Mojo tierstore has no
# ports of a real machine: it puts no binary in place and runs no program, so
# every line it takes exits 1 with one line that says so. Nothing is written
# to standard output.
# =============================================================================

from .args import InstallBinary
from .verb import UPDATE_HOOK_VERB, VerbRun

comptime INSTALL_BINARY_WORD = "install-binary"
"""The word after the verb that selects this form."""
comptime INSTALL_BINARY_USAGE = "usage: tierstore update-hook install-binary [--release <dir>] [--run-as <account> -- <program> [<args>...]]"
"""What the command line looks like, written after a refusal of it."""


def selects_install_binary(args: List[String]) -> Bool:
    """Whether `args` (the program name and the verb first) ask for this
    form."""
    return len(args) > 2 and args[2] == INSTALL_BINARY_WORD


def run_install_binary(args: List[String]) -> VerbRun:
    """Runs the form on `args` (the program name, the verb and the word of
    the form first): its exit status and standard error."""
    var rest = List[String]()
    for i in range(3, len(args)):
        rest.append(args[i])
    var said = String("tierstore ", UPDATE_HOOK_VERB, " ", INSTALL_BINARY_WORD, ": ")
    try:
        _ = InstallBinary.parse(rest)
    except e:
        return VerbRun(2, String(), String(said, e, "\n", INSTALL_BINARY_USAGE, "\n"))
    return VerbRun(
        1,
        String(),
        String(
            said,
            INSTALL_BINARY_WORD,
            " is not in this release of the Mojo tierstore: it has no ports of a real machine yet\n",
        ),
    )
