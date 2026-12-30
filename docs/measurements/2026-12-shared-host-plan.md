# Plan: tierstore's read latency on a shared host, weight only and with reserved cores (December 2026)

Step T26 of [mojo-tierstore.md](../design/mojo-tierstore.md) (section 6.2): the farm measurement of its section 3.5. This page is
a **plan**. Nothing in it has been run, and it holds no figure. It is run with the held script below. The results go in a
document of their own beside this one, and the owner compares them with the bound of open question 11. T26 runs before step T21
switches the first node.

## Why

A cache node shares every CPU with the jobs. Today tierstore's unit has `CPUWeight=1000`, a sibling of `jobscheduler.slice` at the
default 100. A weight is a share, not a reserve. On a core where jobs run, tierstore waits its turn, so its latency grows with the
number of runnable job threads. Section 3.5 recommends keeping the weight only (its option 1) for the first switch. It moves to
reserved cores and the weight (option 3) only if this measurement fails. Open question 11 asks what p99 read latency, with every
core busy, is good enough to keep the weight only.

## What is measured

The program is `src/tierstore_measure` (its README has the detail). The Buck2 target `//src/tierstore_measure:shared_host` runs it as
one build action on the farm. It runs two arms one after the other, each with a node of its own:

| Arm | tierstore's threads | The jobs | The clients that read |
|---|---|---|---|
| `weight` | every CPU the action may use, nice 0 | one spinner per CPU, on every CPU, at nice 10 | every CPU, nice 0 |
| `reserved` | the last 2 of those CPUs, nice 0 | one spinner per other CPU, on those, at nice 10 | the other CPUs, nice 0 |

In each arm, tierstore serves two kinds of read:

- **Through the mount.** One client keeps 4 READs of 4 KiB in flight on the mount's connection, which has 4 readers. The reads are
  pages of a 300000-byte file of a placed tree.
- **Through the S3 front.** 4 clients each GET 64 objects of 4 KiB in turn, with a new connection for each GET.

With the spinners running, the mount's reads come first and the front's after them, so neither path's load is in the other's
figures. Each client counts 2000 reads, after 200 that it does not count. So each arm has 2000 reads of the mount and 8000 GETs of the
front. A read's latency is the monotonic clock's time from just before its request is sent to just after its whole answer is read.
Every answer is checked byte for byte, and a wrong one fails the run. The report gives, for each arm and each path, the count, the
p50, the p99 and the largest latency. It also gives the change of each p99 from the weight arm to the reserved arm. The percentiles
are nearest-rank, as those of `crates/tierstore-measure`.

## How this stands in for a cache node

A build action runs as a user that is not root, with no `/dev/fuse` and no network (docs/farm.md). The measurement therefore takes
what such an action can have. Each stand-in is named here so that the owner reads the figures for what they are:

- **The weight is a nice value.** An action cannot set a cgroup's `CPUWeight`. A thread can raise its own nice value, and the
  scheduler weighs threads by nice value as it weighs cgroups by `CPUWeight`. The weight of nice 0 is 1024 and that of nice 10 is
  110, a ratio of about 9.3. `CPUWeight=1000` against 100 is a ratio of 10. The spinners take nice 10 (`--nice`). tierstore's
  threads and the clients keep nice 0.
- **A reserved core is a thread's affinity.** An action cannot set `AllowedCPUs=` on a slice. A thread can confine itself to some
  of the CPUs it may use. tierstore's threads are started while the thread starting them is confined to the reserved CPUs, and
  they inherit that confinement. The service is sized for that many CPUs, as section 3.5 says a smaller cpuset would size it. The
  spinners and the clients confine themselves to the other CPUs. The reserved arm keeps the spinners' nice value, so it measures
  option 3 (cores and the weight).
- **The kernel's end of the mount is a socket pair.** This is the fake kernel of `tierstore_fs`'s tests. The adapter, its readers,
  the tree core and its store on disk are those of the node. FUSE's queue in the kernel, the page cache and the context switches of
  `/dev/fuse` are not in the figures.
- **The upstream is in memory, and nothing is cached.** The S3 front of step T5 passes every GET to the upstream, and here the
  upstream is in memory. The front's figures are those of tierstore's HTTP and SigV4 work, and of the client's own work for a GET:
  a new loopback connection, its write and the read of the answer (the request is signed before the clock is read).
- **The jobs are spinners.** A spinner is a thread that computes and never sleeps, as a compile does. It does not touch memory or
  files as a compile does.

## The steps

The script is `src/tierstore_measure/held/shared_host.sh`, the place this package keeps its held scripts. It is a dry run unless
it is given `--run`. It never forces: a run whose report folder is already there is refused before anything starts, and the
script removes nothing. It touches no host, because the builds run where the farm runs actions.

1. Check out `main` at a commit that has this page, with a `.buckconfig.local` that names the farm (docs/farm.md) and the buck2
   release that `.github/workflows/farm.yml` pins.
2. Dry run, from the root of the checkout:
   `src/tierstore_measure/held/shared_host.sh --buck2 <buck2> --out <dir> --nonce <prefix>`.
   It prints the three builds it would start, one per run. Each run's nonce is `<prefix>-<i>`. Pick a prefix not used before, so
   that the farm measures again instead of answering from its action cache.
3. Run the same command with `--run` added. Each build's summary line should read `Commands: N (cached: N, remote: N, local: 0)`
   with `remote` at least 1. A build whose measurement came from the cache (`remote: 0`) measured nothing new, so run it again with
   another prefix.
4. Each `<dir>/<prefix>-<i>` then holds `shared-host.md` and `shared-host.json`. Write the results document beside this page. Give
   each run whole, with its nonce and the CPUs its report names. Mark every figure as measured. The farm does not say which worker
   ran an action, so runs may differ by worker.

## What the owner decides

The owner reads the p99 of each path in the weight arm against the bound of open question 11. If it is within the bound, the first
switch keeps option 1 and reserves no core. If it is not, the reserved arm's p99s show what two reserved cores buy, and the
host package moves to option 3 for that switch. The report gives no verdict of its own.

## Not measured here

- The kernel's part of a read through a real mount (above).
- A cgroup weight or a cpuset as systemd sets them. The nice values and affinities above stand in for them.
- A cache hit or miss of a node's cache. The S3 front of step T5 reads no cache.
- The memory and file traffic of real jobs. The spinners compute only.
- Other actions that the farm runs on the same worker at the same time.
