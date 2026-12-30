# tierstore command reference

The sections of the command reference (`/reference/cli/`, which the build writes from `tierstore <command> --help`) of the
commands that both the Rust binary and the Mojo packages of `src/` answer: `attachments`, `gc`, `gc legacy`, `mount` and
`unmount`. A test of each holds the help it prints to its section here, byte for byte: in Rust
`crates/tierstore/src/server/verbs/reference_tests.rs`, in Mojo the tests of the verbs in `src/tierstore_fs`,
`src/tierstore_cache` and `src/tierstore_trees`. A changed help changes this file in the same pull request.

## tierstore attachments

```text
The attachments of the virtual build file system of a node; it serves nothing

Usage: tierstore attachments [OPTIONS]

Options:
      --config <CONFIG>  The node's configuration file, which has an `[[interface]]` with `type = "fs"` (needed)
  -h, --help             Print help
```

## tierstore gc

```text
Garbage collection of a cache node's cache directory

Usage: tierstore gc <COMMAND>

Commands:
  legacy  Remove the digest-v1 layout of the cache directory (obj/, .stage/ and extents-v1/ under local_cache.path), never packs-v2/
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tierstore gc legacy

```text
Remove the digest-v1 layout of the cache directory (obj/, .stage/ and extents-v1/ under local_cache.path), never packs-v2/

Usage: tierstore gc legacy [OPTIONS] --config <CONFIG>

Options:
      --config <CONFIG>  The configuration file of the cache node, whose `[local_cache]` names the directory
      --apply            Remove the files; without it the verb says what it would remove and writes nothing
  -h, --help             Print help
```

## tierstore mount

```text
Mount a tree of the node's store at a path, read-only, and stay in the foreground until Ctrl-C, SIGTERM or `tierstore unmount <path>`; its source names the agent tierstore-mount, so no host may be called that

Usage: tierstore mount [OPTIONS] <ID> <PATH>

Arguments:
  <ID>    The tree's id: 64 lower-case hex digits
  <PATH>  Where the tree is shown: on Linux, with CAP_SYS_ADMIN (root), an empty directory, bind-mounted; on macOS, and on Linux without CAP_SYS_ADMIN, a path where nothing is, made a link to the tree

Options:
      --config <PATH>  The node's configuration file, whose `mount-provider` interface, `trees.ttl_max` and `[content_addressed]` folder the mount uses; by default the package's node file (on Linux etc/tierstore/config.toml, on macOS usr/local/tierstore/etc/tierstore.toml, each from the root directory)
  -h, --help           Print help
```

## tierstore unmount

```text
Remove the mount `tierstore mount` made at a path and release its tree; it succeeds also when the tree was released already

Usage: tierstore unmount [OPTIONS] <PATH>

Arguments:
  <PATH>  The path the tree was mounted at

Options:
      --config <PATH>  The node's configuration file, whose `mount-provider` interface the unmount uses; by default the package's node file (on Linux etc/tierstore/config.toml, on macOS usr/local/tierstore/etc/tierstore.toml, each from the root directory)
  -h, --help           Print help
```
