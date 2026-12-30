# The reworked hot tier: a put answered in S3 Express, the cold copy behind it

Status: **proposed, not built.** This page is the design that step T25 of [mojo-tierstore.md](mojo-tierstore.md)
waits on. It answers that page's open question 9. No code, format or setting changes with it. It was read against main
at the merge of komira-ai/tierstore#1012 (step T22). Each claim about today's code names its file. Figures are marked as
in [ack-levels.md](ack-levels.md): **measured** (with its source), **inferred** (from measured figures or from code, and
how) or **estimate** (no measurement behind it). Rule ids (B8, B16, B20, R9, T10, T11) are those of `AGENTS.md`.

[mojo-tierstore.md](mojo-tierstore.md) section 1.1 sets the target: "a put is answered once the object and its marker
are in the hot store (S3 Express), and the cold store is S3 Standard". The same section takes today's two-tier store out
of the first Mojo release ("the proxy, the entries, the marks, the reconciler and the lease"), and says the Mojo form
"follows the new design, not today's Rust code". [hot-tier-at-store-speed.md](hot-tier-at-store-speed.md) (cited as
HTS) is a different page: it extends the Rust proxy's marker protocol ([put-without-lock.md](put-without-lock.md), cited
as PWL) for an Express hot tier, and part of it is in the Rust code (`crates/tierstore/src/stub.rs`, `put_one_wave` in
`crates/tierstore/src/tiered/plain_put.rs`, `crates/objstore-s3/src/s3/express.rs`). This page takes from both what still
holds once every store call can be conditional, and says what it leaves out.

## 0. Recommendations

| # | Decision | Recommendation | Section |
|---|---|---|---|
| D1 | Question 9: the marks model | **Replace it.** Keep one marker state, named by the key, written by puts and ended by copiers. Drop locks, `gone`, `WANT`, `CLEARING`, reaping and the lease as a fence. Check the new protocol with a model that drives the real Mojo engines (section 2). | 2 |
| D2 | What a put waits for | Two writes, the marker first: the key's marker in the marks bucket, then the object (or a delete's tombstone) at its key in the hot store. That is the `hot` level. `cold` waits for the writer's own copier as well. | 3.2, 3.6 |
| D3 | What a read reads | The hot store alone, then the cold store only behind a stub. The hot store holds an entry for every key the store holds: an object, a stub or a tombstone. | 3.4 |
| D4 | How an object reaches cold | The writer's copier: T22's `Copier` queue with a new attempt that copies hot to cold by compare-and-set on both tiers. | 3.7 |
| D5 | How a hot copy is let go | By last use, not age. One keeper, chosen by today's lease object, keeps an LRU of the hot objects. Writes and the reads that reach the hot store feed it, through use reports the nodes write. It replaces a copied object by a stub. | 3.8 |
| D6 | When a store is down | Hot down: puts and reads that need hot fail with 503; the local cache still serves its hits. Cold down: puts at `hot` and reads of hot objects are unaffected; copies wait; `cold` puts answer 503 after `barrier_wait`. | 3.9 |
| D7 | Configuration | No new key. The served `[hot_store]` keys are today's names. Every other key of today's `[hot_store]` is refused by name. | 1.3 |
| D8 | Formats | Additive. Reuse the marker body, the stub value, the lease, `_tiering/usage` and `_tiering/format`, each with new optional parts. Add two objects: the tombstone and the use report. | 5 |

## 1. The end state

### 1.1 What a client sees

A node of this shape runs the S3 front, the local cache and the two-tier store in one process (configuration C of
[ack-levels.md](ack-levels.md) section 1.4): `[local_cache]` over `[hot_store]` (an S3 Express One Zone directory
bucket) over `[cold_store]` (an S3 Standard bucket). Every node of a zone names the same two buckets and the same marks
bucket.

- **A plain put** is answered `200` once its marker and then its object are in the hot store: two waves, and nothing
  else. No HEAD, no lock, no cold request. Two plain puts of one key both succeed,
  and the one the hot store took last is the key's value, as on S3 (PWL, "match S3 exactly").
- **A create-only put** (`If-None-Match: *`) is the same two waves, with the object written create-only. The hot store's
  own answer decides whether the key exists, because every key the store holds has an object or a stub in the hot store
  (section 3.4). Of racing create-only puts exactly one wins, and the others get `412`. A cold outage refuses none of them.
- **An `If-Match` put** compares the client's tag with the key's write token (3.1). It takes a HEAD of the hot store
  as well, sent beside the marker.
- **A delete** is answered `204` once the key's marker and then a tombstone of the key are in the hot store.
- **A GET or HEAD** costs one hot request when the object is in the hot store. An evicted object costs that request and
  one cold read. A HEAD of an evicted object is answered from its stub, with no cold request.
- **A LIST** is in key order, as S3 lists a general purpose bucket, and shows every acknowledged write (section 3.5).
- **The ETag** of every object is its write token: the 128-bit token each put carries in its metadata (3.1). It is the
  same in the hot store, behind a stub and in the cold store. So `If-Match` works over both tiers, and the local cache
  keeps what it reads.
- **The levels** of [ack-levels.md](ack-levels.md) keep their meaning. The node's own level is `hot` (the object and
  its marker are in the hot store). `cold` waits for the cold copy as well. `page` and `disk` are the outbox in front of
  the tier, under a prefix one node owns, as T22 built them.

### 1.2 What each store holds

| Store | Holds | Written by |
|---|---|---|
| hot bucket (Express) | at each key: the object, or a **stub** (zero bytes; metadata naming the evicted object, 3.8), or a **tombstone** (zero bytes; metadata naming the delete, 3.3). Under `_tiering/`: `format`, `lease`, `usage`, and the use reports `uses/<proxy id>/<n>` | puts and deletes (objects, tombstones); the keeper (stubs, tombstone removal, `lease`, `usage`); every node (its use reports) |
| marks bucket (Express, same zone) | at most one **marker** per key, named exactly by the key, from before a write's object is sent until its copy to cold is made | puts and deletes create or advance it; copiers delete it |
| cold bucket (Standard) | the copies: each object with its write token as user metadata (`x-amz-meta-write-token`) | copiers only |

There are no entries (`_entries/`), no registrations (`_tiering/proxies/`), no journal and no locks.

### 1.3 What an operator writes

The node file has the three tables. `[hot_store]` serves these keys of today's release, with today's meanings and
defaults (`crates/tierstore/docs/configuration.md`, the `[hot_store]` tables):

| Key | Used for |
|---|---|
| `kind = "s3"`, `bucket`, `endpoint`/`endpoints`, `region`, `credentials_file`/`credential_source`, `credential_profile` | the hot bucket |
| `marks_bucket` | the marks bucket. **Required** when the hot bucket is a directory bucket. The default, `<bucket>-marks`, is not a directory bucket name, because a directory bucket's name must end in `--x-s3` (`is_directory_bucket` in `crates/objstore-s3/src/s3/express.rs`). |
| `conditional_delete` | must be `true` (3.1); a start probes it once, as today |
| `budget`, `high_water`, `low_water` | the eviction trigger (3.8) |
| `copy_parallel`, `retry_min`, `retry_max` | the copier (3.7), and the poll of a retried `cold` delete (3.3) |
| `lease_ttl` | the keeper's lease (3.8) |
| `usage_interval`, `usage_refresh`, `proxy_usage_stale_after`, `usage_scan_interval` | use reports, the usage object and the keeper's full listing (3.8) |
| `usage_stale_after` | the age of the usage object past which `/usagez` answers 503, as today |
| `marks_page` | the page size of the keeper's marker listing (default 1,000; S3 gives at most 1,000 names a page) |
| `abandoned_upload_after` | the keeper's abort of hot multipart uploads (0, off, by default) |

Every other key of today's `[hot_store]` is refused by name, with the refusal the Mojo loader already uses
(`src/tierstore_config/tierstore_config/scan.mojo`, `not_served`). Section 4 gives the reason for each group of keys. A
node file has no other new setting. `[cold_store]` needs `kind = "s3"` and `conditional_delete = true` (the Mojo default,
`src/tierstore_config/tierstore_config/cache.mojo`), because a copier deletes from the cold store with `If-Match` (3.7).
`[[policy]] ack = "cold"` is served on such a node. Today the Mojo loader refuses it unless
`local_cache.upstream_level = "cold"` (`cache.mojo`). On this node `cold` is a level the node can confirm (3.6), and
`upstream_level` stays `hot`.

**First start.** The first node over a new hot bucket writes `_tiering/format` create-only, naming the protocol of this
page (5.1). A start refuses a hot bucket whose format object names any other phase, and a hot bucket with no format
object that lists any key (one listing page). The second check catches a bucket of today's protocol from before its
format object. A start refuses a new hot bucket over a cold bucket that already holds keys. Such a pair needs `tierstore stub-backfill --apply` first. It writes a stub
for each cold key and writes the format object last.
Without it, a key that lives only in cold would read as absent (3.4). Each check runs once, at start (rule B20).

