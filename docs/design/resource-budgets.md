# One LRU for every bounded resource: the resource-budget manager

Status: **decided, not built.** Nothing in this document is in the code yet, except what section 2
says exists today. Section 9 is the order of work: 21 pull requests, each with a test that fails
first. The user guide's page of limits (`crates/tierstore/docs/limits.md`) states the policy and
the table of every bound today; this document is how tierstore gets to that policy.

Figures: **measured** means read on the build farm's nodes in single reads (no peak was read);
**inferred** means not read on a host, and the text says where it comes from; **estimate** means
computed from the code (the bytes of one item times a bound); a **guess** is a stated number with
no source yet, to be revised after a measurement.

## 1. The decision

Every limit of tierstore is a criterion of one LRU, not a mechanism of its own.

1. **Every bounded resource is registered with one manager**: the disk bytes of the cache, open
   pack entries and all process descriptors, memory, put folders told to the kernel, staged files,
   committed names, S3 and front connections, tree placements, sources, attachments, and the
   smaller tables of section 6.
2. **Each budget comes from the real limit**, read once at start (`getrlimit`,
   `kern.maxfilesperproc`, `fs.file-max`, RAM, a cgroup limit, the cache volume) and logged with
   its source.
3. **Each item is charged for everything it holds.** An open pack entry is three descriptors on
   Linux, its memory and its disk bytes; a put folder is one slot of the table. Usage is exported
   per resource: budget, held, in use, unused, peak of in use, waits and refusals.
4. **When any resource passes 90% of its budget, the LRU lets go of the least recently used unused
   items that free that resource until it is under 80%**, in the background, and inline at the
   bound for the smallest amount that fits.
5. **In use is a criterion of the same LRU: an item in use is never let go of.** When only items
   in use could make room, a new request is admitted whole (a mount reserves all its packs) or
   waits in a bounded queue, and a refusal names the resource, the budget, what is held and what
   is needed. There is never a wait for each item and never a misleading error.
6. **The two processes of a hand-over share each budget**, and section 8 states how for each
   resource.

## 2. What exists today

The facts are in the user guide's page of limits; in short:

- Each bound is a constant or a key of its own, with its own gauges or none. Nothing reads the
  open-file limit of the process (komira-ai/tierstore#821 took the bound of 1536 open pack entries
  off on Linux, and a later release off on macOS).
- A mount opens every pack of its tree at once (`Tree::open` in `crates/tierstore-tree/src/tree.rs`)
  and holds them all. A refusal at the bound reaches the mount client as `UnknownPack`
  (`attach_refusal` in `crates/tierstore-mount-server/src/server.rs` has a wildcard arm).
- Three pieces already let go of unused items by recency, each in its own way:
  - `crates/tierstore-evict`: `Evictor::evict` removes whole unheld open entries least recently
    used first, then punches the coldest groups of cells of held entries; `Admission::reserve`
    keeps whole-tree reservations under 0.9 of the budget. The driver is the 1 s pass in
    `crates/tierstore/src/server/local_cache/large/stack.rs`, which chases one byte target.
  - `crates/tierstore-entry/src/inproc/store.rs`: `let_go_unused_past` closes unused entries past
    `KEEP_OPEN` (1024), at most 64 a pass, and an open at the bound sorts the unused entries under
    the map lock.
  - `crates/tierstore/src/server/treefs/put/space_dirs.rs`: `make_room` lets go of the first of
    the 64 least recently named put folders that may go, and re-touches the others.
- The object cache (`crates/tierstore/src/server/local_cache/evict.rs`) evicts from 90% to 75% of
  its budget with its own index; it is not a resource of the manager in this plan.

## 3. The manager

A new leaf crate, `crates/tierstore-limits` (the name `tierstore-budget` is the upstream flow
control and stays as it is). It depends on `tokio` (the sync feature) and `thiserror` only (and `futures-core` if a boxed future type is needed): no
tierstore crate, no clock, no I/O, no unsafe. The reads of the operating system (`getrlimit`,
`sysctl`, RAM, cgroup, `fs.file-max`) are in the `tierstore` crate (`server/limits.rs`).
`tierstore-fetch-api` depends on it, so that `EntryError::Budget(Refusal)` can carry the type.

One process-wide `Manager` (a cheap `Clone` over an `Arc`). Its parts:

