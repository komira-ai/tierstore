# One LRU for every bounded resource: the resource-budget manager

Status: **decided, not built.** Nothing in this document is in the code yet, except what section 2
says exists today. Section 9 is the order of work: one pull request for each step, each with a
test that fails first; section 5a (holds) adds the steps H0 to H8. The user guide's page of limits (`crates/tierstore/docs/limits.md`) states the policy and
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
   is needed. There is never a wait for each item and never a misleading error. For the disk of
   the cache, in use includes the cells a running job has said it will read (holds, section 5a).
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

- **`Resource`**: a closed enum that names every resource (the two accounts of the outbox of
  write-behind are those of `docs/design/ack-levels.md` 7.3): `Descriptors`, `Memory`, `CacheDisk`,
  `CacheReserved`,
  `OutboxBytes`,
  `OutboxRecords`,
  `PutDirs`,
  `StagedFiles`, `CommittedNames`, `S3Connections`, `FrontConnections`, `Placements`, `Sources`,
  `Attachments`, `TreeSpans`, `KnownDirs`, `LetGoRecord`, `TreeReads`,
  `DetachedSlots`, `RecordBytes`, `IdleTreeBytes`, `ConcurrentReadBytes`, `FetchBufferBytes`, and
  `TreeLists`, added last when the mount provider's count of preparations was retired. Its label is
  the `resource` label on `/metricz`.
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
  configured), all others 1000; with holds (section 5a) `CacheDisk` is admitted up to its held
  limit and `CacheReserved` is no longer charged. `Manager::set_bound` sets a budget, its admit
  limit and the source it names after the manager is built, for an account whose owner opens
  after the start (the outbox).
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
  mark or a batch makes no progress. A call examines at most the cap for each resource; one that
  stops at the cap leaves the resource marked, and the calls after it go on down to the low mark,
  though the resource is under the high mark by then (with 400,000 items, 12 calls from 91% to
  80%). A resource whose items are all in use is not scanned again
  until a release, an item that turns unused, a budget change, a fall of what cannot go
  (section 5a.4) or a new item; it is exported as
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
surplus, the pool refunds the difference. With holds (section 5a, step H2) the bytes of the charge
are the job's new held groups of `CacheDisk`, not a reservation of `CacheReserved`, and the
charge is the job's, made of the sources of the job that arrive before it is granted.

## 5a. Holds: what a running job will read is in use

Principle 5 says an item in use is never let go of. For the disk of the cache it is true today of
a whole entry only: a pack a mount holds is never removed, but its coldest groups of 16 cells are
punched (the `CacheDisk` row of section 6 said so), and a cell is safe only while a read of it is
in flight. A cell a running job has not read yet is not in use, and nor is a cell its Prepare has
just fetched. Its next read then waits for a fetch from the cold store at class `demand`, with no
deadline; a fetch that fails makes the read `EIO`, and a pack the cold store cannot give back
fails the whole tree (`lost`). So "a cost of time only" (the page of limits, policy 4) is not true
of a cell a running job will read. This section makes it true: a cell is in use while a holder has
said it will read it, not only while a read is in flight. It changes what in use means for
`CacheDisk` and what the shedders look at; the LRU, the marks, the queue and the refusal stay as
sections 3 to 5 have them. Holds are an addition to `tierstore-limits` and the entry stores, not a
second mechanism.

### 5a.1 What is protected today

Read at main, by code and by grep; nothing in this table was run. "Inferred" marks a claim a test
must confirm first (step H0).

