# tierstore-blackbox

The black-box test of a released `tierstore`: the binary of the package under test, started with a
node file of the farm's shape and driven only from outside, as the job agent drives its mount
provider. None of the node's runtime is linked in (the driver links the tree-list format, to write
trees, and the provider's messages): it sees the node's provider socket, its mount, the `/metricz`
of its S3 front, its process (`/proc/<pid>/status`, signals) and the files of its cache directory.

Four programs:

- `tierstore-blackbox`, the driver. It runs the cases below, each against a node of its own in
  `<scratch>/<case>`, prints `PASS <case>: ...` or `FAIL <case>: ...` for each, and exits 0 when
  every case passed, 1 when one failed, 2 when its flags are refused.
- `fake-s3`, the node's upstream: the loopback S3 service of `objstore_s3::s3::fake` as a program
  of its own, with a control socket that stalls or fails every request under a key prefix
  (`src/fake.rs` has its commands; `stats` also counts the requests it has handled by method). It serves on `--listen <address>`, or a free loopback port, and holds every answer `--answer-delay-ms <n>` milliseconds when asked (0 otherwise). The node is pointed at it by its file (`[cold_store] endpoint`).
- `tierstore-mac-check`, the driver of the black-box test of the release's macOS build on a farm
  Mac ([The Mac check](#the-mac-check)).
- `tierstore-bench`, the passthrough bench: one client through a node and the same client straight
  to its upstream ([The passthrough bench](#the-passthrough-bench)); with `--pass heap`, the heap
  bench ([The heap bench](#the-heap-bench)).

## The node

A build node of the farm's shape (`src/config.rs`): a local cache over an S3 upstream, the
`mount-provider` interface and the `fs` interface (the FUSE mount, served in the node's process),
the S3 front on a free loopback port. It has the rig's own paths, user and group, and no name,
address or key of the farm. Every key of `[trees]` is the node's default, but `max_placements` in
`t2-placements` (set to the value the case holds, 1,024 by default, the node's own default too) and
in `t3-stall` (above the Prepares that arrive, so that every one is placed) and in `release-burst`
(the value it holds, as `t2-placements`).

The cases `node-file` and `presentation` start the node on the farm's own file instead: the Linux
build node's `config.toml`, as `crates/tierstore/tests/live_configs/linux-build-node.toml` keeps it,
moved onto the case's directory (`src/farm.rs`). Each change replaces a literal that the file has a
stated number of times: every path below the case's directory (the provider's and the hand-over's
sockets and the mount point at the rig's own paths, the cache at `cache/build-cas`, the key files
and hostkeeper's facts file), the S3 front on a free loopback port, the cold store at the rig's
`fake-s3`, `fs.owner` and `client_group` the rig's own ids, the cache's budget the case's, and the put
directory's floor of free bytes 1 MiB. Every other key is the farm's; a farm file that gains or loses
one of those literals fails the case rather than starting a node on a file that is not the farm's.
A test (`src/farm_tests.rs`) holds every file `live_configs/sources.sha256` names to what runs it:
the Linux build node's file this driver, the Mac's the Mac check (below), the Mac's before its
switch nothing (every release refuses it), and `mac-fs.toml` nothing (no node's file).

The mount is made with `allow_other`, which tierstore always asks for and which a user other than
root gets only by `/etc/fuse.conf`, so a case that mounts needs `/dev/fuse` and a right to mount
with it. `start-without-fs` alone has no `fs` interface in its node file, and so no mount provider
either (tierstore refuses a file with a provider and no `fs` interface), and needs neither: it runs
as an ordinary user with no capabilities and no network.

What each case needs of the host it runs on:

| case | mount (`/dev/fuse`, and `CAP_SYS_ADMIN` or a setuid `fusermount3` with `user_allow_other`) | more |
|---|---|---|
| `start-without-fs` | no | nothing: an ordinary user, the package unpacked |
| `node-file` | yes | - |
| `presentation` | yes | `unshare` of util-linux 2.38 or later in the namespace of the run, for the stand-in job's namespace (below) |
| `t1-cycles`, `t2-placements`, `t3-stall` | yes | - |
| `release-burst` | yes | as many open files as `max_placements` and its own (it raises its limit to the hard one) |
| `upstream-errors` | yes | the node's pid, for its resident memory |
| `restart` | yes | to kill the node and start it again on the same files |
| `restart-held` | yes | as `switch` |
| `disk-full` | yes | a small file system of its own for the cache (`--small-disk`) |
| `switch` | yes | `/bin/sh` and a free loopback port; the node file names `server.handoff_socket` and a fixed port for the S3 front, and the rig serves each of the two units a notify socket (below) |

A run that is not root and selects a case that mounts runs itself again in a user namespace and a mount namespace of its own, where its user and group are root's, with `unshare --user --map-root-user --mount` (util-linux) and the same arguments
plus the hidden flag `--in-namespace`; the node opens `/dev/fuse` and mounts there, with the ids it writes into its node file (`owner`, `client_group`) read from inside the namespace, and nothing outside sees its mount.
A run that is root, or has the flag, runs the cases where it is. A host needs unprivileged user namespaces for that, and a farm job needs `/dev/fuse`.

The stand-in job of `presentation` (`src/job.rs`) is the driver run again with the hidden flag `--stand-in-job` and its arguments, under `unshare --user --map-user=1000 --map-group=1000`: a user namespace of its own, inside the run's, whose uid and gid 1000
are the ids the node's namespace serves the mount to. So it is uid 1000 of a container over the ids `fs.owner` names, as a farm job is over the subordinate ids of the farm's file. It looks at its tree's directory and its put directory, reads a file of its tree,
commits a file to its put directory (the `.part` written and renamed) and prints what it saw, which the rig reads back.

## The cases

A tree is written into the upstream as a CAS service writes one: its files in one pack under
`cas/p/`, its version 2 tree list under `cas/l/<id>` and the L2 sidecar under `cas/l2/<id>`
(`src/tree.rs`). The agent's source is `(blackbox-agent, js.<case>-<n>, 0)`, no attempt, as the
agent on main names it. A read is every file's bytes against their SHA-256, the link and the empty
file. Where a case asks again as the agent does, a Mount answered "unavailable" is followed, a second
later, by a Prepare and a Mount again, for at most the agent's budget for a tree (120 s,
`--mount-provider-wait`'s default).

| case | what it does | passes when | the failure it is the test of |
|---|---|---|---|
| `start-without-fs` | a node with no `fs` interface and no mount provider, started first: its `/readyz`, a read through its S3 front of a pack in the upstream, then a Prepare | `/readyz` answers 200; the front serves the pack's bytes from the upstream; the Prepare has no answer | a package that cannot start, or serve its cache, as an ordinary user without its mount |
| `node-file` | the node on the farm's own Linux build node file (above). The update check of `tierstore update-hook verify`: its two trees (one with its L2 sidecar, one with its list alone), the sources 0 and 1 of the run `js.tierstore-verify` of the agent `tierstore-verify`, each prepared, mounted, read and released; then three trees of jobs written into the cold store, one with its sidecar, one with its list alone (no sidecar) and one of 16,384 files of 1 KiB, each asked for as the agent asks, read and released | the check's trees read byte-exact, and the cold store had no request for any of their five keys (two lists, two sidecar keys, the pack), which the node serves itself; each tree of a job reads byte-exact; no placement is left 60 s after the last Release | a node whose update check reads its trees from the cold store, which fails every update of a host whose cold store does not hold them; a tree without its sidecar refused |
| `presentation` | the node on the farm's file; two sources of one tree, one naming no attempt and one its attempt 2, each asked for as the agent asks; for each, the stand-in job (above) with the tree's directory and the put directory `<mountpoint>/put/cas/b/blackbox/n<n>` | each Mount answers the documented directory, `<mountpoint>/mount-provider/<agent hex>/<run hex>/<index>` or `.../a<attempt>/<index>` (`crates/tierstore/docs/configuration.md`, `params.mountpoint`); the job, uid and gid 1000, sees its tree's directory as a directory of its own ids, mode 0755, reads its file byte-exact, sees its put directory as a directory of its own ids, mode 0700, and commits its file, which reaches the cold store as `cas/b/blackbox/n<n>/out`; no placement is left 60 s after the last Release | a path of another shape, which the agent's jobs do not find; a tree or put directory presented as another owner's or with another mode, which a job of uid 1000 cannot use |
| `t1-cycles` (T1) | 2,100 cycles, one after another, of Prepare, Mount, read, Release of a tree of 16 files of 4 KiB, at the node's defaults | every step of every cycle succeeds at its first ask; no placement is left 60 s after the last Release | placements that a Release does not free: the cycle after `trees.max_placements` (1,025) is refused |
| `t2-placements` (T2) | 1,024 sources prepared, mounted and read (held, as running jobs hold their trees), then a burst of 64 more Prepares, a Mount of each, then the Releases of the held 1,024 | each Mount of the burst is "unavailable" for too many placements (none succeeds, none is a refusal that fails the job); within 60 s of the Releases every source of the burst has its tree; no placement is left 60 s after | a Release that leaves the place counted while the mount holds the tree (komira-ai/tierstore#619) |
| `release-burst` | 1,024 sources (`max_placements`) prepared and mounted, a file of each held open, as a running job's process holds its input; every one released while its file is held; then a burst of 64 new sources, each asked for as the agent asks; then the files closed and the burst released | every source of the burst gets its tree, read as the tree, within the agent's budget (a count, no time is judged); no placement is left 60 s after the last Release | held trees whose places their Releases do not free, so that a burst after them is refused for too many placements |
| `t3-stall` (T3) | the reads of every pack stalled for 300 s while 3,000 Prepares of new sources of one tree of 16,384 files arrive evenly over the first 60 s; the lists and sidecars are served, so the node places each tree and queues its reads | every 5 s under the stall, each bounded gauge the node shows is within the limit it shows beside it (`tierstore_provider_prefetch_queued_bytes`, `tierstore_provider_preparing`, `tierstore_provider_sources`, `tierstore_blocking_threads`, each with `<gauge>_limit`); the stall held requests of the node; the queue gauges are 0 within 120 s of the stall's end; once every source is released `tierstore_provider_sources` is 0, no bound is over its limit and no placement is left. No resident memory is judged: what the allocator keeps is not a bound of the node | no bound on the heap of the reads queued while the upstream stalls (komira-ai/tierstore#613); a release that does not show a bound, which cannot be held to it |
| `restart` | the node killed (SIGKILL) right after a Prepare's answer, and again after a second source's placement is on disk, each time started again on the same files | each source, asked again as the agent asks, gets its tree, read as the tree, within the agent's budget | a node that forgets or refuses a source it was asked to prepare before a crash |
| `restart-held` | the node run as the two units of `switch`; 4 sources asked for and a file of each held open; then the node restarted (`systemctl restart`), and then crashed and started again, each with the descriptor its store kept | after each, every held file reads as its tree through the descriptor held, and a Prepare and a Mount of each source again (the agent asking as it does when its provider comes back, with no restart of the agent) get its tree within the agent's budget; no placement is left 60 s after the last Release | a node that, after a restart, loses the mounts a client holds or refuses the sources the client asks for again |
| `switch` | the node run as the two units `tierstore@a` and `tierstore@b` of `packaging/hostkeeper/units/tierstore@.service` (below), switched by each way, in this order: `hand-over` (the update hook: the other instance started while the live one runs, which hands its sockets and mount over and exits 0 by itself), `restart` (SIGTERM, the wait, the same instance started with the descriptor its store kept), `crash` (SIGKILL, the same), `force` (each running instance stopped, which drops its store, then both instances started at once, as hostkeeper's force does when both markers exist) and `force-one` (the same with only the live instance started). Before each, a source is mounted and read and kept; after it a job asks as the agent does (Prepare, Mount, a read of the tree through the mount, `/readyz` read at each attempt) | a tree is read through the mount within the agent's budget after each way; a read that fails while `/readyz` is not 200 is noted and asked again; the source kept from before reads again after `hand-over`, `restart` and `crash` (after a force it is cut, which is noted); exactly one instance runs at the end of each way | a switch that leaves a dead mount behind a node that says it is ready: released tierstore, with both instances started at once, aborts the second start, which detaches the first one's mount, and answers `/readyz` 200 while every lookup answers ENOTCONN (os error 107) |
| `upstream-errors` | every request to the upstream answered 503 for 60 s, while 8 sources ask for a tree not yet in the cache once a second | every answer meanwhile is "unavailable" with a reason (the start waits): never a tree, never a refusal that fails the job; the resident memory stays under idle plus 1 GiB; once the upstream serves, every source gets its tree | an upstream failure turned into a failed job, or into memory that grows while the starts wait |
| `disk-full` | the cache on a file system of its own (`--small-disk`), filled to its last byte by a ballast file; 5 cycles of a tree not in the cache; the ballast removed; one more source | each answer is a tree read as the tree, a read that fails as the job sees it (an error of the mount, never other bytes), or a refusal with its reason; each Release succeeds; the node lives through it; once the disk has room, the new source gets its tree | a full disk that crashes the node, answers nothing, or serves wrong bytes |

The two units of `switch` are what systemd gives `tierstore@.service` (`FileDescriptorStoreMax=1`, `FileDescriptorStorePreserve=restart`), emulated by the rig (`src/manager.rs`): each has a datagram socket, `NOTIFY_SOCKET`
of its instance, served by a thread that takes `FDSTORE=1` with `FDNAME=` (the descriptor is kept; a second one while the store is full is refused and closed, as systemd refuses it), `FDSTOREREMOVE=1` with `FDNAME=`, and
`BARRIER=1` (the descriptor it carries is closed at once, which releases the node's wait), and ignores `READY=1` and the rest. An instance is started with the descriptor its store holds as systemd starts one: at descriptor 3, with `LISTEN_FDS=1`,
`LISTEN_FDNAMES` and `LISTEN_PID` its own pid, by `/bin/sh` that takes the descriptor as its standard input and runs the program (no `unsafe` code); an instance whose store is empty has none of the three. A store lives across `restart` and `crash` and
is dropped when its instance stops, by a force or by its exit in a hand-over. Both instances read the one node file. `hand-over` fails when the live instance does not exit with status 0 by itself within 30 s; `force` fails when no instance comes up (an instance that aborts is noted).

Every case also fails when the node is not running at its end, and when it does not end as asked
(status 0, or by the SIGTERM) when its rig stops it. Each call on the provider's socket waits as
long as the agent's does (Prepare 10 s, Mount 30 s, Release 5 s) and is "no answer" after that; a
node gets 60 s for its start line. A tree that comes after its case's deadline fails the case as
one that does not come. `t3-stall` reads the bounded gauges and their limits, which a release
without them fails. Each wait is a bound on a condition
the case looks for (once a second, or every 5 s for the memory or the gauges), never a pause whose length is the
test.

The numbers are the plan's; the flags `--cycles`, `--max-placements`, `--burst`, `--prepares`,
`--arrival-secs`, `--stall-secs`, `--stall-files`, `--memory-bound-mib`, `--errors-secs` and
`--sample-secs` change them, for a quick run by hand.

### The contract cases

`node-file`, `presentation`, `t3-stall`, `release-burst` and `restart-held` are the mount
provider's contract as the farm's job agent holds it. `//crates/tierstore-blackbox:contract` runs
them on the farm (`:contract_driver` is `:driver` with those five `--case` flags) against the
package's pin, the latest release's `.deb` (v0.3.244), with `devices = ["fuse"]`, as `:switch`
does, and it waits on the farm as `:switch` does (below). Each case is shown to fail against the
model of a node that does what the release of its incident did (`src/cases/contract_tests.rs`).

## Running it

The two programs are the package's `:bin` (`//crates/tierstore-blackbox:bin`, buildrules' target of
every binary of a member), and the tests of the driver and of `fake-s3` themselves (against the
model of a node in `src/cases/model.rs`, and against the crate's own programs) are its `:test`, as
for every member.

The released package is tested by `//crates/tierstore-blackbox:released`, a `blackbox_test` of
buildrules (`rules/blackbox`): `buck2 test` of it, on the farm, unpacks the pinned `.deb` of a
release onto the farm's base image, named by its digest, and runs `:driver` with that root as its
one argument. `:driver` (`blackbox.bzl`) is the driver and `fake-s3` copied into one directory;
given only a root, the driver takes the binary at `<root>/usr/libexec/tierstore/tierstore`, the
`fake-s3` beside itself and the scratch directory `<root>/var/tmp/tierstore-blackbox`, and runs the
cases that need no mount. A cache in a case's directory gets half the scratch's file system, at
most 1,024 MiB: a farm job's is 1 GiB.

```sh
buck2 test //crates/tierstore-blackbox:released
```

A release passes the package it is about to publish in place of the pin:

```sh
buck2 test //crates/tierstore-blackbox:released \
    -c blackbox.tierstore_url=<url> -c blackbox.tierstore_sha256=<sha256> -c blackbox.tierstore_size=<bytes>
```

A farm job is an ordinary user with no capabilities, no `/dev/fuse` and no network but loopback, so
`:released` runs `start-without-fs` alone. The cases that mount (every other case of the table
above) wait for `blackbox_test` to offer `/dev/fuse` and a right to mount on the farm; until then
nothing runs them but `:switch` and `:contract` (each red on the farm for that reason), and their code is tested against the model of a node. `:switch` runs the case `switch` alone
against the package's pin, the latest release's `.deb` (`:switch_driver` is `:driver` with `--case switch`), with `devices = ["fuse"]`, which asks the farm for `/dev/fuse`; the driver makes its own namespaces
for the node (above). The farm does not pass `/dev/fuse` to a job yet (buildrules' `rules/blackbox` README, "A FUSE mount"), so until it does `:switch` is red on the farm for that reason; it is in no workflow, and it takes a release's package by
the same `-c blackbox.tierstore_*` keys as `:released`. Against the released package it fails `force`. The driver's other form
names its programs and its scratch, for a host that can mount:

```sh
tierstore-blackbox --tierstore <binary> --fake-s3 <fake-s3> --scratch <dir> [--small-disk <fs>] [--case <name>]...
```

Each case's directory keeps the node file and the logs of both programs (`logs/tierstore.out`,
`.err`, `logs/fake-s3.out`, `.err`); a program that ends before its start line is reported with the
first line it wrote to its standard error, since a farm job leaves no log to read.

## The passthrough bench

`tierstore-bench` measures what a tierstore node adds to a read or a write that goes through it. It
runs one client, `objstore_s3::s3::S3Store` with the node's access key, against two ways to the same
bytes on one machine: the S3 front of a node (the node arm), and `fake-s3`, the node's own upstream
(the direct arm). It starts both: `fake-s3` with `--answer-delay-ms` (`--upstream-delay-ms`, 10 by
default, a stand-in for a real upstream's first-byte time, so that one more round trip to the
upstream costs what it would), and the node as the black-box cases start it, without `fs`, with
`write_through = true` and `max_concurrent_fills = 16` in `[local_cache]`. The keys are
`cas/bench/...`, under the policy prefix that caches. The objects are pseudo-random bytes of their
key (8 MiB by default); the upstream's objects are written straight into `fake-s3`, never through
the node. Every PUT is one streamed PUT with an unsigned payload, every read one whole GET drained
to its end, and every answer is checked for its status, its length and its bytes.

The passes, each printed as `ROW <pass> arm=<node|direct|disk> n=<requests> p50_ms=... p90_ms=...
p99_ms=... max_ms=... wall_ms=... mib_s=...`:

| pass | what it does |
|---|---|
| `put-8m` | `--put-count` PUTs of one object each to fresh keys, the two arms alternating, which goes first alternating too; then the PUTs through the node are read back from the upstream (`CHECK`) |
| `miss-8m` | `--miss-count` objects written into the upstream, each read whole through the node (a miss) and straight from `fake-s3`, alternating as above |
| `c16-miss` | `--objects` objects written into the upstream and read by `--readers` lanes at once, each lane taking its share whole: through the node first (the misses fill the cache), then straight from `fake-s3` |
| `c16-hit-warm` | the same objects through the node again, `--hit-rounds` rounds, the page cache as it is |
| `c16-hit-cold` | as `c16-hit-warm`, with every regular file under the node's cache directory taken out of the page cache (written to the disk, then `posix_fadvise` `DONTNEED`) before each round, so that the hits read the disk |
| `disk-c16` | the disk's own rate for the same bytes: after the same eviction, `--readers` threads each read their share of the cache's files whole with `pread`, 8 MiB at a time, with no tierstore involved |
| `c16-direct` | the lanes against `fake-s3` for the same objects, `--hit-rounds` rounds |

The paired passes (`put-8m`, `miss-8m`) also print `PAIR <pass> n=<pairs>
node_minus_direct_p50_ms=<ms>`: the p50 of the node's time less the direct arm's, over the pairs.

Each pass is sampled before and after, and prints, after its rows:

- `COUNTERS <pass> name{labels}=change ...`: the change of every `tierstore_cache_*`,
  `tierstore_s3_*` and upstream series of the node's `/metricz` that moved (histogram buckets left
  out), so that hits, misses, fills and fills skipped for want of a slot show;
- `UPSTREAM <pass> get=<n> head=<n> put=<n> ...`: the requests `fake-s3` handled in the pass, by
  method, from its control socket's `stats`. A HEAD the node sends of its own (the `LOCATE` of an
  object whose GET answered over `whole_fill_limit`) is in no counter of the node's, so this is where
  it shows;
- `CPU <pass> wall_s=... node_cpu_s=... node_cores=... fake_cpu_s=... bench_cpu_s=...`: the user
  and system time of the node, of `fake-s3` and of the bench itself, from `/proc/<pid>/stat`, and the
  cores they make over the pass's wall time;
- `THREADS <pass> node name/tid=seconds ...`: the eight threads of the node that used the most CPU in
  the pass;
- `DISK <pass> node_read_bytes=... node_write_bytes=... dev_sectors_read=... dev_sectors_written=...
  dev_io_ms=...`: the node's `read_bytes` and `write_bytes` from `/proc/<pid>/io`, and the counters
  of the block device that holds the scratch directory from `/proc/diskstats`, found by the
  scratch's `st_dev`. Each is `n/a` where it cannot be read, as on a file system with no block device
  of its own (an overlay or a tmpfs has none).

A run begins with `HOST` (processors, kernel release, memory), `SCRATCH` (its size and free bytes
and its device), `NODE` (the node's start line, its version), `UPSTREAM` (the delay) and `PLAN`
(what will run), and a `NOTE` for each count cut to fit the cache: the cache's budget is half the
scratch's file system, 1,024 MiB at most, the objects of the run take 80% of it at most, so that
nothing is evicted during a run, and the PUTs and the misses are cut first (to 8 each), then the
objects of the 16-reader passes (to one for each reader); a scratch that cannot hold even that is
refused.

It exits 0 when every request was answered right and prints `DONE`, 1 when one was not or a program
failed (a `FAIL <reason>` line), 2 when its flags are refused. It never judges a time: no row is
compared with another, and no number fails a run; the rows are for a person to read.

On the farm, as a black-box test, by hand (it is not scheduled and is in no workflow):

```sh
buck2 test //crates/tierstore-blackbox:passthrough_bench
```

`:passthrough_bench` puts `:tierstore_node_deb` onto the farm's base image, a `.deb` of the optimized
`tierstore-node` of `crates/tierstore-node` built from the commit, at the path of the package's
`tierstore` (the release graph of
`crates/tierstore` alone has no optimized node, since its binary needs the `server` feature), and
runs `:bench_driver`, the optimized `tierstore-bench` and `fake-s3` in one directory, with the root.
The other form names its programs and its scratch:

```sh
tierstore-bench --tierstore <binary> --fake-s3 <fake-s3> --scratch <dir> \
    [--put-count <n>] [--miss-count <n>] [--objects <n>] [--readers <n>] [--hit-rounds <n>] \
    [--object-mib <n>] [--upstream-delay-ms <n>]
```

The tests of the bench run against `objstore_s3::s3::fake` services on loopback ports of the
kernel's choosing, with tiny sizes, and against this crate's own `fake-s3` as a node that forwards
nothing (`tests/bench_integration.rs`).

## The heap bench

`tierstore-bench --pass heap` measures the node's anonymous memory (`RssAnon`) as the node is built:
its global allocator is mimalloc, which gives freed memory back to the kernel. Before that, glibc's
malloc kept the buffers that blocking threads freed in per-thread arenas, and `RssAnon` ratcheted
from wave to wave. The node reads a cache hit a piece at a time, each piece into a fresh, zeroed
1 MiB buffer on a blocking thread of its runtime, and frees the buffer when the piece is sent. A
burst of readers makes the blocking pool grow, the pool's idle threads end after the runtime's
keep-alive (10 s), and a later burst makes new threads. If the allocator holds what those threads
freed, the node's `RssAnon` rises step by step with the bursts while the gauges of what the cache
holds read about nothing. The pass replays such bursts over a warm cache for a long time and prints
the node's memory as it goes, so that a person can read whether it climbs or stays level.

It starts `fake-s3` and the node as the passthrough bench does (the same header, the same cache
budget, the objects taking 80% of it at most, cut to fit with a `NOTE`), and then:

1. **Seeds** `--objects` objects of `--object-mib` MiB (`cas/bench/heap/<i>`) straight into
   `fake-s3`. No PUT or miss pass runs: these objects are all the cache is asked to hold.
2. **Warms** the cache: every object is read whole through the node, one after another, and read
   again until one whole read of all of them is hits and no misses, by the change of the node's
   `tierstore_cache_hits_total` and `tierstore_cache_misses_total` (summed over their labels) in
   `/metricz`, with 2 s between reads. After ten reads of every object it stops with a failure that
   names what it waited for and what the last read had.
3. **Samples the baseline** (`phase=warm`, `wave=0`, `t_s=0.0`).
4. Until `--heap-minutes` have passed since the baseline (a wave is started only before they are
   over), **replays a wave** and then **rests** `--heap-idle-secs`. A wave is `lanes` readers at
   once; with `n` objects, the `l`th reader reads `ceil(n / lanes)` of them whole through the node,
   one after the other, starting at object `l * ceil(n / lanes)` (the first again after the last),
   so that every object is read and every reader reads at least one, and the reads in flight at
   once are the readers. Every answer is checked as
   the other passes check theirs (status, length, bytes). The waves take their `lanes` from the
   cycle `--heap-readers` in turn, so the blocking pool grows and shrinks; the rest is longer than
   the runtime's keep-alive by default, so the pool's threads end and the next wave makes new ones.
5. Prints the summary and `DONE`.

The memory is sampled from `/proc/<node pid>/status`, every `--sample-secs` while a wave runs and
while the pass rests, and once when a wave ends. The pass reads its time from a clock it is given
(the machine's, in a run), so a test of the pass moves that clock and waits for nothing. The lines:

- `HEAP t_s=<seconds since the baseline> wave=<n> phase=<warm|wave|idle> rss_anon_kib=<n>
  vm_rss_kib=<n> vm_hwm_kib=<n> threads=<n>`: `RssAnon`, `VmRSS` and `VmHWM` in KiB and the node's
  thread count. `phase=wave` is a sample taken while wave `n` runs or when it has ended,
  `phase=idle` one taken in the rest after it. Each number is `n/a` where the file cannot be read
  (a node that is gone, a kernel before 4.5, which has no `RssAnon`).
- `WAVE n=<n> lanes=<readers> reads=<whole reads made>`, when a wave has ended.
- `HEAPSUM first_wave_end_kib=<n> last_idle_kib=<n> max_kib=<n> min_idle_kib_after_first=<n>
  waves=<n>`: the `RssAnon` of the sample taken when the first wave ended, of the last sample of the
  last rest, the most of any sample, and the least of any sample taken in a rest (every rest follows
  the first wave), with `n/a` for a word that has no sample (no wave, or no rest).

Reading the curve of `rss_anon_kib` over `t_s`: after each wave the node frees its read buffers, so
a node whose allocator gives them back drops in the rests (`phase=idle`) to about where it was
before the wave, and the curve stays level from wave to wave: `last_idle_kib` is near or below
`first_wave_end_kib`. A node whose allocator keeps them shows steps: `rss_anon_kib` rises when a
wave asks for more threads than any before it, does not fall in the rests, and the least of the
rests (`min_idle_kib_after_first`) stays near `max_kib`. `threads` says whether the pool grew and
shrank as the cycle asks (it falls in the rests, once the keep-alive has passed), and `vm_hwm_kib`
is the node's high-water mark. The bench judges no number: it prints the curve, exits 0 when every
request was answered right, 1 on a wrong answer, a failure or a cache that did not warm, and 2
when its flags are refused.

The flags, with the passthrough bench's `--objects` (32 by default), `--object-mib` and
`--upstream-delay-ms`:

| flag | default | meaning |
|---|---|---|
| `--pass <passthrough\|heap>` | `passthrough` | what the run does; the flags below `--pass` are read by `heap` alone |
| `--heap-minutes <n>` | 24 | how long waves are started for, from the baseline; 0 prints the baseline and the summary only |
| `--heap-idle-secs <n>` | 15 | the rest after each wave, 1 or more |
| `--sample-secs <n>` | 5 | the time between samples, 1 or more |
| `--heap-readers <n>,<n>,...` | `64,256,512,128` | the readers of the waves, in turn, each 1 or more |

On the farm, by hand (it is not scheduled or in a workflow, and judges no number):

```sh
buck2 test //crates/tierstore-blackbox:heap_bench
```

`:heap_bench` is `:passthrough_bench` with `--pass heap` (`:heap_bench_driver`, a `blackbox_driver`
with its `flags`), the same `:tierstore_node_deb` on the same base image. The runner appends the
root after the flags. To run the pass with other flags, use the form that names its programs, as
above, with `--pass heap`.

The tests of the pass run against `objstore_s3::s3::fake` services and a `/metricz` that answers what
the test scripts, with a clock of the test's own that moves only when the pass rests, and with tiny
sizes (`src/bench/heap_tests.rs`); `tests/bench_integration.rs` runs the pass against a node that
forwards nothing.

## The Mac check

`tierstore-mac-check` checks the release's macOS build on a farm Mac before any farm Mac is given the
release (komira-ai/tierstore#643). It exists because 0.3.215 reached every farm Mac at once and left
two of them without their NFS mount, and nothing in the release had started the Mac binary on a
Mac.

It is the driver of `//crates/tierstore-blackbox:released_macos_arm64`, a `blackbox_test` of
buildrules with `platform = "macos-arm64"` and `access = ["loopback", "mount"]`. `buck2 test` of it
on the farm runs one job on a farm Mac, as an account of its own that is not root and that no
earlier black-box run used, in a directory of the job's, with loopback TCP and UDP, Unix sockets
below that directory and mounts at directories below it, and nothing else of the machine. The
runner puts two packages onto a fresh root there, `<job directory>/blackbox-root`:

- the release's `tierstore-<commit>-macos-arm64.tar.gz`: `tierstore` and its licence notice;
- the release's `tierstore-mac-check-<commit>-macos-arm64.tar.gz`: this program and its licence
  notice, in `tierstore-mac-check/`, built by the release's macOS build beside `tierstore`;

and runs `<root>/tierstore-mac-check/tierstore-mac-check <root>`. The test is its status. The two
packages are the release's own files and nothing else: they are given by
`-c blackbox.tierstore_macos_url/_sha256/_size` and `-c blackbox.tierstore_mac_check_macos_url/_sha256/_size`,
and without them the target is incompatible (`release_file`, `blackbox.bzl`), so a run tests the
files a release published or does not run. The farm's Mac properties come from
`[buildrules_re] macos_aarch64_properties`, `macos_loopback_properties` and `macos_mount_properties`.
release.yml's `check-mac` passes all of them, and `deploy-mac` waits for it
(docs/ci-and-release.md).

```sh
buck2 test //crates/tierstore-blackbox:released_macos_arm64 \
    -c blackbox.tierstore_macos_url=<url> -c blackbox.tierstore_macos_sha256=<sha256> -c blackbox.tierstore_macos_size=<bytes> \
    -c blackbox.tierstore_mac_check_macos_url=<url> -c blackbox.tierstore_mac_check_macos_sha256=<sha256> -c blackbox.tierstore_mac_check_macos_size=<bytes>
```

The node runs as a farm Mac runs it, but with the release's binary started directly rather than by
launchd. Its node file is the farm's (`crates/tierstore/tests/live_configs/mac-build-node.toml`,
compiled into the program) moved below `<root>/n` (`src/mac/node.rs`):

- every path the file names moves there, and the mount point to `<root>/n/mnt`;
- the two Unix sockets are kept short, at `<root>/n/p.sock` and `<root>/n/f/control.sock` (at most
  103 bytes each, or the check fails at its start naming the socket);
- the S3 front and the NFS front listen on ports of the system's choosing, since the jobs of a Mac
  share its loopback;
- the upstream, the proxy id, the account (`owner`, `client_group`: the job's own ids) and the cache
  budget are the check's.

A path in the file that the check does not move fails it rather than send the node outside the
job's directory. The config update is applied as the config hook applies one to the process on a
Mac: the new file at the node's `--config`, then `SIGUSR2`, the hand-over to the next image of the
program.

Its steps, each printed `PASS <step>: ...` or `FAIL <step>: ...` (`src/mac/check.rs`). The first
failure ends the run, followed by the last 20 lines of the node's standard error (`LOG ...`), and
the node is stopped:

| step | what it does | fails when |
|---|---|---|
| `upstream` | a loopback S3 service of its own (`objstore_s3::s3::fake`) and a tree of 16 files to put in it | - |
| `start` | the tree put into the upstream; the node file, its key files (mode 0600) and its directories written below `<root>/n`; `<root>/tierstore --config <root>/n/etc/tierstore.toml` started, its output in `<root>/n/log/` | the file names a path the check does not move, or a socket too long; a file or directory cannot be made; the node prints no start line within 60 s, or ends first; its mount is not listed with `/readyz` 200 within 180 s; the node ends |
| `serves after the start` | the mount listing at the mount point, `<mount point>/trees`, `/readyz`, and a tree prepared and mounted on the provider's socket, listed and read through the mount, then released | the mount is not listed, is not tierstore's (`127.0.0.1:/ on <point> (nfs`) or is not alone; `trees` is not a directory; `/readyz` is not 200; the provider refuses, answers "not now" for 120 s, or answers a directory outside the mount; the listing or a file is not the tree's |
| `config update` | the file with another cache budget written at the node's `--config`, then `SIGUSR2` | the node ends; `/metricz` does not name the digest of the new file within 180 s |
| `serves after the config update` | as after the start | as after the start: a hand-over that lost the mount |
| `mount taken away` | `umount -f` of the mount, as 0.3.215 lost it | tierstore's mount is not back with `/readyz` 200 within 180 s |
| `serves after the mount came back` | as after the start | as after the start |
| `another file system at the mount point` | a disk image attached at the mount point (tried again when tierstore's watch mounted first) | `/readyz` is not 503 `not tierstore's mount: ...` within 60 s; the mount is not back with 200 within 180 s of the image's detach |
| `serves after the other file system left` | as after the start | as after the start |
| `stop` | `SIGTERM` | the node does not end within 210 s (launchd's `ExitTimeOut`), ends with another status than 0, or leaves something mounted at its mount point |

It exits 0 when every step passed, 1 when one failed, and 2 when its one argument (the root,
absolute) is refused or it runs as root.

A release whose Mac binary cannot mount fails `start`. A release before komira-ai/tierstore#656
fails `mount taken away`: it looked at its mount once, at its start, and answered `/readyz` 200
with no mount. The steps are tested against a model of a Mac and a node (`src/mac/model.rs`), which
is each of those releases by a switch. The real Mac's parts are tested on any system
(`src/mac/real_tests.rs`).