- **`Resource`**: a closed enum that names every resource from the first pull request, so the
  list does not change later, but for the two accounts of the outbox of write-behind
  (`docs/design/ack-levels.md` 7.3), which came with it: `Descriptors`, `Memory`, `CacheDisk`,
  `CacheReserved`,
  `OutboxBytes`,
  `OutboxRecords`,
  `PutDirs`,
  `StagedFiles`, `CommittedNames`, `S3Connections`, `FrontConnections`, `Placements`, `Sources`,
  `Attachments`, `TreeSpans`, `TreePins`, `KnownDirs`, `LetGoRecord`, `TreeReads`,
  `DetachedSlots`, `RecordBytes`, `IdleTreeBytes`, `ConcurrentReadBytes`, `FetchBufferBytes`. Its
  label is the `resource` label on `/metricz`.
- **`Charge`**: a short inline list (at most four) of `(Resource, amount)` pairs, for example
  `Charge::of(Descriptors, 3).and(Memory, m)`. Each registered item also charges 64 bytes of
  Memory for the manager's own record of it, so the manager's overhead shows.
- **An account for each resource**, all atomics: budget, share, carved, held, in use, peak of in
  use, waits, refusals, and whether a sweep runs. A resource that nothing has charged yet is not
  exported, so no row says "held 0" for a resource the code does not count. `carve` takes a fixed
  amount out of a budget for a user bounded by its own constant and exports it.
- **`Overlap`**: how a resource is shared in a hand-over: `PerProcess`, `Split(permille)` or
  `Volume` (section 8).
- **Marks**: high 900 permille, low 800 permille. An admit limit for each resource:
  `CacheReserved` 900 permille, `OutboxBytes` the outbox's `high_water` (800 permille unless
  configured), all others 1000. `Manager::set_bound` sets a budget, its admit limit and the source
  it names after the manager is built, for an account whose owner opens after the start (the
  outbox).
- **`Kind`**: one for each kind of item that can be let go. It answers `in_use(item, resource)`,
  `let_go(items, resource)` (a batch: one hold of the store's lock for the batch; each item comes
  back `Gone`, `Kept` or `Busy`), `census(resource)` (what its items in use hold, run only inside
  a sweep) and `max_per_pass`. The resource matters: to free descriptors an entry is closed; to
  free disk it is removed or its cold groups are punched. An item is an `ItemRef`: an id the
  manager gives, and a `Weak` handle the kind registered. The manager keeps only the `Weak`, so it
  never changes the strong count that the entry store reads to decide "unused".
