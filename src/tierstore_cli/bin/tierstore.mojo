# =============================================================================
# bin/tierstore.mojo: the program `tierstore`. Everything is `tierstore_main`
# (tierstore_cli/main.mojo); this file hands it the arguments, the version
# and commit of the build, which BUCK gives the build as the defines
# TIERSTORE_BUILD_VERSION and TIERSTORE_BUILD_COMMIT, and the reader of this
# host: its files (`HostFiles.system`) and the STATE_DIRECTORY the service
# manager sets for the unit, and the NOTIFY_SOCKET it names for the start's
# `READY=1` (variables of the platform, not settings: settings are flags and
# the node file).
# =============================================================================

from std.os import getenv
from std.sys import argv, exit
from std.sys.defines import get_defined_string

from tierstore_cli import HostFiles, Release, host_from, tierstore_main
from tierstore_config import HostFacts

comptime VERSION = get_defined_string["TIERSTORE_BUILD_VERSION", "0.0.0"]()
comptime COMMIT = get_defined_string["TIERSTORE_BUILD_COMMIT", "unknown"]()


def _this_host() -> HostFacts:
    return host_from(HostFiles.system(), getenv("STATE_DIRECTORY", ""))


def main():
    var all = argv()
    var args = List[String]()
    for i in range(len(all)):
        args.append(String(all[i]))
    exit(tierstore_main(args, Release(VERSION, COMMIT), _this_host, getenv("NOTIFY_SOCKET", "")))