| What | Protected | How, and where |
|---|---|---|
| A cell being read now | partly | the reader raises the counter of its group of 16 cells before it reads and lowers it after (5.1 of `fetch-cache-serve.md`); the evictor wins a cell (`present` to `evicting`), waits up to `evict_wait` (2 s) for the group's readers to leave, and puts a group still read at the deadline back to `present` (`crates/tierstore-evict/src/protocol.rs`). Only the instant of the read is covered: a group idle between two reads of one file has a counter of 0 |
| Cells of a mounted tree that no read is on | no (the entry: yes) | a session holds every pack of its tree (`Tree::open`), so `remove_unheld`, which keeps only entries with no holder, keeps the entry; `punch_groups` then takes the present groups of every open entry, held or not, coldest first, with no look at holders (`crates/tierstore-evict/src/evictor.rs`) |
| Cells Prepare fetched | yes (step H3) | Prepare opens the tree's session before it asks its first `Engine::ensure` (`provider/serving.rs`), and the session's admission holds every group the tree's ranges read and every group of a cell Prepare's plan ensures (`holds_of`, `served/reserve.rs`: the planner fetches a pack whole when a tree reads half of it, or a fifth of a pack of at most 64 MiB), on both fronts; a `Mount` of the source finds that session, so the groups are held from before the first ensure until the source ends. Before H3 the holds covered the ranges' groups alone, and a tree read in this process (macOS) held no group: cells Prepare fetched arrived `present`, unheld, and were candidates of `punch_groups` at once |
| A pack being filled | yes (step H3) | a fill of the engine holds its pack's entry under a holder of its own from the open of the entry until the engine forgets the fill, or, for a lost pack, until no part of the fill is in flight, when nothing more is fetched into it (`FillHold` in `crates/tierstore-fetch/src/fill.rs`; a new life of the fill holds it again), so `remove_unheld` and `remove` refuse the entry under the fill though no session holds it; a cell with a fetch in flight (`claimed`) or waiting for its hash (`recheck`) is never won, since only `present` cells are. The range fills of the local cache are another store and hold their entry while they run (`Holding` in `crates/tierstore/src/server/local_cache/extents/fill.rs`). Before H3 the fill of the engine took no hold, and a pack filled with no session holding it could be removed whole under the fill |
| Closed entries (packs on disk that no process has open) | yes (steps H1, H4) | `InProcStore::remove_closed` keeps the entry of a pack a hold names (a live placement's hold of its packs by key, `trees/named.rs`; a group held by name after a restart, `served/rebuild.rs`), and removes none until the holds are rebuilt (the first pass of the provider's `resume` has ended) nor in the instance taken over from after `ready` (5a.6). Before H1 it removed them oldest first, before any open entry was looked at, with no look at a holder: in the evictor's shedder of the cache's bytes, which the manager's sweep asks past 90% of the budget and room-making asks inline (the `Shedder` of `Evicting`, in `crates/tierstore/src/server/local_cache/large/pass.rs`), when the process takes the evictor lock (`take_lock`, in `large/evictor_take.rs`), and, in a process without the lock, for the free floor (`Leftovers::bytes`, `large/leftovers.rs`). After a restart or a hand-over the packs of a running job that are not open again yet are closed entries |
| Recency on the Linux read path | yes (step H0) | A served read of a tree mount stamps every group it covered and its pack's entry (`Entry::touch`: the group's epoch, the entry's last use) on the trees' clock, through the read path's entry store, which holds the state page's writable mapping (`Tree::stamp`, `crates/tierstore-tree/src/tree.rs`); a group already stamped in the clock's second is not stamped again. Before H0 the one caller of `Entry::touch` outside tests was the in-process reader `inproc::read`, which macOS uses for every tree and Linux only for the object sessions of `served/objects.rs`: every group sorted as epoch 0 and both orders of the evictor fell back to the order of pack ids, as the tests of H0 showed on main |
| Put folders in use | yes | `dir_in_use` (a staged or committed name below it) is asked for each item before `let_go`, and a folder taken into use after the question answers `Busy` (`crates/tierstore/src/server/treefs/put/limits.rs`) |
| Committed names of the put directory (`CommittedNames`) | no, and none is needed | a committed name holds no bytes: `Commit::finish` records the name with its digest and size and removes the staged file (`crates/tierstore/src/server/treefs/put/commit.rs`); `PutSpace::open` answers a committed name `EACCES`, and a read is `EACCES` (`put/space.rs`). Nor is it a record of dedup: no upload looks at one (`check_commit` asks only for the staged file, the uploads and the keys running; the put upstream is create-only and answers a put made again `AlreadyStored`), and `Commit::finish` replaces an earlier name of the same name if there is one and does the same without it. What sees a committed name until its TTL is the namespace only: a lookup, `getattr` and a listing show it, a `RENAME_NOREPLACE` onto it is `EEXIST` (`PutSpace::plan`, `put/space_rename.rs`), it counts toward `fs.put.max_dir_files`, and it keeps its folder in use (the row above). Let go of early, each answers as after the TTL: the lookup says not there (or a folder when its folder holds no other name: `PutSpace::lookup`), `getattr` of its number `ENOENT`, a no-replace rename onto it commits (and the put answers `AlreadyStored`), and its folder may go. The job's object is upstream and is read from there, so no data a job reads and no upload is lost |
| Open pack entries (descriptors, memory) | yes | an entry with holders (`holders: Mutex<BTreeMap<HolderId, u32>>`) or another strong reference is never closed; closing an entry keeps its cells |
| S3 and front connections, staged files | yes | by policy and by count, with no holder identity (section 6) |
| Whole-tree reservations (`CacheReserved`) | partly | a byte count against 0.9 of the budget (`Admission::reserve`), the sum of the tree's pack sizes, held as long as the session; the evictor never reads it, so it admits jobs but keeps no cell |
| Placements, sources, attachments | yes | in use while held, attached or leased, until a `Release` or a `Sweep`, or until the run detaches (step 19) |
| Objects of the object cache (`obj/`) | partly | a pin set by owner (a mount and a tree): the eviction pass skips a pinned blob and one with more than one link; a pin past `pin_limit` or 4,194,304 pairs is refused and the blob is kept by recency only. The pins are in memory only (step H8): they end with their holder or the process, a start of the mount pins again what the cache holds of the trees it attached, and the file `<path>/pins` earlier releases wrote is removed unread |
| Holds across a restart or a hand-over | yes (step H4) | the mount clients of the served trees run in the tierstore process (`served/connect.rs`), so a restart ends them with their holds, and a hand-over ends every holder at `ready` (`MountServer::end_all`, `served/hand.rs`). `resume` records the placed sources again and, with no session, holds every group of their trees by name (`provider/serving.rs`, `served/rebuild.rs`), which the tree's first session takes over. The evictor of `packs-v2/` has no grace window (`grace_ms: 0` in `take_lock`), so nothing is removed or evicted until the first pass of `resume` has ended (the store's holds are not known, and the evictor's shedder keeps), nor after a take of the write role until the pass it starts has ended; the instance taken over from removes and evicts nothing from `ready` until it exits. Before H4 a tree was held again only at its next `Mount` or the next open of one of its files, and `take_lock` removed closed entries at once. A connection that flaps within one process keeps its holder, and the client sends `open-pack` again for every pack of its table (`crates/tierstore-mount-client/src/driver.rs`) |

### 5a.2 What a hold is

