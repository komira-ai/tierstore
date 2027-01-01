# tierstore_hook

The update hook and the config hook of the Mojo tierstore
(docs/design/mojo-tierstore.md, step T18 of section 6), as the Rust release's
`crates/tierstore/src/server/update_hook/` has them and its contract
`crates/tierstore/docs/update-hook.md` describes them.

- `run_update_hook` and `run_config_hook` (verb.mojo) read the command line
  (`<step> [<artifact>] --params <file>`, args.mojo) and the params file
  (params.mojo; the config hook fills in the defaults of its system), run the
  step on a `StepRunner` and give back the exit status (0, 1 or 75), the last
  line of standard output (one JSON object, report.mojo) and the words for
  standard error.
- `Record` (record.mojo) is the hook's record, `state.json` and
  `config-state.json`, byte for byte the Rust release's: it reads and writes
  the bytes of the stored-format fixtures `hook_record_*.json`.
- `SystemdArm` runs the update hook's `prepare` and `rollback` of the systemd
  arm (systemd*.mojo) over `SystemdPorts` (ports.mojo): the units, markers,
  host, instances, clock and state of the machine. `prepare` picks the mode
  from the node's file (shape.mojo, old_layout.mojo) and the releases'
  capabilities; `rollback` waits for the drains it looks at (look.mojo).
- `InstallBinary` (args.mojo) is the command line of the form a unit runs
  before it starts the service, `update-hook install-binary [--release <dir>]
  [--run-as <account> -- <program> <args>...]`; `run_install_binary`
  (install_binary.mojo) does it: it puts the binary of a release at the
  service binary path and, with `--run-as`, executes the program as the account.
- `Machine` (machine.mojo, with machine_units, machine_files, machine_http and
  machine_binary) is the `SystemdPorts` of a real host over a root directory
  (the program gives `/`): the units through `systemctl`, the markers, the state
  directory with its lock and its atomically replaced `state.json`, the GET of
  the instances' port, the releases' binaries (capabilities and check-config) and
  the copy of the binary the units run. Every program it runs goes through a
  `Runner` (runner.mojo): `SystemRunner` runs it with a time limit, an output cap
  and a closed environment; `FakeRunner` (testing_runner.mojo) answers from a
  script. `run_update_hook_here` and `run_install_binary_here` (here.mojo) are
  the verb and the install form on this machine. `BinaryArm` (verb.mojo) is the
  arm of a program that has no ports; it refuses every step by name.

The other steps of the systemd arm, the launchd arm and the steps of the config
hook come with the steps that port them; a step this release has no code for is
refused by name, and so is every step of `BinaryArm`.

The examples run on the tests' fake machine (`tierstore_hook.testing`).

A step's last line is the JSON object the contract names, its keys in byte
order:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_hook.report import Done, Reason

var done = Done.deferred(Reason.HOST_NOT_READY, "later", 30)
assert_equal(done.outcome.code(), 75)
assert_equal(
    done.report.to_line(),
    '{"class":"environment","detail":"later","promotion_pending":false,"reason":"host_not_ready","retry_after_secs":30,"reversible":true}',
)
```

A record at rest is written as the Rust release writes it, and read back the
same:

<!-- mojo-hidden from std.testing import assert_equal, assert_true -->
```mojo
from tierstore_hook.ports import Instance
from tierstore_hook.record import Record

var rest = Record.idle(Instance.A)
var bytes = rest.encode()
assert_equal(
    String(from_utf8=bytes),
    '{\n  "kind": "single",\n  "live": "a",\n  "markers": [],\n  "schema": 1,\n  "updating": false\n}\n',
)
assert_true(Record.decode(Span(bytes)) == rest)
```

`prepare` on a host that runs the old release on instance a records the
update, and `rollback` after it starts nothing and sets the record at rest:

<!-- mojo-hidden from std.testing import assert_equal, assert_true -->
```mojo
from tierstore_hook.args import Step
from tierstore_hook.ports import Instance
from tierstore_hook.record import Record
from tierstore_hook.testing import FakeSystemd, NEW, OLD, assert_ok, params

var fake = FakeSystemd.installed()
var p = params(NEW, OLD)
assert_ok(fake.run(Step.PREPARE, p))
assert_true(fake.record().updating)
assert_ok(fake.run_as_hostkeeper(Step.ROLLBACK, p))
assert_true(fake.record() == Record.idle(Instance.A))
assert_equal(len(fake.running()), 1)
```

`run_update_hook` takes the command line (the program name and the verb first)
and a `StepRunner`, and gives back the exit status, the last line and the words
for standard error. A command line that is refused runs no step and reads no
file: the failure is `bad_args`, and the runner is not touched:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_hook.testing import FakeSystemd
from tierstore_hook.verb import SystemdArm, run_update_hook

var arm = SystemdArm(FakeSystemd.empty())
var args: List[String] = ["tierstore", "update-hook"]
var got = run_update_hook(args, arm)
assert_equal(got.code, 1)
assert_equal(
    got.out,
    '{"class":"environment","detail":"no step given","promotion_pending":false,"reason":"bad_args","reversible":true}\n',
)
assert_equal(got.err, "tierstore update-hook: no step given\n")
assert_equal(arm.ports.calls(), 0)
```

`run_config_hook` is the same verb for the config package, with its own name in
the words for standard error; a `prepare` without the staged release directory
is refused before the params file is read:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_hook.verb import ConfigArm, run_config_hook

var arm = ConfigArm()
var args: List[String] = ["tierstore", "config-hook", "prepare", "--params", "params.toml"]
var got = run_config_hook(args, arm)
assert_equal(got.code, 1)
assert_equal(
    got.out,
    '{"class":"environment","detail":"prepare needs the staged release directory","promotion_pending":false,"reason":"bad_args","reversible":true}\n',
)
assert_equal(got.err, "tierstore config-hook: prepare needs the staged release directory\n")
```

The install form reads the command line of the plist of a Mac, and puts the
binary of the release it names in place on this machine; a line it refuses exits
2 with the usage, and a release that is not there exits 1:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_hook.args import InstallBinary
from tierstore_hook.install_binary import INSTALL_BINARY_USAGE, run_install_binary, selects_install_binary

var words: List[String] = ["--release", "/cur", "--run-as", "_tierstore", "--", "/usr/local/libexec/tierstore/tierstore"]
var form = InstallBinary.parse(words)
assert_equal(form.release.value(), "/cur")
assert_equal(form.run_as.value().program, "/usr/local/libexec/tierstore/tierstore")
var line: List[String] = ["tierstore", "update-hook", "install-binary", "--bogus"]
assert_equal(selects_install_binary(line), True)
var got = run_install_binary(line)
assert_equal(got.code, 2)
assert_equal(got.err, String('tierstore update-hook install-binary: unexpected argument "--bogus"\n', INSTALL_BINARY_USAGE, "\n"))
var gone: List[String] = ["tierstore", "update-hook", "install-binary", "--release", "/nonexistent-tierstore-release"]
assert_equal(run_install_binary(gone).code, 1)
```

`BinaryArm` refuses every step by name once the command line and the params
were read:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_hook.verb import BinaryArm, run_update_hook

var arm = BinaryArm()
var args: List[String] = ["tierstore", "update-hook", "verify"]
var got = run_update_hook(args, arm)
assert_equal(got.code, 1)
assert_equal(got.err, "tierstore update-hook: --params <file> is required\n")
```
