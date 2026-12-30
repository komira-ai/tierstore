# =============================================================================
# bin/shared_host.mojo: the program of the shared-host measurement. Everything
# is `shared_host_main` (tierstore_measure/run.mojo, whose header gives the
# exit status; flags.mojo lists the flags); this file only hands it the
# arguments.
# =============================================================================

from std.sys import argv, exit

from tierstore_measure import shared_host_main


def main():
    var all = argv()
    var args = List[String]()
    for i in range(1, len(all)):
        args.append(String(all[i]))
    exit(shared_host_main(args))
