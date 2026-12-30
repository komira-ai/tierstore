# Open a tree's packs on first read

Status: **proposed, not built.** Nothing in this document is in the code. Section 2 says what the
code does today; section 9 is the order of work, one pull request per step, each with a test that
fails first. Steps 2 and later are built only if the measurement of step 1 passes the gate of
section 7.

Figures: **measured** means read on the build farm's nodes; **inferred** means not read on a host,
and the text says where it comes from; **estimate** means computed from the code; a **guess** is a
stated number with no source yet, to be revised after a measurement. No figure in this document
says how much lazy open saves: nobody has measured how many packs a tree has, or how many of them
a job reads. Section 7 measures both before anything else is built.

## 1. The end state

A mount of a tree opens no pack. The first read of a file opens the pack that holds it, and a pack
that no read is using can be closed again while the tree stays mounted. A tree session holds only
the packs its job reads, and only while it reads them.

### 1.1 What a `Mount` promises

At `Mount` (or the first open of a file of a tree whose session is not open, with
`trees.prepare_prefetch = "none"`), the provider:

1. reads and checks the tree's list, as today (`Image::open`);
2. checks every pack record of the list against what this node can serve, **without opening a
   pack**: its cell size is 1 MiB, its size has a state page (`StatePageLayout::for_pack`), and
   its record and root are present. A list that fails a check is refused at `Mount` with the same
   answer as today. The check itself is new: today these are found by `open-pack` on the server
   (the record and the cell size) and by the entry's open (the state page), because `Mount` opens
   every pack. It walks the list's own pack records, not `Image::packs()`, because `Image::open`
   drops a pack with no record or root;
3. reserves the tree's bytes in the cache (`CacheReserved`, the admission of today), and the
   session's own descriptors (its socket pair, counter memfd and lifeline);
4. answers. No `open-pack` is sent.

A `Mount` promised more than this only in one way: that every pack could be opened locally at that
moment. It never promised that a pack's bytes exist upstream. Section 4 says what moves from
`Mount` to the first read.

### 1.2 What the first read of a pack does

- The open of a file in the tree (FUSE `OPEN`) starts the open of its pack and does not wait for
  it. Most reads then find their pack open already.
- A read of a pack that is not open yet parks, as a read of a cell that is not present parks
  today. The parked read waits for the open, then for its cells, and is driven again.
- Concurrent first reads of one pack send one `open-pack` (the mount client already joins them,
  `crates/tierstore-mount-client/src/driver.rs`).
- A pack opened once stays open while a read uses it. When no read uses it (no read in its `pread`
  and no wait parked on it), it is unused and can be let go of: the mount client closes its view
  and sends `close-pack`, and the server drops the holder's hold on the entry. The next read opens
  it again.

### 1.3 What a job sees when a pack cannot be opened

| Cause | Today (at `Mount`) | End state (at first read) |
|---|---|---|
| The list names a pack this node cannot serve (cell size, size, missing record) | `Mount` answers `UNAVAILABLE` with the reason, found by the open of that pack | the same answer at `Mount`, found by a new check of the list with no open (1.1 step 2) |
| Every copy of the pack is gone upstream | not found at `Mount`; found mid-job by a fill (4.6 of [fetch-cache-serve](fetch-cache-serve.md)) | unchanged: the tree is lost, reads answer `EIO`, the job is failed with the retriable cause `tree-lost` |
| The descriptor budget is full and every item is in use | an open at the budget lets go of the least recently used unused entries and waits for a close in flight; when every entry is in use, `Mount` fails (`Budget` from the in-process store, naming the resource, budget, held and needed, answered `OpenEntriesFull` and `UNAVAILABLE` with `store_failed`) | the read waits in the budget's queue, within the parked-read bound (2); past it the read answers `EIO`, the log names the budget, what is held and what is needed, and the refusal is counted |
| The other process of a hand-over holds the entry's lock | `Mount` fails: the non-blocking `flock` fails, `HeldByOtherProcess` from the store, refused as `HeldByOtherProcess` (code 9), which may pass, told apart from an I/O error | the server answers the refusal of a pack the other process holds, which resource-budgets step 7 adds; the read waits for the lock within the parked-read bound, as above |
| A local error opening the entry (I/O, a full disk, a bad journal), or in the client (its counter memfd cannot grow, the descriptors fail their checks) | `Mount` answers `UNAVAILABLE` with `store_failed`; the agent asks again | the tree is lost with the cause `tree-lost`: reads answer `EIO`, and the job is failed as retriable and requeued, as it is for a lost pack |
| The tree was released while a read of it was parked | cannot happen: every pack is open | the server answers `UnknownPack` for a tree it no longer lists; the read answers `EIO` as a read of a released tree, and nothing is counted as a failure |

A failure is never turned into another one: no open failure is answered as `ENOENT`, and none is
answered as `UnknownPack`, which is kept for a pack the list does not name and a tree no longer
listed.

### 1.4 What does not change

