# Write-behind ownership: which node may answer a put from its own disk, for 1 to 1,000 nodes

Status: **proposed, not built.** No code, format or configuration change comes with this page. It replaces the static claims that an earlier draft of [ack-levels.md](ack-levels.md) used in its section 4.3, where each node's configuration named its node and the prefixes it owned. Here the nodes share one configuration, and ownership of the keys under a prefix open to write-behind is assigned, moved and taken back at run time.

Figures are marked as in ack-levels.md: **measured** (with its source), **inferred** (computed from other figures or read from code, and how) or **estimate** (an assumption with no measurement behind it). A price is a **list price** with its source. A figure about another system is quoted from the sources listed at the end and says so. Nothing was measured for this page; the one measured figure it uses is quoted from put-without-lock.md. Rule ids (B8, B9, B16, B20, B22, S1, T10) are those of the repository's `AGENTS.md`. Terms of ack-levels.md (outbox, record, lane, passes, order group, barrier, report) are used as defined there.

The problem. Write-behind answers a put once the body is on the node's own disk (`page` or `disk`), before the upstream has it. Two nodes that each answer a put of one key cannot both be right, so write-behind needs exactly one node that may answer for any key at a time. The earlier draft got that from configuration: a node named its prefix and its node name, wrote a create-only claim object at start, and kept the claim until an operator ran `tierstore outbox lost`. That does not scale to 1,000 nodes. It needs 1,000 configurations. A lost node's prefix stays claimed until someone acts. Nothing moves ownership when a node joins or leaves.

## 0. Recommendation

| # | Question | Recommendation | Section |
|---|---|---|---|
| W1 | Unit of ownership | A fixed set of 16,384 **slots**. A key's slot is a hash of its **shard key**: its order group plus as many leading path segments below the policy prefix as the policy names (`shard_segments`; the whole key when unset). One configuration, shared by every node, serves 1 node or 1,000. No node name appears in it. | 3 |
| W2 | Who assigns | One **assigner**, elected among the nodes by a lease object in the upstream (the `If-Match` lease tierstore already has, `crates/tierstore/src/lease.rs`). It writes a **slot map** to the upstream with `If-Match`. It grants each node a lease on its slots in the answer to the node's heartbeat over the LAN, and only while its own lease is valid. Requests to the upstream: about 0.5 `PUT` a second at any cluster size, **list price $6.48 a month on S3 Standard and $1.46 on Express One Zone** (inferred, 4.4). | 4 |
| W3 | How a write reaches the owner | Any node takes any write (put, delete, multipart, copy). If it does not own the key's slot, it streams the request to the owner over the LAN and relays the owner's answer: a **forward**. A non-owner never writes a key of an open prefix to the upstream itself, because that could overtake the owner's records of the key. A read of an open prefix asks the owner before the node's cache and the upstream. | 5, 8 |
| W4 | Failover and fencing | The owner's lease is 20 s, counted on each machine's own clock; no clocks are compared. A dead owner's slots are owned again **about 23 s after its last renewal** (estimate), or about 31 s when the assigner died with it. Two fences. (1) A lapsed lease stops the node answering, writing upstream and serving the slot's records. (2) Every object an owner writes upstream carries the slot's epoch in its metadata, and every such write is a compare-and-set: a `HEAD`, then `PUT` with `If-Match` or `If-None-Match: *`, or `DELETE` with `If-Match`. A `HEAD` that shows a newer epoch fences the write. Each record also carries the epoch it was accepted in. An old owner's late write then replaces nothing a newer owner wrote, except in one named case: a key the newer history leaves absent (6.4). A dead owner's records that were not copied are **fenced**: kept on its disk and named, not copied, as Kafka with `acks=1` truncates a dead leader's unreplicated tail. | 6 |
| W5 | Moves | A planned move **drains**. The old owner stops answering at `page` and `disk`, answers new puts only once their copy has landed, and copies its records of the slot. Only then does the assigner give the slot to the new owner. No put is answered by two owners. A move takes the time to copy the slot's backlog, under ack-levels.md's `max_age` (60 s) while the upstream is up. Join and leave move only the slots that must move. | 7 |

## 1. End state

- **One configuration** for every node. A policy opens a prefix to write-behind with `writers = "node"` (ack-levels.md 4.3). `[local_cache.outbox]` names the outbox, the upstream prefix for shared state (`state_prefix`) and the port for node-to-node calls (`peer_listen`). A node's identity is a random id written into its outbox directory the first time it starts, so a node is its disk.
- **Every key of an open prefix has one owner at a time.** The owner is the only node that answers a write of the key at `page` or `disk`. It orders every write of the key, including those it writes through, and it is the only node that writes the key upstream.
- **Any node accepts any request.** A node that owns the key's slot handles it. Any other node forwards it to the owner and relays the answer, which names the owner and its epoch (`x-tierstore-owner`). Clients keep pointing at their own node, and the local mount keeps working, with no client change.
- **Ownership is data.** A slot map in the upstream holds an owner and an epoch for each slot. One elected node, the assigner, is its only writer. Nodes learn their slots and the map's changes from the answers to their heartbeats.
- **A lost owner loses its slots within a stated bound**: about 23 s, or about 31 s when the assigner is lost too (6.3). Its uncopied records are fenced and named (6.5), as ack-levels.md section 9 already names a lost node's records.
- **Join, leave and rebalancing** move slots by draining (section 7). A node that leaves drains first. A hand-over to a new process on the same node keeps the node's slots (6.6).
- **Reads see a key's latest acknowledged write from any node** while its owner is up: a read of an open prefix asks the owner first (section 8). An earlier draft gave a 404 on other nodes until the copy landed.

## 2. What others did, and what it would cost tierstore

Each row was read from the sources listed at the end. A claim that could not be confirmed on a primary page is marked as such.

