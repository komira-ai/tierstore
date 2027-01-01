# tierstore_config

The node file of the Mojo tierstore and its `--check-config`
(docs/design/mojo-tierstore.md, sections 5.2 and 5.3, step T2 of 6.2). A node
file is read with komira's `toml` and checked as the Rust release checks it:
the same keys, the same defaults, the same old names, and, for a refusal the
Rust release makes in its own words, the same line. A value of the wrong kind
is refused naming the key and the kind it takes, never the value, without
the line and column the Rust release's TOML reader adds.

- `load_config(path, host, flags)` reads the file at `path` to its
  `Settings`, in a `Loaded` with the lines to print on standard error (a note
  for an ignored setting, a warning for each key no release knows). A file it
  refuses raises the line `tierstore` prints after its name:
  `config file {path}: {key}: {why}`, or `reading the config file {path}: {why}`.
- `check_config_run(args, host)` is the whole run of
  `tierstore --config <file> --check-config`: a `CheckRun` with its exit
  status (0, or 2 for a refusal) and what it prints. After the load it makes
  the checks the Rust release makes before it starts: the key files of
  `[server]` (owned by the user the server runs as, mode 0600, of the right
  form), distinct key ids, the shortest secret, the bucket's name.
- `load_checked(path, host, flags)` is the same load and the same checks for a
  start (tierstore_service): it raises the line a refusal prints after
  `tierstore: `, and keeps the notes of a file it loads.
- `HostFacts` is what the checks read of the host: the user the process runs
  as, the memory, `STATE_DIRECTORY`, and the user and group names.
  `HostFacts.read` reads the user from this process and the names from the
  account files it is given, and takes the memory and `STATE_DIRECTORY` from
  its caller; a test builds its own.
- `RunFlags` holds the drain flags of the release before
  (`--drain-lb-wait`, `--drain-deadline`).

The keys of `[server]` are those of the Rust release, with its defaults and
bounds (`server.mojo`: the plain numbers in the order that release reads
them, then the paths, names and lists). A key of `[server]` that neither
release knows is warned and ignored, as the Rust release does,
so a file written for a later release still loads; the warning is one line
on standard error, `tierstore: config key server.<name> is not known to this
release and is ignored` (`unknown_key_line`).

What this release serves, and so what it accepts, is a cache node:
`[local_cache]` over an s3 `[cold_store]`, with s3, mount-provider and fs
interfaces. A part of the Rust release it does not serve (`[hot_store]`,
`[oci]`, `[cache]`, a `dir` or `memory` cold tier, the outbox, TLS, a node
with no `[local_cache]`) is refused by name, so a node whose file has it stays
on the Rust release.

Beside the Rust release's checks, the memory the file asks for is added up
(section 3.4: the pools of reads, cache buffers, connections and the fs
interface) and refused above `server.memory_limit` or the host's memory.
`load_checked` is that load and those checks for a start: it answers the
settings and the notes of a file that passes, and raises the line
`--check-config` prints (after `tierstore: `) for one that does not:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_config import HostFacts, RunFlags, load_checked

var said = String()
try:
    _ = load_checked("no-such-node.toml", HostFacts(euid=0, memory_bytes=0), RunFlags.none())
except e:
    said = String(e)
assert_equal(said, "reading the config file no-such-node.toml: No such file or directory (os error 2)")
```

A file that cannot be read is refused with its path, and so is a run
without `--check-config`, which is a start: the serving node's
(tierstore_node), not a check's:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_config import HostFacts, check_config_run

var args = List[String]()
args.append("--config")
args.append("no-such-node.toml")
args.append("--check-config")
var run = check_config_run(args, HostFacts(euid=0, memory_bytes=0))
assert_equal(run.status, 2)
assert_equal(
    run.stderr,
    "tierstore: reading the config file no-such-node.toml: No such file or directory (os error 2)\n",
)
```

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_config import HostFacts, check_config_run

var args = List[String]()
args.append("--config=node.toml")
var run = check_config_run(args, HostFacts(euid=0, memory_bytes=0))
assert_equal(run.status, 2)
assert_equal(
    run.stderr,
    "tierstore: a check needs --check-config: a start is the serving node's (tierstore_node), not this run's\n",
)
```

`parse_run_args` reads the command line of a run, as `check_config_run` and
the `tierstore` program read it: the file, `--check-config`, and the drain
flags in either spelling. An argument no run takes is refused with the line
the program prints after `tierstore: `:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_config import parse_run_args

var args: List[String] = ["--config", "node.toml", "--check-config", "--drain-lb-wait=15m", "--drain-deadline", "30s"]
var run = parse_run_args(args)
assert_equal(run.config.value(), "node.toml")
assert_equal(run.check, True)
assert_equal(run.flags.drain_lb_wait_ms.value(), UInt64(900000))
assert_equal(run.flags.drain_deadline_ms.value(), UInt64(30000))
var said = String()
var bad: List[String] = ["--serve"]
try:
    _ = parse_run_args(bad)
except e:
    said = String(e)
assert_equal(said, 'unexpected argument "--serve"')
```

`tree put` signs its requests with `read_access_key`: an access key in
either form, else a scoped key. A file that is neither is refused in an
access key's words, and one that cannot be read with the read's words:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_config import HostFacts
from tierstore_config.keys import read_access_key

var said = String()
try:
    _ = read_access_key("--key-file", "no-such.key", HostFacts(euid=0, memory_bytes=0))
except e:
    said = String(e)
assert_equal(said, "--key-file no-such.key: No such file or directory (os error 2)")
```