**Today's hot buckets are refused, and there is no migration in place.** A start refuses a hot bucket of today's
protocols by name: a format object that says `active-marks` (the marker protocol) or `active` (the entry protocol).
Nothing converts such a bucket's markers, entries, locks or registrations, and no deployment has data to carry over.
The two-tier store "runs nowhere in production" (HTS section 11, the answer to its Q7). The files of this repository
that name `[hot_store]` are examples (`crates/tierstore/config-examples/`, `packaging/storage-node.toml`). An operator
who does have such a pair changes it over this way:

1. Stop its writes.
2. Wait until the marks bucket lists no marker (for `active`, the hot bucket lists no `_entries/` key) and the Rust
   release reports a `copy_lag` of 0 in `_tiering/usage`. `copy_lag` alone does not count a delete whose cold object
   is still there (`crates/tierstore/src/entry_reconciler/usage.rs` counts the bytes under `DIRTY` markers with a hot
   object), and a backfill would stub such a key back.
3. Start this tier on a new hot bucket and a new marks bucket over the same cold bucket, after `stub-backfill --apply`.

The Rust release's `stub-backfill` does not do this
(`crates/tierstore/src/server/verbs/stub_backfill.rs`). It refuses unless the format object says `active-marks`,
takes `LOCK(EVICT)` on each key's marker, writes a stub of the cold tag alone (`Stub::of(&object.tag, None)`) and never
writes the format object. T25 writes the verb for this protocol (step T25g). Its dry run stays the default. Each
stub it writes names the cold ETag, size, time, content type and user metadata from a HEAD of the cold key. Its token
is the cold object's `x-amz-meta-write-token`, or the cold ETag as it stands when the object has none, so a client's
`If-Match` on a tag it read from the bucket before keeps working. It writes `_tiering/format` last.

### 1.4 What does not change

- The S3 API the front serves, the local cache and its `[[policy]]` keys, and the outbox and its levels (step T22).
- The cold bucket's objects: whole objects under their keys, readable by any S3 client.
- `server.proxy_id` names the process. It keeps the meaning it has today: kept across restarts, one per process over
  the shared stores (`configuration.md`).

## 2. Question 9: keep the marks model, or replace it

**Recommendation: replace it.** The new model keeps the method of `crates/tierstore-model` and not its protocol.

### 2.1 Why not keep it

`crates/tierstore-model` checks the marker protocol of PWL against a hot store whose DELETE is unconditional. Its own
header states this: "a plain, unconditional DELETE" (`crates/tierstore-model/src/lib.rs`). That fact, measured on the
farm's MinIO (PWL C-1: "DELETE with wrong etag 204, object deleted"), is the reason for most of the protocol's states:

- the lock (`LOCK` with `OVERWRITE`, `DELETE`, `EVICT`, `COPYBACK`, `COLDLAND`), so that the calls that destroy or
  replace a hot object are made one at a time (PWL 7.5, rule A8);
- its refresh, its lease, `queued_call_margin` and the leader's reap, so that a dead or stalled holder does not block
  its key forever (`crates/tierstore/src/tiered/lock_hold.rs`, `crates/tierstore/src/entry_reconciler/reap.rs`);
- registrations, heartbeats and `departure`, so that the reaper can tell a dead owner from a live one
  (`crates/tierstore/src/registrations.rs`);
- `CLEARING`, so that only the owner deletes a marker (rule A9);
- `gone` and `tombstone_hold`, so that a delete is acknowledged before the cold copy is gone (`marks_delete.rs`).

Express judges `If-Match` on DELETE as well as on PUT (HTS section 1, from the AWS documentation; HTS 9 lists a probe of
the answer for an absent key). When every call that removes or replaces can name the version it read, no actor has to
exclude another: a call that lost the race fails, and its caller reads again. HTS took the first steps, the one-wave put,
conditional eviction and stubs, and its model check found three holes in them (HTS 4.4: a CAS that dropped the marker's
`put` field, a plain DELETE that removed a later put, and a LIST that read markers before the hot page). This page takes
the rest of those steps. With them, the states above guard against nothing that can still happen.

Three more reasons:

- The model imports no tierstore code. It restates the protocol by hand (`crates/tierstore-model/Cargo.toml`: no
  dependency), so nothing ties its verdicts to `marks.rs` or the reconciler. A new model can drive the real engines (2.3).
- It is a Rust crate. The tier is Mojo code (rule T11), and the Rust workspace is deleted at step T24.
- [mojo-tierstore.md](mojo-tierstore.md) section 5.1 already leaves today's two-tier objects out of the formats the two
  binaries share.

What is kept from `crates/tierstore-model`: the breadth-first explorer with state fingerprints and a shortest
counterexample (`src/explore.rs`); the online linearizability tracker against a one-key register with put, create-only
put, `If-Match` put and delete (`src/lin.rs`); the liveness check from quiescence (rule A4); and the habit that each
negative variant must be rejected by a named rule (`src/marks/config.rs`, `Flaw`). The three HTS counterexamples become
scenarios of the new model (section 6). `crates/tierstore-model` stays as it is until T24 deletes the Rust tree.

### 2.2 The new model's invariants

Each invariant is about one key. "Truth" is the value the hot store holds at the key: an object's token, or absent for a
tombstone or no object. A stub's truth is the token it names.

| Id | Invariant | Checked as |
|---|---|---|
| H1 | Every put or delete answered `2xx` takes effect at one point between its start and its answer, and only a later write undoes it. | the tracker of `lin.rs`, fed the truth after every step |
| H2 | A GET, HEAD or LIST answers only values the key held while the request ran. | each read's answer against the values truth took during it |
| H3 | Create-only and `If-Match` behave as on S3: one winner among racers; `412` only if the key held a refusing value; `404` only if it was absent. | each answer against the truth while it ran |
| H4 | A key that holds a value has an object or a stub at its key in the hot store. | a state check |
| H5 | A stub names only a token whose object the cold store holds. | a state check |
| H6 | Every call to a store that removes or replaces, other than a client's own write, is conditional on what its caller read (`If-Match` or `If-None-Match: *`). That includes the keeper's delete of a use report. | a step check: the model's store fails the step otherwise |
| H7 | A marker is deleted only by a caller that read it, then found cold holding the token of the hot state it read after the marker. Also: the marker was created by the caller's own answered write (a put, or a delete) and never written back (`gen` 0), or it had settled (3.1). | a step check |
| H8 | From quiescence (no client request open), the copiers and the keeper reach a state with no marker and no tombstone, where cold equals truth. | the liveness pass of `explore.rs` |
| H9 | Every client request ends within a bounded number of its own store calls. Each loop of 3.2 and 3.4 runs again at most once, then answers `503`. The poll of a retried `cold` delete (3.3) reads the hot key at most once per doubling from `retry_min` to `barrier_wait`, then answers `503`. | a terminal check: no client stuck |
| H10 | No object or tombstone that is not yet in the cold store is in the hot store without a marker, except a write that landed after its lifetime (3.10). | a state check |

### 2.3 How they are checked

- **A model check that drives the real engines.** Every engine of the tier is sans-IO, as T22's `Copier` is
  (`src/tierstore_cache/tierstore_cache/outbox_copier.mojo`: it hands out the next store call and takes its answer). That
  covers the put, the delete, the read, the list, the copier attempt and the keeper. The model's stores are three
  in-memory linearizable maps (hot, marks, cold) with exactly the conditions of 3.1. The explorer runs every interleaving
  of the engines' calls. It adds a crash of a node or of the keeper between any two calls, and a write whose answer is
  lost but which landed. It also adds a write whose request is still in flight and lands later, up to its lifetime: a
  guard, not a clock, as in `tierstore-model` (`src/lib.rs`, "The model has no clock"). Bounds: one key, two nodes and
  the keeper, up to three requests per node, one crash. Each verdict is "no counterexample within the bounds", never a
  proof.
- **Negative variants.** Each rule of 3.2 to 3.8 has a variant that breaks it, and the check must reject it with the
  invariant named in section 6.
- **Property tests** of the formats and of the copier attempt's table, on the in-memory stores.

The explorer and the tracker are Mojo test code of `tierstore_upstream` (a port of `explore.rs` and `lin.rs`, about 470
lines in Rust: `wc -l crates/tierstore-model/src/explore.rs crates/tierstore-model/src/lin.rs`). They run in the pull
request check, as the model's tests run in `ci.yml` today. The checks of the largest scenarios run on the farm, as
`tierstore-model`'s `all` did for HTS 4.4.

## 3. How it works

### 3.1 What the stores must do, and the write token