- The L2 list format, the cache's bytes and the cache's admission of a tree's bytes.
- The reader protocol of 5.1 of [fetch-cache-serve](fetch-cache-serve.md), once a pack is open.
- A lost tree stays lost until it is released, and one lost pack still loses the whole tree.
- With `trees.prepare_prefetch = "background"`, Prepare still asks the fetch engine for every run
  of the tree, and the packs Prepare fetched stay in the cache until the job's session is released
  (3.4). They are now kept by a pin instead of an open entry.
- Mount and Prepare never wait for the bytes of a file.

## 2. What exists today

- `Tree::open` (`crates/tierstore-tree/src/tree.rs`) sends `open-pack` for every pack of the
  tree at once (`join_all`, no bound on how many are in flight) and fails with
  `TreeError::Open { pack, source }` for the first pack, by number, that failed. A tree's `slots`
  are a fixed `Box<[Slot]>`, one opened pack each, with a bitmap of the cells read in this
  session.
- `Tree::read` is synchronous and runs on the FUSE reader thread with no wait and no lock. A read
  of a cell that is not present returns `ReadStep::Park`, and `TreeFs` parks it on the core's
  runtime (`crates/tierstore/src/server/treefs/tree_fs.rs`). On the node's mount, which serves the
  trees of the mount provider, a parked read waits at most `served_read_bound`
  (`crates/tierstore/src/server/treefs/in_process.rs`): the time the fetch engine keeps asking a
  store that does not answer (`unavailable_wait_ms` of `crates/tierstore-fetch/src/config.rs`,
  600 s) and one `fs.fetch_timeout` past it. This is
  the **parked-read bound** of this document. A live hand-over keeps it where the kernel can send
  requests again (`FUSE_HAS_RESEND`, Linux 6.9 and later): the settle neither cuts nor waits for
  the parked reads, the old process leaves each unanswered, and the new one, which asks the kernel
  to send them again, parks each with its own whole bound, counted from when it parked there, so no
  hand-over answers such a read `EIO` while its bytes may still come. Before Linux 6.9 the settle
  cuts each parked read to `fs.fetch_timeout` from when it parked and the stop waits for it, so it
  is answered `EIO` then, a limit of those kernels (the alternative would hold every request of the
  mount for the whole bound). A `TreeFs` built alone, as tests build it, has no bound.
- The mount client runs in the tierstore process. Its one production constructor is
  `ServedTrees::mounted` (`crates/tierstore/src/server/local_cache/served.rs`), which starts one
  `PackClient` per tree session, over a socket pair whose other end the mount server serves in
  the same process (`served/connect.rs`). Each `PackClient` runs one thread with its own
  current-thread runtime. Nothing else runs the mount protocol.
- For each pack of each session, the client holds two descriptors (the pack's data file as the
  server opened it read-only, and its state memfd) and one shared read-only mapping of the state
  page (`PackView` in `crates/tierstore-mount-client/src/view.rs`). These are copies that
  `entry_fds` in `crates/tierstore-mount-server/src/server.rs` duplicates for each reply. Each
  session also holds one counter memfd, grown in 64 KiB chunks with one mapping each, and the two
  ends of its lifeline. A pack's counter region is never freed while the session lives
  (`counters.rs`).
- The client has no bound of its own: no bound on in-flight opens, packs or descriptors, and it
  does not read the process's limit. Since it is in the tierstore process, its limit is that
  process's open-file limit.
- On the wire (`crates/tierstore-fetch-api/src/wire.rs`), `PackOpened` carries exactly two
  descriptors, and the client accepts at most two in a message (`MOST_FDS` in
  `crates/tierstore-mount-client/src/framing.rs`). The requests are `Handshake`, `OpenPack`,
  `Wait`, `Ensure` and `Release`. The server runs `Handshake` and `Release` in order in the
  connection's loop, and `OpenPack`, `Wait` and `Ensure` as tasks of their own, which may end in
  any order. A mount can release only all of its holds at once: there is no release of one pack.
  A frame of an unknown kind or with an unknown refusal code is a protocol error, and the client
  reconnects.
- The client keeps a slot for each pack it opened, for its whole life (`driver.rs`). A later
  `open` of that pack is answered from the slot with no request. After a reconnect it sends
  `open-pack` again for every slot that is not broken. A refused reopen of a pack that was open
  breaks the slot for the client's life.
