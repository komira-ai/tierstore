# =============================================================================
# mount_waits_probe.mojo: the program of test_mount_waits_integration.mojo, a
# process that does what `tierstore mount` does with its stop and nothing else.
#
# It makes SystemWaits (which installs komira's SIGTERM/SIGINT handler), says
# `ready` on stdout (flushed: the test sends its signal only after reading that
# line, so the handler is in place), then waits in slices of 100 ms until
# SystemWaits reports a stop. It then says `stopped` and exits 0. It cannot
# hang: after STEPS slices without a stop it says `no stop` and exits 3.
#
# It is built by `buck2 build //src/tierstore_trees:mount_waits_probe` and
# run by `buck2 test //src/tierstore_trees:mount_waits_integration`. It touches
# no file, no socket and no mount.
# =============================================================================

from std.sys import exit

from tierstore_trees.mount_waits import SLICE_MS, SystemWaits

comptime STEPS = 1200
"""The slices the probe waits for a stop (two minutes), the cap that ends it."""


def main() raises:
    var waits = SystemWaits()
    print("ready", flush=True)
    for _ in range(STEPS):
        if waits.sleep_ms(SLICE_MS):
            print("stopped", flush=True)
            return
    print("no stop", flush=True)
    exit(3)