The hot store, the marks bucket and the cold store must each offer: a create-only PUT (`If-None-Match: *`, `412` on an
existing key); `If-Match` on PUT, on DELETE and on GET; user metadata kept on an object; and strong read-after-write for
GET, HEAD and LIST. Amazon S3 and Express both do (HTS section 1). A start checks the one condition a store may ignore,
`If-Match` on DELETE, once per store: the probe that `hot_store.conditional_delete = true` runs today
(`crates/tierstore/docs/operations.md`, "Conditional delete"). A store that fails it is refused.

Every write the tier makes of an object, a tombstone or a multipart upload carries a new 128-bit **write token** in
`x-amz-meta-write-token`, as every single PUT of `tierstore_upstream` does today (`src/tierstore_upstream/README.md`). A
token names one write. It is the version this page compares, and it is the ETag the front answers. Express ETags are
random strings, not MD5s (HTS section 1), and a store's ETag changes when the object moves between tiers. The token does
neither. The store's own ETag is used only as the `If-Match` value of the next call on the same store.

**Every call has a deadline.** Write T for `server.s3_request_timeout`. A put sends its object only within T of
sending its marker, or it answers `503` and sends nothing more. A copier attempt or a keeper step sends each write
only within T of its first read, or it stops and starts again. The client cuts each request at T plus its body at
`server.s3_min_bytes_per_sec` (the time "a write may take", `configuration.md`). So every effect of a put or of an
attempt that moves `len` bytes lands within its **lifetime**:

L(len) = 2T + len / `s3_min_bytes_per_sec`

counted from its first request. With `s3_min_bytes_per_sec` 0, which `configuration.md` allows, a request is cut
at T whatever its body, and L(len) = 2T. The bound is inferred from the two limits. A store may still apply a request after the
client cut it, which is the residual of 3.10.

**Settled.** A caller that must know no earlier write or attempt on a key can still land waits for the key to settle.
The marker and the hot key's ETag must stand unchanged for L(`len`) on the caller's own monotonic clock, counted from
its first read of them, as `MarkBooks` counts `orphan_after` today (`crates/tierstore/src/entry_reconciler/marks.rs`).
Here `len` is the marker's, the largest body its lineage has named (a write-back keeps the larger). The settling
caller's own change of the hot key does not start the wait again: the removal of a tombstone by the copier that found
the key settled. Every request sent before its first read had landed by then, and a new write changes the marker.

**What settling costs.** With the defaults, `s3_request_timeout` 60 s and `s3_min_bytes_per_sec` 1 MiB a second
(`configuration.md`), L is at least 120 s. A 64 MiB body adds 64 s, to 184 s. These figures are inferred from the two
defaults. That is four times `barrier_wait` (30 s, the most a `cold` write waits, 3.6). It follows that:

- **Ending a marker.** A marker with `gen` 0, created by its copier's own answered write (a put or a delete), ends as
  soon as its copy is made (3.7 step 5). Every other marker stands no sooner than L after its last change. That means
  a written-back one (`gen` above 0), one the keeper adopted (3.8, which writes it back first), and one whose writer
  died. It ends at the next retry or adoption pass after that: within `retry_max` (60 s), or `usage_interval`
  (10 s) for the keeper.
- **What a standing marker costs.** While it stands it is one more name in the marker listing of every LIST under its
  prefix (3.5 step 1), and one HEAD of the hot store in every LIST page whose key range holds it (3.5 step 3). A put
  of its key also pays the write-back's two round trips (3.2).
- **The cold level.** A delete at `cold` whose marker has `gen` 0 passes as soon as its cold delete lands, as a put
  does. That covers any delete of a key that no other write touched since its last copy. One whose marker has `gen`
  above 0 waits for the key to settle (3.7 step 3), so with the defaults it cannot pass within `barrier_wait`, and
  neither can any `cold` write of its order group after it (3.6). It is answered `503 SlowDown` with `Retry-After`
  set to `retry_min`, so that the client's retry comes while the tombstone still stands. The delete stands in the hot
  store at `hot`. A `cold` put never waits for settling: its record passes once the cold store holds its token (3.7
  step 4).
- **A retried `cold` delete.** Retrying such a delete must not start the wait again. So a delete at `cold` reads the
  key's hot state before its barrier (3.6 step 1):
  - **no object** (no tombstone either): the key is absent in both stores, because a tombstone is removed only once
    cold holds no object (3.7). The delete is answered `204` with no write, as S3 answers a delete of an absent key.
  - **a tombstone**: it writes nothing and reads the hot key again. It is answered `204` once the key holds no object
    and no tombstone. The earlier writes of its group count for its barrier as they would for its own write. If no
    marker names the key (the residual of 3.10), it first creates one create-only, naming the tombstone's token, so
    that the keeper adopts it once it settles.
  - **anything else**: a delete like any other.
  Any node can make this wait, since it reads only the hot store. A later write of the key in the meantime ends the
  wait, and the retry is a delete like any other. While no keeper runs (3.9), a tombstone whose writer died stays,
  and so does the `503`.
- **A dead node's writes.** Adoption (3.8) and crash points P2 to P5 (3.10) wait L too.

**A marker that never settles.** `gen` is never reset; a marker's lineage ends only when the marker is deleted. A key
written again within L of each previous write, again and again, keeps its marker for as long as the writes go on. Each
write gives the marker a new `nonce`, and each change starts the wait again. The copies still go on: each write's
record passes when the cold store holds its token (3.7 step 4), so `cold` puts are answered and the key can still be
let go (3.8). What it costs is the listing above, for the whole run of writes: one marker name in each LIST of the
prefix and one HEAD in each LIST page that holds the key. Such markers number about the keys written in any window of
L plus `retry_max`, plus the keys whose copy is behind (estimate). The marker ends no sooner than L after the key's
last write, at the next retry after that.

**The cold ETag is not unique.** S3 Standard gives a single-part object stored without SSE-KMS the MD5 of its bytes as
its ETag. So two writes of the same bytes have one ETag, and a stale `If-Match` on it still matches. The protocol
therefore:

- decides each hand-off by the cold token: an eviction and a marker's end read the token from a HEAD of cold;
- makes a cold delete only once the key has settled.

One window is left, crash point P12 of 3.10.

### 3.2 The put

1. **The marker**, to the marks bucket, **create-only**. The body is today's marker body (`crates/tierstore/src/marker.rs`):
   `v`, `key`, `st = "DIRTY"`, `gone = false`, `dirty = true`, `owner` (the proxy id), `nonce` (`<boot>.<counter>`),
   `put` (the new token). It adds these optional fields: `seq` (the writer's sequence number, 3.7), `group` (the order
   group of [ack-levels.md](ack-levels.md) 5.2), `len` (the body length) and `gen` (0). If the marker exists (`412`),
   read it and write it back with `If-Match` on the tag read. The write-back keeps its `put`, `owner` and `seq`, keeps
   the larger `len`, adds 1 to `gen` and takes a new `nonce`. If it moved, or was gone, this runs once more, then the
   put answers `503`.
2. **The object**, once the marker is in and within T of sending it (3.1): to the hot store at its key, a plain PUT
   (or create-only for `If-None-Match: *`). It is streamed once and hashed as it goes (rule B16), and carries its token.
3. **The answer:**

| Marker | Object | Then |
|---|---|---|
| in | `200` | answer `200`, ETag = token |
| in | `412` (create-only) | read the key's hot state. A tombstone means the key is absent: write again with `If-Match` on the tombstone. No object means the tombstone was just removed: write create-only again. Each runs once more at most; a second loss reads the state again for the answer below, or is `503`. An object or a stub means the key exists: answer `412`, and end the marker if this put created it (3.7). |
| in | `409` (`ConditionalRequestConflict`, a conflicting write or delete during a conditional write, HTS section 1) | as `412` on the create-only path; on the `If-Match` path, read the key's hot state and compare again, once |
| in | error or no answer | answer `503`. The object may land later, and its marker makes the copy happen. |
| error | not sent | answer `503`. Nothing of the put is in the hot store, or only a marker (crash point P2, 3.10). |

**Why the marker goes first.** A key whose hot object has not reached the cold store then always has a marker (H10). So
a reader that finds no marker for a key knows the cold store holds the key's value, and a LIST needs no read of the hot
store for unmarked keys (3.5). HTS 4.1 sends the two writes together. Then an object can land before its marker, which
is HTS counterexample 3, and `crates/tierstore/src/tiered/mark_listing.rs` answers it by listing the hot store first.
A directory bucket lists in no order (3.5), so that answer is not open here. The cost is one more round trip to the
marks bucket on each put (open question 3).

The write-back in step 1 keeps the `put` of the marker, not this put's own token. The token a marker names is the
oldest write that may still be on its way, and a copier waits for it (3.7). Writing this put's token instead lets a
copier end the marker while the older write is still in flight. When that write lands, nothing records the copy owed
(HTS counterexample 1). A put that finds a marker pays two more round trips. That happens only for a key written again
before its last copy finished.

