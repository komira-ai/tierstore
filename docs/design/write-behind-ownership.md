# Write-behind ownership: an application claims a prefix at a generation, and tierstore fences older generations

Status: **proposed, built in part.** Slices C1 (the claims), C2 (the node id and the earlier list), C3 (the generations in records and the fence) and C4 (owner reads) are built, and C4 enables `writers = "node"`, so a prefix is open to write-behind from a node file. It replaces the static claims of [ack-levels.md](ack-levels.md) section 4.3, where a node's configuration named the prefixes it owned. Here an application tells tierstore at run time which node owns which prefix, and at which generation. tierstore refuses older generations.

The page is worked backwards from komira's message broker (the public komira repository: `src/broker`, `src/broker_coordinator`, `src/kafka_broker`, and `docs/design/storage_stack.md` section 3). The broker is the first user of write-behind ownership, and every option is judged by what the broker needs. tierstore stays agnostic of it: the primitive is generic, and nothing in tierstore names the broker.

Figures are marked as in ack-levels.md:
- **measured**, with its source;
- **inferred**: computed from other figures, or read from code, saying how;
- **estimate**: an assumption that no measurement backs;
- a **list price**, with its source.

Nothing was measured for this page. A figure about the broker was read from komira's code at the path given, and is inferred. A figure about another system is quoted from the sources at the end. Rule ids (B8, B9, B16, B20, S1, T10) are those of the repository's `AGENTS.md`. Terms of ack-levels.md (outbox, record, lane, passes, order group, barrier, report, `state_prefix`) are used as defined there.

## 0. Recommendation

| # | Question | Recommendation | Section |
|---|---|---|---|
| W1 | What the broker gains, and what it must not do | A broker segment is a create-only object with a unique name, so it may be answered at `disk`. That saves the upload of the segment, about 8 MiB, on each acknowledgement: an estimated 100 to 300 ms on S3 Standard, and less on Express One Zone. The manifest append (the commit and offset allocator), the head pointer, the exactly-once sentinel and the assignment blob are compare-and-set writes, and they stay at `hot`. A broker answering at `disk` gives Kafka's `acks=1`: a node lost before its segments are copied loses committed offset ranges. That can only be a mode the broker names; its default keeps every write at `hot`. | 2 |
| W2 | Who decides ownership | **The application.** The broker coordinator already assigns each partition to one node with a lease generation that only rises, saved by compare-and-swap in the object store. tierstore follows it. It does not elect an assigner, hash keys to slots, or keep a map of its own. The draft before this one did all three; it is set aside in 3.2. | 3 |
| W3 | The primitive | **`claim(prefix, generation, valid_for)`** on the node, plus `release`. A claim is saved once, in the upstream, as `<state_prefix>claims/<sha256 of the prefix>`, by a conditional write that only takes a higher generation. Renewing a claim at the same generation is local and costs no request, so the application can renew it from its own heartbeat. A node answers at `page` or `disk` under a claimed prefix only while it holds a claim there that is still valid. Each record carries its generation. A put under the prefix on any other node is written through and answered at `hot`, as today. | 4 |
| W4 | Fencing and failover | Create-only records with unique keys (every broker segment) are copied whatever their generation, since a create-only write can only fill an absent key. Plain overwrites and deletes are fenced by generation: the generation goes in the object's metadata, and every such copy is a compare-and-set, so a lower generation never replaces a higher one. tierstore adds no wait to failover: a claim at a higher generation is granted as soon as its conditional write lands, which takes tens of milliseconds (estimate). The bound is the application's: in the broker, about 20 s and at most about 25 s, from its 15 s stale threshold and 5 s heartbeat (inferred from code). The old node stops answering when its claim's `valid_for` runs out. | 5, 6 |
| W5 | Moves, routing and reads | No routing in tierstore: the application sends each write to its owner, as Kafka clients do after `NOT_LEADER_OR_FOLLOWER`. A move is `release` on the old node, then `claim` on the new one. For create-only keys the new owner need not wait for the old one to drain. A read that misses in the upstream, for a key under a claimed prefix, asks the current and the earlier claimants over a signed peer channel, so a segment committed but not yet copied can be read from any node while its writer is up. | 7, 8, 9 |

## 1. The broker today, read from its code

This section is read from komira's `main`. Each fact names the file.

- **The produce path** buffers records in memory (`src/broker/broker_core.mojo`, `produce`). It flushes at 8 MiB (`FLUSH_BYTES`) or 250 ms (`FLUSH_MS`) (`broker_core.mojo`, the constants and the module doc; `src/broker/README.md`). A flush makes these writes to the object store, in order:
  1. a **segment**: `<cluster>/topics/<topic>/<partition>/segments/<flush time>-<broker id>-<process id>-<counter>.seg`. It is an Arrow IPC stream with a 40-byte footer, written with `If-None-Match: *`, under a new name after a `412` (up to 8 tries). The name holds no offset and no generation.
  2. a **manifest append**: a create-only write of the next chunk under `<cluster>/_meta/topics/<topic>/<partition>`. It fixes the offsets of the segment's records ("the offset allocator"), so it is the commit.
  3. a `GET` of the log start, inside the append, to refuse a win in a slot that was reaped (`enable_reaped_slot_guard`; the order is inferred from the code).
- **The acknowledgement** is the flush returning after both the segment and the manifest append have landed. The broker's contract is "acked == in the object store (data) == committed in the manifest (offsets) == survives any broker death" (`broker_core.mojo`, module doc). A warm acknowledgement is three synchronous requests to the store (inferred: read from the assertions of `test_broker_flush_local_head_cache_offline.mojo` on an in-memory store; a count, not a time).
- **Other writes.** These go to the store, all conditional:
  - a head pointer, with `If-Match`, every 64 appends and off the acknowledgement path;
  - an exactly-once sentinel, create-only;
  - a topic `config.json`, create-only.

  Retention deletes segments by key (`src/broker/retention.mojo`). The log cleaner writes compacted segments under `segments/` with a plain `PUT`, lists marker objects under the manifest prefix's `compaction_orphans/`, and after a grace deletes the original segment each marker names, by key (`log_cleaner_driver.mojo`).
- **Reads** go straight to the store, with "no broker server in the read path" (`src/broker/consume_core.mojo`). A reader finds the tail by listing manifest chunks, then reads the segments they name.
- **Assignment.** One coordinator per topic assigns each partition to one live node: each node gets the floor or the ceiling of P/N, and a partition stays with its live prior owner while it can (`src/broker/partition_assignment.mojo`). Each partition has a **lease generation**, an integer raised whenever its owner changes and never lowered (`partition_assignment.mojo`). The whole assignment is one object, `<cluster>/_meta/cluster/<topic>/assignment.bin`. It is created with `If-None-Match: *` and replaced by compare-and-swap on its tag (`src/broker/cluster_assignment_store.mojo`).
- **Liveness and routing.**
  - Nodes heartbeat to the coordinator. The code's comment gives a 5 s cadence, and a node is stale after `BROKER_NODE_STALE_THRESHOLD_US`, 15 s (`src/broker_coordinator/broker_heartbeat_handler.mojo`).
  - Each reply carries the node's partitions and generations, and the full routing map of nodes and leaders (`src/broker_proto`).
  - A request to a node that is not the leader gets Kafka's `NOT_LEADER_OR_FOLLOWER` (`src/broker/broker_node_state.mojo`).
  - The coordinator measures staleness on its wall clock at receipt.
  - After a restart, the first node to heartbeat is treated as the only live one, and partitions move to it (`src/broker_coordinator/tests/test_broker_coordinator_heartbeat_relay_e2e.mojo`).
