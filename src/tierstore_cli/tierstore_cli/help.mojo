# =============================================================================
# help.mojo: what `tierstore --help` and `-h` print: the help clap writes for
# the Rust release's flags of a start (crates/tierstore/src/server/cli.rs,
# `Args`, with `COMMANDS_HELP` of server/cli_text.rs after it), byte for byte.
# tests/test_help.mojo holds it to the section `## tierstore` of the command
# reference the build writes from the Rust binary's `--help`
# (`//crates/tierstore:docs_cli`), so a change of the Rust help fails that
# test until this text is changed with it.
# =============================================================================


def help_text() -> String:
    """The help `--help` and `-h` print on standard output (the module
    header), ending in a newline."""
    return String(
        "The flags of a start of the tierstore node, an S3 server in front of a small, fast store and a large, cheap one. Everything that describes the data path is in the file `--config` names; a flag that used to hold a setting of it is refused with the key that replaces it\n",
        "\n",
        "Usage: tierstore [OPTIONS]\n",
        "\n",
        "Options:\n",
        "      --config <PATH>  The configuration file: a TOML file that holds the interfaces, the tiers, the key files and the limits (`docs/configuration.md` lists every key). A start without it is refused with status 2\n",
        "  -h, --help           Print help\n",
        "  -V, --version        Print version\n",
        "\n",
        "Commands:\n",
        "  format-epoch   Pause and resume writes for a change of the stored format\n",
        "  entries        List and show the journal entries of keys\n",
        "  attachments    The attachments of the virtual build file system of a node; it serves nothing\n",
        "  gc             Garbage collection of a cache node's cache directory\n",
        "  stub-backfill  Give every key held only in the cold tier its stub in the hot tier, so that a create-only put of it is refused by the hot store's own write\n",
        "  tree           The trees of the node's store: a folder put as a tree, named by its id\n",
        "  mount          Mount a tree of the node's store at a path, read-only, and stay in the foreground until Ctrl-C, SIGTERM or `tierstore unmount <path>`; its source names the agent tierstore-mount, so no host may be called that\n",
        "  unmount        Remove the mount `tierstore mount` made at a path and release its tree; it succeeds also when the tree was released already\n",
        "  outbox         The outbox of a node that writes behind: the records it keeps for the operator, the drop of one, and the node's claims\n",
        "\n",
        "Each command answers `tierstore <command> --help`.\n",
    )