An **`If-Match` put** sends a HEAD of the hot key beside the marker. Once the token (or a stub's token) equals the
client's tag, it writes the object `If-Match` on the hot ETag just read. When the HEAD or the write ends in an
answer other than `200`, the put ends the marker if it created it, as the create-only row does. Another token answers `412`. No object, or a
tombstone, answers `404`. A conditional write that loses a race reads again once: the race is usually an eviction
replacing the object by a stub with the same token. If the token then differs, it answers `412`.

A **multipart upload** takes its token at `CreateMultipartUpload`. Its parts go to the hot store as they come, and the
completion is the put of the object: the marker, then the completion, with the table above. No upload is ever
begun in the cold store.

### 3.3 The delete

A delete is a put of a tombstone. The marker, then a plain PUT of a zero-byte object at the key, carrying a new token
and the metadata `x-amz-meta-tierstore-tombstone`. The answer table is that of 3.2. A plain delete and a plain
put of one key race as on S3: the later write wins. A tombstone hides whatever the cold store still holds of the key.
Once the key has settled (3.1), the copier deletes the cold object, removes the tombstone with `If-Match`, and ends the marker (3.7). A delete of a
key that does not exist costs the same two writes. A delete at `cold` first reads the key's hot state. Over no object it is
answered at once, and over a tombstone it writes nothing and waits for that tombstone to be removed (3.1, "What
settling costs"). `DeleteObjects` is one such delete per key.

The tombstone replaces today's `gone` marker, and with it the marker read on every hot miss. A read never has to look
past the hot store to learn that a key is deleted.

### 3.4 The get and the head, and in which order

1. The local cache, as today: a hit is served, revalidated as its `[[policy]]` says.
2. The hot store, one GET (or HEAD):
   - an object: served; the hot store's answer is the answer;
   - a tombstone, or no object: `404`;
   - a stub: go to 3;
   - any other error: the error (`503`). The cold store is not asked, because a cold copy may be older than what the
     hot store holds (today's rule, `crates/tierstore/docs/metrics.md`, "a hot outage does not show as cold reads").
3. The cold store: GET of the key with `If-Match` on the cold ETag the stub names. A ranged read keeps its range. A HEAD
   stops at 2: the stub names the size, the time, the content type and the user metadata of the object (3.8).
4. If the cold store answers `404` or `412`, read the hot key once more:
   - a tombstone or no object: a delete ran during the read, so `404`;
   - an object: a put ran during the read, so serve it as in 2;
   - a stub with another cold ETag: read cold by that ETag, as in 3, once; a second miss is `503`;
   - the same stub (the same cold ETag and token): the cold store lost an object it held, so `500`, logged with the
     key.

A GET with a `Range` of a zero-byte stub is answered `416` by the store. The read then makes one HEAD to tell a stub from
an empty object, as `crates/tierstore/src/tiered/read.rs` does today.

The local cache keeps what it reads under the token. Express ETags break today's fill (HTS section 3), and the token
removes that break.

### 3.5 The list

1. **Markers first.** List the marks bucket under the client's prefix, every page, and sort the names in memory. A
   directory bucket lists in no order and refuses `start-after` (HTS section 1), so a listing of it is read whole.
2. **Then the cold page.** List the cold store from the client's `start-after` or continuation, in key order.
3. **Then the hot state of each marked key in the page's key range:** one HEAD each. An object or a stub is listed with
   its size and token. A tombstone or no object is left out.
4. Merge the two in key order, with the marked keys taking their hot state. Repeat until the page is full. The front
   folds the delimiter, as today.

The order matters. A marker is written before its object and ends only after its cold copy is made (3.2, H10). So a
key whose marker the listing did not see held, when the markers were read, the value the cold page read after them
gives (or a later one). A LIST costs one listing request per 1,000 markers under the prefix (the S3 page limit;
`marks_page`). It also costs the cold pages and a HEAD per marked key in range. The number of markers is the copy
backlog. A listed object's ETag is the one its tier gives: the token for a marked key, and the cold store's ETag
otherwise, because a listing carries no metadata. That is a limit T25 adds to `crates/tierstore/docs/limits.md`, beside
its rule that the ETag of a hit may differ from the ETag of a miss.

### 3.6 The ack levels

| Level | Answered when | On this node |
|---|---|---|
| `page`, `disk` | the outbox has the record ([ack-levels.md](ack-levels.md) 6) | only under a prefix one node owns, as T22 built it; the outbox's copier then puts the record through 3.2, which answers it at `hot` |
| `hot` | the marker and then the object (or tombstone) are in the hot store (3.2) | the node's own level, and the default |
| `cold` | `hot`, and the writer's copier has made the cold copy (3.7) | served; it is a barrier |

A put at `cold` is a barrier in the sense of [ack-levels.md](ack-levels.md) 5.2, with one more step:

1. It waits until every earlier write of its order group has passed `cold`. That covers the outbox's records (first they
   reach the hot store, then the copier copies them) and the tier's own records.
2. It is written as in 3.2.
3. It waits for its own copy.

The wait is at most `barrier_wait` (`[local_cache.outbox]`, 30 s when the table or the key is left out). Past it the put
is answered `503 SlowDown` with `Retry-After`. If the put was already written in step 2, the answer says so in its
message: the object stays in the hot store and its copy goes on. This is the only way a table can commit so that a loss
of the zone cannot leave its manifest in cold without its data. The data is written at `hot`, its copies run in
parallel, and the manifest is written at `cold`. A put at `hot` is no barrier for the cold copies, so they are not made
one at a time.

### 3.7 How an object reaches the cold store: the copier

Each node runs one copier over the writes it has answered or left open. It is T22's `Copier[C: Clock]`
(`src/tierstore_cache/tierstore_cache/outbox_copier.mojo`) with these parts kept:

- `copy_parallel` copies at once;
- the records of one key in sequence order;
- retries from `retry_min` doubling to `retry_max`, with no limit on attempts;
- kept records, and the watermark of each order group.

Its records come from the writer's own puts and deletes, not from lane files. A record is the key, the token, the
sequence number, the group and the length. The body is read from the hot store, not from a lane. The new part is one
**attempt**, in place of `copier_copy.mojo`'s:

1. HEAD cold: its ETag `c` and its token, or absent.
2. GET hot, with its ETag `h`. This read comes after 1: if a later write's copy had already reached cold at 1, hot
   already held that later write at 2.
3. Make cold equal to what 2 found:

| Hot holds | Cold holds | Call |
|---|---|---|
| an object, token `t` | token `t` | none |
| an object, token `t` | another token, or absent | PUT cold with `If-Match: c` (or `If-None-Match: *` when absent), the body streamed from the GET of 2 (`If-Match: h`), with `t` as its token |
| a tombstone | an object | DELETE cold with `If-Match: c` |
| a tombstone | absent | once the key has settled (3.1), or at once under the `gen` 0 rule of step 5: DELETE hot with `If-Match: h`, so the tombstone goes and the key reads as absent. Before that, none: a copy sent before the delete, create-only on the absent key, may still land. |
| a stub | anything | none: a stub stands only for a copied token (H5) |
| no object | absent | none |
| no object | an object | none, and logged with the key: H4 is broken. The marker is not ended. |

   A `412` or `409` on any of these calls means another writer or copier moved first: the attempt starts again at 1.
   A cold delete of the tombstone row is sent only once the key has settled, or under the `gen` 0 rule of step 5.
   The same holds for the removal of the tombstone. The wait guards against an earlier write's copy that is still
   streaming. This page takes it that S3 judges a create-only write when it completes, which is the worst case;
   HTS open question 3, which T25 measures, is whether it refuses earlier.
   Any other failure is retried or kept, as T22's copier does (`copier_error.mojo`, `CopyError.can_pass`).
4. The record **passes** once the cold store holds its token or a later write's (or the key is absent after its
   tombstone). A `cold` put waits for this.
5. Then the marker is **ended**: read it (tag `m`), then HEAD hot and cold. The marker is deleted with `If-Match: m`
   only when cold holds the token of that hot state (or both are absent), and one of these holds:
   - its `gen` is 0, it names this copier's own write (a put or a delete), and that write was answered `200` or
     `204`;
   - the key has settled (3.1).
   A `gen` above 0 means another write, or the keeper (3.8), wrote the marker back, and an object or a copy may
   still be on its way. A `gen` 0 marker has had one write and one attempt only: the writer's own, one at a time per
   key. The keeper's adoption writes the marker back before it copies, so no copy of the keeper's can be in flight
   under a `gen` 0 marker. A `412` means a
   put moved the marker, which stays for its next reader.

**When a write can no longer land.** A copier knows its own put's object landed when the put was answered `200`. For
any other write (another node's, or its own put that was answered `503`), it waits for the key to settle (3.1).

**A key written by two nodes at once.** Say node A's put and then node B's put of one key are both answered. Both
copiers run the attempt. Each attempt ends with cold equal to the newest hot state it read. Each cold write is
conditional on the cold ETag that attempt read. So an older copy cannot replace a newer one. B's write-back set `gen` to 1, so
A's copier cannot end the marker at once even though it names A's put. It is ended once the key has settled.

### 3.8 The keeper: adoption, eviction by last use, usage

One process per hot bucket is the **keeper**. It holds today's lease object `_tiering/lease`: taken create-only,
renewed by `If-Match` every third of `lease_ttl`, and taken over once its tag has stood unchanged for `lease_ttl` on the
taker's monotonic clock (`crates/tierstore/src/lease.rs`). The lease only saves work. Every write the keeper makes is
conditional (H6), so two keepers at once, after a takeover that raced a slow renewal, make no wrong write. The keeper
does three things.

**Adopt.** Every `usage_interval` it lists the marks bucket. For each marker whose key has settled (3.1) it first
writes the marker back with `If-Match` (`gen` plus 1, a new `nonce`), so that the writer's own `gen` 0 end (3.7 step
5) can no longer apply. Then it runs the attempt of 3.7, in the order of the markers' `owner`, `nonce` boot and `seq`. Such a marker belongs
to a node that died or restarted before it copied. While cold is down, a live node and the keeper may both retry one old
marker. That costs requests, not correctness.

**Let go by last use.** The keeper keeps an `LruIndex` (komira `containers`, which `src/tierstore_cache` already uses
for `obj/`) of the hot objects that are not stubs or tombstones, with their sizes. A **use** is a write of the key, or a
read the hot store answered with an object. Each node writes a **use report** every `usage_interval` in which it had
any use: `_tiering/uses/<proxy id>/<n>`, written create-only, naming the keys it wrote (with size and token), read and
deleted.

**How big a report gets.** A report names each key at most once, with its last use in the interval. An entry is at
most 1,024 bytes of key (S3's limit on a key) and about 100 bytes besides (estimate); a key escaped for JSON can be
longer. The uses a node holds between reports are charged to the `Memory` budget of the resource manager
(`docs/design/resource-budgets.md`). That budget is half the lower of RAM and the cgroup's limit, read at start
(`crates/tierstore/docs/limits.md`). A report is cut early, before its `usage_interval` is up, when it reaches a
sixteenth of that budget: the share each of the put directory's tables takes (`limits.md`, set). A node holds at
most the report it is filling and the one it is sending, so at most an eighth of the budget. When both are full, the
uses that come next are dropped and counted. That is crash point P10, an older order, and no invariant. The keeper
reads a report as a stream and applies each entry as it comes, so it never holds one whole.

The keeper reads each report, applies it and deletes it with
`If-Match` on the tag it read. When the sum passes `high_water` of `budget`, the
keeper lets go of the least recently used objects until the sum is below `low_water`. For each:

1. HEAD hot (ETag `h`, token `t`), HEAD cold (ETag `c`, token).
2. If cold's token is not `t`, the object is not copied. If no marker names the key, the keeper runs the copy attempt
   first (the residual of 3.10 left it unmarked). Then it moves on. While the marks bucket cannot be read, nothing is
   let go.
3. Otherwise PUT a stub at the key with `If-Match: h`. The stub value is today's
   (`crates/tierstore/src/stub.rs`: `tag=<h>;token=<t>`) with the new parts `cold=<c>;size=<n>;modified=<time>`. The
   stub carries the object's content type and user metadata. A stub whose metadata would pass the store's 2 KiB limit
   on user metadata is not written: the object stays, and the keeper logs it.

**By count, when memory runs short.** Each entry of the index is charged to the memory budget of
[mojo-tierstore.md](mojo-tierstore.md) 3.5. That budget is a real limit: `--check-config` adds the index's charge to
the pools, the connection state and the tree-list budget at deploy. A charge it refuses makes the keeper let go by
count as well as by bytes. It takes the least recently used objects, by last use, through the same three steps, until
the new entry's charge is taken. Only an object whose cold copy holds its token can go, as above. While none can go,
the new entry is not added and is counted, and the next full listing finds that object, as for a lost use report
(P10).

The index is seeded at takeover, and again every `usage_scan_interval`, by one listing of the hot bucket. Its order
then is each object's time of last write, the only time a listing gives. The use reports order it from there. A report
lost with its node leaves the order a little older than the truth until the next listing. The listing also HEADs each
zero-byte object it lists. A tombstone that no marker names (the residual of 3.10, for a delete) gets the attempt of
3.7.

**Usage.** Every `usage_interval` the keeper writes `_tiering/usage` as today: `hot_bytes` is the index's sum, and
`copy_lag` is the bytes the markers name. A node reads it every `usage_refresh`. A put to a node whose usage is at
`budget` is answered `503 SlowDown`, as a full hot tier is answered today (`crates/tierstore/src/tiered/entry_put.rs`,
`hot_full`). A usage object older than `proxy_usage_stale_after` is taken as not full, as today. The keeper also aborts
hot multipart uploads older than `abandoned_upload_after`, when that is set.

### 3.9 When a store is down or slow

| Store | Puts and deletes | GET and HEAD | LIST | Copies and eviction |
|---|---|---|---|---|
| hot down | `503`: the hot store is where a put lands, and nothing lands elsewhere | the local cache's hits are served; the rest `503` | `503` when a marked key is in the page | stop; retried |
| hot slow | as slow as the hot store's PUT; each request bounded by `server.s3_request_timeout` | as slow as its GET | as slow as its HEADs | as slow |
| marks bucket down | `503` (the marker comes first) | unaffected | `503` | markers are not ended; nothing is let go (3.8 step 2) |
| cold down | `hot`, `page`, `disk`: unaffected. `cold`: `503` after `barrier_wait`, the write kept and copied later | hot objects, and a HEAD of a stub, unaffected; a GET behind a stub `503` | `503` | copies retry with back-off; nothing new can be let go, so usage climbs, and at `budget` puts are `503` |
| cold slow | `cold` puts wait longer | a GET behind a stub as slow as cold | as slow as cold | the copy lag grows |
| no keeper | unaffected | unaffected | unaffected | the writers' own copies go on; a dead node's markers wait for a keeper; nothing is let go; the usage object goes stale, so puts are not refused for space |

No path falls back from the hot store to the cold store on an error. The emergency cold landing is not kept (section 4).

### 3.10 Crash points

| | Crash | What it leaves | Who finishes |
|---|---|---|---|
| P1 | a node before its wave | nothing | — |
| P2 | after the marker landed, before the object was sent | a marker naming a token that never lands | the keeper, once the key has settled (3.1): it runs the attempt of 3.7 and ends the marker |
| P3 | while the object is on its way | a marker naming a token that may land up to its lifetime later | the keeper, once the key has settled |
| P4 | after both, before the answer | an object and its marker; the client saw no answer | the keeper, once the key has settled |
| P5 | after the answer, before the copy | the same, answered | the keeper, once the key has settled |
| P6 | a copier between its cold write and the marker's end | cold equal to hot, and a marker | the next attempt finds cold holding the token and ends the marker |
| P7 | a copier between the cold delete and the tombstone's removal | a tombstone, cold absent | the next attempt removes the tombstone |
| P8 | the keeper during an eviction | the object, or the stub | either is a correct state; the next pass goes on |
| P9 | the keeper | a lease that lapses after `lease_ttl` | the next keeper lists the hot bucket and the marks bucket |
| P10 | a node with its unsent use report | uses missing from the order | the next full listing |
| P11 | **the loss of the zone** | the writes and deletes not yet copied are lost; a deleted key whose cold copy was not yet deleted is back. This is the `hot` level's stated loss ([ack-levels.md](ack-levels.md) 1.1: "lost with its zone"). `copy_lag` bounds it in bytes. | the operator: a new hot bucket, `stub-backfill --apply` over the cold bucket, then the nodes start |
| P12 | not a crash: a copier's cold delete of the tombstone row, sent within T of its reads, lands after a later put of the same bytes was copied, over the one MD5 ETag (3.1) | cold without the later put's copy, while its marker stands (a marker ends only on the cold token, H7) | the next attempt copies it again. A `cold` answer given in that window held for at most L. A cold bucket whose ETags differ for every write (SSE-KMS) has no such window (open question 4). |

A residual remains, the same one today's protocol states (PWL 7.3, R3'). A store may apply a write after the writer's
request was cut and after its lifetime has passed. If it lands after a copier has ended its marker, it is an unmarked
object or tombstone in the hot store (the exception of H10). The keeper finds an object when it reaches the end of
the LRU (3.8 step 2), and a tombstone at its next full listing (3.8), and copies either then. Until then a LIST shows
the older cold value.

### 3.11 Bounds, and where each comes from

| Bound | Value | Source |
|---|---|---|
| a write's or an attempt's lifetime | L(len) = 2 × `server.s3_request_timeout` + `len` / `server.s3_min_bytes_per_sec` | the client's own limit on a request, and the rule that the second request of a put or an attempt is sent within one request timeout of its first (3.1) |
| copies at once | `copy_parallel` (16) | today's key |
| retry | `retry_min` (1 s) doubling to `retry_max` (60 s) | today's keys, and T22's `CopierConfig` |
| `cold` wait | `barrier_wait` (30 s) | the outbox's key ([ack-levels.md](ack-levels.md) 5.2) |
| hot bytes | `budget`, `high_water`, `low_water` | today's keys: the operator's limit on what the hot bucket may cost |
| listing page | `marks_page`, default 1,000 | S3 gives at most 1,000 names a page |
| stub metadata | 2 KiB of user metadata | S3's limit on user metadata |
| keeper lease | `lease_ttl` (30 s) | today's key |
| use reports, usage | `usage_interval` (10 s), `usage_refresh` (1 s), `proxy_usage_stale_after` (30 s), `usage_scan_interval` (24 h) | today's keys |
| the keeper's index | the memory budget of [mojo-tierstore.md](mojo-tierstore.md) 3.5; past it, eviction by count (3.8) | the memory `--check-config` adds up at deploy against the configured limit and the memory `host_probe` reports |
| one use report | a sixteenth of the memory budget | the memory budget: half the lower of RAM and the cgroup's limit, read at start (`crates/tierstore/docs/limits.md`); the share is the one the put directory's tables take |

No body is held whole (rule B16): the copier streams the hot GET into the cold PUT, as today's copier does
(`crates/tierstore/src/entry_reconciler/copier.rs`). The tier sets no size cap of its own. The keeper's index takes one
entry per hot object, about 100 bytes plus the key (**estimate**, as [ack-levels.md](ack-levels.md) 6.3 estimates the
outbox index). It is charged to the memory budget of [mojo-tierstore.md](mojo-tierstore.md) 3.5, a real limit, and the
keeper lets go by count when a charge is refused (3.8).

## 4. What is not kept, and why

| Today | Where | Why it goes |
|---|---|---|
| the entry protocol (`_entries/`, `HELD`/`PENDING`/`SEALED`), `entry_rounds`, `held_ttl`, `delete_wait`, `delete_poll_min`, `delete_poll_max`, `step_attempts`, `step_retry_min`, `step_retry_max` | `entry.rs`, `tiered/entry_*.rs`, `entry_reconciler/work.rs` | five waves and three durable writes per put, for a hot store with no conditional DELETE ([ack-levels.md](ack-levels.md) 2.1) |
| the lock and its keeping (`LOCK`, `lock_lease`, `lock_refresh`, `lock_wait`, `queued_call_margin`) | `marks.rs`, `tiered/lock_hold.rs` | every destructive call is `If-Match` (H6), so no call needs another to wait |
| `CLEARING`, `gone`, `tombstone_hold`, `read_window`, `read_retries` | `marker.rs`, `tiered/marks_delete.rs`, `tiered/mark_reads.rs` | a tombstone in the hot store does `gone`'s work, and a read never pairs a marker read with a cold read |
| `WANT` and the copy-back (`want_recent_limit`, `want_retry`, `copy_back_max`, `copy_back_max_bytes`, `copy_back_ttl`) | `marks_copy_back.rs` | the reading node's local cache holds what it read. A copy back costs an Express PUT for each cold read, and helps only other nodes' next read of that key. It is not in the approved plan (below). |
| registrations, heartbeats, `heartbeat`, `departure`, `deadline_margin`, peers | `registration*.rs`, `tiered/heartbeat.rs`, `tiered/peers.rs` | they let the reaper tell a dead lock owner. With no lock there is no reap, and a write's lifetime replaces a writer's liveness. |
| the lease as a fence (`lease_margin`, `require`, `while_held`) | `lease.rs`, `marks_leader.rs` | the keeper's writes are conditional; the lease object stays only to choose one keeper |
| the format phases and the planned pause (`drain`, `drained`, `writes_in_flight`, `format-epoch`, `entries`), `format_refresh` | `format.rs`, `tiered/pause.rs`, `server/verbs/` | there is one protocol. A later change of it is additive (B8), or it is a new bucket. `_tiering/format` stays, read at start only, to refuse a store of another protocol (5.1). |
| the stray sweep (`stray_grace`, `stray_interval`, `stray_rate`) | `marks_sweep.rs` | an unmarked object (the residual of 3.10) is found at the end of the LRU, where it must be copied before it can be let go |
| eviction by age of last write (`candidate_limit`, `tag_record_limit`, `evict_min_age`, `compare_range`) | `entry_reconciler/usage.rs`, `marks_evict.rs` | the owner's rule: the hot copy is let go by last use, not age. The cold token stands in for the byte compare. |
| the emergency cold landing (`emergency_cold_landing`) | `tiered/cold_land.rs` | it cannot be ordered against a put that reached hot (PWL R6', model rule A15), and it is off by default |
| `create_head_min_bytes` (a HEAD before a large create-only put) | `tiered/marked_put.rs` | its 64 MiB is an estimate. Whether Express refuses before the body is HTS open question 3, measured in T25 (open question 3). |
| `stable_etags` | `tiered/if_match_put.rs` | the token is always the ETag (3.1) |
| `listing_heads`, `list_marker_pages`, `listing_page_size`, `upload_listing_calls`, `scan_pages`, `idle_min`, `idle_max`, `stop_wait`, `lock_retry`, `first_beat_poll`, `lock_file`, `copy_concurrency`, `orphan_after`, `critical`, `lease_renew`, `lease_margin` | `server/config_entry.rs` | the passes, listings and waits they tune are gone: uploads live in the hot store alone, and a listing page is S3's. `orphan_after` becomes settling (3.1), a bound taken from the request limits. The lease renews every third of `lease_ttl`. |

**Not done: a read-back copy into the hot store.** No step copies a cold object back into the hot store when a node
reads it. It is not in the approved plan ([mojo-tierstore.md](mojo-tierstore.md) section 6). Before a later page
could propose it, it would need a measurement: of the reads that go to the cold store behind a stub, how many are of
a key another node read from the cold store since the key was let go. The hot store's request counts would give the
cost beside it, at one Express PUT for each copy back.

**Kept:**

- the marker's body and its marks bucket (3.2);
- the stub and `stub-backfill` (3.8, 1.3);
- the write token (3.1);
- the lease object (3.8);
- `_tiering/usage` and its reading by the nodes (3.8);
- the copier's argument that a cold write is conditional on the cold ETag (PWL I11);
- the conditional-delete probe at start;
- the metric families of the two tiers (`tierstore_hits_total{tier,op}` and the rest, `tierstore_store_request_seconds{tier,op}` with `tier` hot, cold or marks, `crates/tierstore/docs/metrics.md`);
- T22's copier queue (3.7).

## 5. Compatibility (B8)

### 5.1 Formats

| Format | Change | Fixture and test |
|---|---|---|
| marker body | new optional fields `seq`, `group`, `len`, `gen` | `marker_put.json` reads; a new `marker_seq.json` reads in the Rust test of `marker.rs` |
| stub value | new parts `cold`, `size`, `modified`; `Stub::decode` already skips parts it does not know (`stub.rs`) | a value with the new parts decodes in Rust to the same `Stub` |
| tombstone | new: a zero-byte object with a metadata entry naming its token (proposed: `x-amz-meta-tierstore-tombstone: token=<t>`; open question 2) | `stored-formats.md` row; Mojo encode and decode tests |
| use report | new: `_tiering/uses/<proxy id>/<n>`, JSON `{"v": 1, "written": [...], "read": [...], "deleted": [...]}`; a reader keeps unknown fields | `stored-formats.md` row; a fixture with an extra field reads |
| `_tiering/format` | a new phase word and epoch 4 for this protocol (open question 2) | the Rust release reads it as a phase it does not know |
| `_tiering/lease`, `_tiering/usage` | unchanged | today's fixtures |

### 5.2 The Rust release over these buckets

The Rust release answers every write `503` under a format phase it does not know. It makes no write there
(`crates/tierstore/src/format.rs`; `crates/tierstore/docs/operations.md`, "The format object and the pause of writes").
It would still serve reads, and it serves a tombstone as an empty object. So a node of this shape must not switch back
to the Rust release. The Mojo hook refuses it at `prepare`. The hostkeeper switch already runs `--capabilities` of both
releases there ([mojo-tierstore.md](mojo-tierstore.md) 5.4, item 2). The Mojo release lists a capability word for this
tier (open question 2), and refuses a switch to a release that lacks the word on a node file with `[hot_store]`. This is
a check at deploy, not a runtime gate (rule B20). The previous Mojo release on new data has the same answer: it refuses
`[hot_store]` by name today (T2). Two tests run each release on the other's input: `a_release_without_the_tier_refuses_a_hot_store_file`
and `the_rust_release_writes_nothing_under_the_new_phase` (section 6).

## 6. The tests T25 writes first

Each test fails before its code exists, and each names the defect it catches. Model scenarios are marked (M) and run in
the explorer of 2.3. The stores are the in-memory ones of 2.3: no network, no fixed port, no sleep, and an injected
clock for every bound (rules T10, T12).

| Test | Asserts | Catches |
|---|---|---|
| `a_put_sends_its_marker_then_its_object_and_nothing_else` | the store calls of a put are the marker, then, once it is in, the object | an object sent before its marker; a HEAD or a cold request back on the put path |
| `a_put_whose_marker_exists_keeps_the_markers_put` | after a second put of a key, the marker's `put` is the first token | a write-back that names its own token (HTS counterexample 1) |
| (M) `a_written_back_marker_is_not_ended_before_it_settles` | H10 when node B writes back a marker over A's copied put and B's object lands after A's copier read hot | a marker ended on the `put` it names while a later object is on its way |
| `a_put_past_its_marker_deadline_sends_no_object` | with the manual clock past T after the marker was sent, the put answers `503` and sends nothing | an object landing after the keeper took its key for settled |
| (M) `a_slow_cold_create_after_a_delete_does_not_bring_the_key_back` | H4, H8 with a copier's create-only cold PUT in flight across a delete | a tombstone removed because cold was absent |
| (M) `a_stale_cold_delete_of_the_same_bytes_loses_no_object` | on a cold store whose ETag is the hash of the bytes: H5 and H8 hold, and the window of P12 is the one counterexample to the `cold` level | a hand-off decided by the cold ETag |
| `a_409_on_a_conditional_put_is_answered_as_s3_answers_it` | create-only: `412`; `If-Match`: compared again once | racing writers answered `503` |
| (M) `two_puts_of_one_key_and_a_copier_converge` | H1, H8 over every interleaving, with a lost answer | a copier that ends a marker before the write it names landed |
| (M) `racing_create_only_puts_have_one_winner` | H3 | create-only decided by a node instead of by the hot store |
| `a_create_only_put_over_a_stub_is_412_and_over_a_tombstone_is_200` | the two answers, with no cold request | a key that lives only in cold being created again; a deleted key refused |
| `an_if_match_put_compares_the_token_not_the_store_etag` | `200` for the token's tag, `412` for another, `404` for a tombstone, and again after the object became a stub | If-Match against a tier's ETag, which changes when the object moves |
| (M) `a_delete_hides_the_cold_copy_until_it_is_gone` | H2 with a delete racing a GET of an evicted key | a read that serves the cold copy of a deleted key |
| `a_read_of_a_stub_reads_cold_by_its_etag_and_rechecks_hot_on_404` | `404` after a racing delete, the new value after a racing put, `500` with the key logged for a lost cold object | a missing cold object answered as absent; a racing put answered `500` |
| `the_full_listing_finds_an_unmarked_tombstone` | a tombstone with no marker gets the attempt | a late delete that never reaches cold |
| `a_hot_error_is_not_answered_from_cold` | `503`, and no cold request | a stale cold copy served during a hot outage |
| `a_head_of_a_stub_makes_no_cold_request` | size, time, type and metadata from the stub | a cold request on every HEAD of an evicted key |
| (M) `a_list_reads_markers_before_the_cold_page` | H2 for a LIST beside a GET, a put and a delete; the variants that read cold first, and that send the object beside its marker, are rejected | HTS counterexample 3 in the new form |
| `a_list_of_a_directory_bucket_is_read_whole_and_sorted` | on a fake that lists in no order and refuses `start-after`, the page is in key order | a page merged as if the bucket listed in order |
| `the_copier_writes_cold_only_on_the_etag_it_read` | each cold call names `If-Match` or `If-None-Match: *`; an older copy that loses its race reads again | an older copy over a newer one |
| (M) `no_destructive_call_is_unconditional` | H6 at every step of every scenario | a plain DELETE or replace by a copier or the keeper |
| `a_tombstone_is_removed_after_the_cold_delete_and_by_its_etag` | the order, and a put after the tombstone survives | a removal that deletes a later put (HTS counterexample 2) |
| `an_object_is_let_go_only_when_cold_holds_its_token` | no stub while cold holds another token; the unmarked one is copied first | the only copy of an object let go |
| `eviction_follows_last_use_not_last_write` | of two objects written in order, the one read since is kept | eviction by age |
| `a_use_report_moves_a_key_in_the_keepers_order` | a report of a read makes its key the most recent | uses lost between nodes and keeper |
| `the_keepers_index_lets_go_by_count_when_its_memory_charge_is_refused` | with a memory budget that holds three entries: a fourth object lets go of the least recently used copied one, by last use, while bytes are below `high_water`; with none copied, the entry is not added, is counted, and the next full listing adds it | an index that grows past the memory budget; eviction by count that ignores last use or lets go of an uncopied object |
| `a_stub_too_large_for_the_metadata_limit_keeps_the_object` | the object stays and is logged | an eviction that drops the object's metadata |
| `a_dead_nodes_marker_is_adopted_once_its_key_has_settled_and_not_before` | with the manual clock one tick short of L(len), nothing is sent; at L(len), the copy | an early adoption that races a slow write; or no adoption at all |
| `adopted_markers_are_copied_in_their_writers_order` | by `owner`, boot and `seq` | a torn table in cold after a writer's death |
| (M) `two_keepers_at_once_make_no_wrong_write` | H1, H5, H6 with a second keeper during a takeover | correctness resting on the lease |
| (M) `a_crash_at_each_point_is_finished` | P1 to P9 each reach H8 | a crash point that leaves a marker or a tombstone for ever |
| `a_cold_put_waits_for_earlier_writes_of_its_group_and_its_own_copy` | the order of the copies, and the `cold` answer | a manifest in cold before its data |
| `a_retried_cold_delete_writes_nothing_and_passes_once_the_key_settles` | with the manual clock: a `cold` delete over another node's write is `503` at `barrier_wait`. Its retry over the standing tombstone makes no write, only HEADs of the hot key, and is answered `204` once the tombstone is removed. A retry that comes after the removal is answered `204` at once with no write. A tombstone that no marker names gets one, create-only. | a `cold` delete whose retries each start the wait again, so it never passes |
| (M) `a_keeper_adoption_voids_the_writers_own_end` | H4, H8 with a keeper's adoption copy streaming while the writer's own attempt ends its `gen` 0 marker, then a delete of the key | a stale create-only copy landing after a delete's cold delete, which brings the key back |
| `a_cold_put_past_barrier_wait_is_503_and_its_copy_goes_on` | `503` with `Retry-After`; the copy lands later | a `cold` put answered at `hot` |
| `with_cold_down_hot_puts_are_answered_and_cold_puts_are_503` | answers and retry counts | the cold store back on the put path |
| `a_put_at_the_budget_is_503_and_a_stale_usage_is_not_full` | both | puts refused because the keeper stopped |
| `the_put_body_is_streamed_once_and_the_copy_streams` | a put of a 64 MiB body through a 1 MiB buffer pool, then its copy to cold. The peak bytes the put holds buffered, and the peak the copy holds, are each at most the pool's 1 MiB. The hot and cold stores receive the whole body, with the SHA-256 computed in that one pass. | a body held whole, or read twice (rule B16) |
| `a_hot_store_without_conditional_delete_is_refused_at_start` | exit 2, the probe named | a fence that is no fence |
| `a_directory_hot_bucket_needs_a_marks_bucket` | refused naming `marks_bucket` | the default `<bucket>-marks`, which is not a directory bucket |
| `each_key_this_tier_does_not_serve_is_refused_by_name` | every `[hot_store]` key of `configuration.md` not in the table of 1.3 | a key read and silently ignored |
| `a_start_over_another_protocols_format_is_refused` | `active-marks` and `active` refused by name, a bucket with no format object and a key refused, and nothing written to the bucket | two protocols over one bucket; a start that writes into today's bucket |
| `a_new_hot_bucket_over_a_cold_bucket_with_keys_is_refused_until_backfill` | refused; after `stub-backfill --apply` it starts | keys of cold read as absent |
| `stub_backfill_writes_full_stubs_and_the_format_last` | each stub names the cold ETag, size, time, type, metadata and a token (the cold ETag when the object has none); a dry run writes nothing; the format object is the last write | a backfilled key whose HEAD or `If-Match` differs from the bucket's before |
| `a_release_without_the_tier_refuses_a_hot_store_file` and `the_rust_release_writes_nothing_under_the_new_phase` | 5.2 | a switch back that serves tombstones as objects |
| `the_marker_stub_tombstone_and_use_report_fixtures_read` | 5.1 | a format change that is not additive |
| one negative variant per rule of 3.2 to 3.8 (M) | each rejected by its named invariant | a model that passes everything |

**Why this list is complete:**

- Each row of the answer tables of 3.2, 3.4 and 3.7 has a test.
- So does each store state of 3.9 and each crash point of 3.10 (P12 by the same-bytes scenario), except P10 (a use lost is a slightly older order, and
  not an invariant) and P11 (an operator's recovery, which the backfill test covers).
- So do each refusal of 1.3 and each format of 5.1.
- Each invariant of 2.2 has a model scenario and a negative variant.

## 7. The steps

T25 lands as these pull requests, in order. Each writes first the tests of section 6 that its column names. A model
scenario (M) drives engines, so it is written by the step that brings the last engine it drives. Until then it cannot
run. Each negative variant (M) lands with the scenario that rejects it. `no_destructive_call_is_unconditional` is a
check of every step of every scenario, so it lands with the first engines and runs over every scenario added after.

| Step | What | The tests of section 6 it writes first |
|---|---|---|
| T25a | formats: the marker fields, the stub parts, the tombstone and the use report, with fixtures and `stored-formats.md` rows; a library | `the_marker_stub_tombstone_and_use_report_fixtures_read` |
| T25b | the explorer and the tracker in Mojo test code | the toy-system tests of `crates/tierstore-model/tests/explore.rs` and `lin.rs`, ported; no test of section 6 |
| T25c | the put, delete and read engines, sans-IO, over the in-memory stores | `a_put_sends_its_marker_then_its_object_and_nothing_else`, `a_put_whose_marker_exists_keeps_the_markers_put`, `a_put_past_its_marker_deadline_sends_no_object`, `a_409_on_a_conditional_put_is_answered_as_s3_answers_it`, (M) `racing_create_only_puts_have_one_winner`, `a_create_only_put_over_a_stub_is_412_and_over_a_tombstone_is_200`, `an_if_match_put_compares_the_token_not_the_store_etag`, `a_read_of_a_stub_reads_cold_by_its_etag_and_rechecks_hot_on_404`, `a_hot_error_is_not_answered_from_cold`, `a_head_of_a_stub_makes_no_cold_request`, (M) `no_destructive_call_is_unconditional`. The stubs and tombstones these tests need are placed in the in-memory hot store by the test. |
| T25d | the copier attempt and the marker's end, on T22's queue; the `cold` level and its barrier | (M) `a_written_back_marker_is_not_ended_before_it_settles`, (M) `a_slow_cold_create_after_a_delete_does_not_bring_the_key_back`, (M) `two_puts_of_one_key_and_a_copier_converge`, (M) `a_delete_hides_the_cold_copy_until_it_is_gone`, `the_copier_writes_cold_only_on_the_etag_it_read`, `a_tombstone_is_removed_after_the_cold_delete_and_by_its_etag`, `a_cold_put_waits_for_earlier_writes_of_its_group_and_its_own_copy`, `a_cold_put_past_barrier_wait_is_503_and_its_copy_goes_on`, `a_retried_cold_delete_writes_nothing_and_passes_once_the_key_settles`, `with_cold_down_hot_puts_are_answered_and_cold_puts_are_503`, `the_put_body_is_streamed_once_and_the_copy_streams` |
| T25e | the keeper: lease, adoption, use reports, the LRU and stubs, usage | (M) `a_stale_cold_delete_of_the_same_bytes_loses_no_object` (H5 needs the keeper's stubs), (M) `two_keepers_at_once_make_no_wrong_write`, (M) `a_keeper_adoption_voids_the_writers_own_end`, (M) `a_crash_at_each_point_is_finished` (a dead node's writes are finished by adoption), `the_full_listing_finds_an_unmarked_tombstone`, `an_object_is_let_go_only_when_cold_holds_its_token`, `eviction_follows_last_use_not_last_write`, `a_use_report_moves_a_key_in_the_keepers_order`, `the_keepers_index_lets_go_by_count_when_its_memory_charge_is_refused`, `a_stub_too_large_for_the_metadata_limit_keeps_the_object`, `a_dead_nodes_marker_is_adopted_once_its_key_has_settled_and_not_before`, `adopted_markers_are_copied_in_their_writers_order`, `a_put_at_the_budget_is_503_and_a_stale_usage_is_not_full` |
| T25f | the list | (M) `a_list_reads_markers_before_the_cold_page`, `a_list_of_a_directory_bucket_is_read_whole_and_sorted` |
| T25g | configuration and start: the served and refused keys, the probes, the format object, the empty-cold check, `stub-backfill`, the capability word and the hook's refusal; the S3 front wiring; the operations and configuration docs; the metric families | `a_hot_store_without_conditional_delete_is_refused_at_start`, `a_directory_hot_bucket_needs_a_marks_bucket`, `each_key_this_tier_does_not_serve_is_refused_by_name`, `a_start_over_another_protocols_format_is_refused`, `a_new_hot_bucket_over_a_cold_bucket_with_keys_is_refused_until_backfill`, `stub_backfill_writes_full_stubs_and_the_format_last`, `a_release_without_the_tier_refuses_a_hot_store_file`, `the_rust_release_writes_nothing_under_the_new_phase` |

Needs: K24, T3, T8, T22 ([mojo-tierstore.md](mojo-tierstore.md) 6.2); from komira, `If-Match` on DELETE and on GET in
`objectstore_s3` (K15b). For speed, not correctness, it also needs Express session signing (separate komira work,
[mojo-tierstore.md](mojo-tierstore.md) section 6). HTS section 3 infers 13 to 19.5 ms on each Express request without a
session (**inferred** from one AWS run whose tables are not in this repository). It needs TLS to the stores' endpoints
as well: the S3 binding of `tierstore_upstream` dials plain TCP today (`src/tierstore_upstream/README.md`).

## 8. Decisions

- **The hot store is the index of keys** (D3): reads and create-only puts cost one hot request with no cold request and
  no marker read. The cost is a stub per evicted key and a backfill of a cold bucket that already holds keys.
- **A delete is a tombstone, not a plain DELETE of the hot object**: a plain DELETE of the hot object would let the cold
  copy show through until the copier deleted it.
- **The marker goes before the object, at one more round trip per put** (3.2): the other way to answer HTS
  counterexample 3 is a HEAD of the hot store for every key a LIST page shows. That is up to 1,000 reads per page, on
  every page.
- **The marker is created create-only and advanced by `If-Match`, keeping its `put`**: it is the one way a copier can
  tell that an older write may still land (HTS 4.4, counterexample 1).
- **Writers copy their own writes; the keeper copies only the dead's**: the `cold` level then needs no wake-up across
  nodes, and copies keep each writer's order.
- **No copy-back**: not in the approved plan; section 4 says what measurement it would need.
- **The keeper's index is charged to the memory budget, and lets go by count when the charge is refused** (3.8): the
  index grows with the number of hot objects, which `budget` does not bound.
- **A `cold` put that timed out is `503`, not a weaker `200`**: a level is a floor ([ack-levels.md](ack-levels.md) 1.2).
- **No fallback to cold on a hot error, and no landing in cold when hot is down**: either could serve or create a version
  older than one acknowledged.
- **LIST keeps today's two-ETag limit** rather than a HEAD per listed key.
- **Settling is taken from the request limits, not a new key**: `orphan_after` was a margin set by hand; the two
  limits already bound when a request can land.
- **The P12 window is stated, not closed by a new store requirement**: closing it means SSE-KMS on the cold bucket,
  which costs money (open question 4).

## 9. Open questions

1. **(the owner's: money)** What this tier costs on AWS per month, and whether it is worth it. Each write costs two
   Express PUTs (object and marker) and a marker DELETE. Each delete adds a tombstone PUT and a cold DELETE. Each
   eviction is a stub PUT. Each node writes one use report per `usage_interval` in which it had uses. Each live key that
   has left the hot store keeps a stub (HTS section 5 **estimates** $0.11 a month per million). A backfill is one PUT per
   cold key. Express prices are in HTS section 1.
2. **(the owner's: new published names)** The format phase word and epoch for this protocol. The capability word of
   5.2. The tombstone's metadata name. The metric families for the copier and the keeper (proposed:
   `tierstore_hot_unpassed_records`, `tierstore_hot_copy_seconds`, `tierstore_hot_kept_records`,
   `tierstore_hot_evictions_total`, `tierstore_hot_adopted_total`).
3. **(the owner's: a run on AWS)** T25's measurement: the put and read rows of HTS section 3 against this tier, with and
   without Express sessions, and what the marker's round trip before the object costs a put. Also whether Express refuses a create-only PUT of an existing key before its body (HTS open
   question 3), and whether CopyObject from a directory bucket to a general purpose bucket is faster than streaming
   through the node. It costs money and runs outside the pull request checks.
4. **(the owner's: money)** Should the cold bucket be required to give a new ETag for every write (SSE-KMS, at a
   KMS request per cold write and read), which closes the window of crash point P12, checked once at start?