- The server can be sent `open-pack` at any time on a handshaken connection. It looks the tree up
  in its lists, checks the pack record and its cell size, and then, on a blocking thread,
  `InProcStore::open`, `entry_fds` and `attach` (which takes the holder's hold). It answers
  `UnknownPack` for a tree it does not know, a pack index with no record, another cell size, or an
  entry with no descriptors. It sends store errors with their own codes
  (`attach_refusal`, exhaustive since komira-ai/tierstore#822).
- `InProcStore::open` (`crates/tierstore-entry/src/inproc/store_open.rs`) holds the map of entries
  locked twice: once to look the pack up, reserve the entry's charge and mark the pack opening, and
  once to put the made entry in the map and end the mark. The file work runs between the two with
  the map free, so the opens of different packs make their files at once, and a second open of a
  pack marked opening waits for the first and gets its entry. A cold open makes the entry's
  directory, opens and `flock`s its data file, reads and replays its snapshot and journal, and folds
  them (with `fdatasync`, a rename and a directory `fsync`) unless the last close was clean in this
  boot. It then scans the data file for holes when cells recovered present, and makes the state
  memfd and, on Linux, a second read-only data descriptor. An open makes no request upstream. A warm
  open (the entry is open already) is one lookup under the lock. The `flock` does not wait: a lock
  held by another process fails at once as an `Io` error.
- The store knows a closed entry (one let go of, or one an earlier process left) only by the stem
  of its path (`crates/tierstore-entry/src/inproc/closed.rs`), not by its `PackId`; a removal of
  closed entries reads an entry's pack from its snapshot, once for as long as the entry is counted,
  to keep the entries of the packs a hold names (the holds of the tree store's live placements, and
  holds of groups taken while a pack is not open). The `Evictor` punches cell groups only of open
  entries.
- Prepare's "hold on every pack" (6, step 7 of [fetch-cache-serve](fetch-cache-serve.md)) is, in
  the code, the session's holds: `serve` in `crates/tierstore/src/server/provider/serving.rs`
  opens the session (all packs) and then asks the fetch engine for every run of the list
  (`ServedTrees::prepare`).
- On macOS, `InProcTree::open` (`served/in_process.rs`) opens the entry of every pack in order on
  a blocking thread and holds each. Nothing is passed over a socket. The read path has no
  bound on open entries (it had 1536 on macOS until it was taken off, as on Linux).
- What is counted: the descriptors the open entries hold, their budget and the refusals, as the
  resource manager's rows of `descriptors` (for the whole store); the tree's own `first_touch_total{ready}` and `first_read_seconds`. Nothing counts the
  packs of a tree, the packs a session read, the live sessions, or the time of an `open-pack`.

## 3. The design, layer by layer

### 3.1 The tree

- Each slot holds the pack's `Arc<Pack>` from its first open (a `OnceLock`), with its bitmap of
  cells read made at that open. The `Pack` stays for the tree's life; what comes and goes is its
  view (3.2). So a slot is set once, never emptied, and `Tree::read` stays lock-free. The `Image`
  lists the packs as today.
- `Tree::read` finds the slot. If it is not set, or `begin_read` finds the pack's view closed
  (3.2), it returns `ReadStep::Park` with a `Wait` whose range is the read's and which says that
  the pack must first be opened. `Tree::wait` (already async, on the parker's runtime) opens the
  pack through the client, sets the slot if it was not set, and answers `Waited::Retry`. The read
  is then driven again and takes the reader protocol of 5.1 from step 1. The FUSE thread never
  waits for an open.
- `Tree::open_ahead(file)` starts the open of a file's pack and returns at once. `TreeFs` calls it
  at the FUSE `OPEN` of a file.
- An open that fails on a cause of table 1.3 that loses the tree calls `mark_lost`, with the
  failure kept as the reason. The watch task of the session then fails every source of the tree
  with `tree-lost`, as for a lost pack. An open that waits for the budget or a lock is a parked
  read that waits, and ends with the read's bound like any parked read.
- `Tree::open` no longer opens a pack. It makes the checks of 1.1 step 2 from the list, with no
  request, and gains an error for each.
- When a pack's view is let go of (3.2), the slot keeps its `Pack` and its bitmap of cells read,
  so `first_touch_total` still counts each cell once per session.

### 3.2 The mount client

- `PackClient::open` is one open per pack, shared by every caller, as today.
- New: the users of a pack's view and a closed mark are one atomic word in the `Pack`. A read's
  `begin_read` and a wait's ticket each move it from n to n + 1 by a compare-exchange, and fail if
  it is closed; the end of the read or the wait moves it back. A reader that finds it closed used
  no view, and goes back to the open-first `Park` of 3.1.
- New: `PackClient::close(pack)` moves the word from 0 to closed by a compare-exchange. Only the
  call that wins it drops the view (its two descriptors and its mapping) and sends `close-pack`.
  There is no window between a check of the count and the close, so a reader can never use a view
  that was dropped, and no `wait` is ever sent on a closed handle.
- New: the driver's slot has a state: `Open`, `Opening`, `Closing` (a `close-pack` sent and not
  answered) or `Closed`.
  - `open` of a `Closed` slot sends a new `open-pack` and moves it to `Opening`. When the reply
    lands, the new view is swapped into the same `Pack` (`swap_view`, as a reconnect's reopen does
    today), and the word becomes 0 users.
  - `open` of a `Closing` slot waits for its `PackClosed`, then opens, so a close and an open of
    one pack never cross.
  - A reconnect sends `open-pack` again only for `Open` and `Opening` slots, and `close-pack` again
    for `Closing` ones. A closed pack is never reopened by a reconnect.
  - A refused reopen of a `Closed` slot (`OpenEntriesFull`, the lock of a hand-over) returns it to
    `Closed` and goes to the waiting read as the cause of table 1.3. It does not break the slot. Only
    a cause that table 1.3 says loses the tree breaks it.
- The pack's counter region stays allocated for a later open. It is 2 bytes for each 16 cells, and
  no descriptor.
- Each opened view is an item of the resource manager of [resource-budgets](resource-budgets.md),
  registered with a lease of 2 descriptors and its mapping, and recency is its last read. The kind
  of client views answers "in use" from the count, and lets go by `close`. So views that no read
  uses are let go of from 90% to 80% of the descriptor budget, like unused entries, and inline when
  an open needs room.
- The client still reads no limit of its own. It is in the tierstore process, and its descriptors
  are charged to that process's `Descriptors` account. A client in another process would be a
  design of its own, and this document plans none.

### 3.3 The mount protocol

- New request `ClosePack { pack: PackHandle }` and reply `PackClosed`, with no descriptors. These
  are a new request kind and a new reply kind, numbered after the last ones. The server ends the
  holder's use of the handle, drops the holder's hold on the entry, and forgets the handle; a
  later `open-pack` of the same pack gives a new handle. `ClosePack` of another holder's handle is
  refused `UnknownHandle`. `ClosePack` of a handle this holder had and closed already is answered
  `PackClosed`, so a close sent again after a reconnect is harmless. The client sends no wait on a
  pack it closes (3.2). An `ensure` that names a closed handle is refused as an unknown handle
  today is; an ensure is a hint, so nothing is lost.
- The server runs `ClosePack` in order in the connection's loop, as it runs `Release`, not as a
  task. A close needs the handle the open's reply gave, so the open has ended before the close is
  read; and the client sends no `open-pack` of a pack while its close is unanswered (3.2). So a
  close and an open of one pack are never reordered.
- New refusal code: the pack's entry is locked by another process. resource-budgets step 7 adds
  the store's error for it (an `flock` that fails because the lock is held); this code carries it
  on the wire, so that the client waits (table 1.3) instead of losing the tree.
- Compatibility: today the mount protocol is spoken only inside one process, by both ends of the
  same build (2), so no client or server of another release ever meets the new kinds or the new
  code. The change is still additive: new kinds and a new code numbered after the last ones,
  `PROTOCOL_VERSION` stays 1, and no field of an existing message changes. The test
  `a_client_that_never_sends_close_pack_is_served_as_before` (section 8) holds the frames of
  today's client to today's answers. The other direction (a server of the previous release sent
  `ClosePack`) cannot happen while both ends are one build.
- `MOST_FDS` stays 2, and nothing new travels with `SCM_RIGHTS`.

### 3.4 The server, the store and Prepare's pin

- `close-pack` calls a new `EntryStore::detach(pack, holder)`, the converse of `attach`. The
  holder's hold goes, and the entry turns unused when nothing else holds it. The registry forgets
  the handle and the `(tree, index)` key of that holder, so a later open makes a new attach.
  `open_pack` keeps the `Arc` of the entry it opened until `attach` has taken the hold, so the
  let-go, which takes only unused entries, cannot close it in between (as today).
- Prepare's hold no longer comes from the session. Prepare asks the store to **pin** each pack of
  the tree for the source: a record of `(PackId, holder)` that keeps the pack's bytes in the cache
  with no entry open.
  - The store's record of closed entries keeps the `PackId` of each stem (read from the entry's
    header when it is closed, or when an earlier process's entries are scanned at start), so a pin
    can be matched to a closed entry.
  - The `Evictor` removes neither a closed entry nor an unheld open entry that has a pin. It
    punches cell groups of open entries only, as today, so a pinned open entry may lose its
    coldest groups as a held one may today (7 of [fetch-cache-serve](fetch-cache-serve.md)), and a
    pinned closed entry keeps its bytes until its pin goes.
  - The pin goes when the source is released (the same event that drops the session's holds
    today). With `trees.prepare_prefetch = "none"` no pin is made, as no hold is made today.
- A pin costs no descriptor: it is a few bytes of memory and is charged to `Memory`. So a large
  tree that its job reads little of costs its pins and its bytes in the cache, but not its
  descriptors.

### 3.5 The budgets: the amendment to resource-budgets.md

[resource-budgets](resource-budgets.md) section 5 admits a tree session whole, on its count of
packs (3 descriptors for each entry and 2 for each view), before its first open. That is right
while `Tree::open` opens every pack: a session that held part of its packs and waited for the rest
could wait for ever. With lazy open the charge splits:

- The **session** is admitted whole at `Mount`: the tree's bytes (`CacheReserved`) and its own
  descriptors (about 12, an estimate in resource-budgets section 6).
- Each **open of a pack** charges its view (2 descriptors) and, when the entry was not open, the
  entry (3 on Linux) through `reserve`, which first lets go of unused views and entries. When only
  items in use could make room, the open joins the `Descriptors` queue (`admit`), and its `give_up`
  is the parked read's bound.

This charge cannot deadlock, because no item waits for the budget while it holds another item in
use:

1. An open that waits holds no pack: it is a parked read, and a FUSE read covers one file of one
   pack.
2. A pack in use is used by a read in its `pread` or by a wait parked on a cell. Neither waits for
   `Descriptors`: the `pread` ends, and the fill that answers the wait opens the pack's entry warm
   (the holder holds it, so that open charges nothing) and uses S3 connections, which are carved
   out of the budget. The fetch engine's and the object sessions' own opens of other entries use
   `reserve`, which is refused at once when the budget is full and never queues (resource-budgets
   section 3), so no fill waits behind a queued open.
3. So every item in use is let go of in finite time (a cell wait ends at the latest when the fetch
   engine stops asking an unreachable store), and the open at the head of the queue then gets room.

What is in use at any moment is the packs with a read in flight, not the packs of the mounted
trees. When this lands, the steps of resource-budgets section 9 that charge a session's packs at
admission (steps 9 and 11) are amended in the same pull request, and its section 7 sizing (3 + 2S
for each pack held by S sessions) becomes a sizing of packs being read.

### 3.6 macOS

`InProcTree` takes the same shape: a slot per pack opened once, the entry's hold taken at the
first read, and let go of when unused. Its open is `InProcStore::open` on a blocking thread, and
nothing travels over a socket. macOS is where the bound of 1536 open entries was reached while it had one, so
the gain, if there is one, may be largest there. The same measurement (section 7) is read on the Macs.

### 3.7 The hand-over

A hand-over ends every mount holder of the predecessor (`end_all`), and the successor opens a tree
at its first `Mount` or first file open, as today. With lazy open, a read in the successor whose
pack's entry is still locked by the predecessor is answered the new refusal of 3.3 and waits for
the lock within the read's bound (table 1.3), instead of failing the whole `Mount` on the first
such pack. Pins are made again by the
successor from its sources. During the overlap the descriptor budget is shared as resource-budgets
section 8 says. Lazy open only lowers what each process holds.

## 4. Missing packs: what moves from `Mount` to the job

The check at `Mount` looks wider than it is. `open-pack` never asks upstream (2). What `Mount`
catches today is:

1. **A list that does not fit this node**: a pack index with no record, another cell size, a pack
   too large for a state page. These are still answered at `Mount` (1.1), but by a new check of
   the list with no open.
2. **A pack the cache cannot open locally right now**: an I/O error, a full disk, a lock held by
   the other process of a hand-over, the open-entry bound on macOS. These move to the first read.
   A transient cause waits within the read's bound. A cause that does not pass loses the tree with
   the retriable cause `tree-lost`, so the job is requeued rather than failed. Today the same cause
   makes `Mount` answer `UNAVAILABLE` and the agent asks again, so a job that was not started is
   now a job that started and is requeued. That costs the work the job did before its read. It is
   the one real change of contract, and section 7 counts it
   (`tierstore_tree_pack_open_failed_total{cause}`).
3. **Nothing about upstream**: a pack deleted upstream or lost beyond the redundancy is found by a
   fill today, mid-job, and is not changed by this design.

The cause `tree-lost` is the one the job service already retries (4.6 of
[fetch-cache-serve](fetch-cache-serve.md)). No new cause crosses to another repository. The reason
in tierstore's own log and in the metric's `cause` label says which of the two it was.

## 5. Cold first-read latency

Today every pack is opened before the job's first read, during Prepare (with prefetch) or `Mount`.
With lazy open, the first read of each pack pays for its open, unless the open of its file started
it early enough (3.1). What a first read adds (estimates from the code, none measured):

| Part | Warm entry (open in the store) | Cold entry (closed) |
|---|---|---|
| Park, hop to the parker's runtime, read driven again | one task wake-up each way | same |
| `open-pack` over the in-process socket pair, and `PackOpened` back with 2 descriptors | two frames, one `recvmsg` with `SCM_RIGHTS` | same |
| Server: list lookup, `spawn_blocking`, `attach`, two `dup`s | microseconds | same |
| `InProcStore::open` under the entries' lock | one lookup | `mkdir`, `open`, `flock`, `fstat`, read and replay of the journal; a fold (two `fdatasync`s, a rename, a directory `fsync`) unless the last close was clean in this boot; a scan for holes |
| Client: check the seals, `mmap` the state page | two system calls | same |

- With prefetch on, Prepare's fills open each entry before the job starts (`store.open` in
  `crates/tierstore-fetch/src/resolve.rs`), so a job's first read usually finds a warm entry, unless
  the entry was let go of since. The cold case then costs a journal replay and at worst a fold. The
  let-go closes an entry without a fold (resource-budgets section 3). Whether the reopen after such
  a close folds (the journal skips the fold only after a clean close in this boot) is checked in
  step 3, and counted by the test of the cold first read.
- With prefetch off, the first read of a cell waits for a fill from upstream anyway, and the open
  adds to that wait.
- The entries' lock serialises opens in the store, so a burst of cold opens queues behind each
  other's `fsync`s. That is true today too, but today the burst happens at `Mount` and not inside a
  job's read. Step 3 of section 9 measures how long the lock is held for a cold open, and if it is
  the cost, the open moves its I/O out of the lock (open under a per-pack slot, publish under the
  lock), as a step of its own.

`first_read_seconds` already measures from Prepare to the first served read of a tree. It is kept,
and a histogram of the open itself is added (section 7), so the added time is seen apart from
fills.

## 6. Descriptors over `SCM_RIGHTS`, and the client's own limit

- Each `PackOpened` carries copies of two descriptors, held by the server's queue of replies until
  sent. The server bounds replies in flight per connection (`max_in_flight`, 16,384), not for the
  process. A wave of sessions opening every pack at once had no total bound, and resource-budgets
  section 7 links this to the burst it measured. With lazy open, the replies in flight are bounded
  by the first reads in flight, which spread over each job's life.
- After a reply, the client holds its two copies for as long as the view lives. Today that is the
  session's life; in the end state it is while a read uses the pack, plus the time until the
  manager lets an unused view go.
- The client's limit is the tierstore process's limit, since it runs there (2). Its views are
  charged to the process's `Descriptors` account (3.2). No separate limit exists to read or to
  guard.
- Each view is also a mapping of its state page, and each counter chunk is one more. Lazy open
  lowers the mappings in the same proportion as the views. The check of mappings against
  `vm.max_map_count` stays as resource-budgets step 10 plans.

## 7. Measurement first, and the gate

Step 1 adds the measurement and changes nothing else. It is read on the farm (Linux and macOS
nodes) under normal load before any other step starts.

| Series | Type | Measures |
|---|---|---|
| `tierstore_tree_session_packs` | histogram, label `sources` (`one`, `many`) | packs a tree's list names, observed at session open |
| `tierstore_tree_session_packs_read` | histogram, label `sources` | packs with at least one cell read in the session (from the bitmaps of cells read), observed when the session ends |
| `tierstore_tree_sessions_live` | gauge | live tree sessions |
| `tierstore_tree_session_packs_held` | gauge | packs that live sessions hold open (the sum over sessions) |
| `tierstore_tree_pack_open_seconds` | histogram, label `entry` (`warm`, `cold`) | the time from the request of an `open-pack` to the view's mapping |
| `tierstore_tree_pack_open_failed_total` | counter, label `cause` (`io`, `client`, `locked`, `budget`) | opens of a pack that failed, by cause: a local error of the store, one of the client, a lock of the other process, and the budget (a wait that ended at its bound); step 1 counts the `Mount` failures of today |

- A session serves every source of its tree, so packs read per **job** is exact only for sessions
  with one source. The label `sources` keeps those apart, and the report says how many sessions
  had one.
- The families are registered in `tierstore-metrics`, and step 1 lists them in section 12 of
  [fetch-cache-serve](fetch-cache-serve.md), whose test holds the two equal, and in the user
  guide's `crates/tierstore/docs/metrics.md`, in the same pull request.
- The report, in `docs/measurements/`, gives on each OS: the median, p90 and p99 of packs per
  session, of packs read per session, and of their ratio; the peak of `packs_held` against
  `tierstore_resource_held{resource="descriptors"}`; and the `open-pack` time, warm and cold.

**The gate.** Steps 2 and later are built only when both hold on Linux or on macOS:

1. The median ratio of packs read to packs listed, over sessions with one source, is at most 0.5 (a
   guess, to be revised with the numbers); a lower saving does not pay for the change of contract
   of section 4.
2. Either the peak of `packs_held`, at 5 descriptors for each pack on Linux (an estimate: 3 for
   the entry and 2 for the view), reaches a quarter of the process's open-file limit (a guess), or
   the Macs refuse opens (`tierstore_resource_refusals_total{resource="descriptors"}` rises).

If the gate fails, the report says so, and the eager open stays with whole-session admission of
resource-budgets section 5. The latency numbers decide step 5's open on `OPEN`: if the cold
`open-pack` p99 is below a tenth of today's `first_read_seconds` median (a guess), step 5 ships
without it.

## 8. Tests

Every step's first commit adds its tests, and each fails by an assertion on main. Tests count
events, never time (no elapsed-time bound): a clock is injected where a bound is needed. The
latency is a measurement on the farm (section 7), not a test.

| Test | Asserts | Catches |
|---|---|---|
| `a_tree_of_1500_packs_mounts_with_no_pack_open` | after `Mount`, the store's open entries and the client's views are 0, and no `open-pack` was sent | an eager open left in `Tree::open` |
| `the_first_read_of_a_file_opens_its_pack_and_no_other` | after one read of a 1500-pack tree: one entry open, one view, two client descriptors, one `open-pack` sent | opening the tree's packs on its first read |
| `concurrent_first_reads_of_one_pack_send_one_open` | 8 parked reads of one pack, one `open-pack`, all served | a request for each read |
| `the_open_of_a_file_starts_the_open_of_its_pack` | after FUSE `OPEN`, an `open-pack` is in flight before any read | open on `OPEN` missing |
| `a_tree_of_no_packs_mounts_and_sends_no_open` | `Mount` of a list with no pack answers; a read of its files sends no `open-pack` | an empty list treated as an error |
| `a_read_of_an_empty_file_opens_no_pack` | a read of a file of size 0 is empty, with no `open-pack` and no entry open | a pack opened for a file with no bytes |
| `a_list_with_a_pack_of_another_cell_size_is_refused_at_mount` | `Mount` is refused with the reason, and no `open-pack` is sent | the list's check moved to the read, or left out |
| `a_list_with_a_pack_too_large_for_a_state_page_is_refused_at_mount` | the same for a pack size with no state page | the same |
| `a_pack_that_cannot_be_opened_loses_the_tree_with_its_reason` | a store `Io` error at first read: the read is `EIO`, the tree is lost, the sources fail with `tree-lost`, the counter has `cause="io"` | an open failure answered as `ENOENT` or retried for ever |
| `a_client_error_at_first_read_loses_the_tree` | a counter region that cannot grow: the same, with `cause="client"` | a client error answered as another one |
| `a_read_of_a_released_tree_answers_eio_and_counts_no_failure` | the source is released while a read is parked on its open: `EIO`, and the counter does not move | a release counted as a failure of the store |
| `a_read_whose_open_finds_every_item_in_use_waits_and_is_served_after_a_release` | budget 10, 10 views in use; an 11th first read waits; a read ends and lets go of its view; the 11th is served | a refusal at once, or an in-use view let go of |
| `a_read_waiting_for_the_budget_answers_eio_at_its_bound_naming_the_budget` | the injected clock passes the bound: `EIO`, the log names `descriptors`, the budget, held and needed, and `cause="budget"` goes from 0 to 1 | a wait with no end, or a reason without the numbers |
| `two_trees_of_60_packs_read_every_pack_under_a_budget_of_100_views` | both trees read all their packs, one read at a time each, and both end; held never passes 100 | the deadlock of a hold-and-wait |
| `a_view_no_read_uses_is_closed_and_its_hold_released` | after the sweep passes 90%, the view is gone, `close-pack` was sent, the entry has no holder | views kept for the session's life |
| `a_view_with_a_parked_wait_is_never_closed` | a sweep with a wait parked on the pack keeps it open | an in-use view let go of |
| `a_read_that_finds_its_pack_as_it_closes_opens_it_again` | a hook between the read's slot lookup and `begin_read` runs `close`: the read parks, the pack is opened again with a new handle, the bytes are right, and no `UnknownHandle` or reconnect happens | a read of a dropped view |
| `a_wait_whose_pack_closes_before_it_is_sent_opens_it_again` | the same with the hook between the wait's ticket and its `Command::Wait` | a wait sent on a closed handle |
| `close_pack_of_another_holders_handle_is_refused_unknown_handle` | another holder's handle is refused, and that holder keeps its hold | a close that drops another holder's hold |
| `a_close_sent_again_after_a_reconnect_is_answered_closed` | a `close-pack` lost to a reconnect is sent again and answered `PackClosed`, and the entry has no hold of the holder | a hold leaked by a lost close |
| `a_close_then_an_open_of_one_pack_end_with_one_live_handle` | `close-pack` then `open-pack` on one connection: one handle, one hold | a close and an open reordered |
| `a_reconnect_does_not_reopen_a_closed_pack` | after a reconnect, only the open packs are opened again | the eager open brought back by a reconnect |
| `a_refused_reopen_does_not_break_the_pack` | a reopen refused for the budget leaves the slot closed, and a later read opens it | one transient refusal failing a pack for the session |
| `a_pack_closed_and_read_again_is_opened_again_with_a_new_handle` | a second open after `close-pack` is served and the read is right | a stale handle reused |
| `two_sessions_reading_one_pack_share_one_entry_until_the_last_close` | two trees read one pack: one entry, two holders; the first close keeps the entry held, the last leaves it unused | an entry for each session, or a hold dropped too early |
| `a_client_that_never_sends_close_pack_is_served_as_before` | the frames of today's client (`Handshake`, `OpenPack`, `Wait`, `Ensure`, `Release`) get today's answers, and the new kinds and code decode with numbers after the last ones | a renumbered or re-meant kind |
| `the_lock_of_another_process_is_its_own_refusal` | an `flock` that fails because the lock is held gives the new code; any other `Io` gives `EntryFailed` | a lock answered as an I/O error |
| `a_prepared_trees_packs_stay_pinned_with_no_entry_open` | Prepare's pins keep a closed entry, matched by its `PackId`, from the evictor; the release of the source frees it | Prepare's hold lost with the eager open |
| `a_cold_first_read_replays_the_journal_once_and_sends_one_open` | counts of journal opens and of `open-pack`s on one cold read | a double open on the read path |
| `a_read_of_a_pack_the_other_process_holds_waits_for_its_lock` | in a hand-over, the read waits and is served once the predecessor lets go | a `Mount` failure moved into the job as `EIO` |
| `the_in_process_tree_holds_only_the_packs_read` (macOS and test builds) | the same as the second test for `InProcTree` | macOS left eager |

The boundary and failure cases these cover, and why the list is complete: a tree of no packs and
of 1500; a file of size 0 (no pack: never opens one); one pack read by many reads at once, and by
two trees (two sessions, one entry); every row of table 1.3 (the list, the budget, the lock, a
local error of the store or the client, a released tree; a pack lost upstream keeps the tests of
4.6); the bound of a waiting read reached; a close racing a read and a wait; a close and an open
of one pack, a close lost to a reconnect, a reconnect with closed packs, a refused reopen; a view
in use and one not in use at a sweep; a handle of another holder; the frames of today's client;
the hand-over; and both OS paths. Each state of a slot (not set, `Opening`, `Open` in use, `Open`
unused, `Closing`, `Closed`) is entered and left by at least one of them.

## 9. The order of work

| Step | Title | Depends on |
|---|---|---|
| 1 | Measure: the series of section 7, at session open and end and around `open-pack`; no change of behaviour | none |
| 2 | The store's pin of a pack with no open entry; Prepare pins instead of relying on the session's holds | the gate |
| 3 | `close-pack` on the wire, run in order, and `EntryStore::detach`; the server's registry forgets a closed handle; the refusal code of a locked entry; the time the entries' lock is held for a cold open is measured | 2, resource-budgets step 7 |
| 4 | The client: the word of users and the closed mark, the slot's states, `close`, and views on the manager's LRU | 3, resource-budgets steps 1 to 3 and 5 |
| 5 | The tree: lazy slots, a parked read waits for its open, open on `OPEN`, the list's checks at `Mount`; an open that finds the budget full is refused with the budget's numbers and loses nothing, and the session is still admitted on all its packs | 4, resource-budgets step 9 |
| 6 | The failures of an open at first read: the budget's queue within the read's bound, the wait for the lock of a hand-over, a lost tree for the rest; the session admitted on its own descriptors only; resource-budgets sections 5 and 7 amended | 5 |
| 7 | macOS: `InProcTree` the same | 6 |
| 8 | The user guide: `limits.md` ("Packs of one mount"), `configuration.md` (what Prepare holds), sections 5.1, 5.6, 6 and 7 of `fetch-cache-serve.md` | 6 |
| 9 | Read the series again on the farm and add the result to the report of step 1 | 7 |

Steps 2 to 4 change nothing a job sees: a pin and a close that nobody uses yet. Step 5 is the
first change of behaviour: it removes the eager open, so it goes after resource-budgets step 9
(whole admission of a session), and the outage fix comes first. Until step 6, the session is still
admitted on all its packs, more than it uses but with no hold-and-wait. Step 6 then lowers the
session's charge to its own descriptors and adds the queue. Each step changes only its own layer,
and a revert of step 5 brings back the eager open with everything under it still in place.

## 10. Alternatives

- **Raise the bounds and keep the eager open.** komira-ai/tierstore#821 did this on Linux. It
  does not lower demand, and a Mac's limit is about a quarter of Linux's (inferred: 245,760 against
  1,048,576), so the burst of resource-budgets section 7 would pass it.
- **Eager open with an LRU of unused views.** It lowers what is held after the job's first minutes,
  but every pack is still opened at `Mount`, so the burst and the cold `Mount` stay.
- **Open the packs Prepare's planner ranks first.** The planner asks for every run of the list
  (`ServedTrees::prepare`), so this is every pack.
- **Open lazily but keep each pack until the session ends, with no `close-pack`.** That is simpler
  on the wire, but a session then holds the packs it has read while it waits for another: the
  hold-and-wait that section 3.5 removes. It would also need whole-session admission again, which
  gives back the saving.
- **One `open-pack` for many packs.** It saves round trips and lowers nothing that is held.

## 11. Risks and open questions

- A job that reads more packs than it holds at once reopens packs. Each reopen of an entry still
  open in the store is warm. Watch `tierstore_tree_pack_open_seconds{entry="cold"}` after step 5.
- Requeueing a job that has started (section 4, item 2) costs that job's work. The counter by cause
  says how often. If it is not rare, a mid-job open failure of a transient cause gets a longer
  wait before the tree is lost.
- The parked-read bound (2) becomes the bound of an open waiting for the budget or for a lock. It
  is the fetch engine's `unavailable_wait_ms` and one `fs.fetch_timeout`, 11 minutes with the
  defaults (600 s and 60 s). Under a budget full of reads in progress, a read can wait that long. The
  queue's `waits_total` and refusals show it. A shorter bound of its own would be a new key, and
  is added only if the counts show long waits.
- Open questions: how many packs a tree has and how many a job reads (step 1); whether the
  entries' lock is the cost of a cold open (step 3); how many sessions share one pack at the peak
  (step 1, `packs_held` against `entries_open`).
