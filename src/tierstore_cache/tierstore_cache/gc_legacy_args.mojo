# =============================================================================
# gc_legacy_args.mojo: the arguments of `tierstore gc` and `tierstore gc
# legacy --config <file> [--apply]`, parsed as the Rust release's clap parses
# them (crates/tierstore/src/server/verbs/gc_legacy.rs, `Args`), and the two
# help pages the verb prints.
#
# The help pages are the sections `## tierstore gc` and `## tierstore gc
# legacy` of the command reference (crates/tierstore/tests/command_reference.md),
# byte for byte; tests/test_gc_legacy_reference.mojo reads that file and holds
# them to it.
#
# `parse_gc` takes `argv` from the program's name on (`tierstore`, `gc`, ...).
# It answers what to do (`GcArgs.show`): run the verb, or print one of the two
# pages (to stdout for `--help` and `help`, exit 0; to stderr for a bare `gc`,
# exit 2, as clap does for a required subcommand that is missing). A usage
# error raises with clap's message (`error: ...`) and sets `usage` to the
# usage line clap prints under it: the one of the command that failed, which
# for a missing required argument lists the required arguments only.
#
# Where it differs from the Rust release's clap: only the errors that this
# command can raise are written (an unknown subcommand, an unexpected argument,
# a value that is missing, a flag given twice, a required flag that is not
# given); clap's suggestions of a similar argument are not made.
# =============================================================================

from std.collections import Optional

comptime SHOW_RUN = 0
comptime SHOW_GC_HELP = 1
comptime SHOW_LEGACY_HELP = 2
comptime SHOW_GC_USAGE_ERROR = 3

comptime USAGE_GC = "Usage: tierstore gc <COMMAND>"
comptime USAGE_LEGACY = "Usage: tierstore gc legacy [OPTIONS] --config <CONFIG>"
comptime USAGE_LEGACY_REQUIRED = "Usage: tierstore gc legacy --config <CONFIG>"
comptime TRY_HELP = "For more information, try '--help'."


def help_gc() -> List[String]:
    """The lines `tierstore gc --help` prints."""
    var lines = List[String]()
    lines.append("Garbage collection of a cache node's cache directory")
    lines.append("")
    lines.append(USAGE_GC)
    lines.append("")
    lines.append("Commands:")
    lines.append(
        "  legacy  Remove the digest-v1 layout of the cache directory (obj/, .stage/ and extents-v1/ under"
        " local_cache.path), never packs-v2/"
    )
    lines.append("  help    Print this message or the help of the given subcommand(s)")
    lines.append("")
    lines.append("Options:")
    lines.append("  -h, --help  Print help")
    return lines^


def help_legacy() -> List[String]:
    """The lines `tierstore gc legacy --help` prints."""
    var lines = List[String]()
    lines.append(
        "Remove the digest-v1 layout of the cache directory (obj/, .stage/ and extents-v1/ under local_cache.path),"
        " never packs-v2/"
    )
    lines.append("")
    lines.append("Usage: tierstore gc legacy [OPTIONS] --config <CONFIG>")
    lines.append("")
    lines.append("Options:")
    lines.append(
        "      --config <CONFIG>  The configuration file of the cache node, whose `[local_cache]` names the directory"
    )
    lines.append(
        "      --apply            Remove the files; without it the verb says what it would remove and writes nothing"
    )
    lines.append("  -h, --help             Print help")
    return lines^


@fieldwise_init
struct GcArgs(Copyable, Movable):
    """What the arguments ask: `show` is `SHOW_RUN` (then `config` and `apply`
    are the flags), `SHOW_GC_HELP` or `SHOW_LEGACY_HELP` (a page on stdout,
    status 0), or `SHOW_GC_USAGE_ERROR` (the `gc` page on stderr, status 2)."""

    var show: Int
    var config: String
    var apply: Bool


def _page(show: Int) -> GcArgs:
    return GcArgs(show, String(), False)


def _unexpected(arg: String) -> Error:
    """clap's refusal of an argument no one asked for."""
    if arg.startswith("-") and arg != "-":
        return Error(
            String("error: unexpected argument '", arg, "' found\n\n  tip: to pass '", arg, "' as a value, use '-- ", arg, "'")
        )
    return Error(String("error: unexpected argument '", arg, "' found"))


def _parse_legacy(argv: List[String], first: Int, mut usage: String) raises -> GcArgs:
    """The flags of `gc legacy`, `argv[first:]`."""
    usage = USAGE_LEGACY
    var config = Optional[String](None)
    var apply = False
    var i = first
    while i < len(argv):
        var arg = argv[i]
        i += 1
        if arg == "-h" or arg == "--help":
            return _page(SHOW_LEGACY_HELP)
        if arg == "--apply":
            if apply:
                raise Error("error: the argument '--apply' cannot be used multiple times")
            apply = True
            continue
        if arg.startswith("--apply="):
            raise Error(
                String("error: unexpected value '", arg[byte = 8 :], "' for '--apply' found; no more were expected")
            )
        if arg == "--config" or arg.startswith("--config="):
            if config:
                raise Error("error: the argument '--config <CONFIG>' cannot be used multiple times")
            if arg == "--config":
                if i >= len(argv) or (argv[i].startswith("-") and argv[i] != "-"):
                    raise Error("error: a value is required for '--config <CONFIG>' but none was supplied")
                config = argv[i]
                i += 1
            else:
                config = String(arg[byte = 9 :])
            continue
        raise _unexpected(arg)
    if not config:
        usage = USAGE_LEGACY_REQUIRED
        raise Error("error: the following required arguments were not provided:\n  --config <CONFIG>")
    return GcArgs(SHOW_RUN, config.value(), apply)


def parse_gc(argv: List[String], mut usage: String) raises -> GcArgs:
    """The arguments of `tierstore gc ...` (`argv` from the program's name
    on). A usage error raises its message and leaves the usage line to print
    under it in `usage`."""
    usage = USAGE_GC
    if len(argv) < 3:
        return _page(SHOW_GC_USAGE_ERROR)
    var arg = argv[2]
    if arg == "-h" or arg == "--help":
        return _page(SHOW_GC_HELP)
    if arg == "help":
        if len(argv) == 3:
            return _page(SHOW_GC_HELP)
        if argv[3] == "legacy" and len(argv) == 4:
            return _page(SHOW_LEGACY_HELP)
        if argv[3] == "help" and len(argv) == 4:
            return _page(SHOW_GC_HELP)
        raise Error(String("error: unrecognized subcommand '", argv[3], "'"))
    if arg == "legacy":
        return _parse_legacy(argv, 3, usage)
    if arg.startswith("-") and arg != "-":
        raise _unexpected(arg)
    raise Error(String("error: unrecognized subcommand '", arg, "'"))
