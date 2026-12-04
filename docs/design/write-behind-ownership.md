# Write-behind ownership: which node may answer a put from its own disk, for 1 to 1,000 nodes

Status: **proposed, not built.** No code, format or configuration change comes with this page. It replaces the static claims of [ack-levels.md](ack-levels.md) section 4.3, where each node's configuration names its node and the prefixes it owns. Here the nodes share one configuration, and ownership of the keys under a prefix open to write-behind is assigned, moved and taken back at run time. Figures are marked as in ack-levels.md: **measured** (with its source), **inferred** (computed from other figures or read from code, and how) or **estimate** (an assumption with no measurement behind it). A price is a **list price** with its source. No figure on this page was measured. Rule ids (B8, B16, B20, B22, S1) are those of the repository's `AGENTS.md`. Terms of ack-levels.md (outbox, record, lane, passes, order group, barrier, report) are used as defined there.

The problem. Write-behind answers a put once the body is on the node's own disk (`page` or `disk`), before the upstream has it. Two nodes that each answer a put of one key cannot both be right, so write-behind needs exactly one node allowed to answer for any key at a time. ack-levels.md (as komira-ai/tierstore#723 leaves it) gets that from configuration: a node names its prefix and its node name, writes a create-only claim object at start, and keeps the claim until an operator runs `tierstore outbox lost`. That does not scale to 1,000 nodes. It needs 1,000 configurations. A lost node's prefix stays claimed until someone acts. Nothing moves ownership when a node joins or leaves.

## 0. Recommendation

| # | Question | Recommendation | Section |
|---|---|---|---|
| R1 | Unit of ownership | A fixed set of 16,384 **slots**. A key's slot is a hash of its **shard key**: its order group plus as many leading path segments below the policy prefix as the policy names (`shard_segments`; the whole key when unset). One configuration, shared by every node, serves 1 node or 1,000. No node name appears in it. | 3 |
| R2 | Who assigns | One **assigner**, elected among the nodes by a lease object in the upstream (the `If-Match` lease tierstore already has in `crates/tierstore/src/lease.rs`). It writes a **slot map** to the upstream with `If-Match`, and grants each node a lease on its slots in the answer to the node's heartbeat over the LAN. Requests to the upstream: about 0.3 `PUT` a second at any cluster size, **list price $3.89 a month on S3 Standard and $0.88 on Express One Zone** (inferred). | 4 |
| R3 | How a put reaches the owner | Any node takes the put. If it does not own the key's slot, it streams the request to the owner over the LAN and relays the owner's answer: a **forward**. A non-owner never writes a key of an open prefix through itself, because that could overtake the owner's records of the key. Reads of an open prefix ask the owner first. | 5, 8 |
| R4 | Failover and fencing | The owner's lease is 20 s, counted on each machine's monotonic clock; no clocks are compared. A dead owner's slots are owned again **about 24 s after its last renewal** (estimate), or about 40 s when the assigner died with it. Two fences: (1) a lease that expired stops both answering and copying; (2) every object the owner writes upstream carries the slot's epoch in its metadata, and every copy is a compare-and-set: a `HEAD`, then `PUT` with `If-Match` or `If-None-Match: *`, or `DELETE` with `If-Match`, refused by the copier when the `HEAD` shows a newer epoch. So an old owner's late copy can never replace a newer object. A dead owner's records that were not copied are **fenced**. They are kept on its disk and named, but not copied, as Kafka with `acks=1` truncates a dead leader's unreplicated tail. | 6 |
| R5 | Moves | A planned move **drains**: the old owner stops answering at `page` and `disk`, takes puts as ordered write-through, and copies its records of the slot. Only then does the assigner give the slot to the new owner. No put is answered by two owners. A move takes the time to copy the slot's backlog, under ack-levels.md's `max_age` (60 s). Join and leave move only the slots that must move. | 7 |

## 1. End state

- **One configuration** for every node. A policy opens a prefix to write-behind with `writers = "node"` (ack-levels.md 4.3), and `[local_cache.outbox]` names the outbox, the upstream prefix for shared state (`state_prefix`) and the port for node-to-node calls (`peer_listen`). A node's identity is a random id written into its outbox directory the first time it starts, so a node is its disk.
- **Every key of an open prefix has one owner at a time.** The owner is the only node that answers a put or delete of the key at `page` or `disk`. It orders every write of the key, write-through included, and its copier is the only one that copies the key's records upstream.
- **Any node accepts any request.** A node that owns the key's slot handles it. Any other node forwards it to the owner and relays the answer, which names the owner and its epoch (`x-tierstore-owner`). Clients keep pointing at their own node, and the local mount keeps working, with no client change.
- **Ownership is data.** A slot map in the upstream holds an owner and an epoch for each slot. One elected node, the assigner, is its only writer. Nodes learn their slots and the map's changes from the answers to their heartbeats.
- **A lost owner loses its slots within a stated bound**: about 24 s, or about 40 s when the assigner is lost too (6.3). Its uncopied records are fenced and named (6.5), as ack-levels.md section 9 already names a lost node's records.
- **Join, leave and rebalancing** move slots one at a time by draining (section 7). A node that leaves drains first. A hand-over to a new process on the same node keeps the node's slots (6.6).
- **Reads see a key's latest write from any node** while its owner is up: a read of an open prefix asks the owner before the upstream (section 8). This replaces ack-levels.md's "404 elsewhere until the copy lands".

## 2. What others did, and what it would cost tierstore

Each row was read from the sources listed at the end. A claim the readers could not confirm on a primary page is marked as such.