- **The broker's own fence.** A flush is refused before the segment write when the writer's generation is below the latest it has seen (`src/broker/flush_fence.mojo`). The code calls this "best-effort": it "does NOT close the full TOCTOU window" between reading the generation and the manifest append (`broker_node_state.mojo`). A segment written and then fenced stays in the store unreferenced, because no sweep exists yet (komira-ai/komira#488).
- **Replication**: none. Durability is the object store's alone (`src/broker/README.md`). The broker does not use tierstore today: it is generic over a `ConditionalWriteStore` backend, one per deployment (`broker_core.mojo`). The storage stack design (`docs/design/storage_stack.md`, section 3, "nothing in this document is built") rolls a topic's IPC tail into an Iceberg table by a maintenance job, outside the broker.

## 2. What the broker needs from write-behind

### 2.1 Which writes may be answered at local disk

| Write | Shape | At `page` or `disk`? | Why |
|---|---|---|---|
| Segment `.seg` | create-only, unique name, about 8 MiB (the trigger is `>=`, so it can be larger), written once | **yes, in a mode the broker names** | Nothing else writes the key, as long as names are unique (2.3, item 1). A late copy can only fill an absent key, and the outbox checks a `412` against the bytes (ack-levels.md 7.4). This is the large write on the acknowledgement path. |
| Manifest append | create-only on the *next* slot; a `412` means another writer won the slot, and the broker reads again and retries | **no** | It is the commit and the offset allocator. Its answer must come from the store, because whoever wins the slot decides the offsets. An answer from local disk could tell two writers they both won. |
| Head pointer | `If-Match` | **no** | A compare-and-set: same reason. It is also off the acknowledgement path. |
| Exactly-once sentinel, topic config | create-only, decides a race | **no** | Same reason. |
| `assignment.bin` | compare-and-swap | **no** | It is the ownership record itself. |
| Retention deletes, rewritten segments | delete by key; plain put | **no** (they stay `hot`) | They are written by whichever node runs the job, not the partition's owner (section 8). |

So the broker would send `x-tierstore-ack: disk` (ack-levels.md 1.3) on segment writes only, and nothing on the others, which then behave as today. A write at `hot` waits for every earlier `page` or `disk` write of its order group (ack-levels.md 5.2). If the manifest append were in the segment's order group, it would wait for the segment's copy, and the gain would vanish. So the broker's policy for segments has **no** order group with the manifest. That is deliberate, and it is what makes the gain an `acks=1` gain (2.3).

### 2.2 The latency it would gain

Per acknowledgement, the segment write goes from an upload to the store to a write on local disk. The manifest append and the log-start `GET` stay as they are.

| Step | Today, on S3 Standard | Segment at `disk` through tierstore on local NVMe |
|---|---|---|
| Linger | up to 250 ms when the 8 MiB trigger is not reached (inferred from `FLUSH_MS`) | the same |
| Segment write, 8 MiB | an upload: about **100 to 300 ms** (estimate: S3's first-byte latency for small objects is 100 to 200 ms per AWS's performance guide, third-party, plus 8 MiB on one connection; not measured) | a lane write plus a group-commit `fdatasync`: about **5 to 15 ms** (estimate: 8 MiB at 1 GB/s or more, and one sync; ack-levels.md 2.2 has no measurement for NVMe either) |
| Manifest append, create-only | one small `PUT` | the same, through tierstore's write-through. That adds a `HEAD` of the key unless `head_before_put` is off for the manifest prefix (ack-levels.md 2.1), and the broker should turn it off: the create-only write decides by itself. |
| Log-start `GET` | one `GET` | the same, or a cache hit |

So on S3 Standard, a flush that reaches 8 MiB would be answered about 100 to 300 ms sooner (estimate). On Express One Zone, whose first byte is in single-digit milliseconds (third-party, AWS), the gain shrinks to the 8 MiB transfer: tens of milliseconds (estimate). A flush triggered by the 250 ms linger carries less than 8 MiB, so it gains less. At low rates the linger dominates and write-behind changes little. None of this is measured. Slice 10 of ack-levels.md measures the `disk` row, and a broker flush of 8 MiB is added to it (14.2) before the broker turns the mode on.

### 2.3 What a lost node may lose, and what the broker must add

With segments at `disk`, the manifest commits offsets whose segment may still be only on the writer's disk. Then:

- **While the writer is up**, a reader on another node that misses the segment in the store asks the writer (section 9). Without that, the reader sees a manifest naming a segment that is not there yet. It must retry until the copy lands, at most ack-levels.md's `max_age` (60 s) while the store is up.
- **If the writer is lost with its disk**, the committed offset ranges whose segments were not copied are lost. That is Kafka's `acks=1`, where an acknowledged write is lost when the leader dies before followers copy it. The amount is bounded by the outbox's limits (ack-levels.md 7.3: `max_age` 60 s, `high_water`), and tierstore's report names the keys (ack-levels.md section 9).
- **If the writer comes back** with its disk, its records are copied, even though its generation is old (5.1). Nothing committed is lost.

The broker's contract "acked == survives any broker death" does not hold in this mode, so the mode must be one the broker names and a producer asks for. Its default keeps segments at `hot`. These are changes to komira, listed here so that tierstore offers what they need. None is part of tierstore:

1. **A produce mode** that sends segments at `disk`, documented as `acks=1`-like. It needs a `broker_id` unique per node. Today a segment name is unique by broker id (default `"kafka-broker"`), process id and a counter, and the real guard is the `412` of `If-None-Match: *` (`test_broker_segment_key_collision_offline.mojo`). At `disk` the producer is answered before the store can return that `412`, so two processes with the default id, the same process id (containers) and the same millisecond would collide: the later copy is a kept conflict (ack-levels.md 7.4) while the manifest already names the key.
2. **A missing segment named in a committed chunk** is "not yet" while tierstore says it is in an outbox. It becomes "lost" once tierstore's report or the operator's `tierstore outbox lost` names it, and the broker then marks the range lost, as Kafka truncates.
3. **The broker node calls `claim`** when a heartbeat reply gives it a partition, with the partition's generation. It renews the claim on each reply that keeps the partition, and calls `release` when a reply takes it away (4.3).
4. **The coordinator holds every moved partition** (leader -1) until the old node's heartbeat no longer reports it, which is the old node's `release`, or until the claim's `valid_for` with room for clock drift (6.2) has passed since the old node's last heartbeat. This applies to every move: a rebalance on a join or a leave as much as a node it has not heard from. Today it gives the partition to the new node at once. That also changes two other things: its staleness is measured on a monotonic clock, not the wall clock; and after a restart it waits before taking partitions from nodes it has not heard from yet, instead of giving them all to the first node.

### 2.4 Why not ask the broker to write to local disk itself

The broker could keep its own write-ahead log on NVMe. That would duplicate tierstore's outbox: lanes, group commit, the copier, back-pressure, loss reports and hand-over (ack-levels.md sections 6 to 9). And it would be specific to the broker. tierstore already sits between komira's processes and the store (`docs/design/storage_stack.md`, the L0 layer), and the claim primitive serves any application with one writer per prefix, such as a node's own shuffle and spill blocks.

## 3. Who decides ownership

### 3.1 The options, judged by what the broker needs

| Option | What tierstore does | For the broker | Verdict |
|---|---|---|---|
| (a) Static claims in each node's configuration (ack-levels.md 4.3 before this page) | a create-only claim per prefix at start | Partitions move at run time, at every join, leave, death and coordinator restart. A static prefix per node cannot follow them. | refused: the problem this page exists to solve |
| (b) tierstore decides ownership itself: 16,384 hash slots, an assigner elected by a lease, leases on the LAN, and forwarding (the draft before this one) | elects, assigns, routes and fails over | It would be a **second** assignment beside the coordinator's, with its own owner per key. A partition's segments could be owned by a node other than its leader, so every segment write would be forwarded, and the two failovers would race. | refused: it duplicates the coordinator and fights it |
| **(c) The application claims a prefix at a generation, and tierstore fences older generations** | saves the claim by a conditional write, gates write-behind on it, and fences copies by generation | The coordinator's generation is passed through unchanged. The leader writes its own partition's segments locally, with no forward. Failover is the coordinator's, on its existing heartbeat. | **recommended** |
| (d) An external lock service (etcd, ZooKeeper) | locks per prefix | a service the user must run, for what the coordinator already does | refused |

### 3.2 What happens to the draft before this one

Its slots, assigner, heartbeats and forwarding were built to decide ownership inside tierstore for applications that have no coordinator. The broker has one. So does any application that needs one writer per partition and fails over: it needs a coordinator anyway, to route its clients. So (b) has no user that (c) does not serve better. It is not built.

Two of its parts are kept:
- **the fence by generation** in object metadata, with compare-and-set (5.2);
- **owner reads** over a signed peer channel (section 9).

An application with no coordinator and one writer per node, such as a node's own spill prefix, claims with `generation = "next"` (4.2) and needs nothing more, as long as the prefix is per-node by construction (4.2).

## 4. The primitive

### 4.1 Claimable prefixes

A policy opens a prefix to write-behind with `writers = "node"` (ack-levels.md 4.3) and names `claim_segments = k`. A **claimable prefix** is the policy's prefix plus exactly `k` more path segments. Every key with more than `k` segments below the policy's prefix has exactly one, so two claims never nest, and a claim is one object, with no listing. A key with `k` segments or fewer has none: it can never be claimed, and a put of it is written through at `hot`.

For the broker: a policy on `<cluster>/topics/` with `claim_segments = 2` makes `<cluster>/topics/<topic>/<partition>/` claimable. A claim covers that partition's `segments/`. The manifest under `<cluster>/_meta/` has no policy with `writers`, so it is written through as today.

The checks at load (B20):
- `claim_segments` is at least 1;
- a policy with `writers = "node"` and an `order` group needs every policy of the group to use the same `claim_segments`;
- a policy with `writers = "node"` needs `claim_segments`, and the node an outbox with a `state_prefix` (as built in slice C4, which enables `writers = "node"`).

An order group's barrier waits only for records of its own claimable prefix, since only that prefix's records are on one node (ack-levels.md 5.2). Slice C1 does not narrow it yet: a barrier still waits for every record of its group on the node, which is the same while one node holds every claim of a group.

As built in slice C1, a key's claimable prefix also needs each of its `k` segments to be non-empty (`a//b` has none), and `claim_segments` may be given on a policy without `writers`, so that every policy of a group can name it; it has no effect there.

### 4.2 Claim, renew, release

The calls go to the node's own front, under `/_tierstore/v1/`, signed like any S3 request. Slice C1 answers them only to the node's full key, as the outbox's operator calls are (`403` to another key); a scoped key allowed to write the prefix is not enough yet. `tierstore outbox claim`, `renew` and `release` do the same from the command line.

- **`POST claim`** `{"prefix": P, "generation": G, "valid_for_ms": D}`, where `G` is an integer or `"next"`. The node reads `<state_prefix>claims/<sha256 of P>`:
  - **absent, or a lower generation**: it writes the claim with `If-None-Match: *`, or `If-Match` on the tag it read. The claim holds `{"prefix", "generation", "node", "peer"}`, with `"earlier"` carried forward (4.4). On `412` (or the object gone under an `If-Match`) it reads again and decides again, at most 8 times, then `503`. On success it answers `200` with the generation. The claims of one node are made one at a time.
  - **the same generation and this node**: a renewal (below).
  - **the same generation and another node, or a higher generation**: `409 Conflict`, naming the stored generation and node. Nothing changes.
  - **`"next"`**: one more than the stored generation, or 1. Two nodes that both claim `"next"` each get a claim, and the earlier one is not told, so `"next"` is only for a prefix that is per-node by construction, such as one that names the node. A generation given as a number is at least 1, since an object without one counts as 0 (5.2).
  - **the same generation, this node, and not held in memory** (after a restart of the process without a hand-over, or after a `release`): granted with the one `GET` and no write, and a fresh deadline.
- **Renewal**: a claim at the generation this node already holds is answered **from memory**, with no request to the upstream; so is `POST claim/renew` `{"prefix": P, "generation": G, "valid_for_ms": D}`, which is `409 NotClaimed` when the node does not hold `G` live (a lapsed claim is claimed again, with one `GET`). It resets the claim's local deadline to `now + D`, on the node's own clock. The application renews from its own heartbeat: the broker node renews on each coordinator reply that keeps the partition. It passes as `D` the claim's length less the time since it **sent** that heartbeat, so the deadline never runs past what the coordinator believes.
- **`POST claim/release`** `{"prefix": P, "generation": G}`: the node stops answering at `page` and `disk` under P at once, and answers `200` with the count of its unpassed records of P. Its records keep being copied (5.1), and it removes itself from `"earlier"` when they have all passed (4.4; slice C2). A release of a claim the node does not hold is answered the same; one of another generation than it holds is `409`. It makes no request to the upstream.

A node **answers a put at `page` or `disk` under P only while** it holds a claim on P whose local deadline has not passed. Acceptance is at the moment of the record's trailer, as in ack-levels.md 6.1: a trailer that finds the deadline passed ends the record `void`. The client gets the next level up (`hot`): the node writes the body through, read back once from the lane it was streamed into, so nothing is held whole in memory (B16). If that fails, the client gets the store's error (`503` when the store is unavailable). A put whose headers arrive with no valid claim is streamed straight through. A delete is gated the same way: a void delete record is followed by a delete through. Each record carries the claim's generation (slice C3).

A put under P on a node **without a valid claim** is written through and answered at `hot`. That is ack-levels.md 1.2: a level is a floor, and the answer names the level reached. Nothing is refused, so a misrouted write costs latency, not an error. Such a write, and the write-through of a void record, wait at their barrier first, as a write at `hot` does (ack-levels.md 5.2), so neither goes around a record of the node not yet copied. Each is counted in `tierstore_outbox_written_through_total{reason="unclaimed"}`.

The clock counts suspended time (`CLOCK_BOOTTIME`), so a node that wakes from a suspension finds its claims expired. On macOS, which has no `CLOCK_BOOTTIME`, it is `CLOCK_MONOTONIC`, which there counts sleep too. The clock is the machine's, so a hand-over of the cache lock passes the live claims to the next process with their deadlines unchanged, before its `written`; a process that starts again without a hand-over holds none, and claims again with one `GET`. A node keeps at most 65,536 claims in memory; past that it drops lapsed and released ones, and a claim with no room is `503`.

### 4.3 What an application must do

- Claim with a generation that only rises per prefix. The coordinator's lease generation does.
- Renew before `valid_for` runs out while the node should own the prefix, and release when it should not.
- **Raise the generation only after** the old owner released, or after the old owner's last renewal could have run out: `valid_for·(1 + 2ρ) + margin` since the coordinator last heard from the old node, on the coordinator's monotonic clock, where `ρ` bounds the rate difference of two clocks. With `valid_for` = 10 s, `ρ` = 1% and a 2 s margin, that is 12.2 s, inside the broker's 15 s stale threshold (inferred).

tierstore cannot check the last rule, because renewals are local, and that is what makes them free. If an application breaks it, two nodes can answer write-behind puts of one prefix for a while. Then the upstream still keeps only the higher generation's overwrites (5.2), and create-only keys keep their own guarantee (5.1). The tests of section 12 say which.

### 4.4 The claim object, and earlier claimants

`<state_prefix>claims/<sha256 of the prefix>` is JSON:
- `format`: 1;
- `prefix`, `generation`, `node` (the node's id: 32 lowercase hexadecimal digits generated into `<outbox.path>/node` at the first start of a node whose outbox has a `state_prefix`, and read from there at every start after; slice C2), and `peer` (its peer address);
- `earlier`: a list of `{generation, node, peer}` for earlier claimants that may still hold unpassed records of the prefix.

A claim at a higher generation by another node moves the current claimant into `earlier`, at its generation and peer; the claiming node is never in its own `earlier`, so a node that claims again leaves it. A node is listed once: an entry of the claimant already there takes the newer generation and peer, and keeps its other fields.

A node removes itself from `earlier` with `If-Match` once it no longer holds its claim live (released, or lapsed) and its records of the prefix have all passed. The release itself makes no request (4.2): the node looks at what it owes after the release, after a claim refused over an object that lists it, and every `report_interval`. When its records have passed it reads the object:
- an object that still names its own claim at its generation means no node has claimed since, and the next claim will list it. It reads again after `report_interval`, then after twice that, up to 64 times it, until another claim has been written. In a planned move the old node usually drains before the new one claims, so this is the common path.
- an object that lists it is written without its entry, reading again on a `412`, at most 8 times; a store that fails is tried again after `report_interval`.
- no object, an object that does not read, one of a lower generation, or one that does not list it: nothing to do.

A node that learns from a claim object that its claim has gone does the same. In slice C2 that is a claim refused `409` over an object that lists the node, after which a node that holds nothing in memory (started again without a hand-over) owes the drain of the generation `earlier` names. Slice C3 adds the other two ways of 5.3: a record fenced by a `HEAD` makes the drain of the record's generation owed, and the read of the claim object at the first copy after the claim lapsed does what a refused claim does with an object that lists the node. A fenced record counts among the node's records of the prefix that have not passed until `tierstore outbox drop` drops it, so a node with one stays listed until then. What a node owes is kept in memory with its claims (at most 65,536, 4.2): a hand-over passes on only the live claims, and a node started again without one forgets what its released and lapsed claims owed. Such a node stays listed until it claims the prefix again, learns from a refused claim, or `tierstore outbox lost` names it.

At most `earlier_max` (8, configurable from 1 to 64) entries are kept. A claim that would add an entry past it is `409 EarlierFull`, naming the nodes listed, until older entries leave; a claim over a list a node with a higher `earlier_max` left longer, that adds no entry, is not refused. A lost node stays in `earlier` until `tierstore outbox lost <node>` removes it: the node the verb calls lists `<state_prefix>claims/` and writes each object that lists the lost node without it, with `If-Match`. Unreadable objects are left as they are and counted, and the verb refuses the id of the node it calls. The list is what a reader asks (section 9), and what a returning node reads to learn that its claim has gone (5.3). Unknown fields are kept (B8), in the object and in each entry, and an entry that names no node is kept as it is.

## 5. Fencing

### 5.1 Create-only records are copied whatever their generation

A create-only record is copied with `If-None-Match: *`. It can only fill an absent key. A `412` is checked by size and SHA-256 (ack-levels.md 7.4): the same bytes mean it passed, and other bytes are a conflict, kept and named. A lower generation can therefore never replace anything, so a create-only record is **copied even after the node lost its claim**. That includes a node that comes back after its partition moved.

For the broker this is required, not merely allowed. A segment the old owner committed in the manifest before it lost the partition is referenced data. Fencing it would lose a committed range for nothing.

The one residual: a key the newer history **deleted** while the old record was not yet copied comes back when the copy lands. For the broker that needs retention or the log cleaner to delete a segment that has not been copied yet. Both delete committed segments by key: retention those older than the log start, the cleaner a compacted original after its grace. Both act far later than `max_age` unless the writer was away. If it happens, the key comes back as an unreferenced object, like the orphans of komira-ai/komira#488, and no reader sees it. It is named in the tests.

As built in slice C3, a create-only record of a claim's generation `G` is sent with `put_stream_generation` under `If-None-Match: *`, which keeps `G` as the object's metadata. It sends no `HEAD` and is not fenced, whatever the node's claim; an answer that the key has an object is judged by size and SHA-256 as above.

### 5.2 Overwrites and deletes are fenced by generation

The broker does not use these. They are kept from the earlier draft for the generic primitive. A plain put or a delete record is copied as a compare-and-set:

- Every object a claimant writes upstream under a claimed prefix, by a copy or by a write-through at `hot`, carries `x-amz-meta-tierstore-generation: <G>`, and every such plain put or delete is the compare-and-set below. An object without the field counts as generation 0. The S3 front leaves the field out of its answers.
- A write under a claimed prefix from a node without a claim (a cleaner's or retention's job) carries no generation. A lower generation's overwrite copied after it may replace it. That is a named residual. The broker does not meet it, because its overwrites (the cleaner's) are of keys no claimant overwrites.
- The node sends `HEAD` of the key:
  - if it shows a higher generation, the record is **fenced**: not sent, kept and named (5.3);
  - otherwise the node sends `PUT` with `If-Match` on the tag it saw, or `If-None-Match: *` if the key was absent, or `DELETE` with `If-Match`.
- `412`, `404` or `409` on that write means the key changed since the `HEAD`. The node sends `HEAD` again.

So a lower generation's write never replaces a higher generation's object, whatever the timing.

The exception is the same as in 5.1: if the higher generation deleted the key, nothing is left to compare. Closing it would need a delete to leave a marker, which would change what a listing shows.

A second exception: the tag names the bytes, not the write (S3's tag of a whole put is the MD5 of its bytes, the memory backend's a hash of them). If a higher generation rewrites the key with the very bytes a lower generation's `HEAD` saw, the tag is unchanged, and the lower generation's conditional put or delete still matches it. That is a named residual. Closing it would need object versions, which not every upstream offers.

What the upstream must offer: `If-Match` and `If-None-Match` on `PUT`, `If-Match` on `DELETE`, and user metadata. Amazon S3 offers all of these (AWS conditional-write and conditional-delete guides). The S3 backend sends a conditional `DELETE` only with the tier's `conditional_delete` set (`crates/tierstore/src/s3/conditional.rs`). The two-tier proxy refuses `If-Match` on `PUT` (`crates/tierstore/src/tiered.rs`, `Proxy::put_if_match`). A node checks this once, at start, and refuses a policy with `writers = "node"` whose upstream lacks the conditions, naming them. The claim objects need `If-Match` on `PUT` in every case, so the two-tier proxy cannot serve `writers = "node"` until it offers it (Q7).

As built in slice C3:
- The `HEAD` of a copy goes to the raw upstream, not to a cache in front of it, which could answer from its own copy without the generation. An object whose metadata does not parse as a number counts as generation 0.
- A copy takes up to 8 rounds of `HEAD` and write. A round whose write answers `412`, `404` or `409` (or `AlreadyExists` for a put of an absent key) goes on to the next, and a copy that has no end after 8 rounds is retried later, with the usual backoff. A delete whose `HEAD` finds the key absent has nothing to delete and has passed. A record of generation 0 is copied as before, with no `HEAD`.
- The S3 backend sends `DELETE` with `If-Match` only with the tier's `conditional_delete`, so the start probe asks the backend whether it deletes conditionally, and then sends a `DELETE` naming another tag, which must be refused and leave the object.
- The probe is one object, `<state_prefix>probe/<node>` (the node's id, or a fresh nonce at a first start, so that the probe makes nothing in the outbox directory), deleted when the probe ends. It runs when the outbox opens, over the store of the claim objects, for any open prefix with `claim_segments`. It checks in turn the claim objects' own calls (a create-only `PUT`, and `If-Match` on `PUT` naming another tag, refused), a create-only put of a generation (refused over an object), a put of a generation on a tag and a `HEAD` that gives the generation back, and the conditional `DELETE`. The two-tier proxy refuses `If-Match` on `PUT`, and has no put of a generation, so its probe names `If-Match` on `PUT`.
- A claimant's write-through at `hot`, `cold` or no level carries the generation too. A create-only put is sent with `If-None-Match: *`. A plain put sends one `HEAD` of the raw upstream and one conditional put; it is answered `503 SlowDown` when the `HEAD` shows a higher generation (the claim then ends, as in 5.3) or the key changed before the put, since its body has been streamed once and cannot be sent twice. A swap (a put with the client's `If-Match`) sends the same `HEAD` and is answered `503 SlowDown` on a higher generation; otherwise its put carries the client's tag, and a key that changed is answered as any swap is, `412` or `404`. A delete, single or in a bulk delete, takes up to 8 rounds as a copy does, and is answered `503 SlowDown` when a higher generation is there or the 8 rounds do not end.
- A presigned put, a multipart upload and a copy inside the store by a claimant carry no generation: the same residual as a write of a node without a claim. A copy inside the store keeps the metadata of its source.
- The S3 front leaves the field out of its answers, and a void record's write-through, which has no live claim, carries none.

Cost: one `HEAD` per copied overwrite or delete. Create-only copies (every broker segment) pay none beyond ack-levels.md's.

### 5.3 What the old owner keeps

A node learns that its claim was superseded in one of three ways:
- a `409` on a claim call (a renewal is answered from memory and cannot tell it);
- a `HEAD` showing a higher generation;
- at its first copy after its claim lapsed, when it reads the claim object once.

As built in slice C3, the node's claim for that prefix then ends at once, whichever way it learned: it answers no write at `page` or `disk` under the prefix (such a write is answered `hot` by write-through), a renewal is answered `NotClaimed`, and `GET /_tierstore/v1/claims/<prefix>` shows `superseded` with the higher generation. A claim object read at the first copy after a lapse is read once for that lapse, and a failed read is not repeated for it. A later claim of a higher generation replaces the entry as usual.

Its **fenced** records (overwrites and deletes of a lower generation only) are kept on disk, never copied and never served. They are named in its report and counted in `tierstore_outbox_lost_records_total{why="fenced"}`. `tierstore outbox list --fenced` shows them, and `outbox drop` drops them.

As built in slice C3, a fenced record stays in the outbox and in the index, which skips it, so the floor stays below it: a restart replays it and the copier fences it again, which the node counts again and does not name again. It does not hold back the records of its key or its order group behind it. `drop` passes it out without counting it a second time, since the fence counted it. A key whose records are all fenced reads as if the node had no record. This is Kafka's rule for a leader that failed with `acks=1`: a write acknowledged by one node is lost with that node's authority.

## 6. Failover

### 6.1 The timeline

When the owner N of prefix P dies, or is cut off from its coordinator:

1. N's application stops renewing. N answers nothing at `page` or `disk` under P once `valid_for` has passed since its last renewal, measured on N's clock.
2. The application's coordinator declares N stale. In the broker this happens at 15 s, when some node next heartbeats (inferred: the coordinator has no timers of its own, `broker_coordinator_service.mojo`). It raises P's generation and gives P to M.
3. M learns this from its next heartbeat reply, within 5 s in the broker, and calls `claim(P, G + 1)`. tierstore answers after one `GET` and one conditional `PUT` of the claim object: tens of milliseconds on S3 Standard (estimate).

So in the broker, a dead owner's prefix is claimed again **about 20 s** after its last heartbeat, and **at most about 25 s**: 15 s, plus up to 5 s until some node heartbeats and the coordinator scans, plus up to 5 s until M's next reply (inferred from the 15 s threshold and the 5 s cadence; the coordinator has no timers). tierstore adds one conditional write to that. N stopped answering at `valid_for` = 10 s, before M began (4.3).

### 6.2 What tierstore needs from the application's clocks

- The deadline on N runs on N's `CLOCK_BOOTTIME`. The application on N passes a `valid_for` counted from when it **sent** the heartbeat that justified it. Then N's deadline never ends later than the coordinator believes, up to clock rate drift.
- The coordinator must count staleness on a monotonic clock, not the wall clock. A step of the wall clock could otherwise declare N stale early. That is a change to komira's coordinator (2.3, item 4).
- No time is compared across machines.

### 6.3 Partitions

- **N cut off from its coordinator but not from the store.** N stops answering at `valid_for`. Its records keep copying, and a create-only record lands even after M claims (5.1). Its local clients get `hot` answers by write-through, which is slower but still answered.
- **N cut off from the store but not from its coordinator.** N keeps its claim and answers at `disk` while its outbox has room, then back-pressure ends in write-through and then `503` (ack-levels.md 7.3).
- **The coordinator down.** Nothing moves. Owners keep renewing only if their application renews without a heartbeat reply, and the broker should not. So N's claim lapses after `valid_for`, and N answers by write-through. That is the cost of not trusting a lease nobody renewed. Q2 asks whether the broker should instead let a node keep renewing for a while without its coordinator.

## 7. Moves

A planned move of P from N to M:

1. The application calls `release(P, G)` on N. N stops answering at `page` and `disk` under P. In the broker, N's node calls it when a heartbeat reply no longer gives it P, and its next heartbeat no longer reports P.
2. The application raises the generation and calls `claim(P, G + 1)` on M. M answers at once. In the broker, the coordinator gives P to M only after N's heartbeat stopped reporting it, or after the wait of 4.3 (2.3, item 4).

For create-only keys there is **no drain**. M writes new keys, and N's records keep copying in the background (5.1). A segment N wrote stays readable from N through the earlier list (section 9).

For overwrite workloads, the application can wait for N's records to pass before it moves P. `release` answers with the count of N's unpassed records of P (4.2), and `GET /_tierstore/v1/claims/<prefix>` gives the count on N, with the state of N's claim (`held`, `lapsed`, `released` or `none`) and its generation. Otherwise N's overwrites that M has superseded are fenced (5.2; slice C3).

A move costs about four requests to the store:
- the claim: one `GET` and one conditional `PUT`;
- when N has drained: one `GET` and one `PUT` to remove N from `earlier`.

When N drains before M claims, which is usual for a planned move, N's first `GET` finds its own claim still stored. It reads again after `report_interval`, doubling up to 64 times it, until M's claim lists it (4.4). That adds one `GET` for each wait before M's claim.

## 8. Routing

tierstore does not route. The application sends each write to the node that holds the claim. A Kafka client follows the leader in the routing map, and the broker answers `NOT_LEADER_OR_FOLLOWER` elsewhere. A put under a claimed prefix on any other node is written through and answered at `hot` (4.2). Nothing is forwarded, so tierstore needs no table of owners on the write path.

Writes of other jobs under a claimed prefix (the broker's retention deletes, the log cleaner's rewritten segments) come from whichever node runs them. They go through at `hot` as today. Section 5.1 names the one interaction with uncopied records.

## 9. Reads of keys not yet copied

A `GET` or `HEAD` that **misses** in the cache and the upstream, for a key under a claimed prefix, asks the claimants:
1. The node reads the claim object, and keeps it for `claim_cache` (1 s) per prefix.
2. It asks the current claimant and the earlier ones (at most `earlier_max`, 4.4) over the peer channel, all at once, with a limit of `peer_read_wait` (1 s).
3. A claimant answers from its outbox (a live record, or a tombstone as `404`) or says it has none.
4. If none has the key, the answer is the upstream's `404`.

For the broker, a reader that finds a chunk naming a segment not yet copied gets the segment from its writer while the writer is up. The reader is any consumer reading through tierstore on any node. Hits pay nothing extra, because a broker segment never changes once written, so an upstream or cache hit is always right. A claim object kept for `claim_cache` may not yet name a claimant that claimed within the last second, so a read can miss that claimant's segment for up to 1 s; the broker retries a missing segment anyway (2.3).

For an overwrite workload, a non-claimant may serve the upstream's older version until the copy lands, as ack-levels.md 8.2 says for every other node. Q3 asks whether to ask the claimant first for such prefixes.

A **listing** under a claimed prefix merges only the upstream and this node's own outbox. The broker lists manifest chunks, not segments, so it is not affected. The log cleaner finds its work through marker objects, not a listing of `segments/`, and deletes by key; 5.1 names what that means for an uncopied segment.

The **peer channel** is HTTP on `peer_listen`, under `/_tierstore/v1/peer/`, signed with `peer_key_file` from the node's secret key file (S1). A request without that signature is `403`. Someone with the key can read any uncopied key of a claimed prefix, as an S3 client with a read key can read the upstream. The claimants' addresses come from the claim object in the upstream, which takes the upstream's credentials to change, and never from a peer.

As built in slice C4, a miss is handled in the read path of the front, for a key under a prefix open to write-behind with `claim_segments`, on a node whose outbox has a `state_prefix` and a `peer_key_file`; with no `peer_key_file` the node asks no one and counts nothing.
- The claim object of the key's claimable prefix is read from the upstream and kept for `claim_cache` by the outbox's clock, at most 65,536 prefixes (as the claims, 4.2); an absent object is kept as absent for the same time. When the cache is full, expired entries go first, then the oldest. A read that fails is not kept: the miss is the upstream's `404` and counts `unreachable`.
- The claimants are ranked: the current one is rank 0, then the earlier ones in list order, at most `earlier_max` of them. This node's own id, and entries with no peer address, are skipped. All are asked at once, each over its own connection, with a `GET` or a `HEAD` as the client asked and the client's `Range` passed on, signed with the peer key.
- A record or a tombstone at rank r decides as soon as every lower rank has answered that it has none (or has failed). All asks share one deadline, `peer_read_wait`; at the deadline the best-ranked record or tombstone among the answers that came decides, and with none the read is the upstream's `404`. Answers not chosen are dropped and their connections closed.
- A chosen record is answered as the front answers a record, with its status (`200` or `206`), `content-length`, `etag`, `last-modified`, `content-range`, `x-tierstore-ack`, the request's conditions and response overrides, and the body streamed through, never held whole. A tombstone is `404` from the reading node, as `NoSuchKey`.
- The peer channel answers only from the outbox of the process that holds the cache lock: a process that does not hold it (read-only, handed over, or whose lock was lost) answers `503` with `retry-after: 1`. The listener is bound by the process that holds the cache lock, with `SO_REUSEPORT`, and is closed at a hand-over, so the process that takes the lock can bind the same address while the one before still holds it. Any other path or method is `400`.
- `tierstore_peer_reads_total{outcome}` counts each handled miss once, as `record`, `tombstone`, `none` (every claimant answered and none had the key, or there were no claimants) or `unreachable` (none had it and one did not answer in time, or the claim object did not read).

## 10. Prior art, judged by what the broker needs

| System | How it gives one writer | What the broker takes from it |
|---|---|---|
| **Kafka** (KRaft) | A controller assigns partition leaders. Brokers heartbeat every 2 s and expire after 9 s (`broker.heartbeat.interval.ms`, `broker.session.timeout.ms`, Kafka 4.1; third-party). A leader epoch is on every batch (KIP-101, KIP-279). A non-leader answers `NOT_LEADER_OR_FOLLOWER` with the new leader (KIP-951). With `acks=1`, a dead leader's unreplicated tail is truncated. | komira's coordinator is this controller, and its lease generation is the leader epoch. Write-behind of segments is exactly `acks=1`, so its loss is Kafka's (2.3). Routing stays the client's, as in Kafka (section 8). |
| **Bigtable / HBase** | One master assigns tablets. Servers hold a Chubby lock with a 12 s session; HBase's ZooKeeper session is 90 s by default (third-party). The Bigtable paper says a master-issued lease "reduced availability significantly". | One assigner per resource, which is the coordinator. The paper's lesson is that a lapse should degrade service, not stop it: a lapsed claim falls back to write-through (6.3). |
| **Dynamo / Cassandra** | Consistent hashing with no single owner, and last-write-wins. Cassandra's CEP-21 moved ownership into transactional metadata, because gossip views disagreed. | Nothing for single ownership. CEP-21's lesson, one authoritative record of ownership, is why tierstore follows the coordinator's record and does not keep a second one (3.1 (b)). |
| **FoundationDB** | Each recovery starts a generation that locks out the old one. Median recovery is 3.08 s (FDB paper; third-party). | Generations that only rise, with the old one unable to commit. The broker's manifest fence is meant to do this, and the code admits a window (section 1). tierstore's fence covers only what tierstore writes (5.2). |
| **SlateDB** | One writer per database. Each start raises `writer_epoch` by compare-and-set, and a write of a lower epoch collides and fails. | The generation in object metadata, and compare-and-set as the arbiter (5.2). |
| **WarpStream** | Stateless agents write files to the object store, and a metadata service sequences the commits. That is komira's broker shape: a segment and then a manifest append. Its latency is the object store's. | Closest to the broker. Its answer for lower latency is a faster object store (S3 Express One Zone, from its documentation; not re-read for this page), not local disk. That is the alternative to write-behind that Q1 weighs: Express cuts the upload time with no `acks=1` loss. |
| **Neon** | A controller raises a tenant's generation, and the generation is in every object's name. | Unique names that no other writer can collide with. Broker segments already have them, which is why their copies need no fence (5.1). |
| **Leases on S3 conditional writes** (Morling; Kleppmann) | A lease object taken with `If-None-Match` and renewed with `If-Match`. Checking a lease is not a fence, because a pause can follow the check, so the store must refuse a stale token. | The claim object is such a record, written only on a change of generation, not renewed in the store (cost, section 11). The store refuses stale writes (5.2), and a lease check is not trusted alone. |

## 11. Cost at 1,000 nodes

List prices for us-east-1 come from the AWS S3 pricing page. On S3 Standard: `PUT` $0.005 and `GET` $0.0004 per 1,000. On Express One Zone: `PUT` $0.00113 and `GET` $0.00003 per 1,000, the figures after AWS's last price reduction for it, per its post on that reduction.

| What | Requests | S3 Standard | Express One Zone |
|---|---|---|---|
| Renewals | **none**: local (4.2) | $0 | $0 |
| One move or failover of one prefix | about 2 `GET` + 2 `PUT` (7) | $0.0000108 | $0.0000023 |
| A coordinator restart that moves 10,000 partitions (estimate of a large cluster's partition count) | about 40,000 | about $0.11 | about $0.02 |
| Reads that miss: one claim-object `GET` per prefix per `claim_cache` | at most 1 per second per prefix read during a miss | under $0.0015 an hour per prefix | negligible |
| For comparison: the draft before this one (in this pull request's first commit), an assigner's lease | 0.5 `PUT`/s | $6.48 a month | $1.46 a month |
| For comparison: one lease object per prefix renewed in the store, 10,000 prefixes, 20 s lease renewed every 6.7 s | about 1,500 `PUT`/s | $19,440 a month | $4,393 a month |

All rows are inferred from the list prices and the counts shown; a month is 2,592,000 s.

Ownership costs nothing while nothing moves. The largest standing cost is ack-levels.md's loss reports: $1,296 a month on S3 Standard from 1,000 busy nodes every 10 s. ack-levels.md now writes a report only when it changed (14.1).

Owner reads cross the LAN only on a miss. Between availability zones that traffic costs $0.01 a GB each way (list price, AWS EC2 data transfer; not re-read for this page), so a broker that reads its tail from other zones pays for it. No write is forwarded, so writes add no transfer.

## 12. Tests that fail first, by rule

These are Rust tests in the crates their slice touches. Nodes are in-process over `FakeS3` (`crates/objstore-s3/src/s3/fake.rs`) or `MemoryBackend`. Each node has its own `Mono` clock (`crates/tierstore/src/clock.rs`), moved only by `advance()`. A fault layer can hold, cut or release any call on an explicit step. The application is a fake that calls `claim`, `renew` and `release`. No test uses the network beyond loopback with port 0, and no test races a real timeout (T10).

### 12.1 By rule

| Test | Rule | Asserts |
|---|---|---|
| `a_claimable_prefix_is_the_policy_prefix_and_k_segments` | 4.1 | each key maps to exactly one claimable prefix; a claim of any other prefix is `400` |
| `claim_segments_rules_are_checked_at_load` | 4.1 | `claim_segments = 0`, and two values in one order group, are refused, naming the policies |
| `a_claim_takes_only_a_higher_generation` | 4.2 | absent: `200`; a higher one: `200`; the same generation on another node, or a lower one: `409` naming the stored one; the claim object is unchanged by a refusal |
| `two_claims_of_one_generation_race_and_one_wins` | 4.2 | two nodes claim `G` at once; one gets `200` and the other `409`, after its `412` and a second read |
| `claim_next_takes_one_more_than_the_stored_generation` | 4.2 | `"next"` on an absent claim gives 1, and on 7 gives 8 |
| `a_renewal_makes_no_request_to_the_upstream` | 4.2 | the fake upstream counts no request on renewal |
| `no_page_or_disk_answer_without_a_live_claim` | 4.2 | before a claim, after `valid_for` with no renewal, and after `release`, a put asking `disk` is answered `hot` by write-through |
| `a_trailer_after_the_deadline_is_void_and_written_through` | 4.2 | the clock steps past the deadline between body and trailer: the record is void, and the answer is `hot` |
| `a_key_with_too_few_segments_is_never_claimed` | 4.1 | a key with `k` segments below the policy's prefix is written through at `hot` |
| `a_restarted_node_reclaims_its_stored_generation_with_no_write` | 4.2 | after a restart without hand-over, a claim at the stored generation by the stored node is granted after one `GET` and no `PUT` |
| `claim_next_twice_on_two_nodes_gives_both_a_claim` | 4.2 | the documented limit of `"next"`; a numeric generation 0 is `400` |
| `a_void_body_is_written_through_from_its_lane` | 4.2, B16 | the write-through reads the lane once; the body is never held whole |
| `earlier_is_bounded_and_drained` | 4.4 | a release with nothing unpassed removes the node; a claim past `earlier_max` is `409`; a node re-claiming is not listed in `earlier` |
| `each_record_carries_its_claims_generation` | 4.2, 13 | a put, a create-only put and a delete under a claim at 7 read back from a lane replay and from the index with 7; a record of a key under no open prefix reads 0 |
| `a_suspended_node_finds_its_claim_expired` | 4.2 | the boottime clock advances while the monotonic one does not; the claim has lapsed |
| `a_create_only_record_is_copied_after_its_claim_moved` | 5.1 | N writes a segment at `disk`, M claims `G + 1`, and N's copy lands |
| `a_returning_node_copies_its_committed_create_only_records` | 5.1 | N stops with records, M claims, N restarts, and every create-only record lands |
| `a_late_create_only_copy_of_a_deleted_key_brings_it_back` | 5.1 | the named residual: M deletes K while N's record of K is uncopied, and N's copy creates K |
| `a_lower_generation_overwrite_never_replaces_a_higher_one` | 5.2 | N's `If-Match` put is held in the store while M copies `G + 1`; on release the calls of N are `HEAD`, the put, and `HEAD` again, the record is fenced as `G + 1`, and the store holds M's bytes at that generation |
| `a_lower_generation_head_after_the_higher_write_sends_nothing` | 5.2 | N's `HEAD` follows M's copy: N's only call on the key is the `HEAD`, and the record is fenced |
| `a_lower_generation_write_that_lands_first_is_replaced` | 5.2 | M's `HEAD` shows `G`, and M's copy replaces it |
| `a_late_delete_of_a_lower_generation_deletes_nothing_newer` | 5.2 | as above, for `DELETE` with `If-Match`: its calls are `HEAD`, the delete, and `HEAD` again, the record is fenced, and M's object stays |
| `the_generation_metadata_is_written_and_not_shown` | 5.2 | a claimant's copy and write-through leave the generation on the upstream object; a `HEAD` and a `GET` through the S3 front show no header of it; an object without it is replaced by a copy at generation 1 |
| `an_upstream_without_the_conditions_refuses_the_policy_at_start` | 5.2 | over a store that fails each condition in turn, the probe names exactly that condition (`If-Match` on `PUT`, `If-None-Match` on `PUT`, the generation metadata, `If-Match` on `DELETE`) and leaves no probe object; opening the outbox over such a store fails and attaches none; over the two-tier proxy, which refuses `If-Match` on `PUT`, it names that condition, for the claim objects |
| `a_claimants_write_through_carries_the_generation_and_is_fenced` | 5.2 | M claims `G + 1` while N's copier `HEAD` is held, and M's `hot` plain put carries `G + 1`; on release N's record is fenced as `G` below `G + 1`, stays unpassed and unserved, and the upstream keeps M's bytes |
| `a_write_by_a_node_without_a_claim_can_be_replaced_by_a_lower_generation` | 5.2 | the named residual: the unclaimed write carries no generation, and N's copy of `G` replaces it |
| `a_create_only_copy_after_a_move_that_finds_other_bytes_is_a_kept_conflict` | 5.1 | the copy is not retried, is named by `outbox list --conflicts`, and the store keeps the other bytes |
| `a_superseded_nodes_fenced_records_are_named` | 5.3 | not copied, not served, named lost as `fenced` and counted once, listed by `outbox list` and `list --fenced`; the claims call shows `superseded`, a renewal is `409`, and a put asking `disk` is answered `hot`; `drop` counts nothing twice and moves the floor |
| `a_release_then_claim_moves_a_prefix_with_no_drain` | 7 | N releases and M claims `G + 1`: M answers at `disk` at once; N's create-only records land later; `earlier` lists N until they have, then not |
| `release_reports_the_unpassed_count` | 7 | the count equals the records of P not passed |
| `a_hand_over_keeps_the_claims_and_their_deadlines` | 14.1 (ack-levels.md 6.5) | the new process answers at `disk` under the claim, and the deadline is the old one's |
| `outbox_lost_removes_the_node_from_earlier` | 4.4 | after the verb, no claim object lists the node |
| `the_claims_call_reports_the_count_on_the_node` | 7 | `GET /_tierstore/v1/claims/<prefix>` gives the unpassed count |
| `a_put_on_a_node_without_the_claim_is_answered_hot` | 8 | no `503`, no forward; the store has the object when the answer comes |
| `a_miss_reads_the_writers_uncopied_record` | 9 | on another node, `GET` and `HEAD` of N's uncopied segment return N's bytes; a tombstone is `404` |
| `a_miss_asks_earlier_claimants_after_the_current_one` | 9 | after a move, N's uncopied segment is served by N through `earlier` |
| `a_miss_asks_claimants_at_once_and_uses_the_cached_claim` | 9 | the claimants are asked in parallel; within `claim_cache` no second `GET` of the claim object is sent |
| `a_miss_whose_claimants_do_not_answer_is_the_upstreams_404` | 9 | after `peer_read_wait` on the stepped clock, `404` |
| `a_peer_call_without_the_peer_key_is_403` | 9 | for a read |
| `a_claim_object_with_fields_of_a_later_release_reads`, `a_lane_record_without_a_generation_reads_as_0` and `a_lane_record_with_a_generation_reads` | 13 | each fixture reads |

### 12.2 The black-box contract

The contract is in `crates/tierstore/tests/ownership_contract.rs`. It drives in-process nodes only through their S3 fronts, the claim calls and `/metricz`, with stepped clocks.

- `two_nodes_never_both_answer_a_write_behind_put_of_one_prefix`. Three nodes and a fake coordinator that follows the rule of 4.3 run under a fixed list of seeds, with each node's clock stepped at its own rate, up to `ρ` = 1% apart. Each seed drives a schedule of create-only and plain puts at `disk`. Between steps, it cuts the links between the coordinator and a node and between a node and the store, kills nodes, and moves prefixes by `release` then `claim`. The test asserts:
  - for each prefix, the `disk` answers, in the order the steps made them, never come from two nodes in one step, and their generations never go back;
  - after every schedule and a flush, the store holds every create-only key answered at `disk`, except where the schedule lost a node for good, and those are named by the outbox report;
  - for each plain key, the store holds the last write of its highest generation, except where the schedule made the exception of 5.2, which the test names.
- `a_coordinator_that_breaks_the_rule_still_leaves_the_store_right`: the same schedules with a fake coordinator that raises the generation without waiting. Two nodes may then answer for one prefix, which the test does not assert against. It asserts the store outcome of the case above.
- `a_dead_owners_prefix_is_claimed_again_within_the_stated_bound`: N dies and its claim lapses at `valid_for`. The fake coordinator raises the generation at its threshold. M's claim is answered after one conditional write, and M answers at `disk`. N gives no `disk` answer after `valid_for` on its clock.

`tierstore-blackbox` gains one case against the released binary, with two nodes and `fake-s3`:
1. node A claims a prefix and writes a segment at `disk`;
2. A releases, and B claims at `G + 1`;
3. a `GET` of the segment on B returns it, from the store or from A;
4. a put at `disk` on A is answered `hot`.

The case waits on the answers and `/metricz`, never on a timer. A failover that needs a claim to run out in real time is tested only in-process, where the clock steps (B9, T10).

### 12.3 Why the list is complete

Each rule of sections 4 to 9 has a row:

- **each answer of `claim`**: absent, higher, same node, same generation on another node, lower, a race, `next`;
- **renewal**: no request;
- **each way a claim ends**: expiry, a void at the trailer, release, suspension;
- **each fate of a record**:
  - create-only after a move, and after a return;
  - the named residual;
  - each ordering of a lower generation's overwrite, and a delete;
  - the metadata, the start probe, fenced records;
- **a move with no drain, and its count**;
- **a put without the claim**;
- **each read path**: current claimant, earlier claimant, none answering, unsigned;
- **each format**.

The contract holds the two promises of section 0: one node answers for a prefix at a time when the application follows 4.3, and a dead owner's prefix is claimed again within the stated bound. The second contract case says what holds when an application does not follow 4.3.

## 13. Configuration, wire, metrics and compatibility (B8)

Everything here is new and additive, and no default comes from a measurement.

| Name | Where | Values and default |
|---|---|---|
| `policy.claim_segments` | config | an integer from 1; required with `writers = "node"` (4.1), checked at load |
| `outbox.state_prefix` | config (ack-levels.md section 9) | required with `writers = "node"` (checked at load); holds `claims/` and the reports |
| `outbox.peer_listen`, `outbox.peer_advertise`, `outbox.peer_key_file` | config | the peer channel (section 9). `peer_key_file` is the path of a key file (an id and a secret, the format of the node's other key files), the same on every node of a cluster (S1). `peer_advertise` defaults to the address `peer_listen` is bound to. `peer_listen` needs `peer_key_file`, and an unspecified IP in `peer_listen` needs `peer_advertise` |
| `outbox.peer_read_wait`, `outbox.claim_cache`, `outbox.earlier_max` | config | `1s`; `1s`; 8 (`earlier_max`: 1 to 64, slice C2) |
| `outbox.node` | config (proposed by ack-levels.md section 9 before) | **dropped**: the id is generated into `<outbox.path>/node` (slice C2). A file that still sets `outbox.node` loads with the one warning of any key a release does not know, and the key is ignored |
| `<outbox.path>/node` | the outbox directory | the node's id, 32 lowercase hexadecimal digits and a newline, written once (to `node.new`, synced, renamed) at the first start of a node whose outbox has a `state_prefix`. A file there that holds no id refuses the start, naming it. A release before slice C2 lists only lane files and the floor, and leaves it |
| `<state_prefix>nodes/<node id>/report/<n>` | in the upstream | the report (ack-levels.md section 9), under the id from slice C2; a release before it wrote under `nodes/unclaimed/` |
| `POST /_tierstore/v1/outbox/lost`, `tierstore outbox lost <node>` | the S3 front, CLI verb | slice C2's part of `outbox lost` (4.4): `{"node"}` answered `{"node", "claims", "unreadable"}`. The keys of the lost node's report that the upstream lacks are slice 8's |
| `409 EarlierFull` | the claim call | 4.4 |
| `/_tierstore/v1/claim`, `/claim/renew`, `/claim/release`, `GET /claims/<prefix>` | the S3 front | 4.2, 7; not `/_tierstore/v1/release`, a call path of earlier releases that stays retired |
| `tierstore outbox claim`, `renew`, `release`, `list --fenced` | CLI verbs | 4.2, 5.3 |
| `<state_prefix>claims/<sha256>` | in the upstream | the claim JSON, format 1 (4.4) |
| the generation in a lane record | lane file | a new optional field of the record header: a u64 after the group, written only when not 0 |
| `x-amz-meta-tierstore-generation` | metadata of each object a claimant writes upstream under a claimed prefix, by a copy or by a write-through | 5.2; not shown by the S3 front |
| `superseded` | a field of the answer of `GET /claims/<prefix>`, present when known | 5.3 |
| `tierstore_claims{state}` | gauge | `held`, `lapsed`, `released_unpassed` |
| `tierstore_claim_answers_total{outcome}` | counter | `granted`, `renewed`, `refused` |
| `tierstore_outbox_written_through_total{reason="unclaimed"}` | a new value of ack-levels.md's counter | 4.2 |
| `tierstore_peer_reads_total{outcome}` | counter | `record`, `tombstone`, `none`, `unreachable` |
| `tierstore_outbox_lost_records_total{why="fenced"}` | a new value of ack-levels.md's counter | 5.3 |

Compatibility:
- **The lane record** gains the generation as an optional header field. Records without it (`crates/tierstore/tests/stored_formats/fixtures/outbox_lane_v1.bin`) read as generation 0, and a record of generation 0 is written with the bytes it had before, so only a record written under a claim differs. A release that predates the field skips it, under the lane format's rule for header bytes after the fields it knows. The new fixture, `outbox_lane_v1_generation.bin`, is described in `docs/stored-formats.md`.
- **The claim object** is JSON whose unknown fields are kept. ack-levels.md's claim object of 4.3 never shipped.
- **Mixed releases.** A node of a release without claims warns about `claim_segments` and `writers` and writes through (ack-levels.md 6.6). The test that runs the previous release on the new configuration is ack-levels.md's `the_previous_release_starts_over_a_config_with_the_new_keys`, whose key list now includes `claim_segments`.
- **The previous release on new data**: `the_previous_release_reads_a_lane_with_generations` runs the last release over an outbox directory whose lane records carry the generation field, and asserts that it replays and copies them as it does records without the field; `the_previous_release_ignores_claim_objects` starts it with claim objects under `state_prefix` and asserts it neither reads nor changes them. **The new release on old data**: `a_lane_record_without_a_generation_reads_as_0` (12.1).
- No released data changes.

## 14. What changes in ack-levels.md and in the slices

### 14.1 In ack-levels.md

- **D4 and 4.3.** `writers = "node"` opens a prefix whose claimable prefixes are owned by the node an application claims them on, at a generation. There are no claims at start and no `outbox.node`. The rest of 4.3 holds: plain puts overwrite, create-only conflicts are checked by bytes, and a live indexed key answers `412`.
- **4.2.** Option (a) is per claim.
- **5.2.** A barrier waits only for its claimable prefix.
- **6.5.** A hand-over keeps the claims: the new process takes over the old one's claims in memory, with their deadlines, under the cache lock.
- **7.1.** Create-only copies need no fence. Overwrites and deletes carry the generation and go out as a compare-and-set.
- **8.2.** A miss under a claimed prefix asks the claimants.
- **Section 9.**
  - The node id is generated.
  - A report is written only when it changed.
  - `outbox lost` removes the node from `earlier` in each claim object.
  - Fenced records are a cause of loss.
- **Section 10.** `why="fenced"` is a new value.
- **12.1 and 12.2.** The claim tests are those of section 12 here.
- **Section 13.** The upstream needs the conditions of 5.2.
- **Sections 14 to 16, and Q1.**

### 14.2 In the slices of ack-levels.md section 16

| ack-levels.md slice | State | Under this design |
|---|---|---|
| 1. Lane files | built (komira-ai/tierstore#736) | changed additively by C3 (built): the generation field |
| 2. The index | built (komira-ai/tierstore#732) | changed additively: the unpassed count per claimable prefix (C1, komira-ai/tierstore#907), and by C3 (built) the generation per record and the `fenced` state |
| 3. The copier | built (komira-ai/tierstore#735) | stays; C3 (built) added the compare-and-set for overwrites and deletes |
| 4. Configuration and headers | built (komira-ai/tierstore#734) | stays; it refused `writers = "node"` until C4, which enables it; C1 added `claim_segments` |
| 5. Write and read paths | built (komira-ai/tierstore#833) | stays |
| 6. Hand-over and the lock | built (komira-ai/tierstore#855) | stays |
| 7. Back-pressure and a failed sync | built (komira-ai/tierstore#856) | stays |
| 8. Reports, losses, verbs | built without the enable (komira-ai/tierstore#900) | the static claims are replaced by C1 to C4; keeps the reports, the losses, `outbox list`, `drop` and `lost`, adds `fenced`; the enable of `writers = "node"` is C4's, not slice 8's |
| 9. Order groups, barriers, flush | built (komira-ai/tierstore#853) | a barrier waits per claimable prefix |
| 10. Measurement | built (komira-ai/tierstore#902) | adds an 8 MiB create-only put at `disk` and at `hot` on S3 Standard and Express One Zone (2.2) |
| 11. `cold` through a two-tier upstream | not queued | stays |

### 14.3 The new slices, in order

| Slice | What | Needs |
|---|---|---|
| **C1. Claims** (built, komira-ai/tierstore#907) | `claim_segments` and its load rules; the claim object and its JSON; `claim`, `renew`, `release` and their verbs; the local deadline on `CLOCK_BOOTTIME`; the gate at the trailer; write-through without a claim | slice 5 |
| **C2. The node id and the earlier list** (built, komira-ai/tierstore#926) | the generated id; `earlier`, and the removal when a node's records have passed; `outbox lost` removing a node | C1 |
| **C3. Generations in records and the fence** (built, komira-ai/tierstore#927) | the lane and index fields; create-only copies at any generation; the compare-and-set for overwrites and deletes; fenced records; the start probe | C1, slice 3 |
| **C4. Owner reads and the contract** (this change) | the enable of `writers = "node"`; the peer channel; a miss asks claimants; the contract tests of 12.2; the `tierstore-blackbox` case | C2, C3 |

C4 enables `writers = "node"`, with its test; slice 8 does not. Until C4, slice 4's refusal kept it off, so nothing a user runs depended on half-built claims. The broker's changes (2.3) are komira's, and they start after slice 10 has measured the gain.

## 15. Decisions

- **Start from the broker.** Its segments may go at `disk`. Its commit, head, sentinel and assignment writes may not, because each decides a race in the store.
- **Ownership follows the application's coordinator**, which already has an authoritative, generation-numbered record of it. tierstore keeps no second one (3.1).
- **One claim object per claimable prefix**, written only when the generation changes. Renewals are local and free (4.2).
- **`claim_segments` fixes claimable prefixes**, so claims never nest and need no listing (4.1).
- **No forwarding.** A put without the claim is written through and answered at `hot`, not refused (4.2, 8).
- **Create-only records are copied whatever their generation**, because a create-only write cannot replace anything, and the broker's committed segments must land (5.1).
- **Overwrites and deletes are fenced by generation in metadata, with compare-and-set**, not by a lease check alone (5.2).
- **No drain on a move of create-only keys.** Earlier claimants stay readable through `earlier` (7, 9).
- **Write-behind of segments is the broker's `acks=1`.** It is a mode the broker names, never its default (2.3).
- **`writers = "node"` keeps its name.** One node owns each claimable prefix at a time.

## 16. Open questions

- **Q1. Is write-behind worth it to the broker, against S3 Express One Zone?** Express One Zone cuts the upload of a segment with no `acks=1` loss. Write-behind cuts more on S3 Standard, but it loses committed ranges with a lost node. **Recommendation**: build C1 to C4 for the generic primitive. Have slice 10 measure an 8 MiB create-only put at `hot` on both store classes and at `disk`. The broker adds its `acks=1`-like mode only if the measured gain over Express is worth the loss.
- **Q2. A coordinator outage.** As proposed, a node whose coordinator is down stops renewing, so after `valid_for` its partitions are written through. **Recommendation**: keep it. The alternative, renewing without the coordinator, lets a node answer after the coordinator, on return, has given its partitions away.
- **Q3. Reads of overwrite workloads from other nodes.** A miss asks the claimant, but a hit in the upstream may be an older version. **Recommendation**: leave it as is until an application with overwrites and readers on other nodes exists. The broker has neither.
- **Q4. Gating the broker's manifest append by the claim.** tierstore could refuse a write-through under a claimed prefix from a node whose claim on it has lapsed. If the broker claims its manifest prefix too, that is a second fence for the window its code admits. **Recommendation**: no for now. It only narrows a window the broker's own design closes with per-generation sub-lineages (`partition_assignment.mojo`), and it would make tierstore refuse writes it accepts today.
- **Q5. Report cost at scale.** **Recommendation**: write a report only when it changed (14.1). Keep 10 s.
- **Q6. The peer channel's transport.** **Recommendation**: signed HTTP now; TLS when a deployment's network needs it.
- **Q7. Configuration C.** The two-tier proxy refuses `If-Match` on `PUT`, which the claim objects need. **Recommendation**: refuse `writers = "node"` over the proxy at start until the proxy offers `If-Match`; the broker's deployments write to S3 directly (configuration A).

## Sources

- komira (public repository): `src/broker/README.md`, `src/broker/broker_core.mojo`, `src/broker/broker_coalescing_produce.mojo`, `src/broker/flush_fence.mojo`, `src/broker/broker_node_state.mojo`, `src/broker/partition_assignment.mojo`, `src/broker/cluster_assignment_store.mojo`, `src/broker/consume_core.mojo`, `src/broker/retention.mojo`, `src/broker_coordinator/README.md`, `src/broker_coordinator/broker_heartbeat_handler.mojo`, `src/broker_coordinator/broker_coordinator_service.mojo`, `src/broker_proto/README.md`, `docs/design/storage_stack.md`; komira-ai/komira#488
- Kafka 4.1 configuration: <https://kafka.apache.org/41/configuration/broker-configs/>, <https://kafka.apache.org/41/configuration/producer-configs/>; KIP-101 <https://cwiki.apache.org/confluence/display/KAFKA/KIP-101+-+Alter+Replication+Protocol+to+use+Leader+Epoch+rather+than+High+Watermark+for+Truncation>; KIP-279 <https://cwiki.apache.org/confluence/display/KAFKA/KIP-279%3A+Fix+log+divergence+between+leader+and+follower+after+fast+leader+fail+over>; KIP-951 <https://cwiki.apache.org/confluence/spaces/KAFKA/pages/263424791/KIP-951+Leader+discovery+optimizations+for+the+client>
- Bigtable: <https://static.googleusercontent.com/media/research.google.com/en//archive/bigtable-osdi06.pdf>; Chubby: <https://www.usenix.org/legacy/event/osdi06/tech/full_papers/burrows/burrows.pdf>; HBase book: <https://hbase.apache.org/book.html>
- Dynamo: <https://www.allthingsdistributed.com/files/amazon-dynamo-sosp2007.pdf>; CEP-21 <https://cwiki.apache.org/confluence/display/CASSANDRA/CEP-21%3A+Transactional+Cluster+Metadata>
- FoundationDB: <https://www.foundationdb.org/files/fdb-paper.pdf>, <https://github.com/apple/foundationdb/blob/main/design/recovery-internals.md>
- SlateDB: <https://github.com/slatedb/slatedb/blob/main/rfcs/0001-manifest.md>; WarpStream: <https://docs.warpstream.com/warpstream/overview/architecture>; Neon generations: <https://raw.githubusercontent.com/neondatabase/neon/main/docs/rfcs/025-generation-numbers.md>
- S3: <https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html>, <https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-deletes.html>, <https://docs.aws.amazon.com/AmazonS3/latest/userguide/optimizing-performance.html>, <https://docs.aws.amazon.com/AmazonS3/latest/userguide/directory-bucket-high-performance.html>, <https://aws.amazon.com/s3/pricing/>, <https://aws.amazon.com/blogs/aws/up-to-85-price-reductions-for-amazon-s3-express-one-zone>
- "Leader Election With S3 Conditional Writes": <https://www.morling.dev/blog/leader-election-with-s3-conditional-writes/>; "How to do distributed locking", on martin.kleppmann.com
