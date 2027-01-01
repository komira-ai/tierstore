# tierstore_cli

The command line of the Mojo tierstore and its program, `tierstore`
(docs/design/mojo-tierstore.md, steps T19 and T19a of section 6, and section 5.4), as
the Rust release's `crates/tierstore/src/server/cli.rs` dispatches it.

- `Command.parse` (command.mojo) says which part of the program a command
  line reaches. A verb in first place is answered first: `update-hook` (with
  its `install-binary` form), `config-hook` and `tree`; the Rust release's
  other verbs (`verbs_not_here`) are refused by name. Then `--capabilities`,
  which takes no other flag, then `--version` (`-V`), `--help` and `-h`, the first
  of them that comes. Anything else is the run of a
  node file: a check with `--check-config`, a start without it. A line it
  refuses raises the whole of what the program writes to standard error.
- `run_with` (main.mojo) runs a command line and gives back its exit status
  and both streams; `tierstore_main` runs it on this process. A start is the
  serving node (tierstore_node's `serve_node`) on this host, with the CPUs
  komira's `host_probe` counts for the process, the system's mount, SIGTERM
  and SIGINT as its stop, and `READY=1` to the service manager at the
  `NOTIFY_SOCKET` the program is given; it writes its streams as it runs, so
  its run gives back its status alone. `update-hook` runs the systemd arm
  over this machine's ports, and `install-binary` puts the binary in place
  on this machine (tierstore_hook's `run_update_hook_here` and
  `run_install_binary_here`).
- `help_text` (help.mojo) is what `--help` and `-h` print: the Rust
  release's `tierstore --help`, byte for byte, held to the build's command
  reference of it (the section `## tierstore` of `//crates/tierstore:docs_cli`).
- `capabilities` and `version_text` (release.mojo) are what the build says of
  itself. This release lists no capability: none of the hand-over words, so
  an update hook switches to it or from it only by a restart.
- `host_from` (host.mojo) reads the host a check is made on from the files it
  is given; the program reads this host's files (`HostFiles.system`).

What this release does not do yet: it lists no hand-over word (step T20), so
an update hook moves a node to it or from it by a restart.

`--capabilities` lists nothing, and `--version` names the build:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_config import HostFacts
from tierstore_cli import Release, run_with

def no_host() -> HostFacts:
    return HostFacts(euid=0, memory_bytes=0)

var build = Release("1.2.3", "0123456789ab")
var caps_line: List[String] = ["tierstore", "--capabilities"]
var caps = run_with(caps_line, build, no_host)
assert_equal(caps.code, 0)
assert_equal(caps.out, "")
var version_line: List[String] = ["tierstore", "--version"]
var version = run_with(version_line, build, no_host)
assert_equal(version.out, "tierstore 1.2.3+0123456789ab\n")
```

A unit's command lines are a check and a start of the node file; a start
reads its file first, and one that is not there is refused, exit 2:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_config import HostFacts
from tierstore_cli import Command, Release, run_with

def no_host() -> HostFacts:
    return HostFacts(euid=0, memory_bytes=0)

var check_line: List[String] = ["tierstore", "--config", "/etc/tierstore/config.toml", "--check-config"]
var check = Command.parse(check_line)
assert_equal(check.kind, Command.CHECK)
assert_equal(check.run.config.value(), "/etc/tierstore/config.toml")
var start: List[String] = ["tierstore", "--config", "/no/such/node.toml"]
assert_equal(Command.parse(start).kind, Command.SERVE)
var run = run_with(start, Release("1.2.3", "0123456789ab"), no_host)
assert_equal(run.code, 2)
```

The install form of the update hook, as the plist of a Mac runs it, and a
verb of the Rust release this release does not have:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_cli import Command, verbs_not_here

var install_line: List[String] = [
    "tierstore", "update-hook", "install-binary", "--release", "/cur",
    "--run-as", "_tierstore", "--", "/usr/local/libexec/tierstore/tierstore", "--config", "/n.toml",
]
var install = Command.parse(install_line)
assert_equal(install.kind, Command.INSTALL_BINARY)
assert_equal(install.install.value().run_as.value().account, "_tierstore")
var volume_line: List[String] = ["tierstore", "cache-volume"]
assert_equal(Command.parse(volume_line).kind, Command.NOT_HERE)
assert_equal(verbs_not_here()[0], "attachments")
```

The host's memory is the `MemTotal` of a meminfo text, in bytes, and 0 when it
names none:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_cli import mem_total_bytes

assert_equal(mem_total_bytes("MemTotal: 4 kB\nMemFree: 1 kB\n"), UInt64(4096))
assert_equal(mem_total_bytes("MemFree: 1 kB\n"), UInt64(0))
```