A hold is a set of groups of 16 cells of one pack, held for one holder. The holder is a
`HolderId` that exists today: a tree's session (a mount client on Linux, an `InProcTree` on
macOS) or the object session of a large object. A hold lives in memory only. It is not a file and
not an index, and nothing new is written to disk for it.

- **Which groups.** Every group that a range of the tree's L2 list touches: the ranges the
  planner plans for Prepare (`tierstore_plan::plan`). A mounted tree may read any of its files,
  so a hold covers all of the tree's ranges, and a read of a mounted tree is never outside its
  hold. A group of a pack that the tree does not read is not held, so two trees that share a pack
  hold only what each reads. A read that no hold covers (a GET of the S3 front, an object
  session's cells beyond its run) keeps today's guard: the reader counter for the instant of the
  read, then a fetch at `demand`.
- **Where it is kept.** Each entry keeps a count of holders for each of its groups, beside its
  `holders` map; a hold of a pack that is not open (after a restart, section 5a.5) is kept by name,
  pack id and group, in the store's map of entries, the map that `remove_closed` takes. A holder's
  own record of what it holds is its tree's list, which its session keeps already. The memory is
  bounded by construction: a hold exists only for a group of an admitted tree, so the counts are at
  most one for each group of the cache (a cache of 200 GB has about 11,900 groups of 16 MiB:
  200 x 10^9 bytes / 16,777,216 bytes = 11,921), and the names at most the groups of the admitted trees whose packs are not open.
- **Counted once.** A group is charged to `CacheDisk` when its count of holders goes from 0 to 1
  and released when it goes back to 0, however many holders share it. The two are one step: an
  admission takes the store's lock of hold counts, works out which of its groups no holder has yet,
  charges those with `try_reserve` (the one call allowed under a caller's lock, section 3) and
  raises every count, then drops the lock. A group another holder has already costs nothing and
  is not released when the first holder ends, since its count stays above 0. Two admissions that
  share a group are ordered by the lock, so the group is charged once. A charge that waits in the
  queue (5a.4) works out its new groups again when it is granted, under the same lock.
- **Taken in order with the evictor.** A holder raises the group's count, then reads the state of
  its cells; the evictor wins a cell (`present` to `evicting`), then reads the count of its group
  (both sequentially consistent, as the reader counter of 5.1). At least one sees the other: an
  evictor that sees a hold puts the cell back to `present` at once, with no wait; a holder that
  sees `evicting` takes the cell as not present, and the hold's charge (section 5a.4) already
  covers its fetch. The candidate lists skip held groups too, but the check at the win is the one
  that holds.

### 5a.3 Who takes a hold, and when it ends

**Taken whole, at the job's admission.** A job is a source's agent, run and attempt (`Source` in
`mount.proto`, without its index). Its holds are charged with everything else the job's trees
hold (step 9's one charge: descriptors, memory) as one `Charge`, all or none, before its first
`ensure` and its first `open-pack`. A job never holds one tree while it waits for another: the
wire has one source in each `Prepare` and no count of the job's sources, so the provider puts
every source of a job that arrives while the job's charge is not granted yet into that one charge
(a queued charge grows in place and keeps its place in the queue: its need, the atomic of section
5, is set again and the head is tried again); a source of a job that holds a granted charge already
is admitted at once or refused at once with the numbers, and never queued. So no job that holds a
charge waits in the FIFO, and holds cannot deadlock. But one `Charge` for every tree of a job, all
or none, is met only for the sources that arrive before the grant, not for every tree the job will
name; whether to close that is the open question for step H2 at the end of this paragraph. A later
source (a further layer, or the first `Mount` with `prepare_prefetch = "none"`) can be refused
while the job holds its earlier trees. That is
`UNAVAILABLE`, which the agent asks again, and the job's earlier holds stay until its `Release`
or `Sweep`; nothing in tierstore waits on it. An additive, optional field of `PrepareRequest` that
names the count of the job's sources would let the charge be whole; it changes the agent's
repository too, so it is an open question for step H2, not part of this plan.

**The holder.** Unless `trees.prepare_prefetch` is `none`, Prepare opens the tree's session
today, before the `Mount` is answered (`provider/serving.rs`), so the session is the holder from
Prepare on: the cells Prepare asks for are held before they arrive. With `none`, the first `Mount`
opens the session and takes the holds. One session serves every source of a tree, so there is no
transfer from Prepare to `Mount`, and no gap. A hold never ends "when the ensure has finished".

**A fill with no hold.** A fill of the engine takes a hold of its pack's entry (not of groups)
from the open of the entry until the engine forgets the fill, or, for a lost pack, until no part
of the fill is in flight (nothing more is fetched into it; a new life holds it again), released in
`Drop` as the range fills' `Holding` is. Its cells are already counted on the
disk, so it charges nothing more. A reader's `wait` is answered only after the publishes of its
cells have returned to their op and every op of the fill that fetches nothing more has ended (an op whose cells are all published or failed, or one the
`LOCATE` it asked again lost or failed), so when nothing else of the fill is fetched or waited
for, its hold is gone by the answer: the reader that removes an entry whose bytes it refused finds
no hold of the fill in the way.

**A hold ends with its holder, once, and on nothing else:**

- the `Release` of the tree's last source, or a `Sweep` that does not keep it (the session goes
  with the last source of its tree, unless a file of it is still being read, as today);
- the end of the placement: a source whose agent never comes back ends with its placement's
  lease (`trees.ttl`, which `Mount` renews to `trees.ttl_max`, 24 h), so the longest a hold can
  outlive a dead agent is `trees.ttl_max`. The purge of a placement whose lease ended
  (`trees/life.rs`) ends its sources in the read path (`served/lease.rs`, step H4; before it, the
  purge left the source and its session) and, with the last, the session, unless a placement is at
  the source's path again. The lease is the bound: there is no new timer and no watchdog. A session kept after its last source by a file
  still being read ends when that read ends;
- a hang-up of the session's lifeline (its client ended, its process exited or was killed), which
  already ends the holder and drops its holds (`crates/tierstore-entry/src/lifeline.rs`). A
  protocol connection that flaps keeps the holder id and its holds;
- on macOS, where the NFS front has no lifeline, the end of the `InProcTree` at its last source's
  `Release`, `Sweep` or placement end, or at the exit of the process;
- a hand-over at `ready` (`end_all`), and the exit of the process.

### 5a.4 Holds are admitted like every other charge

- **The in use of `CacheDisk` is the held groups**, each at its whole size (16 cells x 1 MiB, the
  last group of a pack by its length), whether its cells are present yet or not, so the admission
  of a hold keeps room for the cells it will fetch. `CacheDisk` held is what is on disk (cells of
  open entries and the blocks of closed ones) plus the bytes of held groups not present yet, so
  held is never below in use. The store that keeps the holds measures what of them is present
  (the cells of held groups that count as use in open entries; for a pack held by name whose
  closed entry is counted, its held bytes up to that entry's bytes, since which cells its files
  hold is not read), by pack: a hold, a holder's end and the open of a pack held by name measure
  again the packs they change, and each pass of the evictor measures every pack before its sweep
  (a fill opens its pack's entry under the store's lock, so a measure of every pack at each open
  would walk the whole cache per fill after a hand-over); the account takes the sum off what is
  charged (`Manager::set_held_present`); the evictor's
  bytes on the volume are the account less the held groups not present by that same last
  measure, and its let-go measures nothing, so within a sweep what is held moves only by what is
  let go of. Holds replace the whole-tree reservation, so a tree is not charged twice for the
  same bytes: nothing charges `CacheReserved` any more (it stays in the closed list of section 3,
  and a resource nothing charges is not exported), and the `Oversize` and `Enospc`
  checks of `Admission::reserve` become checks of the hold's charge. A tree whose session is open
  already adds no bytes: its groups are held.
- **The held limit is not a chosen percentage.** It is the low mark (80% of the budget) less
  what the sweep cannot let go of and no hold covers, read at each admission like every other
  budget: closed entries the other process of a hand-over has open, cells with a fetch in flight
  (`claimed`, `recheck`) of groups no hold covers, and, where the object cache shares the budget,
  what it holds (as `target_of` subtracts it today). So holds and what cannot go together stay
  under the low mark, and the sweep from 90% can always reach 80% by letting go of what nobody
  holds.
- **At the limit** a job waits in the bounded FIFO of `CacheDisk` holding nothing, and a job that
  cannot fit is refused with the manager's text, for example
  `cache_disk: budget N, held N (N in use), needed N`, and the reason after it (`Refusal` in
  `crates/tierstore-limits/src/refusal.rs`).
  A job that waited out its `give_up` is refused with the same numbers (`WaitedOut`). Nothing held
  is let go of to make room.
- **The capacity this costs.** Today's reservation charges the sum of a tree's pack sizes against
  90% of the budget; a hold charges only the groups the tree's ranges touch, against the held
  limit. Whether more or fewer trees fit on a node depends on how much of its packs a tree reads,
  which nobody measured: step H2 reads the held bytes and the pack bytes of the trees of a farm
  node before it lands, and its pull request gives both.

### 5a.5 Every let-go honours holds

- `Evictor::evict`: `remove_unheld` skips an entry with a holder or a held group, as today for
  holders; `punch_groups` skips held groups in its candidate list, and the win step checks again
  (5a.2). The reader counter and `evict_wait` stay, as the guard of the groups no hold covers.
- `remove_closed`, in each of its three callers (the evictor's shedder, `take_lock`, `Leftovers::bytes`),
  keeps a closed entry any group of which is held by name.
- The inline room-making of step 13 and the free floor take only what is unheld. A volume short
  of its free floor with only held bytes left refuses new fills and admissions with the numbers,
  and lets go of nothing held.
- The committed names of the put directory (`CommittedNames`) are let go of oldest first, at the
  budget in `Commit::finish` and from 90% to 80% in the sweep, with no look at a hold, and need
  none: a committed name holds no bytes, and no read of data and no upload depends on it (5a.1).
  Letting one go early costs a job no data and no upload; what the job can see is what it sees
  after the name's TTL (a lookup or `stat` of the name that finds nothing, a no-replace rename onto
  it that commits, its folder free to go). No step of holds changes it.
- When only held groups are left above the target, the sweep lets go of nothing more, and
  `CacheDisk` is exported as stuck (`tierstore_resource_sweep_stuck`).
- The evictor keeps its algorithm; what changes is that its candidates are the unheld groups
  only. The order of those is only as good as its stamp, so step H0 makes recency on the Linux
  read path real first.

### 5a.6 Restart and hand-over

Holds are rebuilt, not stored. The placement record of the tree store and the tree's L2 sidecar,
which `resume` reads already, name every group a placed source holds; a hold is derived from them
and never written beside them, so there is no pin index under another name.

- **After a restart**, `resume` records each placed source's holds by name before anything
  removes a closed entry. The evictor of `packs-v2/` has no grace window, and closed entries are
  removed from more than the loop: `take_lock` runs while the stack is built, before the provider
  exists, and removes closed entries at once; the evictor's shedder (the manager's sweep past 90%, and the room a
  writer or a reservation asks for) and the lock-less `Leftovers::bytes` call `remove_closed` too. So `remove_closed`
  itself, in every caller, waits for one event, "holds rebuilt", set when the first pass of
  `resume` ends (or at once on a node with no mount provider): `take_lock` takes the lock at the
  build and removes nothing before the event, and a writer that asks for room before it is
  refused for the bytes, as a volume short of its floor is (5a.5): the evictor's shedder lets
  nothing go before it. An order on an event, not a timer. A hold by name the budget refuses is
  not taken, and the log says so. A source whose sidecar cannot be read is not held, and the export says so; a hold is
  never invented.
- **In a hand-over** the successor rebuilds the holds the same way at its take of the write role:
  the take's pass of `resume` is spawned and not awaited (`provider/sources.rs`), so the take
  begins the pass before it spawns it and sets "holds rebuilt" only when it ends
  (`served/rebuild.rs`), and the successor's `remove_closed` waits for it. The predecessor stays the evictor until it exits, ends every holder
  at `ready`, and cannot see the successor's holds (each process has its own store). So from
  `ready` until it exits the predecessor evicts nothing and removes no closed entry; section 8
  already lets the two together pass the byte budget for the length of the overlap. The
  successor, which knows the holds, makes room for the free floor from the entries no process has
  open, skipping the held ones.

### 5a.7 What operators see

- For `CacheDisk`, beside the families of section 3: held bytes by kind of holder (session,
  object session, fill), the count of holders, the age of the oldest hold, and the held groups
  that no read has touched since they were held. The last is the sign of a hold that leaks (a
  Prepare whose job never mounted): a figure to read, not a timer that ends it.
- A list on the control socket, not labels on `/metricz` (which would be one series for each
  holder): each holder, its kind, its sources (agent, run, index, attempt), its tree's digest, its
  held bytes and groups, and its age. It is bounded by the sessions, so by `Sources`, and by the
  rows that fit in the socket's longest answer (64 KiB) at their largest encoded size: 27 holders
  and 28 sources of their trees; the rest are counted, not named.
- A refusal says how much is held and how much of it is in use, as today; the operator then lists
  who holds it.

### 5a.8 How a hold differs from a pin

The pin index the S3 front had was a record kept in files, keyed by a tree, that outlived its
holder; a pin past its bound was dropped without a word, and the cache could fill with pins. A
hold is in memory, keyed by a holder that is alive, ends with that holder, is rebuilt from the
placement record that exists already, is charged to the budget, and is refused with the numbers.
The object cache (`obj/`) keeps its pins in memory only, as these holds are (step H8): no file,
ended with their holder, and made again by a start of the mount from the trees it attached; no
pass of the eviction runs until that start has asked for them again, or the cache did not take
a batch of them (it lost the write role). The
object cache stays off the manager (section 2).

What stays out: no hold of a tree that no source names, and no prefetch of whole trees beyond what
Prepare plans. The entry trait is the same on Linux and macOS, so a hold behaves the same on
both, and the conformance suite of the entry stores (`tierstore-harness`) runs each case on both
stores.

## 6. Each resource

| Resource | Unit | Budget | Charge | In use | Let go of | At the bound | Overlap in a hand-over |
|---|---|---|---|---|---|---|---|
| `Descriptors` | descriptors that pack entries and tree sessions hold (the pool that can grow and shrink) | the lowest of the soft `RLIMIT_NOFILE` (macOS: and `kern.maxfilesperproc`) and the system cap (`fs.file-max`, `fs.nr_open`), less the carve-outs and a headroom of max(256, 1%) for what is not modelled; section 7 sizes it against the measured burst | 3 for an open entry on Linux (data read-write, data read-only, state memfd), 1 on macOS (the data file), charged until its close ends; 2 on Linux for each pack of each tree session (the mount client's copies of the data file and the state memfd, in the same process), so a pack that S sessions hold costs 3 + 2S; about 12 for each tree session (its sockets, memfds and runtime: an estimate); 2 for each open-pack reply in flight (the copies the reply sends) | an entry whose `Arc` strong count is above 1 or that has holders | least recently used unused entries, closed with no fold; a background fold only for an entry whose journal is long or that was idle past a stated age | a tree session waits whole in the FIFO, then is refused with the numbers, before it sends its first open of a pack; a lone open is refused at once with the same text | the rlimit part is per process; tierstore takes half of the machine's table of open files (`kern.maxfiles`, `fs.file-max`), the other half left to the jobs and the system, and that half is split 500/500 |
| Carve-outs of `Descriptors` | descriptors of users bounded by their own constants | charged once at start and logged for each user: S3 slots x 2 for each endpoint, front connections (8,192) and the OCI front's own bound, hand-off sessions (16), staged files (their budget), the fs core's cache-file descriptors (no constant bounds them, so their carve-out is what the fs core holds open, set again at each of its looks around) | none per request | always | never | the user's own bound | per process |
| `Memory` | bytes | 500 permille of the lowest of RAM and a cgroup memory limit, when set; the other half is left for the page cache, the buffers of the HTTP stack and the rest of the process (a guess, to revise after a measurement) | an entry's state memfd pages and readers from its layout; 64 bytes for each item of the manager; a stated estimate for each item of the put tables (a committed name 300 bytes, a put folder 200, a staged file 400: guesses) | as its item | as a second dimension of the entries: dropping an entry frees it | as its item | split 500/500 |
| `CacheDisk` | bytes of `packs-v2/` | the cache budget (halved while old files exist, or the remainder beside the object cache), lowered by the free floor; logged at start and when it moves by more than 1% | cells x 1 MiB for each open entry, kept by an incremental tally at publish, punch and remove; closed entries keep their block bytes on a fixed lease; entries an earlier process left are registered at start | its held groups (section 5a): a group a holder will read, at its whole size, until the holder ends; a held entry cannot go whole, and only its unheld groups can be punched | the `Evictor`, driven to 80% when held passes 90%, and inline from a fill or put that would pass the budget; only the holder of `packs-v2/.lock` sweeps | as today | the volume's (see section 8) |
| `CacheReserved` | bytes promised to whole-tree reservations; replaced by holds (section 5a, step H2), after which nothing charges it | the same budget, admit limit 900 permille | a reservation, until its job releases it | always | never | `Admission` refuses with the numbers; `Oversize` and `Enospc` stay its own checks | the volume's |
| `OutboxBytes` | bytes of the lane files of the outbox of a node that writes behind | `local_cache.outbox.budget`, admit limit `high_water` percent; set when the outbox opens (`outbox.budget`) | a write behind reserves its framing (header, end of body, trailer) before it is written, not its body, whose length a stream does not give ahead (bodies in flight may pass the budget); once committed, the bytes of its lane file to the record's end, and of a file the lanes moved off, its length, on a fixed lease of each file, released when the file is removed | always | never: a record is never unused until it is copied | past the admit limit a write goes through (`bytes`); at the budget a write of a key with a record not yet copied, and any write while the upstream refuses the copies, is `503 SlowDown` naming the budget, held and needed | the volume's |
| `OutboxRecords` | records of the outbox not yet copied | `local_cache.outbox.max_records` (1,000,000); set when the outbox opens (`outbox.max_records`) | 1 reserved by a write behind before it is written; once committed, the records held on one fixed lease, resized as they are held and pass | always | never: a record is never unused until it is copied | at the budget a write goes through (`records`), or a write of a key with a record not yet copied, and any write while the upstream refuses the copies, is `503 SlowDown` naming the budget, held and needed | per process |
| `PutDirs` | put folders told to the kernel | a sixteenth of the `Memory` budget divided by the measured bytes of a folder (its heap and the kernel's inode and dentry), at least 1, derived at start (`server/limits_tables.rs`), and at most the `Descriptors` budget | 1 at `tell_dir`, released at `forget` or a let-go; folders a hand-over brings and a recall charge without a refusal and are trimmed after | `may_let_go` is false; the count comes from an incremental count of files for each folder, and the exact test runs only inside a sweep | least recently named unused folders first (their stamp is the old tick), kept in the record of folders let go of; from 90% to 80% in the sweep thread; inline after the state lock is dropped | with only folders in use: a lookup of a new folder `ENOENT` and a `mkdir` `EDQUOT`, as today, with the numbers from the manager | per process |
| `StagedFiles` | open staged files | the lower of 131,072 and one eighth of the soft rlimit; that many descriptors are carved out at start | 1 at create and at replay (every reopened file, never refused, logged when over); released by `Table::take`; a fixed lease | always | never: only a commit, an unlink or the 12 h stage TTL ends one | a create is refused at once, before a file is made, `EDQUOT`, with the numbers | per process (a handle a hand-over brings is not a second charge) |
| `CommittedNames` | committed names shown in the put directory's namespace until their TTL (no bytes, and no record of dedup) | a sixteenth of the `Memory` budget divided by the measured bytes of a name, at least 1, derived at start (`server/limits_tables.rs`) | 1 and the memory estimate at `Commit::finish`; a bulk kind over `committed_order` (no lease for each name) | never: a committed name holds no bytes, no read of data and no upload depends on it, and letting one go early answers as after its TTL (section 5a.1), so it costs no data | the oldest names; from 90% to 80% in the sweep; the 600 s TTL stays | a commit is never refused: `finish` tries under the table lock, and when it does not fit it drops the lock, makes room, locks again and tries again | per process |
| `S3Connections` | requests in flight to one endpoint | 64 for each endpoint (the tuning value stays) | the tokio semaphore and the queues of its endpoint are the only objects on the hot path; the manager reads the semaphore at scrape time; its descriptors are a carve-out | a request in flight; idle pooled connections are unused and close after the idle timeout | none | a bounded queue for each class, served by class (metadata, demand, prepare, background) and in arrival order inside a class, with no place set aside for a class (`objstore-s3`, not this crate's FIFO), and the request timeout; the refusal names the class, the budget, held and needed | per process (upstream concurrency may double during the overlap) |
| `FrontConnections` | accepted client connections | 8,192 (the OCI front reports into the same resource with its own bound) | an atomic through the drain's connection guard; read at scrape time; descriptors carved out | while the connection is open | none | the accept waits in the kernel backlog, as today; `waits_total` counts the waits | per process (the old process stops accepting) |
| `Placements` | placement slots | `trees.max_placements` (1024) | 1 for each placement at insert, released at purge only when it is not retained; the placements read at start charge without a refusal | held, or its lease is live | an early purge of expired unheld placements above 90% (their order is the end of the lease) | `CreateError::TooMany` carries the refusal | per process; for the overlap both processes may count the same placements |
| `TreeLists` | bytes of the tree lists the mount provider's preparations hold | an eighth of the `Memory` budget, and never under the largest list (256 MiB); or `trees.tree_lists_bytes` (256 MiB to 1 TiB) when the file sets it | a preparation's list whole, by the size the store's answer gives before any of it is read; once admitted, from that admission until its tree is made or refused | always | never | the preparation waits first in, first out, holding nothing of its list, then is refused with the numbers past the queue's bound | per process |
| `Sources`, `Attachments` | prepared sources (16,384, `trees.max_sources`); attachments of runs to trees (the bound derived at start) | the constant and a sixteenth of the `Memory` budget divided by the measured bytes of an attachment, at least 1, derived at start (`server/limits_tables.rs`) | 1 at `prepare` or `Attachments::add`; start-up charges without a refusal; fixed leases | always | never | the existing errors carry the refusal | per process |
| `TreeSpans` | spans of one tree | a sixteenth of the `Memory` budget divided by the measured bytes of a span, at least 1, derived at start (`server/limits_tables.rs`), for each tree; the account is the highest over the trees | at the existing insert and remove points | as their items | the spans of closed files (`spans.retain(strong_count > 0)` is the kind's let-go) | as today, with the numbers | per process |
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
tierstore's part of the machine's table of open files (`kern.maxfiles`, `fs.file-max`): half,
which the two processes of a hand-over split while both run (section 8), so a process alone
budgets from half of the table and each of the two from a quarter. The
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
| `Descriptors` | the rlimit part is per process and is not split; tierstore's part of the machine's table of open files is half of it (`table-share`), which `begin_overlap` splits 500/500, so in the overlap each process budgets from the lower of its rlimit part and a quarter of the table, and the jobs and the system keep the other half |
| `S3Connections`, `FrontConnections`, the put tables, `Placements`, `Sources`, `Attachments`, `TreeLists` | per process |
| `CacheDisk`, `CacheReserved` | the volume's |
| `OutboxBytes` | the volume's |
| `OutboxRecords` | per process |

`Manager::begin_overlap` applies the splits, and the process sweeps its unused items down to them.
The successor ends the overlap when the predecessor exits (the same event that gives it the write
role). The predecessor restores its full shares when the taker dies before it is ready. A split
shows as the halved `tierstore_resource_budget` of the memory and the descriptors, and each end
logs each budget it splits and makes whole, so that a split an unclean exit left behind can be
seen.

What is not enforced: during the overlap each process's cache account counts only its own open
entries and the closed entries it can lock, so the two together can reach up to two times the byte
budget for the length of the overlap. The successor counts the closed entries it can lock from its
take of the write role, when the predecessor has let go of every entry nothing uses (today's
`ServedTrees::took_over`), not from the predecessor's exit, and counts them again when it takes
the evictor lock. The only guard across both is the free floor of the volume
(`statvfs`), which each process checks. This is stated and tested, not hidden. With holds (section
5a.6), the predecessor removes nothing from `ready` until it exits, since it cannot see the
successor's holds, and the successor keeps the free floor from the entries no process has open
that it does not hold. An open of a pack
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
| 12 | A pure move: the cache pass, `evict_for` and `target_of` into `large/pass.rs` | 11 |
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

**The steps of holds** (section 5a). Each is one pull request, as above, and goes with the step of
the table it names: it lands with that step or after it, never before what it depends on.

| Step | Title | Depends on | With step |
|---|---|---|---|
| H0 | Recency on the Linux read path made real, if the finding of 5a.1 is confirmed: a read stamps its group's epoch and its entry's last use | none | before 13, which orders by recency |
| H1 | Holds of groups in both entry stores, by `HolderId`, counted once for each group, ended by `drop_holder`; `remove_unheld` and `punch_groups` skip held groups, checked again at the win step; `remove_closed` keeps an entry held by name, in its three callers | none (the entry trait gets default methods) | 8 |
| H2 | The in use of `CacheDisk` is the held groups; a job's holds join its one charge; the held limit is the low mark less what cannot go; `CacheReserved` is no longer charged; the FIFO and the refusal with the numbers | H1, 8, 9 | 8, 9 |
| H3 | A tree's session takes its holds at its admission, from Prepare (or the first `Mount` with `prepare_prefetch = "none"`); a fill with no hold holds its entry while its parts are in flight; the macOS `InProcTree` and object sessions hold the same way | H1, H2 | 9, 11 |
| H4 | A hold ends with its holder (`Release`, `Sweep`, the placement's end, the lifeline, `end_all`, the exit); `resume` rebuilds the holds by name before any `remove_closed`, in every caller; the purge of a placement ends its sources; the predecessor of a hand-over evicts nothing after `ready` | H1, H3, 19 | 14, 19 |
| H5 | Export: held bytes by kind of holder, holders, the oldest hold's age, held groups no read touched; the list of holders on the control socket | H1, H2 | 8, 21 |
| H6 | The sweep from 90% to 80%, the room made inline and the free floor take only unheld groups; `CacheDisk` exported as stuck when only held groups are left | H1, H2, 13 | 13 |
| H7 | The page of limits and the page of metrics say what holds do; a test holds the refusal text the page gives to the text the code gives | H2, H6 | 21 |
| H8 | The object cache's pins file (`PinsFile`) goes: its pins are holds in memory, ended with their holder and rebuilt at start from the trees placed | H4 | its own, after H4 |

The test that fails first in each, on main (every wait in them is on an injected clock or an
explicit event, never a sleep):

- H0: a test of the mount path reads cell A, moves the injected clock, reads cell B, and expects
  the epoch of B's group above A's and a last use above 0; and the evictor, with A read before B,
  punches A first. If it passes on main, the finding of 5a.1 is wrong and H0 is dropped.
- H1: in the conformance suite of `tierstore-harness`, on both stores: holder 1 holds groups 1 and
  2 of a pack; `evict` to a target of 0 punches an unheld group and neither held one; after
  `drop_holder(1)` both go. Two holders of one group count once, and the release of one keeps it.
  A hold taken after the evictor won a cell of the group puts the cell back. A closed entry held
  by name survives `remove_closed` in each of its callers.
- H2: two jobs that share a group are charged it once, and after the first ends the group stays
  charged until the second ends. With held groups at the held limit, a job that needs more is refused with
  `cache_disk: budget N, held N (N in use), needed N`; a queued job is admitted when a
  holder ends; a job's second source is never queued behind its first; at the limit, a sweep from
  90% reaches 80%.
- H3: Prepare a tree, `evict` to a target of 0: every cell Prepare asked for is still present
  before the first read. Fill a pack no session holds, evict: the entry is not removed under the
  fill.
- H4: after a `Release`, after a `Sweep` that omits the run, after the end of the placement, and
  after a hang-up of the lifeline, the tree's groups can be punched; after a restart, with no read
  and no `Mount`, a pass to a target of 0 keeps every group of a placed tree (closed entries
  included), and so do the removals of `take_lock` at the build and of a writer's room before the
  first `resume` ends; a placement whose lease ends ends its source and its session, and its
  groups can then be punched; in a hand-over, the predecessor's passes after `ready` remove
  nothing.
- H5: two sources hold groups of one tree and a third another; the list names each holder, its
  sources, its tree, its bytes and its age, and the sum is the account's in use; no label of
  `/metricz` names a holder.
- H6: a cache at 95% with held groups making 85%: the sweep lets go of the unheld groups only and
  reports stuck; a new job is queued, then refused with the numbers.
- H7: the refusal text in the page of limits equals the text of `Refusal`.
- H8: a restart with pins held finds no file of pins, and keeps the pinned blobs of the trees
  placed.

What does not change: a touch stays one atomic; the S3 `take()` stays a `try_acquire`; front
connections still wait in the kernel backlog; no source and no staged file is ever let go of; the
`Evictor` keeps its algorithm, and with holds (step H1) its candidates are the unheld groups.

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
- Holds (section 5a) trade capacity for never re-fetching what a running job will read: a tree's held groups stay until its last source ends, so fewer unheld bytes are left for the LRU, and a node may admit fewer trees at once than today's reservation does, or more (a hold charges what a tree reads, not its whole packs). Step H2 measures both on a farm node before it lands. A hold that leaks lasts at most `trees.ttl_max`; the export shows held groups no read touched, so a leak shows before it fills the cache.
- Head-of-line blocking in the admit FIFO: a large mount at the head blocks smaller ones behind it until it fits or times out. Chosen on purpose (no starvation); the queue limit and the timeout bound it. Watch waits_total and refusals_total after step 9 and consider a bounded skip-ahead only if measured.
- Lock order: Inner is last and never held across a callback, but put-side callers hold the table or state lock. Only try_reserve and Lease::drop may be called under those locks; make_room, reserve, admit and sweep re-enter owner locks. A future caller that breaks this deadlocks; steps 2, 15 and 17 add re-entering-Kind tests that run the real call paths.
- Let-go cost: relief frees descriptors by dropping entries without a fold (cheap), but background folds (idle age, long journal) are fsyncs; they are capped at 64 per pass and run on up to 4 blocking threads. If step 10's farm numbers show fold time dominating, lower the cap or raise parallelism; do not fold inline.
- Hand-over: tierstore's part of the machine's table of open files and RAM are split 500/500 only while two processes exist; each end must restore. A successor that crashes before the predecessor exits leaves the predecessor on halved shares until it exits; step 14 tests the dead-taker path, and a split left behind shows as the halved `tierstore_resource_budget` of the memory and the descriptors, beside each end's log of each budget it split and made whole.
- Volume bytes are not enforced across both processes during the overlap beyond the statvfs free floor (up to 2x the byte budget for minutes). Stated plainly in docs and tested; a stronger guard would need a shared counter file and is not planned.
- Carve-outs make the elastic descriptor pool smaller than the soft limit by a known amount (S3 slots x 2, front 8,192, staged files up to 131,072, and so on). If settings are raised later without the carve-out following, an assertion test (step 18) fails; if the carve-outs exceed half the limit step 4 logs a warning. On a node with a low rlimit set by hand (1,024) the pool falls to the 64 floor and the start log says so.
- The memory share of 500 permille and the per-item memory estimates for put tables are documented guesses. The gauge is for trend; only entries have an exact layout charge. Revise after measuring a node.
- Several steps edit stack.rs (938 lines), served.rs and put/space.rs (912), all near the 1000-line cap, and open PRs komira-ai/tierstore#813, komira-ai/tierstore#820, komira-ai/tierstore#822 and komira-ai/tierstore#823 touch nearby lines. Each step moves code out first, rebases on the open PR rather than duplicating it, and the order of merges is the list order.
- The tierstore crate sits at exactly 99.00% branches. All new decisions live in tierstore-limits (own gate); glue in tierstore is straight-line. A step that adds an uncovered branch in tierstore fails the gate and must add the test in the same PR.
- tierstore-fetch-api gains a dependency on tierstore-limits (for EntryError::Budget); keep the crate a leaf (tokio sync, thiserror) so there is no cycle. objstore-s3 takes it only behind an optional feature.
