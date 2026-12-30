# tierstore_measure

The farm measurement of the Mojo tierstore on a shared host: docs/design/mojo-tierstore.md, section 3.5 and step T26 of
section 6. A cache node shares every CPU with the jobs, and tierstore gets a weight on them, not cores of its own. This
package measures what that costs: tierstore's p99 read latency, through the mount and through the S3 front, with every
core busy, once with the weight only and once with two cores reserved for tierstore. The owner compares the two with
the bound of open question 11 of that page; the report gives no verdict.

It is a measurement, not a test (rule T10): its tests check what it reads, counts and writes, on the manual clock, and
never how long anything took. The plan of the run, the held script that starts it and how to read its report are in
docs/measurements/2026-12-shared-host-plan.md.

## The targets

| Target | What it is |
|---|---|
| `:tierstore_measure` | this package; building it runs its tests and the examples below |
| `:shared_host_bin` | the program (`bin/shared_host.mojo`), which `//:mojo` compiles |
| `:shared_host` | the measurement: the program run as a build action on the farm (`measure.bzl`), in no aggregate |

`buck2 build -c ts_measure.nonce=<n> //src/tierstore_measure:shared_host --out <dir>` measures and leaves
`shared-host.json` and `shared-host.md` in `<dir>`. A nonce not used before makes the farm run it again rather than
answer from its cache. `held/shared_host.sh` is that build, held: a dry run unless it is given `--run`.

## The program

`shared_host_main` is the program (`bin/shared_host.mojo` hands it its arguments): `main_with` on the CPUs this process
may use and the monotonic clock. `main_with` takes the CPUs and the clock from its caller, which is how the tests run it
small on the manual clock. Its status is 0 for a report written, 2 for flags refused (before anything runs) and 1 for a
run that failed. `parse_flags` reads the flags of flags.mojo's header and refuses a bad one by name.

```mojo
from std.testing import assert_equal
from clock import ManualClock
from tierstore_measure import main_with, parse_flags, shared_host_main

var args: List[String] = ["--out", "report", "--scratch", "work", "--reads", "500"]
var flags = parse_flags(args)
assert_equal(flags.reads, 500)
assert_equal(flags.nice, 10)  # the default
var bad: List[String] = ["--out", "report", "--scratch", "work", "--clients", "9"]
try:
    _ = parse_flags(bad)
except e:
    assert_equal(String(e), "shared-host: `--clients` is 9; it must be 1 to 8")
var cpus: List[Int] = [0, 1]
assert_equal(main_with(bad, cpus, ManualClock()), 2)  # refused before anything runs
assert_equal(shared_host_main(bad), 2)
```

## The arms

The farm's build actions are not root, so the measurement cannot set a cgroup's `CPUWeight` or `AllowedCPUs`. It uses
what a thread may set on itself instead (`plan.mojo`):

| Arm | tierstore's threads | The jobs (spinners) | The clients that read |
|---|---|---|---|
| `weight` | every CPU, nice 0 | one per CPU, on every CPU, at `--nice` (10) | every CPU, nice 0 |
| `reserved` | the last `--reserve` (2) CPUs, nice 0 | one per other CPU, on those, at `--nice` | the other CPUs, nice 0 |

A thread at nice 10 has about a tenth of the share of one at nice 0, as the jobs' slice at the default `CPUWeight` of
100 has of tierstore's unit at 1000. The reserved arm keeps the spinners' nice value: it is option 3 of section 3.5,
cores and the weight.

```mojo
from std.testing import assert_equal
from tierstore_measure import reserved_plan, weight_plan

var cpus: List[Int] = [0, 1, 2, 3, 4, 5, 6, 7]
var weight = weight_plan(cpus, 1, 10)
assert_equal(weight.spinners, 8)  # every CPU busy, tierstore on all of them
var reserved = reserved_plan(cpus, 2, 1, 10)
assert_equal(len(reserved.tierstore_cpus), 2)  # CPUs 6 and 7, tierstore's alone
assert_equal(reserved.spinners, 6)  # the jobs spin on the other six
```

