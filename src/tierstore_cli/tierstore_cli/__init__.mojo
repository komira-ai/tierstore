"""The command line of the Mojo tierstore and its program (step T19 of
docs/design/mojo-tierstore.md): which part of the program a command line
reaches (`Command`), its run (`run_with`, `tierstore_main`), what the build
says of itself (`--version`, `--capabilities`, which lists no hand-over word),
its help (`--help`, `-h`)
and the host a check is made on (`host_from`).
"""

from .command import (
    CAPABILITIES_FLAG,
    Command,
    CommandRefusal,
    HELP_FLAG,
    HELP_SHORT_FLAG,
    TREE_VERB,
    VERSION_FLAG,
    VERSION_SHORT_FLAG,
    verbs_not_here,
)
from .help import help_text
from .host import HostFiles, host_from, mem_total_bytes
from .main import Run, run_with, tierstore_main
from .release import Release, capabilities, capabilities_text, version_text