| System | Unit, assigner, discovery | Fencing and failover | What copying it would cost tierstore | Fit |
|---|---|---|---|---|
| **Kafka** (KRaft) | A partition, with one leader. A Raft controller quorum assigns leaders. Brokers heartbeat to the controller: `broker.heartbeat.interval.ms` 2 s and `broker.session.timeout.ms` 9 s (third-party figures, Kafka 4.1 configuration). Producers cache leaders from metadata. A non-leader answers `NOT_LEADER_OR_FOLLOWER`, and KIP-951 puts the new leader in that error. | Leader epoch on every batch (KIP-101, KIP-279). A broker epoch fences stale brokers (KIP-631). A producer epoch fences zombie producers (KIP-98). With `acks=1`, a failed leader's unreplicated tail is truncated when it rejoins, which is the loss the ack level allows. | A Raft quorum is a new replicated service. Clients would need a metadata protocol. Kafka's replication (ISR) is beyond this design. | **Copy**: the epoch per slot (4.2, 6.4); heartbeats to one controller; the owner hint in a refusal (5.2); the `acks=1` rule for a dead leader's tail (6.5). **Not** the quorum. |
| **Bigtable / HBase** | A tablet or region (a key range), assigned by one master. Servers hold a Chubby lock (a ZooKeeper ephemeral node in HBase). Clients cache locations and retry on `NotServingRegionException`. | The master deletes a dead server's lock file, so the server "can never serve again". HBase fences a dead server's log with HDFS `recoverLease`. A move is close, then open. Chubby's session lease is 12 s; HBase's `zookeeper.session.timeout` is 90 s (third-party figures, Chubby paper and HBase book). The Bigtable paper says its first design, a master-issued lease on which servers killed themselves, "reduced availability significantly" under network trouble. | A lock service and a shared log store, two components tierstore lacks. The object store has no "delete the lock file to kill the server", and a successor cannot read a dead node's outbox. | **Copy**: one assigner; close-then-open moves (drain, section 7); the client retry on "not serving" (5.2). **Take the warning**: a lapsed lease must degrade service, not stop the node. It ends write-behind for the slot, and the node keeps serving everything else (6.2). |
| **Dynamo / Cassandra** | Consistent hashing over a token ring, gossip membership, and any coordinator forwards. Phi-accrual failure detection (`phi_convict_threshold` 8, third-party). | No single owner: sloppy quorums, hinted handoff, last-write-wins. A single writer needs Paxos LWT, 4 round trips per write (third-party, DataStax docs). Cassandra's transactional cluster metadata (CEP-21) replaced gossip as the source of truth for ownership, because gossip views disagreed. | Gossip and a failure detector are new code, and they still give no single owner. | **Copy**: hashing keys to a fixed set of slots, and any node accepting and forwarding (Dynamo's coordinator). **Not** gossip as the truth about ownership (CEP-21's lesson). |
| **FoundationDB** | A shard is a key range. Data distribution moves shards (`MoveKeys`). Clients cache locations and retry on `wrong_shard_server`. | Each recovery starts a new generation that locks the old logs, so the old generation cannot commit. Recovery takes a median of 3.08 s (third-party, FDB paper 5.3). | A coordinator quorum, a sequencer and log roles: far more than this needs. | **Copy**: ownership as versioned data, and the new generation that seals the old one before it acts (the assigner's seal of the map, 4.2). |
| **SlateDB** | One writer of a database in an object store. | Each writer start increments `writer_epoch` in the manifest by compare-and-set. Every WAL object carries the writer's epoch in its metadata, and the new writer writes a fencing object at the next WAL id, so the old writer's next write collides and fails. There is no lease and no failure detection: something outside starts the new writer. | Nothing new for one writer. It does not say who should write, or how to find them. | **Copy**: the writer's epoch in each object's metadata, and the upstream's compare-and-set as the arbiter of what lands (6.4). |
| **WarpStream** | Stateless agents. "No Agent is special": any agent serves any partition, and a strongly consistent metadata service sequences every commit. Clients choose agents by zone (`ws_az` in `client.id`). | The metadata service, not ownership. | A strongly consistent metadata service. tierstore has none, and the put path would wait on it, which is what `page` and `disk` exist to avoid. | Not a fit for write-behind. Its routing by zone is a cost optimisation that Q1 takes up. |
| **Neon** (pageserver generations, RFC 025) | A controller attaches a tenant to one pageserver and increments the tenant's generation in a durable database. | The generation is in the name of every object written, so an old pageserver writes only under its own generation. Deletes are validated with the controller first. | Changing key names. tierstore's keys are the client's own S3 keys, so they cannot carry an epoch. | **Copy the idea, not the place**: an epoch per slot, with the old owner unable to touch what the new owner wrote. The compare-and-set of 6.4 holds it, not the key name. |
| **Leases on S3 conditional writes** ("Leader Election With S3 Conditional Writes"; "How to do distributed locking") | A lease object created with `If-None-Match: *` and renewed with `If-Match`; the first article uses a 60 s lease. | The election is "eventually correct": two leaders can overlap after a pause. The second article: checking a lease before acting is no fence, because a pause can follow the check, so the resource itself must refuse a stale token. | One lease object per thing owned. At 16,384 slots that is 2,458 `PUT` a second, **list price $31,850 a month on S3 Standard** (4.4). | **Copy** for the one assigner lease, which tierstore already has (`lease.rs`). **Not** for a lease per slot. **Take** the fencing argument: the upstream write itself is fenced (6.4), not only a lease check before it. |
| **Redis Cluster** (from general knowledge; not re-read for this page) | 16,384 fixed hash slots. Any node answers `MOVED <slot> <node>`. | Failover elects a replica by majority. | Smart clients. | **Copy**: a fixed, large slot count, so the map never needs a resize. |

Conclusion. Every system that gives a single writer per key has three parts:

- one place that decides who owns what;
- a lease or session that lets an owner act without asking each time;
- a fence that the shared resource enforces.

tierstore's only shared resource is the object store, so:

- the decision lives there: the map, written with `If-Match` by one elected assigner;
- the lease lives on the LAN: heartbeats to the assigner, which cost no requests to the store;
- the fence is the store's own compare-and-set on each upstream write, against an epoch in the object's metadata.

## 3. The unit of ownership

### 3.1 Slots and the shard key

There are **16,384 slots**, fixed for good. The count is part of the format (B8), so a map never needs a resize. At 1,000 nodes that is 16 or 17 slots each, so an even spread is within about 6% (inferred: 1/16). At 4,096 slots it would be 4 or 5 each, about 25%.

A key is in exactly one slot:

- Its policy is the `[[policy]]` whose prefix holds it (ack-levels.md 1.3), and its **order group** is that policy's (ack-levels.md 5.2).
- Its **shard key** is the group's name, a newline, then the first `shard_segments` path segments of the key below its policy's prefix, joined by `/`. Without `shard_segments` it is the whole rest of the key. A key with fewer segments uses all it has.
- Its **slot** is the first 14 bits of the SHA-256 of the shard key.

Why the order group is part of the shard key. A barrier (ack-levels.md 5.2) waits for the earlier records of its group, so those records must be on the barrier's node.

- Under one policy `lance/` with `shard_segments = 1`, the keys `lance/t1/data/…` and `lance/t1/_versions/…` share a slot, so table `t1`'s commit waits for `t1`'s data on one owner. Tables `t1` and `t2` may land on different owners.
- With the sibling policies of ack-levels.md 5.2 (`t1/data/` and `t1/_versions/` in one group) and `shard_segments = 0`, the whole group is one slot.

So **order holds within a shard**. The rule of 5.2 becomes "every record of the barrier's group and shard". A group with no `shard_segments` is ordered per key only, which is all a policy without `order` needs.

Rules checked at load, once (B20):

- every policy that names one `order` group sets the same `shard_segments`;
- a policy with `order` and no `shard_segments` is refused, since its order across keys would be meaningless;
- a group whose policies have different prefixes may only have `shard_segments = 0`. Segments are counted below each policy's own prefix, so a deeper split would put the records of one table's sibling prefixes in different slots.

The writes of one shard all go to one node, so one shard can be no busier than one node can write. A workload that needs more than that splits its shards finer, by a larger `shard_segments` or a policy per table.

**The configuration that decides slots** (the policy prefixes, the `writers`, `order` and `shard_segments` keys) must be the same on every node, or two nodes could compute different slots for one key. The map carries a digest of it (4.2). A node whose own digest differs from the map's answers no write of an open prefix, and refuses it with `503`, naming the mismatch, until its configuration matches. To change that part of the configuration: close the affected prefixes (remove `writers`, wait until no record of them is unpassed, ack-levels.md 5.3), change the files on every node, then open them again. The first node with the new file whose heartbeat reaches the assigner after the prefixes are closed moves the map to the new digest.

### 3.2 Why slots and not prefixes or ranges

| Unit | For | Against |
|---|---|---|
| A whole prefix per node (the earlier draft) | Locality: the node writes its own prefix | Static. One owner gets every write of the prefix. Needs a configuration per node. |
| A key range under a prefix (Bigtable, FoundationDB) | Range scans stay on one owner | Ranges must be split and merged as load moves, which is a protocol of its own (splits, meta updates). Keys like block ids are not evenly spread. |
| **Fixed hash slots of a shard key** (Redis Cluster, Dynamo's tokens) | Even spread with no splitting. The count is fixed, so the map's size is bounded (4.2). The operator chooses what stays together (`shard_segments`). | A node's own writes mostly land in other nodes' slots, so most puts are forwarded (5.3). A listing across shards would need every owner (8.2). |

Slots are recommended. The cost is a LAN hop on most puts, a fraction of a millisecond in one zone (estimate, 5.3). Today's put through a storage node takes 47.3 ms (measured, put-without-lock.md section 1). An **affinity** preference, where the assigner gives a slot to the node (or zone) that writes it most, would win back locality without changing the protocol. It is left out until a measurement shows the hop matters (Q1).

### 3.3 One node to 1,000

The configuration does not change with the cluster's size.

- **One node** is its own assigner. It owns all 16,384 slots and forwards nothing. It pays the assigner's lease renewals (0.5 `PUT` a second, 4.4).
- **A thousand nodes** have one assigner and 16 or 17 slots each.

A node joins by starting with the shared configuration (7.2).

## 4. Who assigns

### 4.1 The options

| Option | How | Requests to the upstream at 1,000 nodes (4.4) | What can fail | Verdict |
|---|---|---|---|---|
| (a) Self-claim per slot, no coordinator | A lease object per slot, taken with `If-None-Match` and renewed with `If-Match`. A node claims slots it finds free. | 16,384 renewals every 6.7 s: 2,458 `PUT` a second | nothing central, but 16,384 objects on one prefix approach S3's 3,500 `PUT` a second per partitioned prefix (AWS performance guide) | refused: cost |
| (b) A lease per node in the upstream, and a map | Each node renews `<state_prefix>nodes/<id>`, like today's registrations (`crates/tierstore/src/registration.rs`). An elected assigner lists them and writes the map. | 150 `PUT` a second for renewals; or 150 `GET` a second, if nodes poll the map and hold leases over the LAN | an assigner (elected) | refused: cost |
| **(c) An elected assigner, leases over the LAN** | One lease object for the assigner. The assigner writes the map with `If-Match` only when it changes. Nodes heartbeat to the assigner over the LAN. Each answer renews the node's lease on its slots and carries the map's changes. | 0.5 `PUT` a second | the assigner, elected again by the lease (4.3) | **recommended** |
| (d) An external coordinator (etcd, ZooKeeper) | Locks and leases in the coordinator | none in the upstream | a quorum the user must run | refused: a new service to deploy, for what the upstream and the LAN already provide |
| (e) Consistent hashing over gossip, no leases | Each node computes owners from its view of the members | none | two views disagree during churn, so two owners can answer | refused: breaks the one rule this page exists for |

### 4.2 The assigner

- **Election.** Every node is a candidate. The assigner holds `<state_prefix>owners/assigner` by the existing lease (`crates/tierstore/src/lease.rs`, module doc):
  - it is taken create-only, and renewed with `If-Match` every `renew` (a third of `assigner_ttl`);
  - a contender takes it over only after the same content tag has stood for `assigner_ttl` on the contender's own clock.

  The body adds the holder's node id and peer address, so a node finds the assigner with one `GET`.
- **The assigner grants only inside its own lease.** It grants or renews nothing once its own lease is past `valid_until` (`lease.rs`: the send time of its last successful renewal, plus `assigner_ttl`, less the margin), counted on its own clock. An assigner cut off from the upstream therefore stops granting before any contender can take the lease. Without this rule, an assigner that still reached the nodes over the LAN could keep renewing their leases after a new assigner had moved their slots.
- **Finding the assigner.** A node reads the lease object at start. It reads it again every second once three heartbeats in a row go unanswered or are refused because the assigner no longer holds its lease.
- **The map.** `<state_prefix>owners/map` is a JSON object, written only with `If-Match` on the tag of the assigner's last write. It holds:
  - `format`: 1;
  - `generation`: the assigner's term, one more than the last;
  - `version`, raised on each write;
  - `config_digest`: the SHA-256 of the configuration that decides slots (3.1);
  - the members, each a small index, a node id, a peer address and whether it is leaving;
  - the slots as runs `[first, count, state, member index, epoch]`.

  A slot is `owned(N, e)`, `draining(N, e, to M)`, or `waiting(e)` after a failover (6.3). A slot's epoch is raised on every change of owner. Slots are spread by hash, so most runs are one slot long. At 1,000 members the map is about 0.5 MB at most (estimate: 16,384 runs of about 25 bytes is 410 KB, plus about 70 bytes for each of 1,000 members). Unknown fields are kept (B8, section 11).
- **The seal.** A new assigner first rewrites the map, with `If-Match` on the tag it read and `generation` raised by one. From then on every write of the old assigner fails `412`. Like a new FoundationDB generation, it seals the old one before it acts.
- **Grants.** Each node sends a heartbeat every `heartbeat` (1 s) to the assigner's peer address. It carries:
  - the node's id and boot nonce, and its configuration digest;
  - the map version it has;
  - for each of its draining slots, whether the slot is drained;
  - its outbox's counts.

  The answer renews the node's lease on every slot the map gives it, owned or draining, and carries the map's changes since the version the node named. The assigner writes a change to the map in the upstream before it grants anything that depends on the change, so no node ever holds a grant the map does not show.
- **One id, one machine.** Suppose a heartbeat comes under a known node id with a new boot nonce, from a peer address other than the one the map has, while the id's last grant may still be valid. Then the assigner grants nothing to the new process until that last grant has expired (6.3). A disk cloned from a running node therefore cannot make two owners. A hand-over on one machine keeps its address and is exempt: the cache lock already allows one process (6.6).
- **What the assigner does not do.** It is not on the path of any put, read or copy. Its loss delays moves and failovers until a new one is elected (6.3). Owners keep their slots across the change (4.3).

### 4.3 The assigner's own failure

The defaults are `assigner_ttl` 6 s, renewed every 2 s, against an owner's `lease` of 20 s. When an assigner A dies or loses the upstream:

1. A grants nothing after its own `valid_until`, at most `assigner_ttl` after its last renewal (4.2).
2. A contender B takes the lease at most `assigner_ttl` + `renew` = 8 s after A's last renewal (estimate: the contender's first look, then `assigner_ttl` of the same tag).
3. B seals the map and renews, at once, every owner the map names. That is safe: A can no longer change the map, and A's grants all named slots of the map B sealed.
4. Nodes find B within a second or two of the moment their heartbeats to A failed three times (4.2).

So an owner's last grant from A and its first grant from B are about 10 to 12 s apart (estimate), well inside its 20 s lease. Owners ride through an assigner's loss with no lapse. This is the Bigtable lesson: the master's failure must not stop the servers.

B moves nothing until A's grants must have expired: `lease·(1 + 2ρ) + fence_margin` after its seal, since A granted nothing after the seal (6.3).

### 4.4 Requests and their list price at 1,000 nodes

List prices for us-east-1 come from the AWS S3 pricing page:

- **S3 Standard**: `PUT` and `LIST` $0.005 per 1,000; `GET` and `HEAD` $0.0004 per 1,000.
- **Express One Zone**: `PUT` $0.00113 per 1,000; `GET` $0.00003 per 1,000. These are the figures after AWS's last price reduction for Express One Zone, from AWS's post on it; the live table was not re-read for this page.

A month is 2,592,000 s. All rows are **inferred** from these prices and the rates shown. Rows (a) and (b) assume a 20 s lease renewed every third of it. Row (c) uses the assigner's 6 s lease, renewed every 2 s.

| What | Rate | Requests a month | S3 Standard | Express One Zone |
|---|---|---|---|---|
| (a) a lease per slot | 2,457.6 `PUT`/s | 6.37 billion | $31,850 | $7,198 |
| (b) a lease per node, renewed in the upstream | 150 `PUT`/s | 389 million | $1,944 | $439 |
| (b) a lease per node over the LAN, map polled from the upstream | 150 `GET`/s + 0.5 `PUT`/s | 389 million + 1.3 million | $162 | $13 |
| **(c) the assigner's lease** | **0.5 `PUT`/s** | **1.3 million** | **$6.48** | **$1.46** |
| (c) map writes, about 0.5 MB each | only on change: a join, leave or failover writes it a few times | | under $0.01 | under $0.01 |
| (c) an assigner election | up to 1,000 nodes `GET` the lease object about once a second for about 8 s, then race one `PUT` each | about 9,000 a time | about $0.01 a time | under $0.01 a time |
| the loss reports of ack-levels.md section 9, every 10 s, every node busy | 100 `PUT`/s | 259 million | $1,296 | $293 |

Under (c), ownership costs the same at 1 node and at 1,000.

**Bytes between nodes.** A forward sends the body to the owner, and an owner read sends it back. At 1,000 nodes about 999 in 1,000 writes are forwarded (inferred: the owner is the node itself for 1 slot in 1,000). Within one availability zone, traffic between instances on private addresses has no AWS charge. Between zones it is $0.01 a GB in each direction (list price, AWS EC2 data transfer; from general knowledge, not re-read for this page). So a cluster spread evenly over three zones that writes 100 TB a month at `page` or `disk` would pay about 100,000 GB × 2/3 × $0.02 = **$1,333 a month** to forward it (inferred), plus the same again for each owner read that crosses zones. That is the largest cost this design adds at scale. A cluster in one zone pays none of it, and Q1 asks whether to add zone affinity.

The largest standing request cost at 1,000 nodes is the loss reports that ack-levels.md section 9 already planned. ack-levels.md is changed so that a report is written only when its content changed (13.1), and Q5 asks about the interval. For scale: the data itself costs one `PUT` per copied object.

## 5. How a write reaches its owner

### 5.1 The options

| Option | Latency added to a `page` put of 4 KiB | Works for | Verdict |
|---|---|---|---|
| **Forward**: any node takes the write and streams it to the owner over the LAN | one LAN round trip and the body's time on the LAN: about 0.1 to 0.5 ms in one zone for 4 KiB (estimate). 256 MiB takes about 0.2 s more at 10 Gbit/s (inferred from the line rate). | every client unchanged, the local mount included | **recommended** |
| Redirect: the node answers `307` with the owner's endpoint, and the client sends again | a round trip to the first node, a new connection to the owner, and the body sent again | only clients that follow a redirect on a `PUT` with a body. It is not known which S3 clients do (not checked for this page), and the local mount and the provider socket are clients on the node itself. | refused |
| Smart client: the client learns the map and sends to the owner (a Kafka producer) | none | only a client built for it | refused: a new client protocol, and tierstore's clients are unmodified S3 clients and the mount |
| Non-owner writes through at `hot` | today's put: 47.3 ms through a storage node on the farm (measured, put-without-lock.md section 1); S3 Standard is 100 to 200 ms for a small object (third-party, AWS performance guide) | everyone | refused as a non-owner's answer. Suppose N writes through a key whose owner M holds an earlier record of it. N's write lands before that record, and M's copy then puts the older bytes back. |

### 5.2 The forward

- **Classify.** Every write of a key under a prefix open to write-behind is classified by the key's slot, whatever level it asks:
  - `PUT` and `DELETE` (and a `DeleteObjects`, key by key);
  - `CopyObject` to such a key;
  - every request of a multipart upload of such a key (create, parts, complete, abort).

  A put at `hot` is a barrier in the owner's order (ack-levels.md 5.2), so it must reach the owner too. Multipart is still not write-behind (ack-levels.md 1.3): the owner writes it through, behind its earlier records of the key. Its completion is fenced like any upstream write of the owner (6.4), with `complete_upload_if_match` (`crates/tierstore/src/backend.rs`).
- **Owned here.** If this node owns the slot with a valid lease, it handles the request as ack-levels.md says.
- **Owned elsewhere.** If another node owns or drains the slot (7.1), this node:
  - opens a signed request to the owner's peer address;
  - streams the body through as it arrives, read once and never held whole (B16);
  - relays the owner's status, headers and body;
  - drops its own cached copy of the key.

  The answer carries `x-tierstore-owner: <node id> <epoch>`. The client's signature is checked on the node it reached; the owner trusts the forwarder's peer signature (5.4).
- **Stale map.** The forward names the epoch the forwarder believes. An owner whose epoch is newer, or that no longer owns the slot, answers `421 Misdirected Request` with the current owner and epoch, as Kafka's KIP-951 hint does. The forwarder updates its map and sends again. The body can still be sent because it is streamed only after the owner accepts the request's headers (`Expect: 100-continue` between nodes). A `421` after the body began is answered to the client as `503 SlowDown`. A node that the map names as owner, but whose grant has not reached it yet, holds the forward until the grant comes, up to `forward_wait`, and does not answer `421`.
- **No owner.** While a slot is `waiting` after a failover (6.3), or while its owner cannot be reached, the request is held up to `forward_wait` (5 s) for the map to name a reachable owner. It is then answered `503 SlowDown` with `Retry-After`, and nothing is stored. A client that retries an idempotent put is safe. One that cannot, such as a create-only put whose fate it does not know, is in the same position as after a timeout today. `forward_wait` and `peer_read_wait` (8.2) run on the node's injected clock, so tests step them (section 12).
- **Answers.** A forwarded write is answered at the level the owner reached, with `x-tierstore-ack` (ack-levels.md 1.2) as the owner set it.

### 5.3 Latency of each answer

The forward adds a LAN round trip to every level. The owner's own latencies are those of ack-levels.md 2.2.

| Answer | Owner local | Forwarded |
|---|---|---|
| `page` | under 1 ms (estimate, ack-levels.md 2.2) | under 1.5 ms in one zone (estimate) |
| `disk` | under 2 ms on NVMe (estimate) | under 2.5 ms (estimate) |
| `hot` | today's write-through, plus a `HEAD` for the fence (6.4) | the same, plus well under 1 ms |
| `503` while waiting | none | `forward_wait`, then `503` |

Slice 10 of ack-levels.md measures the forwarded rows with the others on the farm.

### 5.4 The peer channel

Node-to-node calls (heartbeats, forwards, reads from the owner, the flush's fan-out) go over HTTP/1.1 to `peer_listen`, with paths under `/_tierstore/v1/peer/`. Each request is signed (SigV4, as the S3 front checks today) with the key the shared configuration names as `peer_key`, from the same secret file as the node's other keys (S1). A peer call not signed with it is `403`.

What an attacker gains if this is wrong:

- with LAN access and no key: nothing;
- with the key: the power to write any key of an open prefix, as any S3 client with a write key can today;
- by forging grants (a signed peer could pose as the assigner): the power to make two nodes owners of one slot. That is why a node takes the assigner's address only from the lease object in the upstream, which needs the upstream's credentials to change, and never from a peer.

TLS between nodes is left to the network (Q6).

## 6. Failover and fencing

### 6.1 The lease

- A node's lease on a slot starts when the node **sent** the heartbeat whose answer granted it. It lasts `lease` (20 s) on the node's own clock. A node that receives a grant has proof the assigner was alive after the send, so its lease never ends later than the assigner believes.
- The clock counts suspended time (`CLOCK_BOOTTIME` on Linux). Rust's `Instant` reads `CLOCK_MONOTONIC`, which stops while a virtual machine is suspended. A node that was suspended therefore finds its lease expired when it wakes.
- **Clock assumption.** No time is compared across machines, as `lease.rs` and `registrations.rs` already work (their module docs). The one assumption is that two clocks' rates differ by at most `ρ` = 1% (estimate: a bound far wider than a crystal's, of the kind Chubby states).
- **Acceptance.** A write is accepted at the moment its record's trailer is written (ack-levels.md 6.1), and only if the node then holds the slot as `owned`, with a valid lease. The answer may leave later, after a `disk` put's sync, but the write was accepted inside the lease. Each record carries the slot's epoch at acceptance. A trailer that finds the lease expired ends the record `void`: nothing is stored, and the client gets `503 SlowDown`. A trailer that finds the slot `draining` is handled as in 7.1.

### 6.2 What a lapsed lease stops, and what it does not

A node's lease on a slot lapses when its heartbeats go unanswered for `lease`. The node then:

- **stops answering writes of the slot** at any level. It forwards them to the owner the map names, if that is another node, or holds them as in 5.2 and then answers `503`;
- **stops writing the slot upstream**: copies and write-through alike. A write in flight is cut: its body is aborted before its end, so the store never completes it;
- **stops serving the slot's records** from its outbox. A read of the slot on this node goes to the owner the map names, then to the upstream, as on any non-owner (8.2). Its outbox may hold bytes that a newer owner has since replaced;
- **keeps its records.** If the slot is granted to it again at the same epoch (the assigner was away, not the node), it serves and copies them again, and nothing is lost.

The node keeps serving every other slot it holds, and every read. Bigtable's lesson: a lapse degrades service, it does not stop the node.

### 6.3 When a slot is owned again

Let `g` be the time of the last grant to node N, on the assigner's clock. N's lease ended no later than `g + lease·(1 + 2ρ)` in real time (inferred: N's clock may be up to `ρ` slow, and the assigner's up to `ρ` fast).

The assigner moves N's slots this way:

1. When `lease` has passed since `g` with no heartbeat from N, it writes the map with each of N's slots `waiting(e + 1)`. The map holds no time. Times are kept only on the assigner's own clock.
2. When `g + lease·(1 + 2ρ) + fence_margin` has passed on its clock, it writes them `owned(M, e + 1)` for the nodes chosen by the balance rule (7.3).
3. Each new owner learns its slots at its next heartbeat.

A new assigner that finds slots `waiting`, or that must move slots of a node it never heard from, cannot know `g`. It counts the same wait from its own seal instead. No grant of the old assigner outlives the seal, because the old assigner granted nothing after its own lease ended (4.2).

The bound from N's last renewal is:

| Case | Bound | With the defaults |
|---|---|---|
| The owner dies, or is cut off from the assigner | `lease·(1 + 2ρ) + fence_margin + heartbeat` | 20.4 + 2 + 1 = **23.4 s** (estimate) |
| The owner and the assigner die together (one node) | election (`assigner_ttl` + `renew`), then `lease·(1 + 2ρ) + fence_margin` from the seal, then a `heartbeat` | 8 + 22.4 + 1 = **31.4 s** (estimate) |
| The assigner alone dies | owners keep their slots (4.3) | **no lapse** |

These bounds leave out the time of the two map writes and the seal in the upstream: tens of milliseconds on S3 Standard (estimate).

For comparison (third-party figures): Kafka's broker session is 9 s with a 2 s heartbeat (Kafka 4.1 configuration). HBase's ZooKeeper session is 90 s by default, and the HBase book suggests 20 to 30 s. The 20 s lease is chosen to be about twice an assigner election, so owners do not lapse when only the assigner fails (4.3). A shorter lease gives a faster failover and lapses owners on an assigner change (Q3).

A **partition** acts like a death on the minority side:

- A node cut off from the assigner, but still able to reach the upstream, stops at its lease's end. Its slots move within the bound above. Its local clients get `503` for writes of open prefixes until it is back.
- A node cut off from the upstream, but not from the assigner, keeps its lease. It answers at `page` and `disk` while its outbox has room, and its copies retry (ack-levels.md 7.2). Back-pressure (ack-levels.md 7.3) then ends in `503`, as today.

This chooses consistency over availability for writes of open prefixes. Reads stay available.

### 6.4 The fences: which holds, and why

The requirement: an old owner must never land a write upstream after a new owner accepted a write to the same key. Five mechanisms were weighed:

| Mechanism | Holds? |
|---|---|
| The node checks its lease before every upstream write | **Not alone.** A pause, or a store that applies a request late, can fall between the check and the landing (the fencing argument of "How to do distributed locking"). It is kept as the first fence (6.2), because it stops nearly every late write before it is sent. |
| An epoch in the key name (Neon) | **Not possible.** The keys are the client's own S3 keys. |
| An epoch in the object's metadata alone, compared by the next writer | **Not alone.** S3 cannot compare a number inside a request. A writer can compare only after it reads, and another write can fall in between. |
| The record's own epoch against the slot's current one | **Needed, not enough.** It stops a node writing an old record after its slot came back to it at a newer epoch. It cannot see what another node wrote. |
| **The record's epoch, the epoch in the object's metadata, and the upstream's compare-and-set on every write** | **Yes, with one named exception.** This is SlateDB's fence (the writer's epoch on each object, and a conditional write that fails on a collision), on S3's `If-Match`. |

How it works:

- **Every object an owner writes upstream** under an open prefix carries `x-amz-meta-tierstore-epoch: <epoch>`, where the epoch is the record's or, for a write-through, the slot's current one. That covers copies, write-through (`hot` and `cold` puts, writes during a drain, multipart completions) and nothing else. tierstore's S3 backend already writes metadata of its own on puts (`x-amz-meta-write-token`, `crates/objstore-s3/src/s3/cut_put.rs`). An object without the field counts as epoch 0. The S3 front leaves the field out of its answers.
- **A record whose epoch is below the epoch at which its node now holds the slot is fenced** (6.5) and never sent, whatever the upstream shows.
- **Otherwise the node sends `HEAD` of the key.** When the `HEAD` shows a newer epoch, the write is fenced and nothing is sent. Otherwise the node remembers the tag, or that the key was absent, and sends:
  - a put as `PUT` with `If-Match: <tag>`, or with `If-None-Match: *` when the key was absent;
  - a delete as `DELETE` with `If-Match: <tag>`, or nothing when the key was absent;
  - a multipart completion with `If-Match` or `If-None-Match: *` in the same way.

  A create-only put also starts with this `HEAD`, for the epoch. After it, the rule of ack-levels.md 7.4 holds: `If-None-Match: *`, and a `412` is checked by size and SHA-256.
- **An answer that shows another writer changed the key since the `HEAD`** means the node must look again. That answer is `412` on a mismatched tag, `404` for an `If-Match` on a key deleted since, or `409` (`ConditionalRequestConflict`) for a write that raced a delete (AWS conditional-write guide; `crates/tierstore/src/s3.rs`, module doc). The node checks its lease:
  - if the lease is still valid, it repeats the `HEAD`. It is the owner, so its record is the newest write;
  - if the lease lapsed, the write is fenced.

So, whatever the timing:

- An old owner's write whose `HEAD` came before the new owner's write fails its condition, because the new write changed the tag.
- An old owner's write whose `HEAD` came after the new owner's write sees the newer epoch and is fenced.
- An old owner's write that lands before the new owner's first upstream write of the key is replaced by it, because the new owner's `HEAD` shows the older epoch. Meanwhile reads through tierstore go to the new owner first (section 8), so they see the newer write. A reader straight from the store sees the old bytes until the new owner's copy lands. That window also needs the old owner to pause past `fence_margin` after its lease ended (6.2).

**The exception.** The newer history can leave the key absent upstream: the new owner deleted it, or created and then deleted it. That leaves no tag and no epoch to compare. If the old owner's `HEAD` then finds the key absent, its `If-None-Match: *` write succeeds, and the key reappears. This needs both:

- a key whose last write by the new owner is a delete, or that it never wrote while it was absent upstream;
- an old owner that sent its write more than `fence_margin` (2 s) after its lease ended. It must have paused between its lease check and its `HEAD`, or the store must have applied the write that late. The node cuts every write in flight at its lease's end (6.2), so only a pause that kept the cut from happening lets a write land that late.

ack-levels.md 6.5 accepts the same kind of residual for a hand-over, and every client that retries after a timeout has it today. Closing it would need a delete to leave a marker object, which would change what a listing shows.

**Cost**: one `HEAD` per upstream write. That is 8% of a `PUT`'s price on S3 Standard and 2.7% on Express One Zone (inferred from the list prices of 4.4). It adds one round trip to the copy path, which no put waits for, and to a write-through, where today's create-only write-through already sends a `HEAD` by default (`local_cache.head_before_put`, ack-levels.md 2.1). The epoch is a header on requests already sent.

**What the upstream must offer**: `If-Match` and `If-None-Match` on `PUT` and on multipart completion, `If-Match` on `DELETE`, and user metadata kept on an object.

- **Amazon S3** offers them on general purpose and directory buckets (AWS conditional-write and conditional-delete guides). tierstore's S3 backend sends a conditional `DELETE` only when the tier's `conditional_delete` is set (`crates/tierstore/src/s3.rs`, module doc). Otherwise it sends a `HEAD` and then a `DELETE`, with a race between them. An open prefix needs `conditional_delete`.
- **MinIO** documents them (AIStor S3 compatibility page).
- **The two-tier proxy** of configuration C refuses `put_if_match` today (`crates/tierstore/src/tiered.rs`, `Proxy::put_if_match`).

So the node checks once, at start, that its upstream offers them, with a probe like the one `format-epoch --activate-marks` already runs for `If-Match` on `DELETE`. Where the upstream does not, the node refuses to start with a prefix open to write-behind, naming the missing condition (Q4).

### 6.5 The old owner's records that were not copied

A record is **fenced** when its epoch is below the epoch at which its node now holds its slot, or when its node no longer holds the slot at all, because the slot moved on while the node was away (6.3). When the node returns and learns the map, it:

- keeps its fenced records on its disk, never copies them, and never serves them;
- names each by key in its log and its report (ack-levels.md section 9);
- counts them in `tierstore_outbox_lost_records_total{why="fenced"}`.

`tierstore outbox list --fenced` shows them, and `tierstore outbox drop` drops them. `tierstore outbox copy-fenced <key>` copies one, create-only and only where the key is absent upstream. It is for an operator who has decided that the newer history does not matter.

This is Kafka's rule for a leader that failed with `acks=1`: a write acknowledged by one node only is lost with that node. ack-levels.md 1.1 says the same for `page` and `disk`. Copying such records automatically could put older bytes over a newer write, or bring back a key deleted since, with no error to anyone (Q2).

A node cut off for less than the bound of 6.3 loses nothing. Its slots are not moved, its records keep their epoch, and copying resumes when its lease is renewed.

Fenced records count toward the outbox's budget until dropped (ack-levels.md 7.3).

### 6.6 Hand-over to a new process on the same node

The node id is in the outbox directory, which the cache lock gives to one process at a time (ack-levels.md 6.5). The new process continues the old one's heartbeats under the same id and peer address, with a new boot nonce. The assigner treats it as the same node: the lock allows one process (4.2).

Before it passes the lock, the old process stops answering at `page` and `disk` and cuts its upstream writes (ack-levels.md 6.5). The new process renews the lease at its first heartbeat. Then:

- a hand-over shorter than `lease` keeps every slot;
- a longer one lapses the lease. Writes are held or refused meanwhile, and nothing is written upstream;
- one longer than the bound of 6.3 moves the slots, and the new process finds those records fenced.

A hand-over takes seconds (estimate; tierstore-handover.md has no measurement of it).

## 7. Moves: rebalancing, join and leave

### 7.1 A planned move drains

To move slot `s` from N to M:

1. The assigner writes `draining(N, e, to M)` and tells N at its next heartbeat.
2. From then on, N accepts no write of `s` at `page` or `disk`. A write whose trailer comes after this point, including a body that began before it, is still committed to the outbox. It is answered only once its copy has landed, at `hot` (an **ordered write-through**: it lands after N's earlier records of the same key). Forwarded writes are taken the same way.
3. N's copier keeps copying `s`'s records.
4. When N has no unpassed record of `s`, no body of `s` still arriving, and no write of `s` waiting for its copy, its heartbeat says `s` is drained. From then on N commits no new write of `s`. It holds one for the next map (5.2), and a trailer that comes after this point ends the record `void`.
5. The assigner writes `owned(M, e + 1)`. M takes the slot at its next heartbeat, and N forwards to M what it held.

At no point do two nodes answer for `s`:

- N answers at `page` and `disk` only before step 1;
- from step 2 to step 4, N answers only at `hot`, in order behind its own records;
- M answers only from `e + 1`, which the assigner grants after N said drained.

Nothing waits for a lease to run out, because N gives the slot up explicitly. N's lease on `s` at epoch `e` stays valid for a while after step 5, but N accepts nothing of `s` after step 4 (6.1). An upstream write of N's that timed out without an answer may still be applied by the store after N said drained. That is the residual of ack-levels.md 6.5. The epoch fence (6.4) keeps it from replacing anything M writes later.

**Duration.** A drain takes the time to copy `s`'s backlog, at most ack-levels.md's `max_age` (60 s) while the upstream is up, plus a heartbeat or two. A put during the drain waits for its own copy, behind the copies before it, so its latency is the copier's backlog. While the upstream is down, nothing drains. A drain still not done after `drain_wait` (10 min) is called off: the assigner writes `owned(N, e)` again, and the slot stays with N.

A drain whose node then dies becomes a failover (6.3). The map still says `draining(N, e)`, and the assigner raises the epoch as for any lapsed owner.

Why drain rather than transfer. Kafka moves a partition by copying it to the new replica first, and FoundationDB copies a shard, then flips it. Sending N's records to M over the LAN would move slots faster under a large backlog. But it needs:

- a second write path into an outbox;
- an order between the moved records and new puts;
- a protocol for a transfer cut halfway.

A drain uses only the copier, which exists, and `max_age` bounds it. Moves are rare, so a drain's extra time costs little.

### 7.2 Join and leave

- **Join.** A node starts with the shared configuration. It reads the assigner lease object for the assigner's address and sends its first heartbeat. The assigner adds it as a member and moves to it, by drains, the slots that even out the spread: about `16,384 / n`, taken from the nodes with the most. At most `moves_parallel` (64) drains run at once in the cluster, so a join does not turn many slots into write-through slots at once.
- **Leave.** `tierstore outbox leave` (also run by a stop of the service, as its unit's stop step) marks the node leaving in its heartbeat. The assigner drains all its slots to the others. The verb returns 0 when the node owns nothing, and the process may then stop. It returns 1 when a drain was called off (7.1), naming the slots it still owns.
- **Departure.** A node that stops without leaving is a failover (6.3). The assigner drops a member from the map after not hearing from it for `forget_after` (1 h). Its id stays in the path of its reports.

### 7.3 The balance rule

The assigner keeps every member's slot count within one of `16,384 / n`, counting only live members that are not leaving. It moves the fewest slots that reach that, taking from the members with the most. The rule is deterministic, so a new assigner computes the same plan from the map.

There is no load-based balancing: no speculative machinery until a measurement asks for it (B20). The affinity preference of 3.2 would be the first addition (Q1).

## 8. Reads of keys the owner has not copied yet

### 8.1 Keep the 404, or read from the owner

| Option | What another node's reader sees | Cost |
|---|---|---|
| Keep: a 404 elsewhere until the copy lands (the earlier draft) | 404 until the copy lands, then the object | nothing |
| **Read from the owner** | the latest acknowledged write, from any node | one LAN round trip on each read of an open prefix: about 0.1 to 0.5 ms in one zone (estimate) |

Reading from the owner is recommended. With the forward of section 5, the writing node is the owner, not the client's node. Without owner reads, a client would not see its own write through the node it wrote through. A workload that reads its own spill back, through its own node, needs that.

### 8.2 How it works

- **`GET` and `HEAD`** of a key of an open prefix ask the slot's owner first, over the peer channel (or the node's own outbox, when the node owns the slot). The owner answers in one of three ways:
  - from its outbox: a live record, whole or by range, with its level;
  - a tombstone: `404`;
  - "no record". The asking node then reads as today, from its cache and then the upstream. The cache's agreement with the upstream is what it is today.

  A node drops its cached copy of a key whenever it forwards a write of the key (5.2), so its own clients do not read their older bytes from its cache.
- **An unreachable owner** sends the read to the cache and the upstream. That is an owner that does not answer within `peer_read_wait` (1 s), or one whose lease the map shows lapsed. While the owner is lost, its uncopied keys are 404, as in the earlier draft. An owner's loss costs other nodes a wait, not an error. A key read from the owner and then, during its loss, from the upstream can go back to an older value. That is the price of keeping reads available (6.3).
- **A listing** whose prefix fixes the shard (it covers at least `shard_segments` segments below the policy prefix) is one slot, so the asking node merges the owner's index into the upstream's pages (ack-levels.md 8.1). A wider listing merges only the upstream and the asking node's own index, because asking every owner on every listing would cost a call to every node. A client that needs a full listing across shards flushes first (ack-levels.md 5.3).

## 9. Order groups and the flush call

- A barrier (ack-levels.md 5.2) is forwarded to its slot's owner. It waits for that owner's earlier records of its group **and shard** (3.1).
- `POST /_tierstore/v1/flush` with `{"prefix": ...}` covering at least `shard_segments` segments goes to that shard's one owner.
- A flush with `{"group": ...}` or `{}` is sent to every live member over the peer channel. It answers when all of them have answered, or answers `503` naming the members that did not. A flush of a whole group therefore costs one call per node, so a workload flushes per shard when it can.

## 10. Configuration, wire and metrics proposed

All additive. Nothing exists yet. Every default is an **estimate**.

| Name | Where | Values and default |
|---|---|---|
| `outbox.state_prefix` | config (ack-levels.md section 9) | required when a prefix is open to write-behind; holds `owners/assigner`, `owners/map` and the reports |
| `outbox.peer_listen` | config | required when a prefix is open: an address and port for peer calls |
| `outbox.peer_advertise` | config | the address others use. Default: the listen address when it is not a wildcard, else the address the host uses to reach the upstream |
| `outbox.peer_key` | config | the name of a key from the node's secret key file (S1) |
| `outbox.lease`, `outbox.heartbeat`, `outbox.fence_margin` | config | `20s`; `1s`; `2s` (6.1, 6.3) |
| `outbox.assigner_ttl` | config | `6s`, renewed every third of it (4.3) |
| `outbox.forward_wait`, `outbox.peer_read_wait` | config | `5s`; `1s` (5.2, 8.2) |
| `outbox.moves_parallel`, `outbox.drain_wait`, `outbox.forget_after` | config | 64; `10m`; `1h` (7.1, 7.2) |
| `policy.shard_segments` | config | an integer from 0; absent: the whole key (3.1) |
| `outbox.node` | config (proposed by the earlier draft) | **dropped**: the id is generated into `<outbox.path>/node` |
| `<outbox.path>/node` | on disk | the node's id: 128 random bits in hex, written once and synced |
| the epoch in a lane record | on disk, lane file | a new field of the record header (11) |
| `owners/assigner`, `owners/map` | in the upstream | the lease body of `lease.rs` plus the holder's id and address; the map JSON, format 1 (4.2) |
| `/_tierstore/v1/peer/*` | the peer port | heartbeat, the writes of 5.2, get, head, list, flush |
| `x-tierstore-owner` | answer header on forwarded and owned requests | `<node id> <epoch>` |
| `x-amz-meta-tierstore-epoch` | metadata of each object an owner writes upstream under an open prefix | the epoch (6.4); not shown in the S3 front's answers |
| `421 Misdirected Request` | peer answer | the owner hint (5.2) |
| `tierstore outbox leave`, `outbox list --fenced`, `outbox copy-fenced` | CLI verbs | 7.2, 6.5 |
| `tierstore_owner_slots{state}` | gauge | slots this node owns or drains |
| `tierstore_owner_lease_lapses_total` | counter | lapses (6.2) |
| `tierstore_owner_forwards_total{outcome}` | counter | `answered`, `misdirected`, `waited_out`, `unreachable` |
| `tierstore_owner_peer_reads_total{outcome}` | counter | `record`, `tombstone`, `none`, `unreachable` |
| `tierstore_owner_upstream_conflicts_total` | counter | conditions an owner's upstream write did not meet (6.4) |
| `tierstore_owner_moves_total{kind}` | counter, on the assigner | `drain`, `failover`, `drain_called_off` |
| `tierstore_assigner_is_holder` | gauge | 1 on the assigner |
| `tierstore_outbox_lost_records_total{why="fenced"}` | a new value of ack-levels.md's counter | 6.5 |

## 11. Compatibility (B8)

- **The lane record** gains the epoch at acceptance, a new optional field of the record header. A record written before the field existed (slice 1's format, `crates/tierstore/tests/stored_formats/fixtures/outbox_lane_v1.bin`) reads as epoch 0. Nothing has written one under ownership, since the refusal of ack-levels.md slice 4 keeps every prefix closed until slice 8. `a_lane_record_without_an_epoch_reads_as_epoch_0` reads the v1 fixture. `a_lane_record_with_an_epoch_reads` reads a new fixture, described in `docs/stored-formats.md`. A release that reads lanes but predates the field skips it, by the lane format's own rule for fields it does not know.
- **The epoch metadata** is a new field on objects, read only by tierstore. An object written before it, or by another writer, has none and counts as epoch 0, which any owner may replace.
- **The slot function** is a format. `the_slot_of_each_fixture_key_is_fixed` reads a fixture of shard keys and their slots. A change of the hash or the count would move every key to a new owner on an upgrade, so neither is ever changed in place.
- **The map, the assigner lease body and the peer messages** are JSON (or headers) whose unknown fields are kept and ignored. `a_map_with_fields_of_a_later_release_reads` and `a_heartbeat_with_fields_of_a_later_release_is_answered` read fixtures with extra fields.
- **Mixed releases.** A node of a release without ownership does not know `writers = "node"`, so its loader warns and starts write-through (ack-levels.md 6.6), and it does not answer peer calls. A cluster is therefore upgraded to a release with ownership before any policy opens a prefix, and the operations page says so. The test that runs the previous release on the new configuration is ack-levels.md's `the_previous_release_starts_over_a_config_with_the_new_keys`, whose key list includes `shard_segments` and the ownership keys of section 10.
- No released data changes. The ownership keys, the map and the reports are all unbuilt. Slice 1's lane format is built but has not shipped with a prefix open to write-behind.

## 12. Tests that fail first, by rule

These are Rust tests in the crates their slice touches. None needs a network beyond loopback with port 0, a fixed port, or a sleep that races a timeout (T10):

- every node of a cluster test is in-process, over `FakeS3` (`crates/objstore-s3/src/s3/fake.rs`) or `MemoryBackend`;
- each node has its own `Mono` clock, so drift is a clock moved at its own rate;
- a fault layer between nodes, and between each node and the store, can cut, hold or release any call on an explicit step;
- time moves only by `advance()` (`crates/tierstore/src/clock.rs`), and every wait of this page (`lease`, `heartbeat`, `forward_wait`, `peer_read_wait`, `drain_wait`, `assigner_ttl`) runs on that clock.

### 12.1 By rule

| Test | Rule | Asserts |
|---|---|---|
| `a_key_is_in_the_slot_of_its_group_and_leading_segments` | 3.1 | keys differing past `shard_segments` share a slot; one differing inside it may not; with no `shard_segments` the whole key is hashed |
| `sibling_policies_of_one_group_share_one_slot` | 3.1 | `t/data/x` and `t/_versions/y` in one group with `shard_segments = 0` are in one slot |
| `an_ordered_policy_without_shard_segments_is_refused_at_load`, `one_group_with_two_shard_segments_is_refused_at_load` and `sibling_prefixes_split_below_the_group_are_refused_at_load` | 3.1 | each refused, naming the policies |
| `a_node_whose_slot_config_differs_from_the_map_takes_no_open_write` | 3.1 | with one policy's `shard_segments` changed on one node, its writes of open prefixes are `503` naming the mismatch; the others' are answered |
| `the_slot_of_each_fixture_key_is_fixed` | 11 | the fixture's slots |
| `one_config_starts_one_node_and_three` | 3.3 | with the same file, one node owns 16,384 slots, and three own 5,461 or 5,462 each |
| `only_one_contender_becomes_assigner` | 4.2 | of two contenders, one holds the lease; the other heartbeats to it |
| `an_assigner_cut_off_from_the_upstream_stops_granting` | 4.2 | the assigner's renewals fail; past its `valid_until` it answers heartbeats with no grant, and its nodes look for the new assigner |
| `a_new_assigner_seals_the_map_before_it_grants` | 4.2 | after the seal, the old assigner's map write is `412` |
| `no_grant_names_a_slot_the_map_does_not` | 4.2 | with the store holding the map write, no heartbeat answer carries the change |
| `a_cloned_node_id_gets_no_grant_while_the_first_lease_lives` | 4.2 | a second process under one id, from another address, is granted nothing before the first one's last grant has expired |
| `an_assigner_change_lapses_no_owner` | 4.3 | with the assigner stopped and the clocks stepped through an election, every owner answers at `disk` throughout |
| `a_new_assigner_moves_nothing_before_its_wait_from_the_seal` | 6.3 | a slot of a node lost with the assigner stays `waiting` until `lease·(1 + 2ρ) + fence_margin` after the seal, then is owned |
| `a_put_on_a_non_owner_is_answered_by_the_owner` | 5.2 | the owner's outbox has the record; the answer names the owner and the level |
| `multipart_and_copy_to_an_open_key_go_to_the_owner` | 5.2 | the parts, the completion and a `CopyObject` reach the owner; the completion lands after the owner's earlier record of the key, with the epoch |
| `a_forwarded_body_is_streamed_through` | 5.2, B16 | the owner receives the first chunk while the client still holds the last |
| `a_put_to_a_stale_owner_is_misdirected_and_sent_again` | 5.2 | `421` with the hint; the second send lands; a `421` after the body began is `503` |
| `a_new_owner_holds_a_forward_until_its_grant_comes` | 5.2 | a forward that reaches M before M's grant is held, then answered by M, not `421` |
| `a_put_of_a_waiting_slot_waits_then_is_503` | 5.2 | held for `forward_wait` on the stepped clock, then `503` with `Retry-After`; nothing stored |
| `a_non_owner_never_writes_an_open_key_upstream` | 5.1 | with the owner unreachable, the upstream sees no request of the key from the non-owner |
| `a_peer_call_without_the_peer_key_is_403` | 5.4 | for a forward, a heartbeat and a read |
| `an_owner_whose_lease_lapsed_takes_no_write_and_writes_nothing_upstream` | 6.2 | after `lease` with no answer: puts are forwarded or `503`; copies and write-through stop; a held upstream write is cut; the slot's reads go to the map's owner |
| `a_write_whose_trailer_finds_the_lease_expired_is_void` | 6.1 | the clock moved between body and trailer: `503`, a void record, nothing copied |
| `a_dead_owners_slots_are_owned_again_within_the_bound` | 6.3 | with N stopped, no other node answers at `page` for N's slots before `lease·(1 + 2ρ) + fence_margin`, and one does by the bound plus a heartbeat |
| `a_slow_clock_owner_stops_before_its_successor_starts` | 6.3 | N's clock runs 1% slow and the assigner's 1% fast; N's last acceptance precedes M's first |
| `a_late_write_of_an_old_owner_does_not_replace_a_newer_object` | 6.4 | the old owner's `If-Match` put is held in the store while the new owner copies; on release it is `412`, the record is fenced, and the upstream holds the new bytes |
| `a_late_delete_of_an_old_owner_does_not_delete_a_newer_object` | 6.4 | as above, for a `DELETE` with `If-Match` |
| `an_old_owner_whose_head_follows_the_new_write_is_fenced_by_the_epoch` | 6.4 | the old owner's lease check passes and its clock is held; the new owner copies; then the old `HEAD` runs, sees the newer epoch and sends no `PUT` |
| `an_old_write_that_lands_first_is_replaced_by_the_new_owners` | 6.4 | the new owner's `HEAD` shows the old epoch, and its copy replaces the object |
| `a_write_through_of_an_old_owner_is_fenced_like_a_copy` | 6.4 | as the late-write test, for a put at `hot` held after its lease check |
| `a_record_of_an_older_epoch_is_fenced_when_its_slot_returns` | 6.4, 6.5 | a slot moves N to M and back to N at a newer epoch; N's record of the old epoch is fenced and not sent, even with the key absent upstream |
| `a_404_or_409_on_a_conditional_write_heads_again_or_fences` | 6.4 | with the lease valid, the node sends `HEAD` again and lands; with it lapsed, the write is fenced |
| `the_epoch_metadata_is_written_and_not_shown` | 6.4 | the upstream object carries the epoch; a `HEAD` through the S3 front does not show it; an object without it counts as epoch 0 |
| `an_upstream_without_conditional_writes_refuses_an_open_prefix_at_start` | 6.4 | the probe fails, and the start names the missing condition |
| `a_returning_node_keeps_and_names_its_fenced_records` | 6.5 | not copied, not served, named in the report, counted `fenced`; `copy-fenced` copies only an absent key |
| `a_node_away_less_than_the_bound_loses_nothing` | 6.5 | its slots are not moved, and every record is copied |
| `a_hand_over_keeps_the_nodes_slots` | 6.6 | the new process answers at `disk` under the same id, with the epoch unchanged |
| `a_planned_move_never_has_two_owners` | 7.1 | across the move, every answer at `page` or `disk` names N before step 1 and M after step 5, never both; the writes between are answered `hot` |
| `a_body_arriving_across_the_start_of_a_drain_is_answered_hot` | 7.1 | a put whose headers came before step 1 and whose trailer came after is answered at `hot` once its copy landed, and `drained` waits for it |
| `a_write_during_a_drain_lands_after_the_keys_earlier_records` | 7.1 | a put at `disk` of K, then a put of K during a drain, land in that order |
| `a_put_in_the_gap_after_drained_is_answered_by_the_new_owner` | 7.1 | held, then forwarded to M |
| `a_drain_past_drain_wait_is_called_off` | 7.1 | with the upstream held, past `drain_wait` the slot is `owned(N, e)` again, and `outbox leave` returns 1 naming it |
| `a_join_moves_only_the_slots_the_new_node_takes` and `a_leave_drains_every_slot_then_returns` | 7.2 | the slot counts and the moved set; no more than `moves_parallel` drains at once |
| `the_balance_plan_is_the_same_from_any_assigner` | 7.3 | two assigners given one map compute one plan |
| `another_node_reads_the_owners_uncopied_write` | 8.2 | `GET` and `HEAD` on a non-owner serve the record; a tombstone is `404` |
| `a_cached_older_body_does_not_hide_the_owners_newer_write` | 8.2 | with K's old bytes in node X's cache, a write of K through X and a read through X return the new bytes |
| `a_read_whose_owner_is_unreachable_goes_upstream` | 8.2 | after `peer_read_wait` on the stepped clock, the upstream's answer |
| `a_listing_of_one_shard_shows_the_owners_writes` | 8.2 | merged in key order |
| `a_barrier_waits_for_its_shards_records_on_its_owner` and `a_flush_of_a_group_asks_every_member` | 9 | the commit waits only for its shard; the group flush names a member that did not answer |
| `a_lane_record_without_an_epoch_reads_as_epoch_0`, `a_lane_record_with_an_epoch_reads`, `a_map_with_fields_of_a_later_release_reads` and `a_heartbeat_with_fields_of_a_later_release_is_answered` | 11 | each fixture reads |

### 12.2 The black-box contract of ownership

These tests are in `crates/tierstore/tests/ownership_contract.rs`. They drive the nodes only through their S3 fronts and `/metricz`, with the in-process cluster above, so that clocks can be stepped (T10 forbids asserting elapsed real time).

- `two_nodes_never_both_answer_a_write_behind_put_of_one_key`. Three nodes run with a fixed list of seeds. Each seed drives a schedule of puts of a few keys at `page` on every node. Between steps it cuts LAN and store links, kills owners and the assigner, and starts drains. The test asserts:
  - for each key, the `(node, epoch)` pairs of the `page` answers, in the order the steps committed them, never move back to a lower epoch;
  - one epoch belongs to one node;
  - after every schedule and a flush, the upstream holds each key's last answered write, except where the schedule made the exception of 6.4, which the test names.
- `a_dead_owners_prefix_is_owned_again_within_the_stated_bound`. The owner of a key's slot is stopped, and the clocks are stepped. At the bound of 6.3 plus one heartbeat, a put of the key on a surviving node is answered at `page`. One step before `lease·(1 + 2ρ) + fence_margin`, it is not.

`tierstore-blackbox` gains one case against the released binary: two nodes and `fake-s3`. A put at `disk` of one key goes on each node. Then `tierstore outbox leave` runs on the owner, and a put of the key on each node follows. The case waits on the progress events of the leave (the verb's return and the `tierstore_owner_slots` gauge), never on a timer. It asserts that each answer's `x-tierstore-owner` names one node per epoch, and that the key's slot moved without a `page` answer from both. A failover needs a lease to expire in real time, so it is tested only in the in-process contract above, where the clock is stepped. That keeps the case fast and timer-free (B9, T10).

### 12.3 Why the list is complete

Each list in sections 3 to 9 has a row:

- **the unit**: each rule of 3.1, its three refusals, the digest, the fixture, one configuration;
- **the assigner**: election, granting only inside its lease, the seal, grant order, a cloned id, its own loss;
- **each answer of a forward**: owned, misdirected, held for a grant, waiting, unreachable, unsigned, and multipart and copy;
- **each step of failover**:
  - the lapse and the void at the trailer;
  - the bound and the wait from a seal;
  - drift;
  - each ordering of a late upstream write: its `HEAD` before or after the new write, its landing before or after it, a late delete, and a late write-through;
  - a record of an older epoch;
  - `404` and `409`;
  - the epoch metadata and the probe;
- **each fate of an uncopied record**: fenced, away briefly, a hand-over;
- **each move**: drain, a body across its start, the gap, a drain called off, join, leave, the plan;
- **each read path**: owner, cache, unreachable, one shard;
- the barrier and the flush;
- each format.

The contract tests hold the two promises of sections 1 and 6: one owner per key at a time, and a stated bound on ownership after an owner's death.

## 13. What changes in ack-levels.md and in the slices

### 13.1 Where ack-levels.md points here

- **D4 and 4.3**: `writers = "node"` means the prefix's keys are owned, slot by slot, by the cluster's nodes. There are no claims. The rest of 4.3 is as it was: plain puts overwrite, create-only conflicts, and a `412` from a live indexed key.
- **4.2**: the cost of option (a) is the ownership of this page.
- **D8 and 8.2**: reads ask the owner first (section 8).
- **5.2 and 5.3**: order holds per group and shard; a group flush asks every member (section 9).
- **6.5**: a hand-over keeps the node's slots (6.6).
- **7.1**: every upstream write carries the epoch and is a compare-and-set, under a valid lease (6.2, 6.4).
- **Section 9**: there is no `outbox.node`, because the id is generated. A report is written when its content changed, at most every `report_interval`. A node that returns with a new disk is a new node, and its old id is a lost one. Fenced records are a loss cause.
- **Section 10**: `why="fenced"` is a new value.
- **12.1 and 12.2**: the tests of ownership are in section 12 here.
- **Section 13**: an upstream for write-behind must offer the conditions of 6.4.
- **Section 14**: the configuration rows of section 10 here.
- **Section 16 and Q1**: as in 13.2 below.

### 13.2 In the slices of ack-levels.md section 16

| ack-levels.md slice | State | Under this design |
|---|---|---|
| 1. Lane files | built (komira-ai/tierstore#736) | **changed additively** by O5: the epoch field in the record header, with its fixture (11) |
| 2. The index | built (komira-ai/tierstore#732) | **changed additively** by O5 and O6: each record's slot and epoch, a count of unpassed records by slot for the drain, and the `fenced` state |
| 3. The copier | built (komira-ai/tierstore#735) | **stays**; O5 adds the lease gate, the cut at lapse and the compare-and-set write to it |
| 4. Configuration and headers | open (komira-ai/tierstore#734) | **stays as it is**: it has no `outbox.node`, `state_prefix` or claims, and it refuses `writers = "node"`; O1 adds `shard_segments` and O3 the ownership keys |
| 5. Server write and read paths | queued | **stays**; behind the refusal, a node owns every slot, as one node does |
| 6. Hand-over and the lock | queued | **stays**, and carries the node id (6.6) |
| 7. Back-pressure and a failed sync | queued | **stays** |
| 8. Claims, reports, losses, verbs; `writers = "node"` enabled | queued; waits for this design | **changed**: slices O1 to O6 **replace** the claims. Slice 8 keeps the reports, the losses, `outbox list`, `drop` and `lost`, the metrics and the docs, and adds `fenced`. It enables `writers = "node"` only after O1 to O6. |
| 9. Order groups, barriers, flush | queued | **changed**: order per shard, and a group flush fans out (section 9); needs O4 |
| 10. Measurement | queued | **changed**: adds the forwarded `page` and `disk` rows (5.3) |
| 11. `cold` through a two-tier upstream | not queued | stays; Q4 asks whether configuration C waits for `If-Match` in the proxy |

### 13.3 Order of work: the new slices

One pull request each, all before slice 8 enables `writers = "node"`. Until then the refusal of slice 4 keeps every prefix closed, so nothing a user runs depends on half-built ownership.

| Slice | What | Needs |
|---|---|---|
| **O1. Slots** | The slot function and its fixture; `shard_segments`, its load rules and the configuration digest (3.1); the map's JSON and its read of unknown fields (4.2). A pure library. | none |
| **O2. The assigner** | Election on `lease.rs`; granting only inside the assigner's lease; the seal; map writes with `If-Match`; the balance plan (7.3); grant bookkeeping, a cloned id, and the waits of 6.3. A library over `Backend`, driven by an in-process peer fake. | O1 |
| **O3. The peer channel and the node's lease** | `peer_listen`, signing with `peer_key`, heartbeats and grants, finding the assigner, the node id file, the lease on the `CLOCK_BOOTTIME` clock, acceptance and the void at the trailer (6.1), lapses (6.2). | O2, slice 5 |
| **O4. Forwarding and owner reads** | Classifying every write (multipart and copy included), the forward, the misdirected retry, `forward_wait`, owner reads ahead of the cache, listings of one shard (sections 5 and 8). | O3 |
| **O5. Fencing** | The epoch in the lane record and the index; the epoch metadata and the compare-and-set on every upstream write of an open prefix (6.4); the gate and the cut at a lapse; fenced records and their verbs (6.5); the start probe. | O3, slice 3 |
| **O6. Moves and the contract** | Drains, `drain_wait`, join, leave and `moves_parallel` (section 7); the contract tests of 12.2 and the `tierstore-blackbox` case. | O4, O5 |

O1, O2 and O3 go in that order, then O4 and O5 in parallel, then O6. Slice 8 then needs O6 and slice 7, and slice 9 needs O4.

## 14. Decisions

- **Fixed 16,384 slots, not ranges or prefixes**: there is nothing to split, the map has a bounded size, and the spread is within about 6% at 1,000 nodes (3.1, 3.2).
- **The order group is part of the shard key**, so a barrier's records are always on its owner (3.1).
- **The configuration that decides slots is checked against a digest in the map** rather than trusted to match: a mismatch would make two owners (3.1).
- **Leases over the LAN, the decision in the upstream**: the upstream is the only shared truth tierstore can rely on, but renewing 1,000 leases in it costs $1,944 a month at list price (4.4), and the LAN costs nothing.
- **The assigner runs inside the nodes**, elected by `lease.rs`'s lease: no new service, and the lease is code that already runs (4.2).
- **The assigner grants only inside its own lease**, so a sealed assigner that still reaches the nodes cannot renew a lease that a new assigner has given away (4.2).
- **The owner's lease (20 s) is about twice an assigner election**, so an assigner's loss lapses no owner (4.3).
- **Forward, not redirect**: the local mount and unmodified S3 clients cannot follow a redirect (5.1).
- **Every write of an open key goes to its owner**, multipart and copy included: a non-owner's write could overtake the owner's record of the same key (5.1, 5.2).
- **A record is accepted at its trailer, under the lease, in state `owned`**, so acceptance has one instant that the lease covers (6.1).
- **Fencing is the record's epoch, the epoch in each object's metadata and the store's compare-and-set on every upstream write, not a lease check alone** (6.4).
- **A dead owner's uncopied records are fenced, not copied automatically**: the ack level said they live on one node, and copying them late could replace a newer write (6.5).
- **Moves drain, not transfer**: the copier exists, and `max_age` bounds a drain (7.1).
- **Owner reads, ahead of the cache**: a client's own write must be readable through its own node once that node is no longer the writer (8.1).
- **The node id is generated into the outbox directory**: one shared configuration, and a node is its disk (section 1).
- **`writers = "node"` keeps its name**: its meaning, that one node owns each key, holds, and renaming it would churn komira-ai/tierstore#734 for nothing.

## 15. Open questions

- **Q1. Locality and zones.** Slots spread a node's own writes over every node, so most puts are forwarded, and across zones each forwarded GB costs about $0.02 (4.4). **Recommendation**: build slots as above. Run a cluster within one zone. Measure the forwarded rows in slice 10, and add an affinity preference (by node or by zone) to the assigner only if the hop or the transfer cost matters.
- **Q2. Fenced records.** A dead owner's uncopied writes are kept and named for the operator, not copied automatically. **Recommendation**: keep them for the operator (Kafka's `acks=1` rule). Copying them later can replace a newer write or bring back a deleted key without an error, and the ack levels already say those writes live on one node.
- **Q3. Lease length.** A 20 s lease gives a failover of about 23 s (about 31 s with the assigner) and rides through an assigner's loss. A 10 s lease would fail over in about 13 s, but an assigner's loss (about 10 to 12 s, 4.3) would lapse every owner for a moment, with `503` on writes of open prefixes. **Recommendation**: 20 s.
- **Q4. Configuration C.** The two-tier proxy refuses `If-Match` today, so a node whose upstream is the proxy cannot fence its upstream writes by compare-and-set. **Recommendation**: refuse write-behind there at start until the proxy offers `If-Match` on `PUT` and `DELETE`. The alternative, the lease alone, leaves the pause window of 6.4 open for every write, not only for the named exception.
- **Q5. Report cost at scale.** ack-levels.md's reports, every 10 s from 1,000 busy nodes, cost $1,296 a month on S3 Standard at list price (4.4). **Recommendation**: write a report only when it changed, as 13.1 says. Keep 10 s until a deployment of that size exists.
- **Q6. The peer channel's transport.** Peer calls are signed but not encrypted. **Recommendation**: signed HTTP on the LAN now, as the S3 front is served today. Add TLS when a deployment's network needs it.

## Sources

- Kafka 4.1 configuration: <https://kafka.apache.org/41/configuration/broker-configs/>, <https://kafka.apache.org/41/configuration/producer-configs/>; KIP-631 <https://cwiki.apache.org/confluence/display/KAFKA/KIP-631%3A+The+Quorum-based+Kafka+Controller>; KIP-101 <https://cwiki.apache.org/confluence/display/KAFKA/KIP-101+-+Alter+Replication+Protocol+to+use+Leader+Epoch+rather+than+High+Watermark+for+Truncation>; KIP-279 <https://cwiki.apache.org/confluence/display/KAFKA/KIP-279%3A+Fix+log+divergence+between+leader+and+follower+after+fast+leader+fail+over>; KIP-98 <https://cwiki.apache.org/confluence/display/KAFKA/KIP-98+-+Exactly+Once+Delivery+and+Transactional+Messaging>; KIP-951 <https://cwiki.apache.org/confluence/spaces/KAFKA/pages/263424791/KIP-951+Leader+discovery+optimizations+for+the+client>; operations <https://kafka.apache.org/41/operations/basic-kafka-operations/>
- Bigtable: <https://static.googleusercontent.com/media/research.google.com/en//archive/bigtable-osdi06.pdf>; Chubby: <https://www.usenix.org/legacy/event/osdi06/tech/full_papers/burrows/burrows.pdf>; HBase book: <https://hbase.apache.org/book.html>; HBASE-2593 <https://issues.apache.org/jira/browse/HBASE-2593>
- Dynamo: <https://www.allthingsdistributed.com/files/amazon-dynamo-sosp2007.pdf>; Cassandra: <https://cassandra.apache.org/doc/latest/cassandra/architecture/dynamo.html>, <https://raw.githubusercontent.com/apache/cassandra/trunk/conf/cassandra.yaml>; CEP-21 <https://cwiki.apache.org/confluence/display/CASSANDRA/CEP-21%3A+Transactional+Cluster+Metadata>; lightweight transactions <https://docs.datastax.com/en/ddac/doc/datastax_enterprise/dbInternals/dbIntLtwtTransactions.html>
- FoundationDB: <https://apple.github.io/foundationdb/architecture.html>, <https://www.foundationdb.org/files/fdb-paper.pdf>, <https://github.com/apple/foundationdb/blob/main/design/recovery-internals.md>, <https://github.com/apple/foundationdb/blob/main/design/data-distributor-internals.md>
- SlateDB: <https://github.com/slatedb/slatedb/blob/main/rfcs/0001-manifest.md>; WarpStream: <https://docs.warpstream.com/warpstream/overview/architecture>, <https://docs.warpstream.com/warpstream/kafka/configure-kafka-client/configure-clients-to-eliminate-az-networking-costs>; Neon generations: <https://raw.githubusercontent.com/neondatabase/neon/main/docs/rfcs/025-generation-numbers.md>
- S3 conditional writes and deletes: <https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html>, <https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-deletes.html>; performance: <https://docs.aws.amazon.com/AmazonS3/latest/userguide/optimizing-performance.html>; prices: <https://aws.amazon.com/s3/pricing/>, <https://aws.amazon.com/blogs/aws/up-to-85-price-reductions-for-amazon-s3-express-one-zone>; MinIO: <https://docs.min.io/aistor/developers/s3-api-compatibility/>
- "Leader Election With S3 Conditional Writes": <https://www.morling.dev/blog/leader-election-with-s3-conditional-writes/>; "How to do distributed locking", on martin.kleppmann.com