| System | Unit, assigner, discovery | Fencing and failover | What copying it would cost tierstore | Fit |
|---|---|---|---|---|
| **Kafka** (KRaft) | Partition, with one leader. A Raft controller quorum assigns leaders. Brokers heartbeat to the controller (`broker.heartbeat.interval.ms` 2 s, `broker.session.timeout.ms` 9 s, Kafka 4.1 configuration). Producers cache leaders from metadata. A non-leader answers `NOT_LEADER_OR_FOLLOWER`. KIP-951 puts the new leader in the error. | Leader epoch on every batch (KIP-101, KIP-279). A broker epoch fences stale brokers (KIP-631). A producer epoch fences zombie producers (KIP-98). With `acks=1`, a failed leader's unreplicated tail is truncated when it rejoins: the loss the ack level allows. | A Raft quorum is a new replicated service. Clients would need a metadata protocol. Its replication (ISR) is beyond this design. | **Copy**: the epoch per slot, heartbeats to one controller, the owner hint in a refusal (6.1, 5.2), and the `acks=1` rule for a dead leader's tail (6.5). **Not** the quorum. |
| **Bigtable / HBase** | Tablet or region (a key range), assigned by one master. Servers hold a Chubby lock (ZooKeeper ephemeral node in HBase). Clients cache locations and retry on `NotServingRegionException`. | The master deletes a dead server's lock file, so it "can never serve again". HBase fences a dead server's log with HDFS `recoverLease`. A move is close, then open. Chubby's session lease is 12 s. HBase's `zookeeper.session.timeout` is 90 s (HBase book). The Bigtable paper says its first design, a master-issued lease on which servers killed themselves, "reduced availability significantly" under network trouble. | A lock service and a shared log store, two components tierstore lacks. The object store has no "delete the lock file to kill the server", and a dead node's outbox is not readable by a successor. | **Copy**: one assigner, close-then-open moves (drain, section 7), the client retry on "not serving" (5.2). **Take the warning**: a lapsed lease must degrade service, not stop the node, so it ends `page` and `disk` and the node keeps serving reads (6.4). |
| **Dynamo / Cassandra** | Consistent hashing over a token ring, gossip membership, any coordinator forwards. Phi-accrual detection (`phi_convict_threshold` 8). | No single owner: sloppy quorums, hinted handoff, last-write-wins. Single-writer needs Paxos LWT, 4 round trips a write (DataStax docs). Cassandra's transactional cluster metadata (CEP-21) replaced gossip as the source of truth for ownership, because gossip disagreed. | Gossip and a failure detector are new code, and still give no single owner. | **Copy**: hash keys to a fixed set of slots, and any node accepts and forwards (Dynamo's coordinator). **Not** gossip as the truth about ownership (CEP-21's lesson). |
| **FoundationDB** | A shard is a key range. Data distribution moves shards (`MoveKeys`). Clients cache locations and retry `wrong_shard_server`. | Each recovery starts a new generation that locks the old logs, so the old one cannot commit. Recovery takes a median of 3.08 s (FDB paper, 5.3). | A coordinator quorum, sequencer and log roles: far more than this needs. | **Copy**: ownership as versioned data, and the new generation that seals the old one before acting (the assigner's seal of the map, 4.2). |
| **SlateDB** | One writer of a database in an object store. | Each writer start increments `writer_epoch` in the manifest by compare-and-set, then writes a fencing object at the next WAL id. The old writer's next write collides and fails. No lease and no failure detection: something outside starts the new writer. | Nothing new for one writer. It does not say who should write, or find them. | **Copy**: the writer's epoch in each object's metadata, and the upstream's compare-and-set as the arbiter of what lands (6.4). |
| **WarpStream** | Stateless agents. "No Agent is special." Any agent serves any partition, and a strongly consistent metadata service sequences every commit. Clients choose agents by zone (`ws_az` in `client.id`). | The metadata service, not ownership. | A strongly consistent metadata service. tierstore has none, and the put path would wait on it, which is what `page` and `disk` exist to avoid. | Not a fit for write-behind. Routing by zone is only a cost optimisation. |
| **Neon** (pageserver generations, RFC 025) | A tenant is attached to one pageserver by a controller, which increments the tenant's generation in a durable database. | The generation is in the name of every object written, so an old pageserver writes only under its own generation. Deletes are validated with the controller first. | Changing key names. tierstore's keys are the client's own S3 keys, so they cannot carry an epoch. | **Copy the idea, not the place**: an epoch per slot, with the old owner unable to touch what the new owner wrote, held by the compare-and-set of 6.4 instead of by the key name. |
| **Leases on S3 conditional writes** (Morling; Kleppmann) | A lease object created with `If-None-Match: *` and renewed with `If-Match`. Morling uses a 60 s lease. | Morling's election is "eventually correct": two leaders can overlap after a pause. Kleppmann: checking a lease before acting is no fence, because a pause can follow the check. The resource itself must refuse a stale token. | One lease object per thing owned. At 16,384 slots that is 2,458 `PUT` a second: **list price $31,850 a month on S3 Standard** (4.4). | **Copy** for the one assigner lease, which tierstore already has (`lease.rs`). **Not** for a lease per slot. **Take** Kleppmann's point: the copy itself is fenced in the store (6.4), not only by a lease check. |
| **Redis Cluster** (from general knowledge; not re-read for this page) | 16,384 fixed hash slots, any node answers `MOVED <slot> <node>`. | Failover elects a replica by majority. | Smart clients. | **Copy**: a fixed, large slot count, so the map never needs a resize. |

Conclusion. Every system that gives a single writer per key has three parts: one place that decides who owns what, a lease or session that lets an owner act without asking each time, and a fence the shared resource enforces. tierstore's only shared resource is the object store. So the decision lives there (the map, written with `If-Match` by one elected assigner), the lease lives on the LAN (heartbeats to the assigner, which cost no requests to the store), and the fence is the store's own compare-and-set on each copy.

## 3. The unit of ownership

### 3.1 Slots and the shard key

There are **16,384 slots**, fixed for good: the count is part of the format (B8), so a map never needs a resize. At 1,000 nodes that is 16 or 17 slots each, so an even spread is within about 6% (inferred: 1/16). At 4,096 slots it would be 4 or 5 each, about 25%.

A key is in exactly one slot:

- Its policy is the `[[policy]]` whose prefix holds it (ack-levels.md 1.3), and its **order group** is that policy's (ack-levels.md 5.2).
- Its **shard key** is the group's name, a newline, then the first `shard_segments` path segments of the key below the policy prefix, joined by `/`. Without `shard_segments` it is the whole rest of the key. A key with fewer segments uses all it has.
- Its **slot** is the first 14 bits of the SHA-256 of the shard key.

Why the order group is part of the shard key. A barrier (ack-levels.md 5.2) waits for the earlier records of its group, so those records must be on the barrier's node. With `shard_segments = 1` under a policy `lance/`, the keys `lance/t1/data/…` and `lance/t1/_versions/…` share one slot, and table `t1`'s commit waits for `t1`'s data on one owner. Tables `t1` and `t2` may land on different owners. With the sibling policies of ack-levels.md 5.2 (`t1/data/` and `t1/_versions/` in one group) and `shard_segments = 0`, the whole group is one slot. So **order holds within a shard**. The rule of 5.2 becomes "every record of the barrier's group and shard". A group with no `shard_segments` is ordered per key only, which is all a policy without `order` needs.

Rules checked at load, once (B20):

- policies that name one `order` group must all set the same `shard_segments`;
- a policy with `order` and no `shard_segments` is refused, since its order across keys would be meaningless.

### 3.2 Why slots and not prefixes or ranges

| Unit | For | Against |
|---|---|---|
| A whole prefix per node (today's design) | Locality: the node writes its own prefix | Static. One owner gets every write of the prefix. Needs a configuration per node. |
| A key range under a prefix (Bigtable, FoundationDB) | Range scans stay on one owner | Ranges must be split and merged as load moves, which is a protocol of its own (split, meta updates). Keys like block ids are not evenly spread. |
| **Fixed hash slots of a shard key** (Redis Cluster, Dynamo's tokens) | Even spread with no splitting. A fixed count, so the map's size is bounded (4.2). The operator chooses what stays together (`shard_segments`). | A node's own writes mostly land on other nodes' slots, so most puts are forwarded (5.3). A listing across shards needs every owner (8.2). |

Slots are recommended. The cost is a LAN hop on most puts, a fraction of a millisecond in one zone (estimate, 5.3), against the 47.3 ms of today's put through a storage node (measured, put-without-lock.md section 1). An **affinity** preference, where the assigner gives a slot to the node that writes it most, would win back locality without changing the protocol. It is left out until a measurement shows the hop matters (Q1).

### 3.3 One node to 1,000

The configuration does not change with the cluster's size.

- **One node** is its own assigner. It owns all 16,384 slots and forwards nothing. It pays the assigner's lease renewals (0.3 `PUT` a second, 4.4).
- **A thousand nodes** have one assigner and 16 or 17 slots each.

A node joins by starting with the shared configuration (7.3).

## 4. Who assigns

### 4.1 The options

| Option | How | Requests to the upstream at 1,000 nodes (section 4.4) | Failure | Verdict |
|---|---|---|---|---|
| (a) Self-claim per slot, no coordinator | A lease object per slot, taken with `If-None-Match` and renewed with `If-Match`. A node claims slots when it finds them free. | 16,384 renewals every 6.7 s: 2,458 `PUT` a second | none central, but 16,384 objects on one prefix approach S3's 3,500 `PUT` a second per partitioned prefix (AWS performance guide) | refused: cost |
| (b) A lease per node in the upstream, and a map | Each node renews `<state_prefix>nodes/<id>` (like today's registrations, `crates/tierstore/src/registration.rs`). An elected assigner lists them and writes the map. Nodes poll the map. | 150 `PUT` a second for renewals, or 150 `GET` a second for map polls with LAN leases | an assigner (elected) | refused: cost, and a lapse needs an upstream round trip |
| **(c) An elected assigner, leases over the LAN** | One lease object for the assigner. The assigner writes the map with `If-Match` only when it changes. Nodes heartbeat to the assigner over the LAN, and each answer renews the node's lease on its slots and carries the map's changes. | 0.3 `PUT` a second | the assigner, elected again by the lease (4.3) | **recommended** |
| (d) An external coordinator (etcd, ZooKeeper) | Locks and leases in the coordinator | none in the upstream | a quorum the user must run | refused: a new service to deploy, for something the upstream and the LAN already provide |
| (e) Consistent hashing over gossip, no leases | Each node computes owners from its view of membership | none | two views disagree during churn, so two owners can answer | refused: breaks the one rule this page exists for |

### 4.2 The assigner

- **Election.** Every node is a candidate. The assigner holds `<state_prefix>owners/assigner` by the existing lease: taken create-only, renewed with `If-Match` every `renew`, and taken over by a contender only after the same content tag has stood for `assigner_ttl` on the contender's own monotonic clock (`crates/tierstore/src/lease.rs`, module doc). The body adds the holder's node id and peer address, so a node finds the assigner with one `GET`. A node reads the lease object only at start, or when the assigner stops answering its heartbeats.
- **The map.** `<state_prefix>owners/map` is a JSON object, written only with `If-Match` on the tag of the assigner's last write. It holds:
  - `format`: 1;
  - `generation`: the assigner's term, one more than the last;
  - `version`, raised on each write;
  - the members: node id, peer address, and whether it is leaving;
  - for each run of slots: state, owner and epoch.

  A slot is `owned(N, e)`, `draining(N, e, to M)`, or `waiting(e, until)` after a failover (6.3). The epoch of a slot is raised on every change of owner. Written as runs of slots, the map is at most a few hundred KB (estimate: 16,384 single-slot runs of about 20 bytes each is 320 KB). Unknown fields are kept (B8, section 11).
- **The seal.** A new assigner first rewrites the map, with `If-Match` on the tag it read and `generation` raised by one. From then on every write of the old assigner fails `412`. Like a new FoundationDB generation, it seals the old one before it acts.
- **Grants.** Each node sends a heartbeat every `heartbeat` (1 s) to the assigner's peer address. It carries:
  - the node's id and boot nonce;
  - the map version it has;
  - for each of its draining slots, whether the slot is drained;
  - its outbox's counts.

  The answer renews the node's lease on every slot the map gives it, owned or draining, and carries the map's changes since the version the node named. The assigner writes a change to the map in the upstream before it grants anything that depends on the change. So no node ever holds a grant the map does not show.
- **What the assigner does not do.** It is not on the path of any put, read or copy. Its loss stops moves and failovers until a new one is elected (6.3). Owners keep their slots across the change (6.3).

### 4.3 The assigner's own failure

The assigner's lease (`assigner_ttl` 10 s, renewed every 3.3 s) is shorter than an owner's (`lease` 20 s, 6.2). The election (at most `assigner_ttl` plus one renewal period, about 13 s; estimate) therefore ends before any owner's lease runs out. The new assigner seals the map and at once renews every owner the map names, which is safe because the map is the one truth and the old assigner can no longer change it. It moves nothing until the old assigner's last grants have expired (6.3). Owners ride through an assigner's loss with no lapse. This is the Bigtable lesson again: the master's failure must not stop the servers.

### 4.4 Requests and their list price at 1,000 nodes

List prices for us-east-1 come from the [AWS S3 pricing page](https://aws.amazon.com/s3/pricing/):

- **S3 Standard**: `PUT` and `LIST` $0.005 per 1,000; `GET` and `HEAD` $0.0004 per 1,000.
- **Express One Zone**: `PUT` $0.00113 per 1,000; `GET` $0.00003 per 1,000. These are the figures after the April 2025 reduction, from AWS's post on it; the live table was not re-read for this page.

A month is 2,592,000 s. All rows are **inferred** from these prices and the rates shown, with a 20 s lease renewed every third of it.

| What | Rate | Requests a month | S3 Standard | Express One Zone |
|---|---|---|---|---|
| (a) a lease per slot | 2,457.6 `PUT`/s | 6.37 billion | $31,850 | $7,198 |
| (b) a lease per node, renewed in the upstream | 150 `PUT`/s | 389 million | $1,944 | $439 |
| (b) a lease per node over the LAN, map polled from the upstream | 150 `GET`/s + 0.3 `PUT`/s | 389 million + 0.78 million | $159 | $13 |
| **(c) the assigner's lease** | **0.3 `PUT`/s** | **0.78 million** | **$3.89** | **$0.88** |
| (c) map writes | only on change: a join, leave or failover writes it a few times | | under $0.01 | under $0.01 |
| (c) an assigner election | up to 1,000 nodes `GET` the lease object about once a second for 13 s, then race one `PUT` each | about 14,000 a time | under $0.01 a time | under $0.01 a time |
| reports (ack-levels.md section 9), at 10 s, every node busy | 100 `PUT`/s | 259 million | $1,296 | $293 |

Under (c), ownership costs the same at 1 node and at 1,000. The largest standing cost at 1,000 nodes is the loss reports that ack-levels.md section 9 already planned. ack-levels.md is changed so that a report is written only when its content changed (section 10), and Q5 asks about the interval. For scale: the data itself costs one `PUT` per copied object.

## 5. How a put reaches its owner

### 5.1 The options

| Option | Latency added to a `page` put of 4 KiB | Works for | Verdict |
|---|---|---|---|
| **Forward**: any node takes the put and streams it to the owner over the LAN | one LAN round trip and the body's time on the LAN: about 0.1 to 0.5 ms in one zone for 4 KiB (estimate); 256 MiB takes about 0.2 s more at 10 Gbit/s (inferred from the line rate) | every client unchanged, the local mount included | **recommended** |
| Redirect: the node answers `307` with the owner's endpoint, and the client sends again | a round trip to the first node, a new connection to the owner and the body sent again | only clients that follow a redirect on a `PUT` with a body. It is not known which S3 clients do (not checked for this page), and the local mount and the provider socket are clients on the node itself | refused |
| Smart client: the client learns the map and sends to the owner (a Kafka producer) | none | only a client built for it | refused: a new client protocol, and tierstore's clients are unmodified S3 clients and the mount |
| Non-owner writes through at `hot` | today's put: 47.3 ms through a storage node on the farm (measured, put-without-lock.md section 1), and S3 Standard's 100 to 200 ms for a small object (AWS performance guide) | everyone | refused as the answer of a non-owner: a write-through by N of a key whose owner M holds an earlier record lands before that record, and M's copy then puts the older bytes back |

### 5.2 The forward

- **Classify.** A `PUT` or `DELETE` (a `DeleteObjects` key by key) under a prefix open to write-behind is classified by its key's slot, whatever level it asks. A put at `hot` is a barrier in the owner's order (ack-levels.md 5.2), so it must reach the owner too. Multipart uploads are not write-behind (ack-levels.md 1.3), so they are not forwarded and keep today's path.
- **Owned here.** If this node owns the slot with a valid lease, it handles the request as ack-levels.md says.
- **Owned elsewhere.** If another node owns it (or drains it, 7.1), this node opens a signed request to the owner's peer address, streams the body through as it arrives (read once, never held whole: B16), and relays the owner's status, headers and body. The answer carries `x-tierstore-owner: <node id> <epoch>`. A forward checks the client's signature here; the owner trusts the forwarder's peer signature (5.4).
- **Stale map.** The forward names the epoch the forwarder believes. An owner whose epoch is newer, or that no longer owns the slot, answers `421 Misdirected Request` with the current owner and epoch, as Kafka's KIP-951 hint does. The forwarder updates its map and sends once more, if the client's body can still be sent: a body is streamed only after the owner accepts the request's headers (`Expect: 100-continue` between nodes). A `421` after the body began is returned to the client as `503 SlowDown`.
- **No owner.** While a slot is `waiting` after a failover (6.3), or while its owner cannot be reached, the request is held up to `forward_wait` (5 s) for the map to name a reachable owner, and is then answered `503 SlowDown` with `Retry-After`. Nothing is stored. A client that retries an idempotent put is safe. One that cannot (a create-only put whose fate is unknown) has the same position as after a timeout today.
- **Answers.** A forwarded put is answered at the level the owner reached: `x-tierstore-ack` (ack-levels.md 1.2) as the owner sets it.

### 5.3 Latency of each answer

The forward adds a LAN round trip to every level. The owner's own latencies are those of ack-levels.md 2.2.

| Answer | Owner local | Forwarded |
|---|---|---|
| `page` | under 1 ms (estimate, ack-levels.md 2.2) | under 1.5 ms in one zone (estimate) |
| `disk` | under 2 ms on NVMe (estimate) | under 2.5 ms (estimate) |
| `hot` | today's write-through | the same, plus well under 1 ms |
| `503` while waiting | none | `forward_wait`, then `503` |

Slice 10 of ack-levels.md measures the forwarded rows with the others on the farm.

### 5.4 The peer channel

Node-to-node calls (heartbeats, forwards, reads from the owner, the flush's fan-out) go over HTTP/1.1 to `peer_listen`, with paths under `/_tierstore/v1/peer/`. Each request is signed (SigV4, as the S3 front checks today) with the key the shared configuration names as `peer_key`, from the same secret file as the node's other keys (S1). A peer call not signed with it is `403`.

What an attacker gains if this is wrong:

- with LAN access and no key, nothing;
- with the key, the power to write any key of an open prefix, as any S3 client with a write key can today;
- by forging heartbeats or grants (a signed peer could pose as the assigner), the power to make two nodes owners of one slot. That is why the assigner's address is read from the lease object in the upstream, which needs the upstream's credentials to change, and not from a peer.

TLS between nodes is left to the network (Q6).

## 6. Failover and fencing

### 6.1 The lease

- A node's lease on a slot starts when it **sent** the heartbeat whose answer granted it. It lasts `lease` (20 s) on the node's own monotonic clock. A node that receives a grant has proof the assigner was alive after the send, so its lease never ends later than the assigner believes.
- The clock counts suspended time (`CLOCK_BOOTTIME` on Linux, where `CLOCK_MONOTONIC`, which Rust's `Instant` reads, stops while a virtual machine is suspended). A node that was suspended therefore finds its lease expired when it wakes.
- **Clock assumption.** No time is compared across machines, as `lease.rs` and `registrations.rs` already work (their module docs). The only assumption is that two clocks' rates differ by at most `ρ` = 1% (estimate: a bound far wider than a crystal's, and the same kind of bound Chubby states).
- **Acceptance.** A put or delete is accepted at the moment its record's trailer is written (ack-levels.md 6.1), and only if the lease of its slot is valid then. The answer may leave later, after a `disk` put's sync, but the write was accepted inside the lease. A record whose trailer finds the lease expired is ended `void`: nothing is stored, and the client gets `503 SlowDown`.

### 6.2 What a lapsed lease stops, and what it does not

When a node's lease on a slot lapses (its heartbeats go unanswered for `lease`), the node:

- stops answering puts and deletes of the slot at any level. It forwards them to the owner the map names, if that is another node, or holds them as in 5.2 and then answers `503`;
- stops copying the slot's records. A copy in flight is cut: its body is aborted before its end, so the store never completes it;
- keeps serving reads of the slot from its outbox and cache. Bigtable's lesson: a lapse degrades service, it does not stop the node;
- keeps its records. If the slot is granted to it again at the same epoch (the assigner was away, not the node), copying resumes and nothing is lost.

### 6.3 When a slot is owned again

Let the last grant to node N, by the assigner's clock, be at `g`. N's lease ended no later than `g + lease·(1 + 2ρ)` in real time (inferred: a clock up to `ρ` slow at N, and one up to `ρ` fast at the assigner).

The assigner moves N's slots this way:

1. When `lease` has passed since `g` with no heartbeat from N, it writes the map with each of N's slots `waiting(e + 1, until g + lease·(1 + 2ρ) + fence_margin)`.
2. When that time has passed, it writes them `owned(M, e + 1)` for the nodes chosen by the balance rule (7.3).
3. The new owner learns the slot at its next heartbeat.

The bound from N's last renewal is:

| Case | Bound | With the defaults |
|---|---|---|
| The owner dies or is cut off from the assigner | `lease·(1 + 2ρ) + fence_margin + heartbeat` | 20.4 + 2 + 1 = **about 24 s** (estimate) |
| The owner and the assigner die together (one node) | election (about `assigner_ttl` + `renew`) + the old assigner's overlap (`renew`, `lease.rs` module doc) + `lease·(1 + 2ρ) + fence_margin + heartbeat` | 13.3 + 3.3 + 23.4 = **about 40 s** (estimate) |
| The assigner alone dies | owners keep their slots (4.3) | **no lapse** |

Kafka's broker session is 9 s with a 2 s heartbeat (Kafka 4.1 configuration); HBase's ZooKeeper session is 90 s by default and its book suggests 20 to 30 s. The 20 s lease is chosen to be longer than an assigner election, so owners never lapse when only the assigner fails (4.3). A shorter lease gives a faster failover and lapses on every assigner change (Q3).

A **partition** acts like a death on the minority side:

- A node cut off from the assigner but still able to reach the upstream stops at its lease's end. Its slots move at the bound above. Its local clients get `503` for open prefixes until it is back.
- A node cut off from the upstream but not the assigner keeps its lease. It answers at `page` and `disk` while its outbox has room, and its copies retry (ack-levels.md 7.2). Back-pressure (ack-levels.md 7.3) then ends in `503`, as today.

This is a choice of consistency over availability for write-behind. Reads stay available.

### 6.4 The fences: which holds, and why

The brief asks that an old owner never land a copy after a new owner accepted a write to the same key. Four mechanisms were weighed:

| Mechanism | Holds? |
|---|---|
| The copier checks its lease before every copy | **Not alone.** A pause, or a store that applies a request late, can fall between the check and the landing (Kleppmann). It is kept as the first fence (6.2), because it stops nearly every late copy before it is sent. |
| An epoch in the key name (Neon) | **Not possible.** The keys are the client's own S3 keys. |
| An epoch in the object's metadata alone, compared by the next writer | **Not alone.** S3 cannot compare a number inside a request, so a writer compares only after it reads, and another write can fall between. |
| **The epoch in the metadata, plus the upstream's compare-and-set on every copy** | **Yes, with one named exception.** This is SlateDB's fence (the writer's epoch on each object, and a conditional write that fails on a collision) on S3's `If-Match`. |

How it works:

- Every object the owner writes upstream under an open prefix carries `x-amz-meta-tierstore-epoch: <epoch of its slot>`. That covers its copies and its ordered write-through (7.1). tierstore's S3 backend already writes its own metadata on puts (`x-amz-meta-write-token`, `crates/objstore-s3/src/s3/cut_put.rs`). An object without the field counts as epoch 0. The S3 front leaves the field out of its answers.
- The copier sends `HEAD` of the key. When the `HEAD` shows an epoch newer than its record's, the record is fenced (6.5) and nothing is sent. Otherwise the copier remembers the tag (or that the key was absent) and sends:
  - a put as `PUT` with `If-Match: <tag>`, or `If-None-Match: *` when the key was absent;
  - a delete as `DELETE` with `If-Match: <tag>`, or nothing when the key was absent.
- A `412` means another writer changed the key since the `HEAD`. The copier checks its lease again:
  - if the lease is valid, it repeats the `HEAD`. The node is the owner, so its record is the newest write;
  - if the lease lapsed, the record is fenced.

So, whatever the timing:

- An old owner's copy whose `HEAD` came before the new owner's copy fails `412`, because the new copy changed the tag.
- One whose `HEAD` came after it sees the newer epoch and is fenced.
- An old copy that lands before the new owner's copy is replaced by it, because the new owner's `HEAD` shows an older epoch.
- Reads in between go to the new owner first (section 8), so they see the newer write.

A create-only put keeps the rule of ack-levels.md 7.4: `If-None-Match: *`, and a `412` is checked by size and SHA-256.

**The exception.** A delete of a key that is absent upstream sends nothing, so it leaves no epoch to compare. Suppose the new owner deletes such a key while the old owner is creating it, and the old owner's `If-None-Match` put lands more than `fence_margin` (2 s) after the old lease's end. The key then reappears. It needs both:

- a delete, by the new owner, of a key the old owner was creating;
- a pause on the old owner between its lease check and the landing, or a store that applies a request late, longer than `fence_margin`. The copier cuts every copy in flight at its lease's end (6.2), so only a copy that a pause kept from being cut can land that late.

ack-levels.md 6.5 already accepts the same kind of residual for a hand-over, and every client that retries after a timeout has it today. Closing it would need the delete to leave a marker object, which would change what a listing shows.

Cost: one `HEAD` per copy. That is 8% of a `PUT`'s price on S3 Standard and 2.7% on Express One Zone (inferred from the list prices above), and one more round trip on the copy path, which no put waits for. The epoch is a header on requests already sent.

What the upstream must offer: `If-Match` and `If-None-Match` on `PUT`, and `If-Match` on `DELETE`.

- **Amazon S3**: has both (`If-Match` on `PUT` since November 2024; `If-Match` on `DELETE` since September 2025 for general purpose buckets and November 2024 for directory buckets, per the AWS announcements). tierstore's S3 backend sends a conditional `DELETE` only when the tier's `conditional_delete` is set (`crates/tierstore/src/s3.rs`, module doc). Otherwise it sends a `HEAD` then a `DELETE` with a race between them.
- **MinIO** documents both (AIStor S3 compatibility page).
- **The two-tier proxy** of configuration C refuses `put_if_match` today (`crates/tierstore/src/tiered.rs`, `Proxy::put_if_match`).

So the node checks once, at start, that its upstream offers both: a probe as `format-epoch --activate-marks` already does for `If-Match` on `DELETE`. Where the upstream does not, the node refuses to start with a prefix open to write-behind, naming the missing condition (Q4).

### 6.5 The old owner's records that were not copied

Records of a slot whose epoch moved on while their node was away are **fenced**. When that node returns and learns the map, it:

- keeps them on its disk, never copies them, and never serves them;
- names each by key in its log and its report (ack-levels.md section 9);
- counts them in `tierstore_outbox_lost_records_total{why="fenced"}`.

`tierstore outbox list --fenced` shows them. `tierstore outbox drop` drops them. `tierstore outbox copy-fenced <key>` copies one create-only, and only where the key is absent upstream, for an operator who has decided the newer history does not matter.

This is Kafka's rule for a leader that failed with `acks=1`: a write acknowledged by one node only is lost with that node. ack-levels.md 1.1 says so for `page` and `disk`. Copying such records automatically could put older bytes over a newer write, or bring back a key deleted since, with no error to anyone (Q2).

A node cut off for less than the bound of 6.3 loses nothing. Its slots are not moved, and copying resumes when its lease is renewed.

Fenced records count toward the outbox's budget until dropped (ack-levels.md 7.3).

### 6.6 Hand-over to a new process on the same node

The node id is in the outbox directory, which the cache lock gives to one process at a time (ack-levels.md 6.5). The new process continues the old one's heartbeats under the same id with a new boot nonce. The assigner treats the new nonce as the same node: the lock guarantees one process.

The old process stops answering at `page` and `disk` and cuts its copies before it passes the lock (ack-levels.md 6.5). The new process renews the lease at its first heartbeat:

- a hand-over shorter than `lease` keeps every slot;
- a longer one lapses the lease. Writes are held or refused meanwhile, and nothing is copied;
- one longer than the bound of 6.3 moves the slots, and the new process finds those records fenced.

A hand-over takes seconds (estimate; tierstore-handover.md has no measurement of it).

## 7. Moves: rebalancing, join and leave

### 7.1 A planned move drains

To move slot `s` from N to M:

1. The assigner writes `draining(N, e, to M)` and tells N at its next heartbeat.
2. N stops answering puts of `s` at `page` and `disk`. It takes them instead as an **ordered write-through**: sent upstream after N's earlier records of the same key, and answered `hot`, as a put past a bound is in ack-levels.md 7.3. The same applies to a forwarded put.
3. N's copier keeps copying `s`'s records.
4. When N holds no unpassed record of `s` and has no write-through of `s` in flight, its heartbeat says `s` is drained. From then on N holds any new put of `s` for the next map (5.2).
5. The assigner writes `owned(M, e + 1)`. M takes the slot at its next heartbeat. N forwards what it held to M.

At no point do two nodes answer for `s`:

- N answers only until it says drained, and from step 2 only at `hot`, in order behind its own records;
- M answers only from `e + 1`, which the assigner grants after N said drained.

Nothing waits for a lease to run out, because N gave the slot up explicitly. A drain takes the time to copy `s`'s backlog, at most ack-levels.md's `max_age` (60 s) while the upstream is up, plus a heartbeat or two. Puts are not refused meanwhile: they are written through.

A drain whose node then dies becomes a failover (6.3): the map still says `draining(N, e)`, and the assigner raises the epoch as for any lapsed owner.

Why drain rather than transfer. Kafka moves a partition by copying it to the new replica first, and FoundationDB copies a shard, then flips it. Sending N's records to M over the LAN would move slots faster under a large backlog. But it needs a second write path into an outbox, an order between the moved records and new puts, and a protocol for a transfer cut halfway. A drain uses only the copier, which exists, and `max_age` bounds it. Moves are rare, so the drain's extra time costs little.

### 7.2 Join and leave

- **Join.** A node starts with the shared configuration. It reads the assigner lease object for the assigner's address and sends its first heartbeat. The assigner adds it as a member and moves to it, by drains, the slots that make the spread even: about `16,384 / n` slots, taken from the nodes with the most. At most `moves_parallel` (64) drains run at once in the cluster, so a join does not turn every node into a write-through node at once.
- **Leave.** `tierstore outbox leave` (or a stop of the service, by its unit's stop step) marks the node leaving in its heartbeat. The assigner drains all its slots to the others. The verb returns when the node owns nothing, and the process may then stop.
- **Departure.** A node that stops without leaving is a failover (6.3). The assigner drops a member it has not heard from for `forget_after` (1 h) from the map, keeping its id in the report path.

### 7.3 The balance rule

The assigner keeps every member's slot count within one of `16,384 / n`, counting only live members that are not leaving. It moves the fewest slots that reach that, taking from the members with the most. The rule is deterministic, so a new assigner computes the same plan from the map.

There is no load-based balancing (B20: no speculative machinery until a measurement asks for it). The affinity preference of 3.2 would be the first addition (Q1).

## 8. Reads of keys the owner has not copied yet

### 8.1 Keep the 404, or read from the owner

| Option | What another node's reader sees | Cost |
|---|---|---|
| Keep (ack-levels.md 8.2 today) | 404 until the copy lands, then the object | nothing |
| **Read from the owner** | the latest acknowledged write, from any node | one LAN round trip on each read of an open prefix that misses the node's own cache: about 0.1 to 0.5 ms in one zone (estimate) |

Reading from the owner is recommended. With the forward of section 5, the writing node is the owner, not the client's node. Without owner reads, a client would not see its own write from the node it wrote through. A workload that reads its own spill back, through its own node, needs that.

### 8.2 How it works

- **`GET` and `HEAD`** of a key of an open prefix ask the node's own cache first, then the slot's owner over the peer channel, then the upstream. The owner answers:
  - from its outbox: a live record, by range, with its level;
  - with a tombstone: `404`;
  - or "no record", and the asking node goes to the upstream.
- **An unreachable owner** (no answer within `peer_read_wait`, 1 s, or a lapsed lease the map shows) sends the read to the upstream. While the owner is lost, its uncopied keys are 404, as today. So an owner's loss costs other nodes a timeout, not an error.
- **A listing** whose prefix fixes the shard (it covers at least `shard_segments` segments below the policy prefix) is one slot. The asking node merges the owner's index into the upstream's pages (ack-levels.md 8.1). A wider listing merges only the upstream and the asking node's own index. Asking every owner on every listing would cost a call to every node. A client that needs a full listing across shards flushes first (ack-levels.md 5.3).

## 9. Order groups and the flush call

- A barrier (ack-levels.md 5.2) is forwarded to its slot's owner and waits for that owner's earlier records of its group **and shard** (3.1).
- `POST /_tierstore/v1/flush`:
  - with `{"prefix": ...}` covering at least `shard_segments` segments, or with a key, goes to one owner;
  - with `{"group": ...}` or `{}`, it is sent to every live member over the peer channel. It answers when all of them have answered, or `503` naming the members that did not.

  A flush of a whole group therefore costs one call per node, so a workload calls it per shard when it can.

## 10. Configuration, wire and metrics proposed

All additive. Nothing exists yet. Every default is an **estimate**.

| Name | Where | Values and default |
|---|---|---|
| `outbox.state_prefix` | config (ack-levels.md section 9) | required when a prefix is open to write-behind; holds `owners/assigner`, `owners/map` and the reports |
| `outbox.peer_listen` | config | required when a prefix is open; an address and port for peer calls |
| `outbox.peer_advertise` | config | the address others use; default: the listen address when it is not a wildcard, else the address the host uses to reach the upstream |
| `outbox.peer_key` | config | the name of a key from the node's secret key file (S1) |
| `outbox.lease`, `outbox.heartbeat`, `outbox.fence_margin` | config | `20s`; `1s`; `2s` (6.1, 6.3) |
| `outbox.assigner_ttl` | config | `10s`; renewed every third of it (4.3) |
| `outbox.forward_wait`, `outbox.peer_read_wait` | config | `5s`; `1s` (5.2, 8.2) |
| `outbox.moves_parallel`, `outbox.forget_after` | config | 64; `1h` (7.2) |
| `policy.shard_segments` | config | an integer from 0; absent: the whole key (3.1) |
| `outbox.node` | config (ack-levels.md, proposed) | **removed**: the id is generated into `<outbox.path>/node` |
| `<outbox.path>/node` | on disk | the node's id: 128 random bits, hex, written once and synced |
| `owners/assigner`, `owners/map` | in the upstream | the lease body of `lease.rs` plus id and address; the map JSON, format 1 (4.2) |
| `/_tierstore/v1/peer/*` | the peer port | heartbeat, put, delete, get, head, list, flush |
| `x-tierstore-owner` | answer header on forwarded and owned requests | `<node id> <epoch>` |
| `x-amz-meta-tierstore-epoch` | metadata of each object the owner writes upstream under an open prefix | the slot's epoch (6.4); not shown in the S3 front's answers |
| `421 Misdirected Request` | peer answer | the owner hint (5.2) |
| `tierstore outbox leave`, `outbox list --fenced`, `outbox copy-fenced` | CLI verbs | 7.2, 6.5 |
| `tierstore_owner_slots{state}` | gauge | slots this node owns or drains |
| `tierstore_owner_lease_lapses_total` | counter | lapses (6.2) |
| `tierstore_owner_forwards_total{outcome}` | counter | `answered`, `misdirected`, `waited_out`, `unreachable` |
| `tierstore_owner_peer_reads_total{outcome}` | counter | `record`, `tombstone`, `none`, `unreachable` |
| `tierstore_owner_copy_conflicts_total` | counter | `412`s on the compare-and-set copy (6.4) |
| `tierstore_owner_moves_total{kind}` | counter, on the assigner | `drain`, `failover` |
| `tierstore_assigner_is_holder` | gauge | 1 on the assigner |
| `tierstore_outbox_lost_records_total{why="fenced"}` | an added value of ack-levels.md's counter | 6.5 |

## 11. Compatibility (B8)

- **The epoch metadata** is a new field on objects, read only by tierstore: an object written before it, or by another writer, has none and counts as epoch 0, which every owner may replace.
- **The slot function** is a format. `the_slot_of_each_fixture_key_is_fixed` reads a fixture of shard keys and their slots. A change of the hash or the count would move every key to a new owner on an upgrade, so it is never changed in place.
- **The map, the assigner lease body and the peer messages** are JSON (or headers) whose unknown fields are kept and ignored. `a_map_with_fields_of_a_later_release_reads` and `a_heartbeat_with_fields_of_a_later_release_is_answered` read fixtures with extra fields.
- **Mixed releases.** A node of a release without ownership does not know `writers = "node"`, so its loader warns and starts write-through (ack-levels.md 6.6). It does not answer peer calls. A cluster is therefore upgraded to a release with ownership before any policy opens a prefix, and the operations page says so. The test that runs the previous release on the new configuration is ack-levels.md's `the_previous_release_starts_over_a_config_with_the_new_keys`. Its key list gains `shard_segments` and the `outbox.peer_*` keys.
- Nothing has shipped. The outbox, the claims and the reports are all unbuilt, so no released data changes.

## 12. Tests that fail first, by rule

Rust tests in the crates their slice touches. None needs a network beyond loopback with port 0, a fixed port, or a sleep racing a timeout:

- every node in a cluster test is in-process, over `FakeS3` (`crates/objstore-s3/src/s3/fake.rs`) or `MemoryBackend`;
- each node has its own `Mono` clock, so drift is a clock moved at its own rate;
- a fault layer between nodes, and between each node and the store, can cut, hold or release any call on an explicit step;
- time is moved only by `advance()` (`crates/tierstore/src/clock.rs`).

### 12.1 By rule

| Test | Rule | Asserts |
|---|---|---|
| `a_key_is_in_the_slot_of_its_group_and_leading_segments` | 3.1 | keys differing past `shard_segments` share a slot; one differing inside it may not; no `shard_segments` hashes the whole key |
| `sibling_policies_of_one_group_share_slots_by_shard` | 3.1 | `t/data/x` and `t/_versions/y` in one group with `shard_segments = 0` are in one slot |
| `an_ordered_policy_without_shard_segments_is_refused_at_load` and `one_group_with_two_shard_segments_is_refused_at_load` | 3.1 | refused, naming the policies |
| `the_slot_of_each_fixture_key_is_fixed` | 11 | the fixture's slots |
| `one_config_starts_one_node_and_three` | 3.3 | the same file: one node owns 16,384 slots; three own 5,461 or 5,462 each |
| `only_one_contender_becomes_assigner` | 4.2 | of two contenders, one holds the lease; the other heartbeats to it |
| `a_new_assigner_seals_the_map_before_it_grants` | 4.2 | after the seal, the old assigner's map write is `412` and it grants nothing more |
| `no_grant_names_a_slot_the_map_does_not` | 4.2 | with the store holding the map write, no heartbeat answer carries the change |
| `an_assigner_change_lapses_no_owner` | 4.3 | with the assigner stopped and the clocks moved through an election, every owner answers at `disk` throughout |
| `a_new_assigner_moves_nothing_before_the_old_grants_expire` | 6.3 | a slot of a node lost with the assigner is `waiting` until the bound, then owned |
| `a_put_on_a_non_owner_is_answered_by_the_owner` | 5.2 | the owner's outbox has the record; the answer names the owner and the level |
| `a_forwarded_body_is_streamed_through` | 5.2, B16 | the owner receives the first chunk while the client still holds the last |
| `a_put_to_a_stale_owner_is_misdirected_and_sent_once_more` | 5.2 | `421` with the hint; the second send lands; a `421` after the body is `503` |
| `a_put_of_a_waiting_slot_waits_then_is_503` | 5.2 | held for `forward_wait`, then `503` with `Retry-After`; nothing stored |
| `a_non_owner_never_writes_an_open_key_through` | 5.1 | with the owner unreachable, the upstream sees no request from the non-owner |
| `a_peer_call_without_the_peer_key_is_403` | 5.4 | forward, heartbeat and read |
| `an_owner_whose_lease_lapsed_takes_no_write_and_copies_nothing` | 6.2 | after `lease` with no answer, puts are forwarded or `503`, copies stop, a held copy is cut, reads still answer |
| `a_write_whose_trailer_finds_the_lease_expired_is_void` | 6.1 | the clock moved between body and trailer: `503`, a void record, nothing copied |
| `a_dead_owners_slots_are_owned_again_within_the_bound` | 6.3 | with N stopped, no other node answers at `page` for N's slots before `lease·(1 + 2ρ) + fence_margin`, and one does by the bound plus a heartbeat |
| `a_slow_clock_owner_stops_before_its_successor_starts` | 6.3 | N's clock runs 1% slow and the assigner's 1% fast: N's last acceptance precedes M's first |
| `a_late_copy_of_an_old_owner_does_not_replace_a_newer_object` | 6.4 | the old owner's `If-Match` put is held in the store while the new owner copies; on release it is `412`, the record is fenced, the upstream holds the new bytes |
| `a_late_delete_of_an_old_owner_does_not_delete_a_newer_object` | 6.4 | as above, for a `DELETE` with `If-Match` |
| `an_old_owner_whose_head_follows_the_new_copy_is_fenced_by_the_epoch` | 6.4 | the old owner's lease check passes, its clock is held, the new owner copies, then the old `HEAD` runs: it sees the newer epoch and sends no `PUT` |
| `the_epoch_metadata_is_written_and_not_shown` | 6.4 | the upstream object carries the slot's epoch; a `HEAD` through the S3 front does not show it; an object without it counts as epoch 0 |
| `an_old_copy_that_lands_first_is_replaced_by_the_new_owners` | 6.4 | the new owner's `HEAD` sees the old tag and its copy replaces it |
| `an_upstream_without_if_match_refuses_an_open_prefix_at_start` | 6.4 | the probe fails; the start names the missing condition |
| `a_returning_node_keeps_and_names_its_fenced_records` | 6.5 | not copied, not served, named in the report, counted `fenced`; `copy-fenced` copies only an absent key |
| `a_node_away_less_than_the_bound_loses_nothing` | 6.5 | its slots are not moved and every record is copied |
| `a_hand_over_keeps_the_nodes_slots` | 6.6 | the new process answers at `disk` under the same id, epoch unchanged |
| `a_planned_move_never_has_two_owners` | 7.1 | across the move, every answer at `page` or `disk` names N before `drained` and M after, never both; puts between are answered `hot` |
| `a_write_through_during_a_drain_lands_after_the_keys_earlier_records` | 7.1 | put `disk` then put `hot` of K during a drain land in that order |
| `a_put_in_the_gap_after_drained_is_answered_by_the_new_owner` | 7.1 | held, then forwarded to M |
| `a_join_moves_only_the_slots_the_new_node_takes` and `a_leave_drains_every_slot_then_returns` | 7.2 | slot counts and the moved set; no more than `moves_parallel` drains at once |
| `the_balance_plan_is_the_same_from_any_assigner` | 7.3 | two assigners given one map compute one plan |
| `another_node_reads_the_owners_uncopied_write` | 8.2 | `GET` and `HEAD` on a non-owner serve the record; a tombstone is `404` |
| `a_read_whose_owner_is_unreachable_goes_upstream` | 8.2 | after `peer_read_wait`, the upstream's answer |
| `a_listing_of_one_shard_shows_the_owners_writes` | 8.2 | merged in key order |
| `a_barrier_waits_for_its_shards_records_on_its_owner` and `a_flush_of_a_group_asks_every_member` | 9 | the commit waits only for its shard; the group flush names a member that did not answer |
| `a_map_with_fields_of_a_later_release_reads` and `a_heartbeat_with_fields_of_a_later_release_is_answered` | 11 | fixtures read |

### 12.2 The black-box contract of ownership

In `crates/tierstore/tests/ownership_contract.rs`. The test drives the nodes only through their S3 fronts and `/metricz`, with the in-process cluster above, so that clocks can be stepped (T10 forbids asserting elapsed real time):

- `two_nodes_never_both_answer_a_write_behind_put_of_one_key`. Three nodes run with a fixed list of seeds. Each seed drives a schedule of puts of a few keys at `page` on every node, with cuts of LAN and store links, owner deaths, assigner deaths and drains between steps. The test asserts:
  - for each key, the `(node, epoch)` pairs of the `page` answers, in the order the steps committed them, never move back to a lower epoch;
  - one epoch belongs to one node;
  - after every schedule and a flush, the upstream holds each key's last answered write.
- `a_dead_owners_prefix_is_owned_again_within_the_stated_bound`. With the owner of every slot of a key's shard stopped, and the clocks stepped to the bound of 6.3 plus one heartbeat, a put of the key on a surviving node is answered at `page`. One step before `lease·(1 + 2ρ) + fence_margin`, it is not.

`tierstore-blackbox` gains one case against the released binary: two nodes and `fake-s3`, a put at `disk` on each for one key, then `SIGKILL` of the owner. It waits on the survivor's `tierstore_owner_slots` gauge, a progress event, not a timer, then puts again. It asserts that each answer's `x-tierstore-owner` names one node per epoch.

### 12.3 Why the list is complete

Each list in sections 3 to 9 has a row:

- each rule of the unit (3.1, its two refusals, the fixture, one config);
- each role of the assigner (election, seal, grant order, its own loss);
- each answer of a forward (owned, misdirected, waiting, unreachable, unsigned);
- each step of failover: lapse, void at the trailer, the bound, drift, each of the four orderings of a late copy (its `HEAD` before or after the new copy, its landing before or after it, and a late delete), the epoch metadata, the probe;
- each fate of an uncopied record (fenced, away briefly, a hand-over);
- each move (drain, gap, join, leave, the plan);
- each read path (owner, unreachable, one shard);
- the barrier and the flush;
- each format.

The contract tests close the two promises the brief names.

## 13. What changes in ack-levels.md and in the slices

### 13.1 In ack-levels.md (edited in the same pull request)

- **D4 and 4.3**: `writers = "node"` now means the prefix's keys are owned, slot by slot, by the cluster's nodes, as this page says. The claims at start, `<state_prefix>claims/` and the claims' release by `outbox lost` are removed. The rest of 4.3 stays: plain puts overwrite, create-only conflicts, a `412` from a live indexed key.
- **4.2**: option (a)'s cost is the ownership of this page, not a claim per prefix.
- **D8 and 8.2**: reads ask the owner first (section 8). The 404 elsewhere stays only while the owner is unreachable.
- **5.2 and 5.3**: order holds per group and shard. A group flush asks every member (section 9).
- **6.5**: a hand-over keeps the node's slots (6.6).
- **7.1 and 7.4**: every object written upstream carries the slot's epoch in its metadata. A plain put is copied as `HEAD`, then `PUT` with `If-Match` or `If-None-Match: *`, and a delete as a `DELETE` with `If-Match`; a `HEAD` showing a newer epoch fences the record. A copy is sent only under a valid lease (6.2, 6.4).
- **Section 9**: `outbox.node` is gone (the id is generated). A report is written when its content changed, at most every `report_interval`. A node that returns with a new disk is a new node, and its old id is lost (`outbox lost <old id>`). Fenced records are a loss cause.
- **Section 10**: `why="fenced"` is added.
- **12.1 and 12.2**: the claims tests become the tests of section 12 here, and the claim JSON becomes the map's.
- **Section 13**: an upstream for write-behind must offer `If-Match` on `PUT` and `DELETE`.
- **Section 14**: the configuration rows of section 10 here.
- **Section 16 and Q1**: as 13.2 below.

### 13.2 In the slices of ack-levels.md section 16

| ack-levels.md slice | State | Under this design |
|---|---|---|
| 1. Lane files | built (komira-ai/tierstore#736) | **stays** |
| 2. The index | built (komira-ai/tierstore#732) | **stays** |
| 3. The copier | built (komira-ai/tierstore#735) | **stays**; slice O5 below adds the compare-and-set copy and the lease gate to it |
| 4. Configuration and headers | open (komira-ai/tierstore#734) | **stays as it is**: it has no `outbox.node`, `state_prefix` or claims, and it refuses `writers = "node"`; O1 adds `shard_segments` and O3 the `outbox.peer_*` keys |
| 5. Server write and read paths | queued | **stays**; behind the refusal, a node owns every slot, as one node does |
| 6. Hand-over and the lock | queued | **stays**, and carries the node id (6.6) |
| 7. Back-pressure and a failed sync | queued | **stays** |
| 8. Claims, reports, losses, verbs; `writers = "node"` enabled | queued; waits for this design | **changed**: the claims are **replaced** by slices O1 to O6. Slice 8 keeps the reports, the losses, `outbox list`, `drop` and `lost`, the metrics and the docs, adds `fenced`, and enables `writers = "node"` only after O1 to O6 |
| 9. Order groups, barriers, flush | queued | **changed**: order per shard; a group flush fans out (section 9); needs O4 |
| 10. Measurement | queued | **changed**: adds the forwarded `page` and `disk` rows (5.3) |
| 11. `cold` through a two-tier upstream | not queued | stays; Q4 asks whether configuration C waits for `If-Match` in the proxy |

### 13.3 Order of work: the new slices

One pull request each, all before slice 8 enables `writers = "node"`. Until then the refusal of slice 4 keeps every prefix closed, so nothing a user runs depends on half-built ownership.

| Slice | What | Needs |
|---|---|---|
| **O1. Slots** | The slot function and its fixture; `shard_segments` and its load rules (3.1); the map's JSON and its read of unknown fields (4.2). A pure library. | none |
| **O2. The assigner** | Election on `lease.rs`; the seal; map writes with `If-Match`; the balance plan (7.3); grant bookkeeping and the bound (6.3). A library over `Backend`, driven by an in-process peer fake. | O1 |
| **O3. The peer channel and the node's lease** | `peer_listen`, signing with `peer_key`, heartbeats and grants, the node id file, the lease on the `CLOCK_BOOTTIME` clock, the void at the trailer (6.1), lapses (6.2). | O2, slice 5 |
| **O4. Forwarding and owner reads** | Classification, the forward and the misdirected retry, `forward_wait`, owner reads, listings of one shard (sections 5 and 8). | O3 |
| **O5. Fencing** | The epoch metadata on every upstream write of an open prefix, and the compare-and-set copy (6.4) in the copier; the copy gate and cut at lapse; fenced records and their verbs (6.5); the start probe of `If-Match`. | O3, slice 3 |
| **O6. Moves and the contract** | Drains, join, leave, `moves_parallel` (section 7); the contract tests of 12.2 and the `tierstore-blackbox` case. | O4, O5 |

The dependency order is O1, then O2, then O3; O4 and O5 in parallel; then O6. Slice 8 then needs O6 and slice 7, and slice 9 needs O4.

## 14. Decisions

- **Fixed 16,384 slots, not ranges or prefixes**: there is nothing to split, the map has a bounded size, and the spread is within about 6% at 1,000 nodes (3.1, 3.2).
- **The order group is part of the shard key**, so a barrier's records are always on its owner (3.1).
- **Leases over the LAN, the decision in the upstream**: the upstream is the only shared truth tierstore can rely on, but renewing 1,000 leases in it costs $1,944 a month at list price (4.4), and the LAN costs nothing.
- **The assigner runs inside the nodes**, elected by `lease.rs`'s lease: no new service, and the lease is code that already runs (4.2).
- **The owner's lease (20 s) is longer than an assigner election (about 13 s)**, so an assigner's loss lapses no owner (4.3).
- **Forward, not redirect**: the local mount and unmodified S3 clients cannot follow a redirect (5.1).
- **A non-owner never writes an open prefix through**: it could overtake the owner's record of the same key (5.1).
- **A record is accepted at its trailer, under the lease**, so acceptance has one instant that the lease covers (6.1).
- **Fencing is the slot's epoch in each object's metadata plus the store's compare-and-set on every copy, not a lease check alone** (6.4).
- **A dead owner's uncopied records are fenced, not copied automatically**: the ack level said they live on one node, and copying them late could replace a newer write (6.5).
- **Moves drain, not transfer**: the copier exists, and `max_age` bounds a drain (7.1).
- **Owner reads**: a client's own write must be readable through its own node once that node is no longer the writer (8.1).
- **The node id is generated into the outbox directory**: one shared configuration, and a node is its disk (section 1).
- **`writers = "node"` keeps its name**: its meaning, one node owns each key, holds; renaming it would churn komira-ai/tierstore#734 for nothing.

## 15. Open questions for the project owner

- **Q1. Locality.** Slots spread a node's own writes over every node, so most puts are forwarded. **Recommendation**: build slots as above, measure the forwarded rows in slice 10, and add an affinity preference to the assigner only if the hop matters.
- **Q2. Fenced records.** A dead owner's uncopied writes are kept and named for the operator, not copied automatically. **Recommendation**: keep them for the operator (Kafka's `acks=1` rule). Copying them later can replace a newer write or bring back a deleted key without an error, and the ack levels already say those writes live on one node.
- **Q3. Lease length.** 20 s gives a failover of about 24 s (about 40 s with the assigner) and rides through an assigner's loss. 10 s would fail over in about 13 s, but an assigner's loss would lapse every owner for a few seconds (`503` on open prefixes). **Recommendation**: 20 s.
- **Q4. Configuration C.** The two-tier proxy refuses `If-Match` today, so a node whose upstream is the proxy cannot fence copies by compare-and-set. **Recommendation**: refuse write-behind there at start until the proxy offers `If-Match` on `PUT` and `DELETE`. The alternative, the lease alone, leaves Kleppmann's pause window open.
- **Q5. Report cost at scale.** ack-levels.md's reports, every 10 s from 1,000 busy nodes, cost $1,296 a month on S3 Standard at list price (4.4). **Recommendation**: write a report only when it changed, as 13.1 does. Keep 10 s until a deployment of that size exists.
- **Q6. The peer channel's transport.** Peer calls are signed but not encrypted. **Recommendation**: signed HTTP on the LAN now, as the S3 front is served today. Add TLS when a deployment's network needs it.

## Sources

- Kafka 4.1 configuration: <https://kafka.apache.org/41/configuration/broker-configs/>, <https://kafka.apache.org/41/configuration/producer-configs/>; KIP-631 <https://cwiki.apache.org/confluence/display/KAFKA/KIP-631%3A+The+Quorum-based+Kafka+Controller>; KIP-101 <https://cwiki.apache.org/confluence/display/KAFKA/KIP-101+-+Alter+Replication+Protocol+to+use+Leader+Epoch+rather+than+High+Watermark+for+Truncation>; KIP-279 <https://cwiki.apache.org/confluence/display/KAFKA/KIP-279%3A+Fix+log+divergence+between+leader+and+follower+after+fast+leader+fail+over>; KIP-98 <https://cwiki.apache.org/confluence/display/KAFKA/KIP-98+-+Exactly+Once+Delivery+and+Transactional+Messaging>; KIP-951 <https://cwiki.apache.org/confluence/spaces/KAFKA/pages/263424791/KIP-951+Leader+discovery+optimizations+for+the+client>; operations <https://kafka.apache.org/41/operations/basic-kafka-operations/>
- Bigtable: <https://static.googleusercontent.com/media/research.google.com/en//archive/bigtable-osdi06.pdf>; Chubby: <https://www.usenix.org/legacy/event/osdi06/tech/full_papers/burrows/burrows.pdf>; HBase book: <https://hbase.apache.org/book.html>; HBASE-2593 <https://issues.apache.org/jira/browse/HBASE-2593>
- Dynamo: <https://www.allthingsdistributed.com/files/amazon-dynamo-sosp2007.pdf>; Cassandra: <https://cassandra.apache.org/doc/latest/cassandra/architecture/dynamo.html>, <https://raw.githubusercontent.com/apache/cassandra/trunk/conf/cassandra.yaml>; CEP-21 <https://cwiki.apache.org/confluence/display/CASSANDRA/CEP-21%3A+Transactional+Cluster+Metadata>; lightweight transactions <https://docs.datastax.com/en/ddac/doc/datastax_enterprise/dbInternals/dbIntLtwtTransactions.html>
- FoundationDB: <https://apple.github.io/foundationdb/architecture.html>, <https://www.foundationdb.org/files/fdb-paper.pdf>, <https://github.com/apple/foundationdb/blob/main/design/recovery-internals.md>, <https://github.com/apple/foundationdb/blob/main/design/data-distributor-internals.md>
- SlateDB: <https://github.com/slatedb/slatedb/blob/main/rfcs/0001-manifest.md>; WarpStream: <https://docs.warpstream.com/warpstream/overview/architecture>, <https://docs.warpstream.com/warpstream/kafka/configure-kafka-client/configure-clients-to-eliminate-az-networking-costs>; Neon generations: <https://raw.githubusercontent.com/neondatabase/neon/main/docs/rfcs/025-generation-numbers.md>
- S3 conditional writes: <https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html>, <https://aws.amazon.com/about-aws/whats-new/2024/11/amazon-s3-functionality-conditional-writes>, <https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-deletes.html>, <https://aws.amazon.com/about-aws/whats-new/2025/09/amazon-s3-conditional-deletes-s3-general-purpose-buckets>, <https://aws.amazon.com/about-aws/whats-new/2024/11/amazon-s3-express-one-zone-conditional-deletes>; performance: <https://docs.aws.amazon.com/AmazonS3/latest/userguide/optimizing-performance.html>; prices: <https://aws.amazon.com/s3/pricing/>, <https://aws.amazon.com/blogs/aws/up-to-85-price-reductions-for-amazon-s3-express-one-zone>; MinIO: <https://docs.min.io/aistor/developers/s3-api-compatibility/>
- Leases on S3: <https://www.morling.dev/blog/leader-election-with-s3-conditional-writes/>; fencing: <https://martin.kleppmann.com/2016/02/08/how-to-do-distributed-locking.html>