`Load` is the jobs of an arm: it starts the plan's spinners, returns once each is spinning, and `stop` joins them.

```mojo
from std.testing import assert_equal
from host_probe.cpu_topology import CpuTopology
from tierstore_measure import ArmPlan, Load

var cpus = CpuTopology.detect().allowed_cpus()
var load = Load.start(ArmPlan("weight", cpus.copy(), cpus.copy(), 2, 19))
assert_equal(load.count(), 2)
assert_equal(load^.stop(), 2)
```

## The reads

Each arm starts a node of its own (`reads.mojo`): tierstore_service and the S3 front of tierstore_front on a loopback
port, over an upstream in memory holding 64 objects of 4 KiB, and the mount's adapter of tierstore_fs with
`--tree-readers` readers over a tree core whose store is on disk, with the sample tree of tierstore_fs's tests placed at
`files`. The farm gives a build action no `/dev/fuse`, so the kernel's end of the mount's connection is tierstore_fs's
fake kernel, a socket pair.

- The mount: one client keeps `--clients` READs of 4 KiB pages of `files/big.bin` in flight on the connection.
- The S3 front: `--clients` clients each GET the objects in turn, a connection for each GET.

Every answer is checked (each byte of a page, the status and the bytes of an object); a wrong one fails the run. Each
client counts `--reads` reads after `--warmup` it does not count.

## The report

`report_of` writes the report of a run: `shared-host.json`, one line for a program, and `shared-host.md` for the owner.
It refuses, by name, a run that lacks either arm, has one twice or one of another name, or has an arm with no read of a
path: a report always has both latencies. The same run gives the same bytes.

```mojo
from std.testing import assert_equal, assert_true
from tierstore_measure import ArmRun, SharedHostRun, report_of

var all: List[Int] = [0, 1, 2, 3]
var jobs: List[Int] = [0, 1]
var mine: List[Int] = [2, 3]
var reads: List[UInt64] = [1000, 3000, 2000]
var arms = List[ArmRun]()
arms.append(ArmRun("weight", all.copy(), all.copy(), 4, 10, reads.copy(), reads.copy()))
var run = SharedHostRun(all.copy(), 3, 0, 1, 1, arms.copy())
try:
    _ = report_of(run)
except e:
    assert_equal(String(e), "shared-host report: the run has no arm `reserved`")
arms.append(ArmRun("reserved", mine^, jobs^, 2, 10, reads.copy(), reads.copy()))
var report = report_of(SharedHostRun(all^, 3, 0, 1, 1, arms^))
assert_true('"p99_ns":3000' in report.json)
assert_true("| tree | 3.000 | 3.000 | +0.000 |" in report.markdown)
```

Percentiles are nearest-rank (the q-quantile of n sorted samples is the one of rank ceil(q * n)), as those of
crates/tierstore-measure; latencies are integers of nanoseconds, written in microseconds with three decimals, and CPU
sets as the kernel lists them.

```mojo
from std.testing import assert_equal
from tierstore_measure import Latency, cpu_ranges, latency_of, micros, micros_change, nearest_rank

var sorted = List[UInt64]()
for i in range(1, 101):
    sorted.append(UInt64(i))
assert_equal(nearest_rank(sorted, 99), 99)  # rank ceil(0.99 * 100)
var samples: List[UInt64] = [30, 10, 20]
assert_equal(latency_of(samples), Latency(3, 20, 30, 30))  # n, p50, p99, max
assert_equal(micros(1500), "1.500")
assert_equal(micros_change(2500, 1000), "-1.500")
var cpus: List[Int] = [9, 3, 0, 1, 2, 8]
assert_equal(cpu_ranges(cpus), "0-3,8-9")
```

## What it does not measure

- The kernel's side of the mount: FUSE's queue, the page cache, the context switches of a real `/dev/fuse`.
- A cgroup's weight or cpuset: nice values and thread affinity stand in for them (above).
- The cache of a node: the front's GETs go to the upstream in memory, the mount's reads to a pack on the action's disk.
- Other actions of the farm on the same worker, which the farm does not report.
