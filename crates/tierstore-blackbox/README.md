# tierstore-blackbox

The black-box test of a released `tierstore`: the binary of the package under test, started with a
node file of the farm's shape and driven only from outside, as the job agent drives its mount
provider. None of the node's runtime is linked in (the driver links the tree-list format, to write
trees, and the provider's messages): it sees the node's provider socket, its mount, the `/metricz`
of its S3 front, its process (`/proc/<pid>/status`, signals) and the files of its cache directory.

Five programs:

- `tierstore-blackbox`, the driver. It runs the cases below, each against a node of its own in
  `<scratch>/<case>`, prints `PASS <case>: ...` or `FAIL <case>: ...` for each, and exits 0 when
  every case passed, 1 when one failed, 2 when its flags are refused.
- `fake-s3`, the node's upstream: the loopback S3 service of `objstore_s3::s3::fake` as a program
  of its own, with a control socket that stalls or fails every request under a key prefix
  (`src/fake.rs` has its commands; `stats` also counts the requests it has handled by method). It serves on `--listen <address>`, or a free loopback port, and holds every answer `--answer-delay-ms <n>` milliseconds when asked (0 otherwise). The node is pointed at it by its file (`[cold_store] endpoint`).
- `tierstore-mac-check`, the driver of the black-box test of the release's macOS build on a farm
  Mac ([The Mac check](#the-mac-check)).
- `tierstore-examples-check`, the driver of the examples on a clean install of the release, on
  Linux and on a farm Mac ([The examples on a clean install](#the-examples-on-a-clean-install));
  its code is `tierstore_examples::installed`.
- `tierstore-bench`, the passthrough bench: one client through a node and the same client straight
  to its upstream ([The passthrough bench](#the-passthrough-bench)); with `--pass heap`, the heap
  bench ([The heap bench](#the-heap-bench)); with `--pass crash`, the crash bench
  ([The crash bench](#the-crash-bench)).

And one build step, not a driver: `deb-unzstd <in.deb> <out.deb>` copies a Debian package with its
`data.tar.zst` decompressed into a `data.tar`, every other member as it is (`src/deb.rs`). The
black-box runner unpacks `data.tar`, `data.tar.gz` and `data.tar.xz` and refuses `data.tar.zst`,
which is what Ubuntu's packages have, so the Ubuntu packages a test unpacks are built through it
(`unzstd_debs` in `blackbox.bzl`). It exits 0 when it wrote the package, 1 when the input is not an
`ar` archive, has no `data.tar.zst` or cannot be decompressed (or the output is there already),
and 2 when its arguments are not two paths.

## The node

A cache node of the farm's shape (`src/config.rs`): a local cache over an S3 upstream, the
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

The mount is made with `allow_other` where the node's jobs run as a user other than the node's
(`fs.owner`), which a user other than root gets only by `/etc/fuse.conf`; the node files of this
crate name the run's own ids as `owner`, so the node asks for no `allow_other`, and a case that
mounts needs `/dev/fuse` and a right to mount. `start-without-fs` alone has no `fs` interface in its node file, and so no mount provider
either (tierstore refuses a file with a provider and no `fs` interface), and needs neither: it runs
as an ordinary user with no capabilities and no network.

What each case needs of the host it runs on:

| case | mount (`/dev/fuse`, and `CAP_SYS_ADMIN` or a setuid `fusermount3`) | more |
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
| `fuse-handover`, `fuse-lost-reply`, `fuse-stalled`, `fuse-ways` | yes | as `switch`, and the FUSE control file system at `/sys/fs/fuse/connections` for the count of waiting requests (below) |
| `switch` | yes | `/bin/sh` and a free loopback port, which the rig holds while the case runs (`src/port.rs`); the node file names `server.handoff_socket` and a fixed port for the S3 front, and the rig serves each of the two units a notify socket (below) |
| `owner-reads` | no | nothing but the loopback: two nodes and one `fake-s3`; run only when named (`--case owner-reads`) |
| `claims-upstream` | no | the SeaweedFS program (`--weed`, or `usr/bin/weed` of the root) and eight free loopback ports (four, and the four ten thousand above them, which SeaweedFS takes for gRPC), which the rig holds while the case runs (`src/port.rs`); run only when named |

A run that is not root and selects a case that mounts runs itself again in a user namespace and a mount namespace of its own, where its user and group are root's, with `unshare --user --map-root-user --mount` (util-linux) and the same arguments
plus the hidden flag `--in-namespace`; the node opens `/dev/fuse` and mounts there, with the ids it writes into its node file (`owner`, `client_group`) read from inside the namespace, and nothing outside sees its mount.
A run that is root, or has the flag, runs the cases where it is. A host needs unprivileged user namespaces for that, and a farm job needs `/dev/fuse`.
Before it starts a node, the driver raises its soft limit of open files to its hard limit (`os::open_files`), which the nodes inherit, as the node's unit sets `LimitNOFILE`: a node keeps descriptors for each tree it holds, and the soft limit of 1024 a container starts with refuses the packs of the trees past about two hundred, which `switch` and the fuse cases read thousands of.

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
| `release-burst` | 1,024 sources (`max_placements`) prepared and mounted, a file of each held open, as a running job's process holds its input; every one released while its file is held; then a burst of 64 new sources, each asked for as the agent asks; then the files closed and the burst released | within 60 s of the Releases the node's holds (`holders` of its control socket) name none of the released sources, their files still open; every source of the burst gets its tree, read as the tree, within the agent's budget (a count, no time is judged); no placement is left 60 s after the last Release | held trees whose places their Releases do not free, so that a burst after them is refused for too many placements; Releases that leave the holds of their trees, which the evictor then cannot let go of |
| `t3-stall` (T3) | the reads of every pack stalled for 300 s while 3,000 Prepares of new sources of one tree of 16,384 files arrive evenly over the first 60 s; the manifests are served, so the node places each tree, and the stall holds the reads of the packs of the trees it serves from its read path, which Prepare asks for | every 5 s under the stall, each bounded gauge the node shows is within the limit it shows beside it (the sources, `tierstore_resource_held{resource="sources"}` beside `tierstore_resource_budget{resource="sources"}`, and `tierstore_blocking_threads` beside `tierstore_blocking_threads_limit`); the stall held requests of the node; the gauge of the preparations under way, `tierstore_provider_preparing`, is 0 within 120 s of the stall's end; once every source is released `tierstore_resource_held{resource="sources"}` is 0, no bound is over its limit and no placement is left. No resident memory is judged: what the allocator keeps is not a bound of the node | a node whose sources or blocking threads pass the bound it shows, and a release that does not show a bound, which cannot be held to it |
| `restart` | the node killed (SIGKILL) right after a Prepare's answer, and again after a second source's placement is on disk, each time started again on the same files | each source, asked again as the agent asks, gets its tree, read as the tree, within the agent's budget | a node that forgets or refuses a source it was asked to prepare before a crash |
| `restart-held` | the node run as the two units of `switch`; 4 sources asked for and a file of each held open, and a fifth asked for and released; then the node restarted (`systemctl restart`), and then crashed (SIGKILL) and started again, each with the descriptor its store kept; then the files closed, a Sweep that keeps every run but the first, and the others released | within 60 s the node's holds (`holders` of its control socket) name the fifth source until its Release and not after it; after each restart, before any read or Mount, they name every held source again within 60 s and not the fifth; then every held file reads as its tree through the descriptor held, and a Prepare and a Mount of each source again (the agent asking as it does when its provider comes back, with no restart of the agent) get its tree within the agent's budget; the Sweep releases one source, and within 60 s the holds no longer name the first and still name the others; no placement is left 60 s after the last Release | a node that, after a restart, loses the mounts a client holds or refuses the sources the client asks for again; one that rebuilds no hold from its placements, so that the evictor may let go of a running job's tree until its next Mount; one whose Release or Sweep leaves the holds of its sources |
| `fuse-handover` | the node run as the two units of `switch`, its cache filled (8 trees of 32,768 files of 64 B, each held mounted, and 20,000 trees of one file of 4 KiB read and released, as `switch` reads them), the put interface on (`cas/b/`), fs.threads 16 (`--fs-threads`); a load of 64 lanes on the mount (below) started, then 3 hand-overs, `a` to `b` to `a` and on | every call of the load is answered within 5 s of its start, with data or an error it may have, through each hand-over and between them; at least one call was made from the new instance's ack to the old one's bye; with the load held, the count of the mount's waiting requests is 0 within 5 s of bye; one instance runs at the end | a hand-over that leaves the mount without a reader from ack to bye while the old instance drains its fills (main before the bounded quiesce): the calls made then are answered only after bye, or with an error |
| `fuse-stalled` | as `fuse-handover`, with fs.fetch_timeout 20 s and one more tree (64 files) prepared and mounted with no file read (`trees.prepare_prefetch = "none"`), whose reads the upstream holds from the start of the load to the end of the switches: its lane's reads park in the old instance through each hand-over | as `fuse-handover`, but a read of the stalled tree is answered with its bytes within 5 s of the upstream serving again (or of its arrival, if later), through every hand-over, and with EIO only once it waited the parked-read bound (the fetch engine's wait for a store that does not answer, 600 s, and fs.fetch_timeout); the count of waiting requests, which has the parked reads in it until the upstream serves, is taken once, 0 within 5 s of the upstream serving again | a hand-over that answers a parked read EIO while its bytes may still come (the cut of a read to fs.fetch_timeout where the kernel can send requests again), or a quiesce that waits for every parked fill while nobody reads the mount: every other call waits with them |
| `fuse-lost-reply` | as `fuse-stalled`, with one hand-over in which the old instance is killed (SIGKILL) as soon as the new one's ack is in its log, a read of the stalled tree parked in it, and started again as its unit's `Restart=on-failure` does, with its store; then the upstream serves | every call is answered as in `fuse-stalled`, the read parked at the kill too, with its bytes within 5 s of the upstream serving again; the count of waiting requests is 0 within 5 s of the restart | a request the old instance read and never answered, which no instance has the kernel send again (no resend on take-over): it waits for ever |
| `fuse-ways` | as `fuse-handover`, with each way of `switch` once, in its order, under the load | as `fuse-handover`; around a force (which ends the mount's connection) a call it overlaps, and a read of a handle opened before it, may fail | a way that leaves the mount without an answer for longer than the bound |
| `switch` | the node run as the two units `tierstore@a` and `tierstore@b` of `packaging/hostkeeper/units/tierstore@.service` (below), switched by each way, in this order: `hand-over` (the update hook: the other instance started while the live one runs, which hands its sockets and mount over and exits 0 by itself), `restart` (SIGTERM, the wait, the same instance started with the descriptor its store kept), `crash` (SIGKILL, the same), `force` (each running instance stopped, which drops its store, then both instances started at once, as hostkeeper's force does when both markers exist) and `force-one` (the same with only the live instance started). Before each, a source is mounted and read and kept; after it a job asks as the agent does (Prepare, Mount, a read of the tree through the mount, `/readyz` read at each attempt) | a tree is read through the mount within the agent's budget after each way; a read that fails while `/readyz` is not 200 is noted and asked again; the source kept from before reads again after `hand-over`, `restart` and `crash` (after a force it is cut, which is noted); exactly one instance runs at the end of each way | a switch that leaves a dead mount behind a node that says it is ready: released tierstore, with both instances started at once, aborts the second start, which detaches the first one's mount, and answers `/readyz` 200 while every lookup answers ENOTCONN (os error 107) |
| `owner-reads` | no mount: two nodes of the binary under test over one `fake-s3`, each with an outbox (`state_prefix`, `peer_listen` on a loopback port of the system's choosing, a peer key the rig writes at mode 0600) and a prefix `wb/` with `writers = "node"`, `claim_segments = 1` and `ack = "disk"` (`docs/design/write-behind-ownership.md` 12.2). Node A claims `wb/p0/` at generation 1 (`POST /_tierstore/v1/claim`, signed with the node's full key) while the upstream stalls the segment's key; A writes a segment at `disk` (`x-tierstore-ack: disk`, `if-none-match: *`); A releases; B claims at generation 2; the upstream serves again; B is asked for the segment; A is asked for a put at `disk` with no claim | A answers the segment at `disk` and the upstream holds a request of its copy; B's GET answers the segment byte-exact and its HEAD its length, from the upstream or from A over the peer channel (the note says which, from `tierstore_peer_reads_total` on B's `/metricz`), with no read of a claimant unanswered; A's put at `disk` with no claim is answered `hot`. It waits on answers and the stalled count, each bounded on the rig's clock, never on a timer | a segment written at `disk` that a node that took over the claim cannot read; a put acked `disk` by a node that holds no claim; a peer channel that does not answer |
| `claims-upstream` | no mount: one node whose cold store is a SeaweedFS the rig starts (`weed server -s3 -ip=127.0.0.1 -ip.bind=127.0.0.1 -dir=<case directory> -volume.max=4 -master.volumeSizeLimitMB=256 -s3.config=<identities>`, release 4.54 as `docs/measurements/2026-11-objstore-conformance.md` ran it, with the actions Admin, Read, Write, List and Tagging) and whose outbox has a `writers = "node"` prefix with one claim segment and a `state_prefix`. The node's start runs the probe of what claims need of the upstream | `/readyz` answers 200 and `GET /_tierstore/v1/outbox` answers 200 (the outbox opened, so SeaweedFS does what claims need: create-only puts, conditional puts and deletes, and the generation kept in an object's metadata); the probe object `<state_prefix>probe/<node>` is gone; and the bucket the rig made is emptied and removed. A condition SeaweedFS does not do shows as the start failing with the node's first line, `a prefix with claim segments needs a condition the upstream does not do: ...`, which names it | an upstream whose conditions the node's claims rely on that it does not do; a probe left behind |
| `upstream-errors` | every request to the upstream answered 503 for 60 s, while 8 sources ask for a tree not yet in the cache once a second | every answer meanwhile is "unavailable" with a reason (the start waits): never a tree, never a refusal that fails the job; the resident memory stays under idle plus 1 GiB; once the upstream serves, every source gets its tree | an upstream failure turned into a failed job, or into memory that grows while the starts wait |
| `disk-full` | the cache on a file system of its own (`--small-disk`), filled to its last byte by a ballast file; 5 cycles of a tree not in the cache; the ballast removed; one more source | each answer is a tree read as the tree, a read that fails as the job sees it (an error of the mount, never other bytes), or a refusal with its reason; each Release succeeds; the node lives through it; once the disk has room, the new source gets its tree | a full disk that crashes the node, answers nothing, or serves wrong bytes |

The two units of `switch` are what systemd gives `tierstore@.service` (`FileDescriptorStoreMax=1`, `FileDescriptorStorePreserve=restart`), emulated by the rig (`src/manager.rs`): each has a datagram socket, `NOTIFY_SOCKET`
of its instance, served by a thread that takes `FDSTORE=1` with `FDNAME=` (the descriptor is kept; a second one while the store is full is refused and closed, as systemd refuses it), `FDSTOREREMOVE=1` with `FDNAME=`, and
`BARRIER=1` (the descriptor it carries is closed at once, which releases the node's wait), and ignores `READY=1` and the rest. An instance is started with the descriptor its store holds as systemd starts one: at descriptor 3, with `LISTEN_FDS=1`,
`LISTEN_FDNAMES` and `LISTEN_PID` its own pid, by `/bin/sh` that takes the descriptor as its standard input and runs the program (no `unsafe` code); an instance whose store is empty has none of the three. A store lives across `restart` and `crash` and
is dropped when its instance stops, by a force or by its exit in a hand-over. Both instances read the one node file. With `--tierstore-from <binary> --tierstore-to <binary>` (given together; every other case still runs `--tierstore`) the two instances run two binaries: `tierstore@a`, which starts first, runs `--tierstore-from` at each of its starts and `tierstore@b` runs `--tierstore-to` at each of its own, on the same node file and cache directory, so `hand-over` switches from the first binary to the second and `force` starts both at once; a run with the two flags the other way round switches back. A binary a flag names that is not there is refused before any case runs, with exit status 2, naming the flag and the path. `hand-over` fails when the live instance does not exit with status 0 by itself within 30 s; `force` fails when no instance comes up (an instance that aborts is noted).

Every case also fails when the node is not running at its end, and when it does not end as asked
(status 0, or by the SIGTERM) when its rig stops it. Each call on the provider's socket waits as
long as the agent's does (Prepare 10 s, Mount 30 s, Release 5 s) and is "no answer" after that; a
node gets 60 s for its start line. A tree that comes after its case's deadline fails the case as
one that does not come. `t3-stall` reads the bounded gauges and their limits, which a release
without them fails. Each wait is a bound on a condition
the case looks for (once a second, or every 5 s for the memory or the gauges), never a pause whose length is the
test.

The numbers are the plan's; the flags `--cycles`, `--max-placements`, `--burst`, `--prepares`,
`--arrival-secs`, `--stall-secs`, `--stall-files`, `--memory-bound-mib`, `--errors-secs`,
`--handover-trees`, `--fs-threads`, `--load-lanes`, `--load-trees`, `--load-files`, `--handovers`
and `--sample-secs` change them, for a quick run by hand.

## The mount during an update

The four `fuse-` cases hold one contract of the mount (`src/during.rs`, `src/cases/during.rs`):
while tierstore is switched from one process to another, every request on its mount is answered,
with data or a real error, within 5 s of its arrival (the bound, a constant of the code: raising it
is an edit of the contract); the bound holds during the switch, from the new instance's ack to the
old one's bye, and not only after it; a handle opened before the switch reads the same bytes after
it; and no request the old instance read is left without an answer.

The load is lanes, each a thread of its own, that call on the mount for the whole run and wait
10 ms after each call (`src/during/load.rs`): a stat of the root; a lookup of a path placed while
the load runs (`mount-provider/<agent>/<run>/<n>`, from Prepares and Mounts the rig makes on the
provider's socket every 10 ms beside the lanes, each recorded as a call too); lookups, whole reads
and listings of the held trees' files; a lookup of a path the tree does not have (ENOENT, and
nothing else, is its answer); a put file created, written and closed, then committed by its rename,
in `put/cas/b/blackbox/<name>/` (`handover`, `stalled`, `lost-reply`, `ways`), a write that failed followed by another write rather than its commit; reads of handles opened before the switches; and, for the cases
that stall, reads of the stalled tree. Each call is recorded with its start and its answer on the
rig's clock; a call still not answered when the load stops (5 s after the end) is recorded with
none.

The marks of a hand-over are read from the instances' logs as they are written
(`src/during/marks.rs`), each stamped when the rig reads it (every 20 ms): `ack` is the new
instance's line `start: asking the running instance for its mount and sockets took`, `bye` the old
one's `fs: a successor serves the mount`; the rig adds its own (an exit, a kill). A hand-over whose
ack or bye is not in the logs fails, as one whose window cannot be judged, and so does one in whose
span from ack to bye no call of the load was made.

After each hand-over's bye (after a restart's or a crash's end; a force ends the connection; not in
`fuse-stalled`, whose stalled reads stay parked through the hand-overs) the
load is held and the kernel's count of the mount's waiting requests,
`/sys/fs/fuse/connections/<n>/waiting` (`<n>` the minor number of the mount's device in
`/proc/self/mountinfo`, read without a request to the mount), is read every 100 ms until it is 0;
a count above 0 5 s after bye fails the case. In `fuse-stalled` the count is taken once instead, within 5 s of
the upstream serving again (noted as "the upstream's serving: ..."), since its stalled reads stay parked until then. The count is a gauge the case waits on, not a pause:
it passes as soon as it reads 0.

What each call may be answered with is `src/during/judge.rs`'s: data within the bound; ENOENT for
the missing path; for a read of the stalled tree its bytes within the bound of the upstream serving again (or of
its arrival, if later), and EIO only once it waited the parked-read bound; any
error for a call a force overlaps and for a read of a handle after a force; on the provider's
socket, a success or "ask again", and no answer only while a restart, a crash, a force or a kill
stops the instance that serves it, never in a hand-over. Anything else fails the case, named with
the first call of its kind (its lane, its path, when it was made and in which switch, and its
answer).

`fuse-lost-reply` kills the old instance from outside, right after its ack, in place of a fault
inside it: a black-box test has no hook into the node, and a SIGKILL after the ack is the fault a
hand-over must survive (the old instance gone with requests it read and did not answer, the new
one not yet reading). The rig starts the killed unit again with its store, as `Restart=on-failure`
does, and the new instance gives way.

### The contract cases

`node-file`, `presentation`, `t3-stall`, `release-burst` and `restart-held` are the mount
provider's contract as the farm's job agent holds it. `//crates/tierstore-blackbox:contract` runs
them on the farm (`:contract_driver` is `:driver` with those five `--case` flags) against the
package's pin, the latest release's `.deb` (v0.3.244), with `devices = ["fuse"]`, as `:switch`
does, and it waits on the farm as `:switch` does (below). Each case is shown to fail against the
model of a node that does what the release of its incident did (`src/cases/contract_tests.rs`).
The holds `release-burst` and `restart-held` judge are read from the `holders` request of the
node's `fs` control socket, which releases from v0.3.288 answer; the pin's release refuses it, and
those two cases fail on it for that reason until the pin moves to a release that rebuilds the holds
at a restart.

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
nothing runs them but `:switch` and `:contract` (each red on the farm for that reason, and each waiting in the release's gate, below), and their code is tested against the model of a node. `:switch` runs the case `switch` alone
against the package's pin, the latest release's `.deb` (`:switch_driver` is `:driver` with `--case switch`), with `devices = ["fuse"]`, which asks the farm for `/dev/fuse`; the driver makes its own namespaces
for the node (above). The farm does not pass `/dev/fuse` to a job yet (buildrules' `rules/blackbox` README, "A FUSE mount"), so until it does `:switch` is red on the farm for that reason, and the release's gate (below) names it as waiting; it takes a release's package by
the same `-c blackbox.tierstore_*` keys as `:released`. Against the released package it fails `force`. The four `fuse-` cases run on the farm as three tests of the
same kind, each with `devices = ["fuse"]`: `:fuse_during_update` (fs.threads 16) and `:fuse_during_update_64` (64) against the node built from this
commit (`:tierstore_node_deb`), and `:fuse_during_update_released` against the latest release's `.deb` (v0.3.244), which has neither half of the fix of the hand-over.
They are red on the farm while it does not pass `/dev/fuse` to a job, as `:switch` is. The first two are in no
workflow; `:fuse_during_update_released` waits in the release's gate (below).

The Mojo tierstore (`//src/tierstore_cli:tierstore`, built from this commit) has its own three, each run by hand with `buck2 test` and in no
workflow, over `:tierstore_mojo_deb`, a `.deb` that puts it at `usr/libexec/tierstore/tierstore`: `:mojo_start_without_fs` runs `start-without-fs`
alone, with no device, as `:released` does; `:mojo_mounts` runs `t1-cycles`, `t2-placements`, `t3-stall` and `restart` (`:mojo_mounts_driver`), and
`:mojo_switch` runs `switch` (`:switch_driver`), both with `devices = ["fuse"]`, so, as `:switch`, waiting in the release's gate
(below) until the farm passes `/dev/fuse` to a job. Both units of `:mojo_switch` run the Mojo binary; a switch from the Rust release to the Mojo one and back is the driver's other form, with
`--tierstore-from` and `--tierstore-to`, run by hand on a host that can mount. All three are red for now for another reason first: the
`.deb` holds the program alone, and the program loads the Mojo runtime libraries from `lib/` beside it (its run path is `$ORIGIN/lib`), so it
ends at once with `libKGENCompilerRTShared.so: cannot open shared object file`. The program is to be one static ELF file, with komira's static
Mojo runtime inside and no `lib/` (komira's `mojo_binary(static = True)`), so the package carries one file. komira refuses `static = True` for
this program today because its closure opens libz, libbz2 and liblzma at run time; the program switches to it once this repository pins a
komira that links those codecs and opens none of them.

The runner of a `blackbox_test` gives the driver its root alone, so a driver of chosen cases or flags (`:switch_driver`, `:fuse_driver`, `:fuse_driver_64`) has them
written into `tierstore-blackbox.args` beside it (`blackbox.bzl`), one per line, which the driver reads before the root when it is given the root alone; a bench's flags
(`--pass heap`, `--pass crash`) go the same way into `tierstore-bench.args`, which the bench reads. The driver's other form
names its programs and its scratch, for a host that can mount:

```sh
tierstore-blackbox --tierstore <binary> --fake-s3 <fake-s3> --scratch <dir> [--tierstore-from <binary> --tierstore-to <binary>] [--small-disk <fs>] [--weed <weed>] [--case <name>]...
```

Each case's directory keeps the node file and the logs of both programs (`logs/tierstore.out`,
`.err`, `logs/fake-s3.out`, `.err`); a program that ends before its start line is reported with the
first line it wrote to its standard error, since a farm job leaves no log to read.

With no `--case`, every case runs but `owner-reads` and `claims-upstream`, which run only when named: they need a package that has write-behind ownership, and the second needs the SeaweedFS program (`--weed`, or `usr/bin/weed` of the root). A node that refuses to open its outbox (a prefix with claim segments over an upstream that lacks a condition) ends before its start line, and the case's start fails with that line of its standard error.

## The release's gate

The build nodes are sent a release only once its black-box suite passed on the farm: `deploy` of
`release.yml` needs `check-linux` and runs only when it succeeded, so a suite that failed, was
cancelled or was skipped sends no build node the release, and nothing overrides that.
`check-linux` calls `mac-check.yml` with `check: linux`, whose step `cargo xtask release
mac-check-args --check linux` gives the tests the release's own `.deb` (its URL on the release, its
SHA-256 and its size, held to the release's `SHA256SUMS`) as the candidate `tierstore`, and
buck2-farm runs them with `buck2 test` on the farm (`local: 0`).

The suite is every `blackbox_test` of this package that takes the candidate `tierstore`, and a test
of the verb holds the two lists of `crates/xtask/src/release/mac_check_args.rs` to this BUCK file,
so a new test of that kind is in the gate or fails that test:

| target | cases | in the gate |
|---|---|---|
| `:released` | `start-without-fs` | run |
| `:contract` | `node-file`, `presentation`, `t3-stall`, `release-burst`, `restart-held` | waiting for `/dev/fuse` in a farm job |
| `:switch` | `switch` | waiting for `/dev/fuse` in a farm job |
| `:fuse_during_update_released` | `fuse-handover`, `fuse-stalled`, `fuse-lost-reply`, `fuse-ways` | waiting for `/dev/fuse` in a farm job |
| `:mojo_mounts` | `t1-cycles`, `t2-placements`, `t3-stall`, `restart` | waiting for `/dev/fuse` in a farm job; takes this commit's Mojo package, not the release's |
| `:mojo_switch` | `switch` | waiting for `/dev/fuse` in a farm job; takes this commit's Mojo package, not the release's |

`:owner_reads` (`owner-reads`) and `:claims_upstream` (`claims-upstream`, with the SeaweedFS release 4.54 as the package `:seaweedfs_linux_amd64`) take this commit's `:tierstore_node_deb` and no candidate, so they are in neither list. They mount nothing and ask for no device. The Mojo program's tests take this commit's `:tierstore_mojo_deb`: those that ask for `/dev/fuse` (`:mojo_mounts`, `:mojo_switch`) are waiting, so the gate names them and never runs them against the release, and `:mojo_start_without_fs`, which asks for no device, is in neither list.

A waiting target (`LINUX_WAITING`) mounts the node and asks for `/dev/fuse` (`devices = ["fuse"]`),
which no farm job gets until the build farm passes the request on to the job service
(buildrules' `rules/blackbox` README, "A FUSE mount"). Until then it is not
run, since it would be red for that reason alone in every release, and the step's log names each
one with that reason (`waiting: <target> is not run: ...`). When the farm passes the device, each
moves to `LINUX_TARGETS` and the gate runs it.

## The TSTR tree path

`tests/tstr_integration.rs` runs the tree path of TSTR folder records through a real node in the
pull request's check (ci.yml's `test` job), not through a released package: the `tierstore` binary
of the same build, beside `fake-s3` in Cargo's target directory, started by the live rig
(`src/live.rs`) with the node file above and `write_through` on, so that its S3 front takes writes.
The folder records of a tree and the input trees made of them are written through the front; the
files' bytes, whole objects `cas/l/<sha256>` and packs, are put straight into `fake-s3`, so the node
holds none of them before it reads them; `fake-s3`'s `seen <key>` counts what the node asked its
upstream for. The tests:

| test | what it checks |
|---|---|
| `two_pack_layouts_one_tree_digest` | the same files located as whole objects and as ranges of a pack make one root digest and equal records; the lazy mount of the root and the job mount of an input tree of the pack's ranges read the same bytes |
| `input_tree_has_exactly_the_paths` | the job mount of an input tree lists the paths asked for, the folders above them, the whole of a folder asked for and the extra blobs, and nothing else |
| `input_tree_reads_only_the_folders_on_its_paths` | making the input tree reads each record on its paths, each as often as each other, and no other; its job mount reads no record |
| `lazy_worktree_mount_reads_on_demand` | a read through `trees/<root>` of one file deep in the tree reads the records on its path (each as often as each other) and that file's bytes alone; a second tree that holds the same subtree reads only its own root's record from the upstream, and the shared records and the bytes from the node's cache |
| `tstree_job_mount_still_reads_its_tree` | the job mount of a version 2 tree list over a pack (the rig's `Tree`) still reads its tree |

They mount: they need `/dev/fuse` and `fusermount3`. The node file names the test's own ids as
`fs.owner`, so the node's mount is not `allow_other`, and `/etc/fuse.conf` need not say
`user_allow_other`. A test that finds no
`/dev/fuse` or no `fusermount3` says so on stderr and does not run (a Buck2 test action has
neither). `cargo test -p tierstore-blackbox` alone does not build the `tierstore` binary: build it
first (`cargo build -p tierstore --features server`), or run the workspace's tests.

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
| `--pass <passthrough\|heap\|crash>` | `passthrough` | what the run does; the `--heap-*` flags and `--sample-secs` below are read by `heap` alone, the crash pass's are in its own table |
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

## The crash bench

`tierstore-bench --pass crash` measures a cache node's restart after a kill, for caches of the sizes
asked for: when the node is ready, and when it takes the write role, which calls that write to the
cache wait for. A start after a kill finds the saved index (the cache's `index` file) behind the
directory, serves read-only from it, and the first tick of its lock reads the directory and makes it
read-write (`crates/tierstore/docs/operations.md`, the lock).

It starts `fake-s3` and the node as the passthrough bench does (the same header, with the pass's own
`PLAN` line), and then, for each size of `--crash-objects` in turn, on the same node and cache:

1. **Fills** the objects the cache does not hold yet, of `--crash-object-bytes` bytes
   (`cas/bench/crash/<i>`): each is written straight into `fake-s3` and read whole through the node,
   which fills it into its cache, `--crash-lanes` readers at once; then prints
   `FILL objects=<n> fill_ms=<ms>`.
2. **Settles** `--crash-settle-secs`, longer than the node's 30 s between two writes of its saved
   index, so that the file holds the fills.
3. **Fills one object more** (`cas/bench/crash/last/<round>`), which the saved index does not hold:
   the state a crash leaves.
4. **Kills** the node (SIGKILL) and starts it again on the same files. From just before the kill the
   pass reads the node's standard error every 10 ms and stamps each new line with the time since
   the kill, until the node says `took the lock, read-write`, or fails after `--crash-wait-secs`.
5. Prints each line the restarted node said, `LOG objects=<n> at_ms=<ms since the kill> <line>`,
   and the summary, `CRASH objects=<n> deferred=<yes|no> ready_ms=<ms> seen_ready_ms=<ms>
   seen_write_role_ms=<ms> write_role_after_ready_ms=<ms>`: whether the open left the read of the
   directory to the first tick (it said `a fill ran since the saved index was written`), what the
   node's ready line says its start took, when that line and the line of the write role were read
   after the kill, and the time between the two; `n/a` for what the node did not say.
6. Reads the object of step 3 through the restarted node and checks its bytes.

The node's lines have no time of their own, so a stamp is late by up to 10 ms; the node's own
figures are in its lines (`start: ready <ms> ms after the start began (opening the local cache
<ms> ms, starting the read path <ms> ms, ...)`, `took the write role in <ms> ms: ...`). The bench
judges no number: it exits 0 when every read was answered right and every restart took the write
role, 1 otherwise, and 2 when its flags are refused.

| flag | default | meaning |
|---|---|---|
| `--crash-objects <n>,<n>,...` | `20000,80000` | the objects the cache holds at each crash, in increasing order, each 1 or more |
| `--crash-object-bytes <n>` | 1024 | the size of each object, 1 to 1,048,576 |
| `--crash-lanes <n>` | 16 | the readers that fill the cache at once, 1 or more |
| `--crash-settle-secs <n>` | 35 | the wait between the fills and the one fill before the kill |
| `--crash-wait-secs <n>` | 600 | the longest wait after a kill for the write role |

On the farm, by hand (it is not scheduled or in a workflow, and judges no number):

```sh
buck2 test //crates/tierstore-blackbox:crash_bench
```

`:crash_bench` is `:passthrough_bench` with `--pass crash` (`:crash_bench_driver`), the same
`:tierstore_node_deb` on the same base image. A farm job's scratch is small (`SCRATCH` says its
size), and each object takes two files in the cache.

The tests of the pass run its parts against `objstore_s3::s3::fake` services and log files of the
test's own (`src/bench/crash_tests.rs`); `tests/bench_integration.rs` runs the whole pass against a
node that stands in for tierstore across a crash.

## The Mac check

`tierstore-mac-check` checks the release's macOS build on a farm Mac before any farm Mac is given the
release (komira-ai/tierstore#643). It exists because 0.3.215 reached every farm Mac at once and left
two of them without their NFS mount, and nothing in the release had started the Mac binary on a
Mac. Its steps hold the node to what it promises over its mount's life: a mount that cannot be
made keeps the process up, answering `/readyz` 503 with the reason (0.3.226 and 0.3.227 ended
and were started again by launchd about once a minute, komira-ai/tierstore#697); a mount taken
away is reported not ready and made again (komira-ai/tierstore#656); and a hand-over under load,
with slow fills, never leaves the mount missing (komira-ai/tierstore#658).

It is the driver of `//crates/tierstore-blackbox:released_macos_arm64`, a `blackbox_test` of
buildrules with `platform = "macos-arm64"` and `access = ["loopback", "mount"]`. `buck2 test` of it
on the farm runs one job on a farm Mac, as an account of its own that is not root and that no
earlier black-box run used, in a directory of the job's, with loopback TCP and UDP, Unix sockets
below that directory and mounts at directories below it, and nothing else of the machine. The
runner puts two packages onto a fresh root there, `<job directory>/blackbox-root`:

- the release's `tierstore-<commit>-macos-arm64.tar.gz`: `tierstore` and its licence notice;
- the release's `tierstore-mac-check-<commit>-macos-arm64.tar.gz`: this program and its licence
  notice, in `tierstore-mac-check/`, built by the release's macOS build beside `tierstore` (with
  `tierstore-examples-check`, which this test does not run);

and runs `<root>/tierstore-mac-check/tierstore-mac-check <root>`. The test is its status. The check
starts the node with an empty PATH: a job's PATH, unlike launchd's, may lack `/usr/sbin`, so a node
that ran a program by its bare name (0.3.248 ran `sysctl` for the boot's identity) would start on
the farm's Macs and not in a job; with no PATH it fails the check instead. The two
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
  budget are the check's;
- the S3 front takes 16384 connections at once and keeps an idle one an hour
  (`server.max_connections`, `server.header_timeout`; the farm's file has the defaults, 8192 and
  60 s), so that it takes and keeps the connections the step with more than 10240 descriptors
  holds.

The check raises its own soft limit of descriptors to 32768, as far as its hard limit lets it,
before it starts the node, which takes it over (the package's launchd job gives the node
1,048,576).

A path in the file that the check does not move fails it rather than send the node outside the
job's directory. The config update is applied as the config hook applies one to the process on a
Mac: the new file at the node's `--config`, then `SIGUSR2`, the hand-over to the next image of the
program.

Its steps, each printed `PASS <step>: ...` or `FAIL <step>: ...` (`src/mac/check.rs`). The first
failure ends the run, followed by the last 20 lines of the node's standard error (`LOG ...`), and
the node is stopped. One step can be skipped, printed `SKIP <step>: <why>`: `mount taken away while
the node holds more than 10240 descriptors` holds its connections at descriptors numbered 10240 and
up, so it runs only where the check's soft limit, once raised, reaches 20640. A job of the farm's
Macs is held to its share of the host's open-file table, 2457 descriptors to each of its processes
and to all of them together (komira-ai/jobscheduler#1439 and #1440), so there the step is skipped
and the check goes on; what it guards, that the node's commands start while no descriptor below
10240 is free, is tested on macOS by the node's own test
`a_command_runs_while_no_descriptor_below_10240_is_free` (`crates/tierstore/src/server/treefs/nfs/spawn_fds_tests.rs`):

| step | what it does | fails when |
|---|---|---|
| `upstream` | a loopback S3 service of its own (`objstore_s3::s3::fake`) and a tree of 16 files to put in it | - |
| `start` | the tree put into the upstream; the node file, its key files (mode 0600) and its directories written below `<root>/n`; `<root>/tierstore --config <root>/n/etc/tierstore.toml` started, its output in `<root>/n/log/` | the file names a path the check does not move, or a socket too long; a file or directory cannot be made; the node prints no start line within 60 s, or ends first; its mount is not listed with `/readyz` 200 within 180 s; the node ends |
| `serves after the start` | the mount listing at the mount point, `<mount point>/trees`, `/readyz`, and a tree prepared and mounted on the provider's socket, listed and read through the mount, then released | the mount is not listed, is not tierstore's (`127.0.0.1:/ on <point> (nfs`) or is not alone; `trees` is not a directory; `/readyz` is not 200; the provider refuses, answers "not now" to a Prepare, a Mount or a Release for 120 s, or answers a directory outside the mount; the listing or a file is not the tree's |
| `config update` | the file with another cache budget written at the node's `--config`, then `SIGUSR2` | the node ends; `/metricz` does not name the digest of the new file within 180 s |
| `serves after the config update` | as after the start | as after the start: a hand-over that lost the mount |
| `config update under load` | 20 trees of 32 files (more than the 16 a start makes again at once) put into the upstream, which then holds each answer 250 ms, so every first read waits for a slow fill; each prepared and mounted under a source of its own; 8 readers reading them all, again and again; then the file with another budget and `SIGUSR2`; the upstream set back once each reader read every tree again; the 20 sources released | at any look from `SIGUSR2` until every reader read every tree again, tierstore's mount is not listed at the mount point (the line names `/readyz`'s answer) or a read through the mount failed; `/metricz` does not name the new file within 180 s; a reader does not read every tree again within 300 s; `/readyz` is not 200 after it |
| `serves after the config update under load` | as after the start | as after the start |
| `mount taken away` | 2 readers reading a tree through the mount; `umount -f`, the mount point's directory set aside (`mv` to `<point>.away`; tried again, at most 3 times, when tierstore's watch mounted first) and an empty file put in its place, so no mount can be made there; once `/readyz` says so and has stayed not 200 for 12 looks more (two looks of tierstore's watch), the file removed and the directory put back | `/readyz` is not non-200 `not mounted: <point>...` within 60 s, or answers 200 at one of the 12 looks; the mount is not back with `/readyz` 200 within 180 s of the directory's return; a reader does not read the tree whole again within 120 s of it |
| `serves after the mount came back` | as after the start | as after the start |
| `another file system at the mount point` | the `trees` directory of the node's own NFS export mounted at the mount point (`mount_nfs ... 127.0.0.1:/trees <point>`, read-only and soft, on the port of the address the node records in `<root>/n/f/nfs-mounted`; tried again when tierstore's watch mounted first): tierstore takes only `127.0.0.1:/` for its own mount. A farm Mac job may mount an NFS export of the loopback address below its directory, and may not make a disk image (`hdiutil create` is `Operation not permitted` to it) | the node's record holds no `127.0.0.1:<port>`; the mount fails; `/readyz` is not 503 `not tierstore's mount: ...` within 60 s; the mount is not back with 200 within 180 s of the other's unmount |
| `serves after the other file system left` | as after the start | as after the start |
| `mount taken away while the node holds more than 10240 descriptors` | 10,400 idle connections to the node's S3 front, each held by the check at a descriptor numbered 10240 or more (so that its own commands start); once `/metricz`'s `process_open_fds` counts more than 10240, `umount -f`; once the mount is back, a tree prepared, mounted, read through it and released; the connections let go | a connection cannot be made (the line names the check's limit); `/metricz` does not count more than 10240 descriptors within 60 s; the mount is not back with `/readyz` 200 within 180 s; the tree is not read as after the start |
| `stop` | `SIGTERM` | the node does not end within 210 s (launchd's `ExitTimeOut`), ends with another status than 0, or leaves something mounted at its mount point |
| `a start whose mount cannot be made` | a second node, its files below `<root>/u` and its mount point (of the `fs` interface and the mount provider) `/private/var/empty`: a directory of root's on every Mac, outside the job's directory, which no other account may mount on and which tierstore refuses before `mount_nfs` (the mount point is not the mount user's); then 180 looks a second apart; then `SIGTERM` | the node prints no start line within 60 s (no front bound), or ends first; at a look the process the check started has ended, `/readyz` is not 503 `not mounted: /private/var/empty (<why>)` (after the first look the reason without its why also passes: a look of tierstore's watch sets it while it tries the mount), or tierstore's mount is listed there; the stop fails as `stop` does |

It exits 0 when every step passed or was skipped, 1 when one failed, and 2 when its one argument (the root,
absolute) is refused or it runs as root.

A release whose Mac binary cannot mount fails `start`. A release before komira-ai/tierstore#656
fails `mount taken away`: it looked at its mount once, at its start, and answered `/readyz` 200
with no mount. 0.3.230 fails `mount taken away while the node holds more than 10240 descriptors`:
macOS starts no program with a descriptor numbered 10240 or more, and it started the commands of
its watch itself, so with that many held it could list the mounts no more and never made its mount
again; a release since starts them from a helper process whose descriptors are few
(`tierstore command-helper`). 0.3.226 and 0.3.227 fail `a start whose mount cannot be made`: they ended with
status 1 before their start line. A hand-over that leaves the mount unanswered under load until
the kernel marks it dead fails `config update under load`, at the look that finds the mount gone
or a read failed. Every wait is a bound on a state the check looks at once a second; no step
passes because time went by. The steps are tested against a model of a Mac and a node (`src/mac/model.rs`), which
is each of those releases by a switch. The real Mac's parts are tested on any system
(`src/mac/real_tests.rs`).

## The examples on a clean install

`tierstore-examples-check <root>` runs the examples of `examples/` (the runner of
`crates/tierstore-examples`) against the `tierstore` a release's package put below `<root>`, before
the release is promoted (docs/ci-and-release.md, "The examples on a clean install"). The examples
are compiled into the program, so the repository is not needed where it runs; a test of
`crates/tierstore` holds them equal to `examples/`, each example compiled in or left out by name.
Left out are `duckdb-dashboards` and `lancedb-vector`, whose clients the clean systems below do not
carry yet (`tierstore_examples::bundled::LEFT_OUT`, komira-ai/tierstore#805). It is the driver of
two `blackbox_test`s:

- `//crates/tierstore-blackbox:examples_linux_x86_64`: a container of the farm's bare Ubuntu 24.04
  image, as an ordinary user, with loopback alone, and unpacked onto its root `/`: the release's
  `tierstore_<version>_amd64.deb` (`release_file` `tierstore_deb`, given by
  `-c blackbox.tierstore_deb_url/_sha256/_size`); sccache, the client of the compiler-cache example,
  as a package of its own (`sccache_linux_x86_64`: the program alone at `usr/bin/sccache`, taken
  from sccache's release archive, pinned by URL, SHA-256 and size); and the Ubuntu packages `gcc`
  and `make` and what they depend on (`ubuntu.bzl`, pinned at a snapshot of the archive, each
  rewritten by `deb-unzstd` into a package whose data member the runner reads). The
  driver, `:examples_driver`, is built for the farm's Linux.
- `//crates/tierstore-blackbox:examples_macos_arm64`: a fresh account on a farm Mac
  (`platform = "macos-arm64"`, `access = ["loopback"]`: sccache binds a Unix socket below the
  job's directory), with the release's tarball of `tierstore`, the tarball of the Mac check
  (which holds this program, run from it as `driver_in_package`) and sccache
  (`sccache_macos_arm64`) unpacked below `<job directory>/blackbox-root`; `cc` and `make` are the
  Mac's own, its Command Line Tools' in `/usr/bin` (the job gives the program no `PATH`, so it
  searches `/usr/bin:/bin`).

What it takes from the root (`src/installed.rs` of `crates/tierstore-examples`):

- `tierstore` where the system's release package puts it: `usr/libexec/tierstore/tierstore` on
  Linux (the Debian package), `tierstore` on a Mac (the top of the release's tarball);
- the client and its tools from `<root>/usr/bin`, searched before the program's own `PATH`, or
  before the system's `/usr/bin:/bin` when the program has no `PATH` (or an empty one);
- on Linux, `cc`: Debian's `gcc` makes `/usr/bin/cc` in its maintainer script, which the runner
  does not run, so when `<root>/usr/bin` has `gcc` and no `cc` the program makes the link the script
  makes, `<root>/e/alternatives/cc`, and searches it first.

It writes below `<root>/e` alone, which must not exist: each example's files, its work directory,
and `e/t`, the commands' `TMPDIR`, short enough for a Unix socket on macOS. It prints `PASS <name>`
and the report of each example that passed on standard output, `FAIL <name>` and what differs (or
why the run ended) on standard error, and runs the next. It exits 0 when every example passed, 1
when one did not or the root cannot be used (no `tierstore` there, `e` there already), and 2 when
its arguments are not one absolute path or the system is one no release is packaged for.

```sh
buck2 test //crates/tierstore-blackbox:examples_linux_x86_64 \
    -c blackbox.tierstore_deb_url=<url> -c blackbox.tierstore_deb_sha256=<sha256> -c blackbox.tierstore_deb_size=<bytes>
```

`release.yml`'s `check-examples` runs both with the release's files (`mac-check.yml` with
`check: examples`), and `promote-check` waits for it.

## The Mac update check

`tierstore-mac-check update` checks the update of tierstore on a Mac as hostkeeper's daemon does it
(komira-ai/tierstore#643). It exists because of three incidents of the macOS update hook, whose
own tests run against a stand-in `Mac`: 0.3.203 started the job of the old two-process layout,
which a node served by one process had disabled; 0.3.212 read the volume from the step, which
launchd gives no Full Disk Access; and 0.3.224 sent a signal to a process that was stopped
and held the mount. Nothing had run the hook's steps as launchd jobs on a Mac.

It is a second mode of the program of [The Mac check](#the-mac-check), chosen by its first
argument:

```text
tierstore-mac-check update [--case <name>]... [--previous-pkg <path>] [--candidate-pkg <path>] \
    [--manifest <path>] <root>
```

`<root>` is absolute. The three inputs are the files below it, `<root>/update/previous.pkg` (the
release before the candidate), `<root>/update/candidate.pkg` and `<root>/update/manifest.json` (the
hostkeeper manifest the candidate was published with), unless a flag names them. With no `--case`
every case runs, in the order below.

It plays hostkeeper on a whole Mac, so it runs as root, on a Mac whose own tierstore is not in
service: a `system/tierstore` or `system/tierstore-fs` that is loaded refuses it, and so does a file
of a node already on the Mac (the node's file, keys, cache and logs, the old layout's plist, the
hook's state), since the check installs tierstore, takes its job and removes those files at the end
of every case. It is a stand-in, not hostkeeper, and what it does is hostkeeper's
(`src/mac/update/steps.rs` and `setup.rs`):

- Both packages are staged as hostkeeper stages one: `pkgutil --expand-full`, the payload copied to
  `/var/lib/tierstore-mac-check/releases/<version>/tree/`, owned by root and not writable by group
  or others. A package is activated by `installer -pkg <package> -target /`: the candidate's
  between `prepare` and `cutover`, the previous one's again before a `rollback` that follows it.
- The hook's program is the candidate's own copy of it in the candidate's staged tree,
  `<release dir>/tree/<path>`, for every step, the `rollback` included (hostkeeper's `hook_command`
  maps it so, and starts each step with the candidate's hook; the previous release's is only the one
  it falls back to when the candidate's cannot be started). A `prepare`, which runs before the
  candidate's package is installed, is the candidate's own as well.
- The params file is `/var/lib/tierstore-mac-check/params.toml`: the daemon's `updater.*` keys, then
  every param of the manifest (text, integer and flag, each as the TOML value of its kind).
- The node is always started on the farm's node file, which has an `fs` interface: since 0.3.210 a
  mount provider with no `fs` interface is refused when the file is loaded, so a node of the old
  layout cannot be started from its file. For the case `two-process` the file is replaced by the old
  layout's once the node serves, which the hook reads at `prepare` and the process that serves does
  not read again. The previous release is therefore one that accepts the farm's file (0.3.210 or
  later; the farm pins v0.3.244).
- Each step is a transient job of the system domain, as the daemon runs one: a plist with the label
  `tierstore-mac-check.step.<step>.<n>`, the manifest's hook command, the step, the staged release
  (for `prepare`) and `--params <file>`, run at load, its output in files below
  `/var/run/tierstore-mac-check/<label>/`. It is looked at once a second with `launchctl print
  system/<label>` until it has no process and shows `last exit code` or a terminating signal; a job
  that is no longer loaded, or that runs past the manifest's `timeoutSecs` for the step (an hour for
  `prepare`'s 0), has no exit code and fails the step. Its last non-blank line of output is its
  report. Being a launchd job it has launchd's privacy grants and none of the check's own: this is
  the condition 0.3.212's verify failed under.
- What follows each step is hostkeeper's table (`next.rs` of `hostkeeper-hook`): `prepare`,
  `cutover`, `verify`, `cleanup`; a step that fails is followed by `rollback`; a `verify` that
  exits 75 is run again after the `retry_after_secs` of its report (60 s when it says none, at most
  an hour) until the manifest's `verifyDeadlineSecs` after the cutover; a `cleanup` that fails is
  run again `cleanupRetries` times.
- An observer looks at every look of every step, and every second of the pause between two tries
  of a `verify`: it asks `/readyz`, asks launchd whether the node's job exited 2 with no process
  (the status a node gives a file it refuses), and reads one file of a tree through the mount, a
  different file at each look. A read that fails, returns other bytes or is not answered within 60
  s fails the case at once, as `a read ... through the mount failed during <step> (/readyz 200: a
  dead mount behind a ready node)`: it is what a job that reads through the mount sees of the
  update. While a case holds the node's process stopped, reads are not required. The request to
  `/readyz` is given up after 10 s, a stat or a read of the mount after 60 s, and the read of a whole
  tree after 600 s: a node that is stopped accepts connections and answers none, and a read through
  the mount of a node that hangs blocks for as long as it hangs.

Its cases, each from a clean Mac (the previous release installed, a fresh node file, its job booted
in and its mount listed), each printing `PASS <case>/<step>: ...` or `FAIL <case>/<step>: ...`; a
failure ends the case, followed by the last 20 lines of the node's standard error (`LOG ...`), and
the next case runs. Every case ends with a teardown: a process the case stopped is continued, the
jobs (the node's, the old layout's, a step's that is left) are booted out and enabled, the mount is
unmounted, and the files of the node and of the check are removed. The installed package, the account
`_tierstore` and the directories the package made stay:

| case | the node | what it does | fails when |
|---|---|---|---|
| `switched` (0.3.203) | one process serving the mount; the job `tierstore-fs` of the old layout is on the Mac, disabled | the whole update, the observer reading a tree at every look; then the build, the process, the mount, a tree placed and read, and the old job | any step fails (0.3.203's cutover bootstraps the disabled job: `launchctl bootstrap` exits 5 and the step fails `unit_failed`); the node's process is not the one of before (a hand-over keeps it); `/metricz` does not name the candidate; the mount is not tierstore's or `trees` is not a directory; a tree cannot be read; `tierstore-fs` is loaded or enabled |
| `two-process` (0.3.203) | a node file with a mount provider and no `fs` interface, put in place once the node serves; the old job on the Mac | `prepare`, which must either refuse with `mode_unsupported` (then the rollback, the process of before kept and the previous release served) or succeed, and the update goes on to a tree | a `prepare` that fails otherwise; the rollback after a refusal fails; the process is not the one of before; a look finds the node's job exited 2 |
| `nfs-large-tree` (0.3.212) | one process; a tree of 2048 files of 64 KiB read through the mount at every look | the whole update, then every file of the tree once | a `verify` whose report says the volume could not be read (`Operation not permitted`: the step has no Full Disk Access), even when it defers; any step fails; the build or mount is wrong; a file is not the tree's |
| `stopped-hand-over` (0.3.224) | one process, stopped with `SIGSTOP` just before the `cutover` | the whole update with no read required while the process holds the mount; after a cutover that passed, the tree placed again through the process that replaced the stopped one and read (`tree again`), since the stopped process's mount is gone with it | the cutover signals the stopped process and does not replace it (it looks 1000 times and fails `not_ready`); the stopped process is still there after; the tree cannot be placed or read again; the build, mount or a tree is wrong |
| `forced-rollback` (0.3.224) | one process | the update to the end of `verify`, the process stopped, the previous package activated again, `rollback` | the rollback signals the stopped process instead of replacing it; the process is not replaced; the previous release is not served after; the mount or a tree is wrong |

It exits 0 when every case passed, 1 when a case failed, and 2 when it is refused: a root that is
not absolute, an account that is not root, an input that is not there or a manifest that is not a
hostkeeper manifest, a `system/tierstore` or `system/tierstore-fs` that is loaded, or a file of a
node that is on the Mac.

### The releases of the incidents

The tests of `src/mac/update` run each case against a model of a Mac (`model.rs`: launchd's system
domain, the installer, the node, its mount and `/readyz`) whose candidate release's hook is
today's, or the hook of one of these releases by a switch, and assert the exact lines each case
prints for it. The real releases are what the pins below are for. The manifest of 0.3.203, which
names `fs_launchd_label`, and today's are in `src/mac/update/manifests/`.

| the update | case | the release's `.pkg` (size, SHA-256) |
|---|---|---|
| 0.3.202 to 0.3.203 | `switched` | 0.3.202: 7948227, `db97ea42caa4ce116a407cee485152d7e50f5ad689743fb81bc1b90546a17cab`; 0.3.203: 7950527, `092b6ec04a562bdb24696b4b470f7af0b028be51b30f2bbb20cc471e9597f3ce` |
| 0.3.211 to 0.3.212 | `nfs-large-tree` | 0.3.211: 8021298, `d2d9f7bcaa8dd1d678e37d6ddba175d9b5e786602c170e0b7897181fb644f12e`; 0.3.212: 8018730, `13a6947b7b683e0facdca53f666ac0c6b32cb510142fb56f4fb668919bf65e0a` |
| 0.3.223 to 0.3.224 | `stopped-hand-over`, `forced-rollback` | 0.3.223: 7984801, `a0108216c85a3d6b6d41f67550bc7747707241fe4cece4aa1ec812f04e3060fb`; 0.3.224: 7971173, `d46b8bee3be60030756b9e0cf624be0009bfcfd3ba33928201c7c01573d4d990` |

Each is the release's asset `tierstore-<version>-macos-arm64.pkg`, at
`https://github.com/komira-ai/tierstore/releases/download/v<version>/`.

Both 0.3.223 and 0.3.224 hold the defect of `stopped-hand-over` and `forced-rollback` (the hook signals a process that is stopped); the fix
is 0.3.225. A run of the two cases on the pair above is therefore a red run: each case looks
1001 times, a second apart, at a node that does not answer, so it takes more than 1000 s before it
fails `not_ready`. An update to 0.3.225 or later passes them.

### On the farm

`//crates/tierstore-blackbox:update_macos_arm64` is the `blackbox_test` of it: the check's archive,
the previous release's `.pkg` (pinned to v0.3.244), the release's `.pkg` and its manifest
(`-c blackbox.tierstore_macos_pkg_url/_sha256/_size` and `-c
blackbox.tierstore_macos_pkg_manifest_url/_sha256/_size`, as `released_macos_arm64`'s files are
given). It is incompatible, and in no workflow, because the farm does not yet offer what it needs:

- a Mac job that runs as root, in the system launchd domain, on a Mac whose own tierstore is not in
  service, with the farm's privacy profile (Full Disk Access for the job, and none for the jobs
  launchd starts for it);
- the two packages and the manifest placed as files, not unpacked as archives; and
- the driver's first argument `update`: the runner passes the root alone.

`:waiting_on_mac_root_jobs_package`, which no platform satisfies, is the marker of that; it and the
lines it stands for come out of the target's `packages` when the farm has them. Until then the
check is run by hand on a Mac that meets those conditions.