- **`Lease`**: the charge of one live item. `touch` is one atomic `fetch_max` on the item's stamp
  (no lock, no move in a list: the same cost as an entry's touch today); `resize` and `shrink_to`
  change one part; `Drop` uncharges with atomics and marks the record dead, and never takes the
  manager's lock (the sweep reaps dead records). `Lease::fixed` is a lease that is never on the
  LRU, for items that are never let go of.
- **`Reservation`**: the charge of a whole request, held against the budgets before the items
  exist. It becomes leases (`into_lease`), can be split, refunds a part, and gives back the rest
  when dropped. A pool for an owner (a mount's connection) holds a reservation that the owner's
  opens draw from.
- **`Refusal`**: `{ resource, budget, held, needed, in_use, why: Full | QueueFull | WaitedOut }`.
  Its text always names the resource, the budget, what is held and what is needed, for example
  "descriptors: budget 12000, held 11990 (11980 in use), needed 15: every item that holds it is in
  use".

Entry points:

- `try_reserve(charge)`: does not block and takes no manager lock (one compare-and-swap for each
  resource of the charge, all or nothing). The only call allowed under a caller's own lock.
- `make_room(charge)`: lets go of the least recently used unused items that free the pressed
  resource, enough for the charge and a small batch (16), examining at most a capped number of
  items (4096). It runs with no caller lock held and not on a runtime worker (a stated
  precondition). To free descriptors or memory, the kind of entries closes an entry without
  folding its journal, so no `fsync` runs on the thread of an open; folds run in the background.
- `reserve(charge)`: `try_reserve`, then `make_room`, then again while `make_room` made progress;
  `Full` only when no unused item is left.
- `admit(charge, give_up)` (async; mounts): `reserve` on a blocking thread through an injected
  runner; when only items in use could make room, the request joins a bounded queue (section 5).
  `give_up` is a future the caller builds from its own timer.
- `sweep()`: for each resource above the high mark, lets go in batches until it is under the low
  mark or a batch makes no progress. A resource whose items are all in use is not scanned again
  until a release, an item that turns unused, a budget change or a new item; it is exported as
  stuck (`tierstore_resource_sweep_stuck`). The existing loops (the 1 s pass of the cache, the sweep thread of the put directory)
  call it, and the crossing of 90% wakes it once.
- `snapshot()` and `render()`: the families `tierstore_resource_budget`, `_held`, `_in_use`,
  `_unused`, `_in_use_peak`, `_waits_total` and `_refusals_total`, each with the label
  `resource`, and `tierstore_resource_carved{resource,user}`. Unused is held less in use. In use
  is exact for reservations, pools, fixed leases and entries with holders; for an entry that only
  a read or a fill holds (an `Arc` strong count), it is sampled at each census. The help text says
  which.

## 4. The one LRU

One mutex (`Inner`), always taken last and never held across a callback or I/O, guards: a slab
of records (kind, `Weak` handle, charge, the stamp cell, dead), **one ordered set of
`(stamp, item)` for all kinds**, a cursor, and the queues.

Recency is the item's own atomic stamp, read at sweep time with a second chance: take the oldest
`(stamp, item)`; if the item's stamp is newer, put it back with the new stamp and go on; else it is
the least recently used. An item in use met in the scan keeps its original stamp, and the cursor
moves past it, so the scan itself never changes the order (the re-touch of the put folders today
does). The cursor wraps, and `make_room` starts again from the oldest, so an item that turned
unused behind the cursor is found. A scan stops at its cap; a capped scan with no progress is
"stuck", never "full".

Callbacks run with `Inner` released: mark a batch as leaving, release the lock, run `in_use` and
`let_go` (they take the store's own locks and check again under them; a lost race answers `Busy`),
take `Inner` again to settle. The lock order everywhere is: the caller's locks, then the kind's
locks, then `Inner` last.

Costs: register is O(log n), once for each open of a pack, not for each read; touch is one atomic;
`try_reserve` and a release are a few atomics; a sweep that lets go of k items examines at most the
cap; a census runs only inside a sweep; an admit is O(1) to queue and O(1) for each wake.

The disk of the cache and the tables of the put directory register with the same marks, accounts,
export and queues. Where an order of items exists already, it becomes the item's stamp, so there
is never a second recency order. The `Evictor` stays the shedder of disk bytes, given the low mark
as its byte target.

## 5. Admission and the queue

- One FIFO for each resource. A request joins the queue of the first resource it lacks.
- Strict FIFO inside a queue. A head that needs more than is free blocks those behind it: this
  head-of-line blocking is accepted, because it is the price of no starvation, and the queue limit
  and the caller's timeout bound it.
- The need of the head and the length of the queue are atomics, so a release with no waiter takes
  no lock, and a release wakes the head only when the free amount covers every resource of its
  charge.
- A grant is a hand-off: the release charges on behalf of the head under the manager's lock, so a
  small request cannot take the room first. While a queue is not empty, a `reserve` that does not
  fit after `make_room` is refused with the numbers. Draws from a pool are not refused (their
  owner was admitted).
- A granted waiter that is cancelled gives its grant back and wakes the next head. A queued head
  that is cancelled wakes the new head.
- The head tries again on a release, on an item that turns unused, on a budget rise and on every
  sweep tick, so a request that fits after a mount ended is admitted without a crossing of 90%.
  `give_up` firing answers `WaitedOut`. `waits_total` counts the requests that waited.

A mount builds one charge: the bytes of its reservation (`CacheReserved`), the descriptors of its
packs (two for each pack in the client's view, kept for the life of the tree session, and three for
each pack's entry, an upper bound), the session's own (about 12) and their memory. The unit is the
tree session: all mounts and sources of one tree share one session, but two trees that list the
same pack each hold their own two copies of it. It makes one `admit`, and never waits while it holds a
reservation of bytes. When an open finds the pack open already, and after `Tree::open` for the
surplus, the pool refunds the difference.

## 6. Each resource

| Resource | Unit | Budget | Charge | In use | Let go of | At the bound | Overlap in a hand-over |
|---|---|---|---|---|---|---|---|
| `Descriptors` | descriptors that pack entries and tree sessions hold (the pool that can grow and shrink) | the lowest of the soft `RLIMIT_NOFILE` (macOS: and `kern.maxfilesperproc`) and the system cap (`fs.file-max`, `fs.nr_open`), less the carve-outs and a headroom of max(256, 1%) for what is not modelled; section 7 sizes it against the measured burst | 3 for an open entry on Linux (data read-write, data read-only, state memfd), 1 on macOS (the data file), charged until its close ends; 2 on Linux for each pack of each tree session (the mount client's copies of the data file and the state memfd, in the same process), so a pack that S sessions hold costs 3 + 2S; about 12 for each tree session (its sockets, memfds and runtime: an estimate); 2 for each open-pack reply in flight (the copies the reply sends) | an entry whose `Arc` strong count is above 1 or that has holders | least recently used unused entries, closed with no fold; a background fold only for an entry whose journal is long or that was idle past a stated age | a tree session waits whole in the FIFO, then is refused with the numbers, before it sends its first open of a pack; a lone open is refused at once with the same text | the rlimit part is per process; tierstore takes half of the machine's table of open files (`kern.maxfiles`, `fs.file-max`), the other half left to the jobs and the system, and that half is split 500/500 |
| Carve-outs of `Descriptors` | descriptors of users bounded by their own constants | charged once at start and logged for each user: S3 slots x 2 for each endpoint, front connections (8,192) and the OCI front's own bound, hand-off sessions (16), staged files (their budget), the fs core's cache-file descriptors (no constant bounds them, so their carve-out is what the fs core holds open, set again at each of its looks around) | none per request | always | never | the user's own bound | per process |
| `Memory` | bytes | 500 permille of the lowest of RAM and a cgroup memory limit, when set; the other half is left for the page cache, the buffers of the HTTP stack and the rest of the process (a guess, to revise after a measurement) | an entry's state memfd pages and readers from its layout; 64 bytes for each item of the manager; a stated estimate for each item of the put tables (a committed name 300 bytes, a put folder 200, a staged file 400: guesses) | as its item | as a second dimension of the entries: dropping an entry frees it | as its item | split 500/500 |
| `CacheDisk` | bytes of `packs-v2/` | the cache budget (halved while old files exist, or the remainder beside the object cache), lowered by the free floor; logged at start and when it moves by more than 1% | cells x 1 MiB for each open entry, kept by an incremental tally at publish, punch and remove; closed entries keep their block bytes on a fixed lease; entries an earlier process left are registered at start | a held entry cannot go whole, but its coldest groups of 16 cells can be punched | the `Evictor`, driven to 80% when held passes 90%, and inline from a fill or put that would pass the budget; only the holder of `packs-v2/.lock` sweeps | as today | the volume's (see section 8) |
| `CacheReserved` | bytes promised to whole-tree reservations | the same budget, admit limit 900 permille | a reservation, until its job releases it | always | never | `Admission` refuses with the numbers; `Oversize` and `Enospc` stay its own checks | the volume's |
| `OutboxBytes` | bytes of the lane files of the outbox of a node that writes behind | `local_cache.outbox.budget`, admit limit `high_water` percent; set when the outbox opens (`outbox.budget`) | a write behind reserves its framing (header, end of body, trailer) before it is written, not its body, whose length a stream does not give ahead (bodies in flight may pass the budget); once committed, the bytes of its lane file to the record's end, and of a file the lanes moved off, its length, on a fixed lease of each file, released when the file is removed | always | never: a record is never unused until it is copied | past the admit limit a write goes through (`bytes`); at the budget a write of a key with a record not yet copied, and any write while the upstream refuses the copies, is `503 SlowDown` naming the budget, held and needed | the volume's |
| `OutboxRecords` | records of the outbox not yet copied | `local_cache.outbox.max_records` (1,000,000); set when the outbox opens (`outbox.max_records`) | 1 reserved by a write behind before it is written; once committed, the records held on one fixed lease, resized as they are held and pass | always | never: a record is never unused until it is copied | at the budget a write goes through (`records`), or a write of a key with a record not yet copied, and any write while the upstream refuses the copies, is `503 SlowDown` naming the budget, held and needed | per process |
| `PutDirs` | put folders told to the kernel | 65,536 | 1 at `tell_dir`, released at `forget` or a let-go; folders a hand-over brings and a recall charge without a refusal and are trimmed after | `may_let_go` is false; the count comes from an incremental count of files for each folder, and the exact test runs only inside a sweep | least recently named unused folders first (their stamp is the old tick), kept in the record of folders let go of; from 90% to 80% in the sweep thread; inline after the state lock is dropped | with only folders in use: a lookup of a new folder `ENOENT` and a `mkdir` `EDQUOT`, as today, with the numbers from the manager | per process |
| `StagedFiles` | open staged files | the lower of 131,072 and one eighth of the soft rlimit; that many descriptors are carved out at start | 1 at create and at replay (every reopened file, never refused, logged when over); released by `Table::take`; a fixed lease | always | never: only a commit, an unlink or the 12 h stage TTL ends one | a create is refused at once, before a file is made, `EDQUOT`, with the numbers | per process (a handle a hand-over brings is not a second charge) |
| `CommittedNames` | committed names kept for dedup | 262,144 | 1 and the memory estimate at `Commit::finish`; a bulk kind over `committed_order` (no lease for each name) | never | the oldest names; from 90% to 80% in the sweep; the 600 s TTL stays | a commit is never refused: `finish` tries under the table lock, and when it does not fit it drops the lock, makes room, locks again and tries again | per process |
| `S3Connections` | requests in flight to one endpoint | 64 for each endpoint (the tuning value stays) | the tokio semaphore stays the only object on the hot path; the manager reads it at scrape time; its descriptors are a carve-out | a request in flight; idle pooled connections are unused and close after the idle timeout | none | the bounded FIFO and the request timeout stay; the refusal names the budget, held and needed | per process (upstream concurrency may double during the overlap) |
| `FrontConnections` | accepted client connections | 8,192 (the OCI front reports into the same resource with its own bound) | an atomic through the drain's connection guard; read at scrape time; descriptors carved out | while the connection is open | none | the accept waits in the kernel backlog, as today; `waits_total` counts the waits | per process (the old process stops accepting) |
| `Placements` | placement slots | `trees.max_placements` (1024) | 1 for each placement at insert, released at purge only when it is not retained; the placements read at start charge without a refusal | held, or its lease is live | an early purge of expired unheld placements above 90% (their order is the end of the lease) | `CreateError::TooMany` carries the refusal | per process; for the overlap both processes may count the same placements |
| `Sources`, `Attachments` | prepared sources (16,384, `trees.max_sources`); attachments of runs to trees (65,536) | as the constants | 1 at `prepare` or `Attachments::add`; start-up charges without a refusal; fixed leases | always | never | the existing errors carry the refusal | per process |
| `TreeSpans` | spans of one tree | 65,536 for each tree; the account is the highest over the trees | at the existing insert and remove points | as their items | the spans of closed files (`spans.retain(strong_count > 0)` is the kind's let-go) | as today, with the numbers | per process |
| `TreePins` | pins of one tree | 262,144 for each tree | at the existing insert and remove points | as their items | never | as today, with the numbers | per process |
| `KnownDirs` | folders the kernel knows | 65,536 | at the existing insert and remove points | as their items | cleared whole at the bound, kept (step 20: the map is a cache of paths found again from the locations, one call to the node's tree store and a hash per directory above a location, no data read, and the live need is a few hundred directories against 65,536); each clear is counted in `tierstore_fs_known_dirs_cleared_total` | as today, with the numbers | per process |
| `LetGoRecord` | records of folders let go of | 524,288 | at the existing insert and remove points | as their items | as today | as today, with the numbers | per process |
| `TreeReads` | reads of trees | 32 permits | at the existing acquire and release points | while the read runs | never | as today, with the numbers | per process |
| `DetachedSlots` | detached slots | the bound today | at the existing insert and remove points | as their items | never | as today, with the numbers | per process |
| `ConcurrentReadBytes` | bytes of reads in flight | 512 reads x 2 chunks x 8 MiB | at the existing points | while the read runs | never | as today, with the numbers | per process |
| `FetchBufferBytes` | dirty and buffered bytes of `tierstore-fetch` | the bound today | at the existing points | as their items | never | as today, with the numbers | per process |
| `IdleTreeBytes`, `RecordBytes` | bytes of idle trees in memory; bytes of records | 4 GiB each; their accounts (held, limit, refused) exist and are adopted, not doubled | at the existing points | as their items | as today | as today, with the numbers | per process |

The lanes of the blocking threads and the permits of `max_concurrent_puts` are read at scrape
time by their own families (`tierstore_blocking_calls_*`, `tierstore_s3_bodies_*`): the closed list
of resources has no member for either, so they are not rows of the manager.

## 7. Budgets at start

`server/limits.rs` reads, through a `trait Os` that tests replace: the soft open-file limit, on
macOS `kern.maxfilesperproc`, on Linux `fs.file-max` and `fs.nr_open`, the RAM and a cgroup
memory limit, and the cache volume. The reads use `rustix` and the `sysctl` crate (as
`boot_source.rs` does): no `libc`, no unsafe. Before it reads the soft open-file limit, it raises
it to the most the machine allows: the hard limit, lowered on macOS to `kern.maxfilesperproc`
(macOS refuses a soft limit above it, and an infinite one) and on Linux to the lower of
`fs.file-max` and `fs.nr_open`; a soft limit already there or above is kept, and a raise that is
refused keeps the old soft limit, named in the budget's source. The total is also lowered to
the process's share of the machine's table of open files (`kern.maxfiles`, `fs.file-max`): a
quarter, half of the table for tierstore split between the two processes of a hand-over. The
launchd job allows a million and the kernel holds each process to `kern.maxfilesperproc`
(245,760 on the farm's Macs), so two processes at that limit would take `kern.maxfiles`
(491,520), the whole table, and leave nothing to the jobs. So the budgets do not depend on
the soft limit the process was launched with (the units of the packages set a million already;
a shell or a test runner may start it with 10,240 or 1,024). Each budget is logged once with its source. When the
carve-outs pass half of the descriptor limit, the start logs a warning; on a node whose rlimit
was set low by hand (1,024), the pool falls to a floor of 64 and the start says so.

**Sized against a measured burst.** When the release with no bound on Linux reached the nodes with
a backlog of queued jobs, the descriptors of the process moved between 80,000 and 270,000 on each
node within a minute, with 10,000 to 12,000 open pack entries (about 10 to 25 descriptors for each
entry), and fell back within seconds (measured). The limit of 1,048,576 held; a Mac's cap of
245,760 would not. The code explains it as follows (the count of sessions is inferred, not
measured):

- The entries hold 3 each: 30,000 to 36,000.
- The mount client runs in the tierstore process (an in-process socket pair,
  `crates/tierstore/src/server/local_cache/served/connect.rs`), and each tree session keeps 2
  descriptors for each pack of its tree (`PackView` in `crates/tierstore-mount-client/src/view.rs`).
  `Tree::open` opens every pack at once. A pack that S sessions hold costs 3 + 2S, so 10 to 25 for
  each entry means about 4 to 11 sessions for each pack.
- Each reply to an open of a pack sends copies of 2 descriptors (`entry_fds` in
  `crates/tierstore-mount-server/src/server.rs`), held until the send ends. The bound of replies in
  flight (`max_in_flight`, 16,384) is for each connection, not for the process, so a wave of
  sessions that start together has no total bound. This fits the spike that falls back in seconds.
- All other users (fills, S3 sockets, staged files, the control socket) are bounded and small
  beside these.

So the charge counts each class at its real cost, as in the table of section 6. A tree session
is admitted whole, on its count of packs, before it sends the first open, and the copies of the
replies in flight draw on a carve-out sized by a bound for the process (a step 9 decision, with a
test). `in_use_peak` keeps the highest value since start, not a sample, because a scrape misses a
burst of seconds; the export also counts the descriptors of each class (entries, client views,
sessions, replies in flight), the live sessions and the packs they hold, so that a node can compare
`process_open_fds` with the sum. Each map of a state memfd (one for each entry and one for each
client view) is also a memory map, which `vm.max_map_count` bounds; step 4 reads it and step 10
checks the count (inferred: not read on a node).

## 8. The hand-over

During a live hand-over two processes share one volume, one machine and one kernel file table.

| Resource | Overlap |
|---|---|
| `Memory` | split 500/500 |
| `Descriptors` | the rlimit part is per process; tierstore takes half of the machine's table of open files and splits it 500/500, so each process budgets from the lower of the rlimit part and a quarter of the table (`table-share`), and the jobs and the system keep the other half |
| `S3Connections`, `FrontConnections`, the put tables, `Placements`, `Sources`, `Attachments` | per process |
| `CacheDisk`, `CacheReserved` | the volume's |
| `OutboxBytes` | the volume's |
| `OutboxRecords` | per process |

`Manager::begin_overlap` applies the splits, and the process sweeps its unused items down to them.
The successor ends the overlap when the predecessor exits (the same event that gives it the write
role). The predecessor restores its full shares when the taker dies before it is ready. An
`overlap` gauge shows a split that an unclean exit left behind.

What is not enforced: during the overlap each process's cache account counts only its own open
entries and the closed entries it can lock, so the two together can reach up to two times the byte
budget for the length of the overlap. The successor counts the closed entries it can lock from its
take of the write role, when the predecessor has let go of every entry nothing uses (today's
`ServedTrees::took_over`), not from the predecessor's exit, and counts them again when it takes
the evictor lock. The only guard across both is the free floor of the volume
(`statvfs`), which each process checks. This is stated and tested, not hidden. An open of a pack
that the other process holds locked is its own error (`HeldByOtherProcess`), not `UnknownPack`.

## 9. The order of work

Each step is one pull request. Main is green after each. The first commit of each adds the tests
and the smallest stubs that compile, and each test fails by an assertion on main; the second
commit makes them pass. Each new decision lives in `tierstore-limits` (its own 99% gate), and the
glue in `tierstore` stays straight-line. Old `/metricz` names stay until step 21. Steps that touch
code that open pull requests also touch (komira-ai/tierstore#813, komira-ai/tierstore#820,
komira-ai/tierstore#822, komira-ai/tierstore#823) start from their merged result and never
duplicate them.

| Step | Title | Depends on |
|---|---|---|
| 1 | `tierstore-limits` core: resources, compact charges, accounts, fixed leases, refusals, export for each resource | none |
| 2 | `tierstore-limits`: the one LRU, handles, batched callbacks, sweep from 90% to 80% | 1 |
| 3 | `tierstore-limits`: `make_room`, `reserve`, admission of a whole request with a FIFO for each resource, pools | 2 |
| 4 | Read the real limits at start, carve out the fixed users, log each budget, export | 1 |
| 5 | Open pack entries: leases, incremental counts, the closed entries charged, gauges (behaviour unchanged) | 2, 4 |
| 6 | A mount's close forgets its holder only on its own packs | 5, komira-ai/tierstore#813 |
| 7 | The bound of open entries becomes the descriptor budget: `try_reserve`, `make_room`, the exact refusal, the refusal of a pack the other process holds | 3, 5, komira-ai/tierstore#822 |
| 8 | Cache disk bytes and whole-tree reservations on their own accounts; export | 5, komira-ai/tierstore#823 |
| 9 | Admission of a whole mount on the read path: one charge, a bounded FIFO, a pool for the mount's opens, the exact refusal | 6, 7, 8 |
| 10 | Cost shown by counters: 20,000 real entries and 400,000 synthetic items | 7, 9 |
| 11 | Entries everywhere: the macOS in-process tree and object sessions admit whole; `OPEN_MOST`, `KEEP_OPEN` and `with_open_most` go; an idle criterion stays | 10 |
| 12 | A pure move: the cache pass, `evict_for` and `target_of` into `large/limits.rs` | 11 |
| 13 | Cache disk: the sweep from 90% to 80% through the manager, the `Evictor` as its shedder, the free floor as a moving budget, room made inline | 8, 12 |
| 14 | Hand-over: each budget states its split; both ends restore; a pack the other process holds is a clear error | 13, 18 |
| 15 | Put folders: the data structure moves onto the manager's LRU (no change of behaviour) | 3, komira-ai/tierstore#820 |
| 16 | Put folders: no re-touch by the scan, no blind spot of 64 folders | 15 |
| 17 | Staged files and committed names on the manager (fixed leases and a bulk kind), no deadlock in `finish` | 16 |
| 18 | S3 and front connections: carve-outs charged, gauges read at scrape time, refusals with the numbers | 4 |
| 19 | Tree placements, sources and attachments on the manager: charged, exported, exact refusals, an early purge | 3 |
| 20 | The other bounded resources: spans, pins, known folders, the record of folders let go of, tree reads, detached slots, the large users of memory | 18, 19 |
| 21 | Retire the gauges for each bound and the holder rows that the resource families replace, once no dashboard or alert reads them | 11, 13, 14, 17, 18, 19, 20 |

Steps 1 to 4 add the crate, the real budgets and the export, with nothing charged on the read
path. Steps 5 to 7 make the bound of open entries real. Step 8 puts reservations and cache bytes on
accounts. Step 9 is the fix of the outage proper: admission of a whole mount. Step 10 checks the
cost with counters. Step 11 retires the guessed constants. Steps 12 and 13 are the disk, step 14
the hand-over, steps 15 to 17 the put side, step 18 the connections, steps 19 and 20 the other
tables, and step 21 removes the gauges the new families replace.

What does not change: a touch stays one atomic; the S3 `take()` stays a `try_acquire`; front
connections still wait in the kernel backlog; no source and no staged file is ever let go of; the
`Evictor` keeps its algorithm.

To check while building (each finding goes in its pull request): the count of live tree sessions
for each pack during a burst, which section 7 infers; the macOS in-process entry's one descriptor
(from the code); the cap of the fs core's cache-file descriptors (step 20: there is none, see the
carve-outs); that
`ServedTrees::mounted()` can learn the `HolderId` that the client's connection is given before
`Tree::open`; whether the conformance cases of `EntryStore` need the new default methods.

## 10. Risks

- The 90% -> 80% band holds the cache between 80% and 90% of its byte budget (today it holds up to 100% and chases one target). This is the approved design, but effective cache capacity falls by up to 20%. Measure hit rate at the step 13 rollout; raise the budget if it hurts.
- Retiring KEEP_OPEN (step 11) leaves idle entries open until 90% of the descriptor budget (about 900k on Linux, about 220k on a Mac). The plan keeps the old job through an idle-age and journal-length criterion, and runs the step 10 farm measurement on the Mac hosts first; if the Mac misbehaves the same criterion gets a Mac-only idle cap (not a constant).
- Whole-mount admission reserves an upper bound (3 descriptors per pack) and refunds per pack when open_as finds the pack already open and the surplus after Tree::open. For the time between admit and refund, two mounts of different trees that share packs over-reserve, so under heavy load a mount may queue a little earlier than the real use would require. The wait is bounded and the numbers are in the refusal; do not remove the upper bound, since an exact estimate races with other mounts and brings back the late refusal.
- A late refusal on the wire carries only a code (the wire has no text); numbers reach the client only for the whole-mount admit (through ServeError). Step 7 and 9 say so in code comments; do not read the plan as promising numbers on every path.
- The exported in_use for entries held only by an Arc is sampled at each census; the rest is exact. This is stated in the metric help text. The alternative (a guard type returned by open, used by the mount server, InProcTree and object sessions) is a larger API change and is not planned.
- Head-of-line blocking in the admit FIFO: a large mount at the head blocks smaller ones behind it until it fits or times out. Chosen on purpose (no starvation); the queue limit and the timeout bound it. Watch waits_total and refusals_total after step 9 and consider a bounded skip-ahead only if measured.
- Lock order: Inner is last and never held across a callback, but put-side callers hold the table or state lock. Only try_reserve and Lease::drop may be called under those locks; make_room, reserve, admit and sweep re-enter owner locks. A future caller that breaks this deadlocks; steps 2, 15 and 17 add re-entering-Kind tests that run the real call paths.
- Let-go cost: relief frees descriptors by dropping entries without a fold (cheap), but background folds (idle age, long journal) are fsyncs; they are capped at 64 per pass and run on up to 4 blocking threads. If step 10's farm numbers show fold time dominating, lower the cap or raise parallelism; do not fold inline.
- Hand-over: the system file cap and RAM are split 500/500 only while two processes exist; each end must restore. A successor that crashes before the predecessor exits leaves the predecessor on halved shares until begin/end are matched; step 14 tests the dead-taker path, but a stuck 'overlap' flag after an unclean exit should be visible in the export (an `overlap` gauge) so that it can be seen.
- Volume bytes are not enforced across both processes during the overlap beyond the statvfs free floor (up to 2x the byte budget for minutes). Stated plainly in docs and tested; a stronger guard would need a shared counter file and is not planned.
- Carve-outs make the elastic descriptor pool smaller than the soft limit by a known amount (S3 slots x 2, front 8,192, staged files up to 131,072, and so on). If settings are raised later without the carve-out following, an assertion test (step 18) fails; if the carve-outs exceed half the limit step 4 logs a warning. On a node with a low rlimit set by hand (1,024) the pool falls to the 64 floor and the start log says so.
- The memory share of 500 permille and the per-item memory estimates for put tables are documented guesses. The gauge is for trend; only entries have an exact layout charge. Revise after measuring a node.
- Several steps edit stack.rs (938 lines), served.rs and put/space.rs (912), all near the 1000-line cap, and open PRs komira-ai/tierstore#813, komira-ai/tierstore#820, komira-ai/tierstore#822 and komira-ai/tierstore#823 touch nearby lines. Each step moves code out first, rebases on the open PR rather than duplicating it, and the order of merges is the list order.
- The tierstore crate sits at exactly 99.00% branches. All new decisions live in tierstore-limits (own gate); glue in tierstore is straight-line. A step that adds an uncovered branch in tierstore fails the gate and must add the test in the same PR.
- tierstore-fetch-api gains a dependency on tierstore-limits (for EntryError::Budget); keep the crate a leaf (tokio sync, thiserror) so there is no cycle. objstore-s3 takes it only behind an optional feature.
