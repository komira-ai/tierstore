# =============================================================================
# here.mojo: the update hook and `install-binary` on the machine the program
# runs on: what the tierstore program calls (step T19a of
# docs/design/mojo-tierstore.md, the update hook's real host ports).
#
# The update hook runs the systemd arm (`SystemdArm`) over the real ports
# (`Machine`) of the host's own files under `/`, with `systemctl` and the
# release's binary run as child processes (`SystemRunner`). The arm still
# refuses by name the launchd arm and the steps this release does not have
# (`systemd.mojo`). `install-binary` is `install_binary.mojo`'s form on the same
# machine.
# =============================================================================

from .install_binary import run_install_binary
from .machine import Machine, MachineConfig
from .runner import SystemRunner
from .verb import SystemdArm, VerbRun, run_update_hook


def run_update_hook_here(args: List[String]) -> VerbRun:
    """Runs the update hook on `args` (the program name and the verb first) on
    this machine: its exit status, last line and standard error."""
    var arm = SystemdArm(Machine(MachineConfig.system(), SystemRunner()))
    return run_update_hook(args, arm)


def run_install_binary_here(args: List[String]) -> VerbRun:
    """Runs `update-hook install-binary` on `args` (the program name, the verb
    and the word of the form first) on this machine: its exit status and
    standard error."""
    return run_install_binary(args)
