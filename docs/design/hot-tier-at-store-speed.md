# Puts and reads at the hot store's speed, and two writers of one key as on S3

Status: **proposed, not built.** This page changes no code, no format and no setting; the configuration keys and metrics it names are proposed. It extends [put-without-lock.md](put-without-lock.md) (the marker protocol of the two-tier proxy, cited as PWL) for a hot store that is an S3 Express One Zone directory bucket, and it replaces PWL 5.1 (the put), 5.4 (c) (the create-only put) and the local cache's HEAD before a put (PWL 5.16) once its steps (section 10) are built. Nothing changes until the design is approved. Figures are marked as in PWL: **measured** (with its source), **inferred** (computed from measured figures or read in the code, and how), **estimate** (no measurement behind it). The AWS figures come from one run of tierstore v0.3.241 on an i4i.xlarge in us-east-1 (cache on the instance's NVMe; hot tier and marks bucket in Express directory buckets in one zone; cold tier in S3 Standard), against S3 Express and S3 Standard read and written directly by `curl` with the same request shapes; p50 unless marked. Rule ids are those of `AGENTS.md`. A **wave** is a set of requests sent together; the time of a wave is the time of its slowest request.

## 0. The end state

What a client sees, through the S3 front of a node whose proxy has an S3 Express hot tier and an S3 Standard cold tier, with or without the local cache in front:

1. **A plain put** (no condition) is answered once the object and its `DIRTY` marker are both written in the hot store. The two writes are sent together, and nothing is sent before them: no HEAD, no marker read, no lock, no cold request. The copy to cold, the marker's `CLEARING` and its delete stay in the background, as today.
2. **A create-only put** (`If-None-Match: *`) is the same single wave: the object written create-only in the hot store beside the marker. The hot store's own answer decides "does the key exist", for keys in hot and for keys held only in cold, because an evicted key leaves a small **stub** object at its key in the hot store (section 5). No cold request is on the answer path, and a cold outage no longer refuses create-only puts.
3. **An `If-Match` put** (compare-and-swap) gives S3's answers over two tiers: 200 to exactly one of several racing writers with the right tag, 412 on another tag, 404 for an absent key, 409 when the key changed while the put ran (section 6). It costs more waves than S3's one; only its outcomes are promised, not its speed.
4. **Two writers of one key** end as they would on S3 directly, for each of the three kinds, on one node or on two, through the cache or not (the rules of section 2): plain puts both succeed and the last one the hot store took wins; of racing create-only puts exactly one succeeds and the others get 412; of racing `If-Match` puts with one tag exactly one succeeds. No reader sees a mix of two objects. The cold tier ends equal to the hot tier after the last write, at every crash point (section 4.2).
5. **A first read and a first range read** cost one request to the hot store on the answer path, the same request a client would send it directly, and the answer starts with its first bytes. A range read sends exactly the asked bytes first; what else the cache keeps is fetched after the answer, without fetching the asked bytes again (section 8).
6. **The speed:** each row of section 9 within a stated margin of the same request sent to S3 Express directly.

Four things make today's figures far from that, and three of them are not the protocol (section 3): the proxy signs every Express request with plain IAM credentials and no session, which this run shows as about 13 to 19 ms on every request; the local cache sends a HEAD before every create-only put; and the cache drops the copy of every object it reads from Express, because it takes Express's ETag for an MD5 and fetches the object a second time. The fourth is the protocol's own wave before the write (a hot HEAD; for a create-only put, a hot HEAD, a cold HEAD and a marker read).

## 1. Two writers of one key on S3

From the AWS documentation (the links are the sources; quotes are short):

- **Strong consistency and atomic keys.** "Amazon S3 provides strong read-after-write consistency for PUT and DELETE requests of objects in your Amazon S3 bucket in all AWS Regions", for new objects, overwrites and deletes, and for HEAD and LIST. "Updates to a single key are atomic ... you will get either the old data or the new data, but never partial or corrupt data." ([data consistency model](https://docs.aws.amazon.com/AmazonS3/latest/userguide/Welcome.html#ConsistencyModel); [PutObject](https://docs.aws.amazon.com/AmazonS3/latest/API/API_PutObject.html): "Amazon S3 never adds partial objects; if you receive a success response, Amazon S3 added the entire object.")
- **Plain PUT: both succeed, the last one wins.** "Amazon S3 does not support object locking for concurrent writers. If two PUT requests are simultaneously made to the same key, the request with the latest timestamp wins." Two writes are concurrent when the second begins before the first is acknowledged; "the order in which Amazon S3 receives the requests and the order in which applications receive acknowledgments cannot be predicted", and the way to learn the final value is a read after both acknowledgements ([consistency model](https://docs.aws.amazon.com/AmazonS3/latest/userguide/Welcome.html#ConsistencyModel)).
- **Create-only (`If-None-Match: *`): exactly one wins.** "If multiple conditional writes or copies occur for the same object name, the first write operation to finish succeeds. Amazon S3 then fails subsequent writes with a `412 Precondition Failed` response." A `409 Conflict` can come instead "if a delete request to an object succeeds before a conditional write operation on that object completes", and a PutObject may be retried on it ([conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html)). In-progress multipart uploads are not objects and do not count.
- **`If-Match: "<etag>"`: compare-and-swap.** The write takes effect only if the object's ETag equals the one given: 412 if it differs, 404 if there is no object, and 409 `ConditionalRequestConflict` "if a conflicting operation occurs during the upload", after which a client fetches the ETag again and retries ([conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html); [PutObject](https://docs.aws.amazon.com/AmazonS3/latest/API/API_PutObject.html)).
- **Conditional DELETE.** DeleteObject takes `If-Match` (412 on another ETag) "for both general purpose and directory buckets"; directory buckets also take `x-amz-if-match-last-modified-time` and `x-amz-if-match-size` ([DeleteObject](https://docs.aws.amazon.com/AmazonS3/latest/API/API_DeleteObject.html); [conditional deletes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-deletes.html)). The documentation disagrees with itself on the answer for an absent object (204 in the API reference, 404 in the user guide); section 9 lists a probe of it.
- **No charge for conditions.** "There is no additional charge for conditional reads, conditional writes or conditional deletes" ([conditional requests](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-requests.html)).

**What S3 Express One Zone does the same.** The same consistency ("strong read-after-write consistency for PUT and DELETE requests of objects in your directory buckets", [directory buckets](https://docs.aws.amazon.com/AmazonS3/latest/userguide/directory-bucket-high-performance.html)), the same conditional writes and the same conditional DELETE. **Measured** on this run's Express bucket (probes sent by the run; their output is not in this repository): `If-None-Match: *` on a new key 200, on the same key again 412; `If-Match` with the current ETag 200, with another 412; 20 rounds of 8 concurrent create-only puts of one new key, exactly one 200 and seven 412 in every round; `CompleteMultipartUpload` with `If-None-Match: *` over an existing key 412. An earlier run (2026-11-28) saw exactly one winner of 160 racing creates in every round.

**What it does differently** ([differences](https://docs.aws.amazon.com/AmazonS3/latest/userguide/s3-express-differences.html), [ListObjectsV2](https://docs.aws.amazon.com/AmazonS3/latest/API/API_ListObjectsV2.html), [CreateSession](https://docs.aws.amazon.com/AmazonS3/latest/userguide/s3-express-create-session.html)), and what this design depends on:

| Difference | Consequence here |
|---|---|
| "Entity tags (ETags) for directory buckets are random alphanumeric strings unique to the object and not MD5 checksums." The tag of this run's probe was 32 lowercase hex characters. | Every place that takes a 32-hex tag for the MD5 of the bytes is wrong on Express: the cache's tee (section 3), the copier's and the sweep's "same plain MD5" test, the same-bytes shortcut of PWL 5.4 (a). |
| No versioning, no Object Lock, no MD5 checksums (CRC32, CRC32C, SHA-1, SHA-256 are kept). | No change: the protocol uses none. |
| ListObjectsV2: results "not in lexicographical order"; `start-after` "not supported"; only prefixes ending in `/` with the `/` delimiter. **Measured:** the probe listed 50 keys "not sorted", and the run's leader logged `501 NotSupported: This bucket does not support start-after query parameter for ListObjectsV2 API` on every pass. | The leader's marker discovery, usage scan and stray sweep list with `start-after` from their second page and the sweep merge-joins two listings as if sorted: on Express they fail after the first page, so the copier and eviction stop (step 2 of section 10). The S3 front's own LIST over two tiers has the same dependency (Q8). |
| Session authentication: a `CreateSession` gives credentials for five minutes, "optimized for low-latency authorization of data requests"; requests are signed for the service `s3express` with `x-amz-s3session-token`. | tierstore signs every Express request with the instance role's keys for the service `s3` and no session (`crates/objstore-s3/src/s3/sigv4.rs`, read). The direct `curl` arm used a session. This is the likeliest cause of the fixed per-request cost of section 3 (inferred; step 1 measures it). |
| One zone, "99.95 percent availability"; storage $0.11 per GB-month, PUT $0.00113 and GET $0.00003 per 1,000, upload $0.0032 and retrieval $0.0006 per GB on every byte (us-east-1 price list published 2026-11-29). | Prices of section 5. |
| Appendable objects, `RenameObject`. | Not used. |

## 2. The rules: the same outcome as S3

"Node" is a process with its own proxy (and cache, if configured) over the shared hot and cold stores. "After both" means a read that starts after both writes were answered.

| Writers of key K | One node, no cache | Two nodes, no cache | Through the cache, one node | Through caches, two nodes |
|---|---|---|---|---|
| Two plain puts | both 200; a read after both returns the object the hot store took last, from any node | the same | the same: the cache sends each put to the proxy and keeps no copy of either when they overlap (`local_cache/write.rs`, `Writing`), so a read after both fills from the hot store | both 200; a read after both on the node whose put lost returns the winner only once its cached copy of its own put is dropped or revalidated: PWL's local-cache exception (I3), bounded by the key's `revalidate_after` (of its `[[policy]]`, else `local_cache.revalidate_after`); exact under a policy with `revalidate_after = "0s"`, at one upstream HEAD a hit, and an object named by its hash (`<prefix>l/<hex>`) is never checked (Q5, decided) |
| Two create-only puts of an absent key | exactly one 200, the others 412 (409 if a delete overlapped) | the same | the same: the cache passes the create-only put to the proxy and keeps a copy only of the one that won | the same (no cache answers a create-only put alone) |
| Create-only put of a key that exists in hot or only in cold | 412 | the same | the same | the same |
| Two `If-Match` puts with the tag the key holds | exactly one 200; the other 412, or 409 if it read the tag before the winner landed | the same | the same: passed to the proxy, no copy kept | the same |
| A plain put and a create-only put | either order: both 200 (create first), or the plain put 200 and the create-only 412 (plain first) | the same | the same | the same |
| A put and a delete | either order, as S3: the key ends with the put's object or absent, and a read after both agrees with that order | the same | the same: the cache forgets the key before and after each | as the first row for a cached copy |

And for every row: no read returns a mix of two objects or a version older than one acknowledged before the read began (PWL I2), and the cold tier ends equal to the hot tier (or absent where the key is absent) once the writes stop (PWL I4).

## 3. Where today's time goes

**Measured** (the run's result table, not in this repository; "tierstore" = tierstore with the cache over Express hot over Standard cold; "direct" = S3 Express directly; ms):

| Row | What it is | tierstore | direct |
|---|---|---|---|
| `create` | 1000 create-only puts of 200 B | 96.4 (p99 127.5) | 7.2 (p99 10.0) |
| `elb-4k-put` | 1000 plain puts of 4 KiB (elbencho) | 49.7 (p99 198.7) | 7.0 (p99 8.8) |
| `put-1m` / `put-8m` / `put-64m` | plain puts | 53.4 / 118.1 / 590.0 | 12.6 / 75.4 / 544.8 |
| `pair` | an 8 MiB create-only put and a 200 B create-only put, timed together | 261.7 | 82.6 |
| `consume-1` | first read of an 8 MiB object | 68.3 | 55.3 |
| `elb-4k-miss` | first read of a 4 KiB object | 23.8 | 4.7 |
| `seg-range-1` | first read of 256 KiB at offset 1 MiB of an 8 MiB object | 23.6 | 5.2 |
| `big1g-range-256k-1` | first read of 256 KiB of a 1 GiB object | 26.0 | 6.5 |
| `consume-2`, `seg-range-2`, `elb-4k-hit` | the same reads again (cache hits) | 11.8, 0.86, 0.48 | 54.9, 5.0, 4.7 |

Over S3 Standard alone (tierstore's cache over Standard against Standard directly) the first reads already match: `consume-1` 137.1 against 143.3, `seg-range-1` 103.2 against 112.8, `create` 28.8 against 27.3. So the gap is in the path to Express, not in the cache or the front.

**A fixed cost on every Express request (inferred).** A first read is one request from the cache to the proxy and one Express GET from the proxy (`local_cache/tee.rs`, `tiered/read.rs`, read; tierstore's read counters show no cold request). Yet each first read is 13 to 19.5 ms slower than the same GET sent directly, whatever its size: 19.1 ms for 4 KiB, 18.4 ms for 256 KiB of an 8 MiB object, 19.5 ms for 256 KiB of 1 GiB (a read the cache passes through and keeps nothing of), 13.0 ms for 8 MiB. Counting the waves each put makes (read in the code, below) at about 23.5 ms a wave (an Express request sent directly, 4.7 ms for `elb-4k-miss`, plus the 18.4 to 19.5 ms excess of the small reads above) predicts the puts: `elb-4k-put`, two waves, about 47 against 49.7; `create`, four waves, about 94 against 96.4. The direct arm signed with an Express session; tierstore signs with plain IAM credentials and no session (section 1). That the session is the cost is the likeliest reading, not a measurement: step 1 adds a per-request time histogram per store and measures both.

**The waves on the answer path today (read in the code):**

| Put | Waves | Requests |
|---|---|---|
| plain, new key | 2 | hot HEAD; then object (create-only) ∥ marker (create-only) (`tiered/plain_put.rs`, `marked_put.rs::land_marked`) |
| plain, key in hot | 4 to 5 | hot HEAD; marker GET; lock (create or CAS); [hot HEAD]; `If-Match` replace (`tiered/overwrite.rs`) |
| create-only, through the cache | 4 | the cache's HEAD through the proxy (hot HEAD; then marker GET ∥ cold HEAD); the proxy's own hot HEAD ∥ cold HEAD ∥ marker GET; object ∥ marker (`local_cache/keep.rs:593`, `tiered/marked_put.rs::require_absent`) |
| any put, about half the time | +1 | a GET of `_tiering/format` when the cached format is older than `format_refresh` (5 s), while the heartbeat that also refreshes it beats every 10 s (`tiered/pause.rs::format_state`) |

The cache's HEAD is there because `Proxy::refuses_held_key_after_body` answers `true` whatever the format (`tiered.rs`), and `local_cache.head_before_put` was not set; the cache's counters in the run show 3,223 HEADs from the cache for 1,001 create-only puts and 2,200 pair puts. PWL 5.1 step 1 says no put pays a format refresh; the code does (a finding for step 3).

**Every first read fetches the object twice (measured).** The cache's tee keeps a copy only if a 32-hex ETag equals the MD5 of the bytes (`local_cache/tee.rs`, `md5_shaped` and the check after the write). Express tags are 32 hex characters and not MD5s, so every copy is dropped: the cache's counters after `consume-1` show 1,100 misses, 1,100 fills, and `fills_skipped_total` 1,100 with none of them busy, slow or cut. The object is then filled again in the background (a HEAD, the GETs, a HEAD: 2,200 hot GETs and 2,209 hot HEADs for 1,100 misses), so Express serves each first read twice. The reader is not delayed by it; the hot store's load is doubled. The elbencho miss phase shows the same (2,191 skipped of 2,192 misses).

**A range read fetches more than was asked.** The answer path is right: the cache sends exactly the asked range and answers with its first bytes (`tee.rs::passed`). After it, for an object of at most 64 MiB (`whole_fill_limit`), a background fill reads the whole object again: HEAD, the object in 8 MiB GETs, HEAD, the asked bytes included (the cache's counters of the range phase: `upstream_bytes_read` = 100 × (8 MiB + 256 KiB)). A range of a larger object keeps nothing, so `big1g-range-256k-2` is a miss again (21.9 ms). (Over Standard alone the same second read is a hit, 1.39 ms: a node without a hot store reads through the fetch engine, which keeps 1 MiB cells.)

## 4. The put: one wave

### 4.1 The plain put

```mermaid
sequenceDiagram
    participant C as client
    participant P as proxy
    participant H as hot store
    C->>P: PUT K (body)
    par object
        P->>H: PUT K, no condition, x-amz-meta-write-token: t
        H-->>P: 200
    and marker
        P->>H: PUT marks/K create-only, DIRTY gone=false put=t
        H-->>P: 200 (or 412: a marker exists)
    end
    P-->>C: 200
    Note over H: cold is not asked; the copier copies later
```

1. **Admission** from cached state only: the format phase and level, refreshed by a background task before they go stale, never by a put (step 3 moves the refresh off the answer path).
2. **One wave, two writes, nothing before them.**
   - The object: a PUT with no condition. It carries the metadata `x-amz-meta-write-token: t`, the 128-bit token every single PUT already carries (`crates/objstore-s3/src/s3/cut_put.rs`); a multipart upload carries it from its `CreateMultipartUpload`. The token names this put's object in the hot store.
   - The marker: a create-only PUT of `marks/K`, `DIRTY, gone=false, dirty=true`, with a new field `put = t` (section 4.2).
3. **Answer** by the table. The answer's ETag is the hot PUT's, as today.

| Object | Marker | Action |
|---|---|---|
| 200 | 200 | **200** |
| 200 | 412 (a marker exists) | GET the marker, then by its state: `DIRTY` or `WANT` (version `a`): CAS it to `DIRTY`, keeping its `gone` and its `put` (M2 of PWL 4.3; section 4.2 says why `put` is kept), then **200**; a lost CAS reads again, up to `entry_rounds`, then 503 "may not have landed". None: create it with `put` absent, then **200**. `LOCK` or `CLEARING`: wait (PWL 5.2) and GET again; if by then hot no longer holds our token's object and no marker follows it, a delete or a newer put came after ours, a legal order: **200**; otherwise as the states above. |
| 200 | error or timeout | read the marker back by nonce, retry it until `marker_deadline`, else 503 "may not have landed" (the object is in hot; the next write or the sweep marks it) |
| error or reset | 200 | 503, outcome unknown; the marker names a token whose object may never land: the copier waits for it as for an orphan (4.2) |
| error | error | 503, outcome unknown |

What is gone from today's path: the hot HEAD, the overwrite's marker read, its lock, its HEAD under the lock and its `If-Match` replace, and the same-bytes shortcut of PWL 5.4 (a) (it needs the HEAD, and it can never fire on Express, whose ETag is not an MD5). A plain put no longer tells a new key from an overwrite; the store does.

**The marker write must not clear `gone`.** A marker that says `gone` (a delete whose cold copy is not yet removed) is never overwritten by the parallel write: that write is create-only and meets the existing marker, and the change to `DIRTY` comes only after the object landed and keeps `gone` (M2). A reader that misses hot in between still finds `gone` and answers 404 (PWL A12, `bump_keeps_gone`).

**A lock still in the way.** The put waits only when the marker is a `LOCK` or `CLEARING` of another actor (a delete, an eviction, a copy-back): those are short (PWL 5.10, 5.11) and are the only waits left on a plain put.

### 4.2 The marker names its object

The copier's argument today (PWL I10, 5.9) is: it reads marker version `a`, then hot, copies, and clears by a CAS on `a`; any write to hot is preceded or followed by a marker write that changes the version, so a copy that missed a write cannot clear. A plain put that writes its object and its marker in parallel breaks that for an overwrite:

1. Key K is in hot and cold (copied, no marker). Put P sends its object and its marker together. The marker lands first: `DIRTY`, version `a`.
2. The copier reads `a`, HEADs hot (the **old** object, P's has not landed), finds cold equal, and clears by CAS on `a`: it succeeds, since nothing wrote the marker.
3. P's object lands. P answers 200. Hot holds P's object, cold the old one, and no marker is left: the cold tier does not converge (PWL I4, I7) until the stray sweep, up to `stray_interval` (24 h) later.

Today this cannot happen: a new key's parallel object write is create-only (there is no old object to copy), and an overwrite writes its marker before the replace. The fix is that **a marker written beside its object names that object**: the field `put = t` holds the object's write token.

**The copier's rule.** For a `DIRTY` marker with `put = t`: if the hot object carries the token `t` (from the hot HEAD it already makes; the token is in the object's metadata), P's object has landed and any later put will write the marker after its own object (its create meets this marker), so the copier copies and clears as today. If the hot object carries another token, or hot is absent, P's object may still land with no further marker write: the copier does not clear. It waits as for an orphan marker (PWL 5.9: unchanged for `orphan_after`, 120 s; a slow put re-asserts its marker after `reassert_after`, 30 s, PWL 5.1 step 5), and then copies whatever hot holds and clears. A marker created after its object landed (a create after a wait, a re-assertion) has no `put`: what it marks has landed, so the copier copies and clears at once.

**Every CAS of the marker keeps its `put`**, except the copier's own CAS to `CLEARING`. A put whose create met an existing marker CASes it to `DIRTY` after its own object landed; if that marker named another put Q whose object is still in flight, dropping Q's name would let the copier copy and clear before Q lands, the hole of the steps above with Q in the place of P. The model found exactly that (section 4.4, counterexample 1), and the same through a delete's lock taken by CAS and through the reap of a dead owner's lock. So the bump, the lock, the release and the reap all carry `put` over unchanged; only a create sets it.

**Why the cold tier ends equal to the hot tier.** Take the last write W to K before quiescence (hot holds W's object, token `t_W`). Either W's marker write was the parallel create (so the marker names `t_W`, and the copier copies once it sees `t_W` in hot, which it does, since W's object is the last one), or it met an existing marker, and W changed the marker after its object landed (M2), so any copier pass that read hot before W's object landed fails its clear and the next pass copies W's object. A copier never clears a marker that names a token hot does not show unless `orphan_after` has passed, and then it copies what hot holds. Two writers P and Q of one key: whichever object the hot store took last is what hot holds; the copier copies hot, never a put's own bytes, so cold ends with the same winner. Every crash point:

| Crash after | State | What happens |
|---|---|---|
| nothing written | nothing | the client retries |
| the marker landed (`put = t`), the object did not | marker names `t`, hot holds the old object or nothing | the copier waits `orphan_after`, finds `t` still absent, copies what hot holds (equal to cold already, or the old object) and clears; the put was not answered |
| the object landed, its create-only marker did not, and no marker existed | hot holds the new object, no marker | the crash window of PWL 7.1 row 3, now for overwrites too: reads are right (hot wins); eviction will not evict it (its tags do not match a recorded copy, so it compares bytes and marks it `DIRTY`); the stray sweep marks it otherwise. The put was not answered. |
| the object landed, the marker met an existing marker, before the M2 CAS | the existing marker (`DIRTY` of an earlier write, `LOCK`, `CLEARING`, `WANT`) | `DIRTY` naming nothing or naming a landed token: the copier copies what hot holds, which includes this object; naming an earlier put Q still in flight: it waits for Q and then copies hot; `LOCK(EVICT)`: the eviction's conditional DELETE fails on the changed tag and it releases `DIRTY` (4.3); `LOCK(DELETE)`: if the object landed before the delete's HEAD, the delete removes it (put then delete), else its `If-Match` DELETE fails and it releases `DIRTY(gone)` (delete then put), both legal orders; `CLEARING`: the marker is deleted with the object unmarked, as the row above. The put was not answered. |
| both landed, before the answer | as an answered put | the copier copies; the client's retry is a plain overwrite with the same bytes |

### 4.3 What the other actors need

The plain put now replaces a hot object without a lock and without a tag. Each actor that removes or replaces a hot object must not remove one it did not look at:

| Actor | Today | With the one-wave put |
|---|---|---|
| Eviction | `LOCK(EVICT)`, HEADs, then `delete_if_match` on the compared tag; with `conditional_delete = false` (the default for `s3`, and this run's hot tier) that is a HEAD, a compare and a plain DELETE | **a DELETE with `If-Match`, required**: a put that lands after the compare makes it fail, and the evictor releases `DIRTY` (PWL 5.10 step 3 already does this on a 412). With stubs (section 5) the delete becomes a PUT of the stub with `If-Match` on the compared tag. A hot store that does not enforce `If-Match` on DELETE (MinIO, PWL C-1) keeps PWL 5.3's locked overwrite: the proxy takes the one-wave plain put only over a hot tier set `hot_store.conditional_delete = true`, which a start checks once (section 11). |
| Client delete | `LOCK(DELETE)`, HEAD under it, `gone`, plain DELETE | **its hot DELETE becomes `If-Match` on what its HEAD found** (the object, or with stubs the stub). Once the delete has written `gone` it has taken effect; a plain put that lands after that and before the DELETE is a later write, and a plain DELETE would remove it after it was answered (section 4.4, counterexample 2). With `If-Match` the DELETE fails, the delete answers 204 (its effect came first) and releases the marker `DIRTY` with `gone` kept, so the copier copies the later object. |
| Copy-back | `LOCK(COPYBACK)`, create-only hot write | unchanged (with stubs: `If-Match` on the stub, section 5). A put that lands first makes the copy-back's write fail; one that lands after replaces the copied-back object, and its marker change follows. |
| Emergency cold landing (off by default) | lock, cold write, plain hot DELETE | its hot DELETE becomes `If-Match` on the tag its HEAD read, for the same reason as eviction; it stays off by default (PWL 5.5). |
| Copier, reap, sweep | | the copier's rule of 4.2; the reap keeps the marker's `put` (4.2); the sweep is unchanged (no plain put holds a lock any more, so `LOCK(OVERWRITE)` is reaped only from older writers). |
| LIST | wave 1 hot page ∥ marker page, wave 2 cold page (PWL 5.8), so the marker page may be read before the hot page | **wave 1 the hot page; wave 2 the marker page ∥ the cold page** (the pair bounded by `read_window` as today): the order a GET already uses, and still two waves. Reading the marker page first lists a stale object in today's protocol (section 4.4, counterexample 3); the one-wave put makes it easier to hit. |

PWL I8 changes: "a hot object is deleted or replaced without its tag only by the live holder of the key's lock" becomes "a hot object is deleted, or replaced by a stub, only by the holder of the key's lock and only by `If-Match` on the tag that holder read; a plain put replaces it without a tag and with no lock". The model's A8 is kept for the evictor; a delete's `If-Match` DELETE already satisfies it.

### 4.4 The model check

The model of PWL Appendix B (`crates/tierstore-model`) was extended with six switches, all off by default, and a configuration `newput` with all six on: `one_wave` (the plain and create-only put of 4.1 and 5), `pending_check` (the copier's rule of 4.2), `cas_keeps_put` (4.2), `cond_delete` (the client delete's `If-Match` DELETE, 4.3), `cond_evict` (eviction's `If-Match`, 4.3), `stubs` (section 5). The patch is step 0 of section 10; this pull request changes no code, so the figures below were measured on 2026-12-03 on that patch, which is not yet in the repository, with its farm build (`//crates/tierstore-model:release`) running the verbs `all`, `newput-sweep` and the single scenarios; they are "no counterexample within the bounds", never a proof.

The four switches first written for this page were not enough: the model found two holes in them, closed by the two extra switches (counterexamples 1 and 2), and a third hole that is in today's protocol (counterexample 3).

1. **A second put's CAS dropped the first put's name (A7, cold does not converge).** Start with K in hot and cold. Put 0's object lands; put 1 creates the marker naming its object, which is still in flight; put 0's create meets it and CASes it to `DIRTY`, writing no `put`; the copier reads hot (put 0's object), copies it and clears; put 1's object lands. Hot holds put 1's object, cold put 0's, and no marker is left. Fixed by `cas_keeps_put`; the same drop came through a delete's lock and a reap.
2. **A delete's plain DELETE removed a later put (A1, an acknowledged write lost).** The evictor stubs K; a delete takes the lock, HEADs the stub, writes `gone` (the delete has taken effect); a plain put lands and is answered; the delete's plain DELETE removes it. Fixed by `cond_delete`.
3. **A LIST read the marker page before the hot page (A2, a stale object listed).** This one is in today's protocol: with no switch on, `ColdOnly` with [Put, Delete] against [List] fails A2 in 921 states, a scenario no suite has. A LIST reads no marker, a put lands and is acknowledged after the copier cleared, a delete removes it, the LIST reads an empty hot page and lists the cold copy of an object overwritten before the LIST began. The one-wave put makes it easier to hit (it widens the window between an object and its marker). With the LIST reading the hot page first, as a GET does, an experiment outside the patch passed this case and the whole sweep below. It is step 0a.

**New scenarios** (`one-wave/*`, run under `newput` unless marked; all give their required verdict):

| Scenario | What it covers | Verdict | States |
|---|---|---|---|
| `puts-get-both`, `puts-get-lagging` | two one-wave plain puts and a reader, K in both tiers or hot ahead of cold | pass | 1,332; 8,040 |
| `overwrite-race-both`, `overwrite-race-lagging` | two plain overwrites racing the copier and one eviction | pass | 47,348; 99,947 |
| `overwrite-race-crash` | the same with a proxy crash at every step | pass | 520,663 |
| `put-delete-both`, `put-delete-empty`, `put-delete-cold-only` | a plain put racing a client delete, K in both tiers, absent, or cold-only (a stub) | pass | 3,392; 2,313; 3,401 |
| `put-vs-create-only-empty`, `put-vs-create-only-both` | a plain put racing a create-only put | pass | 618; 378 |
| `create-only-race`, `create-only-race-crash` | two create-only puts of an absent key, without and with crashes | pass | 568; 2,600 |
| `create-only-cold-only` | a create-only put of a key held only in cold (a stub) against a reader: a 200 would fail A5 | pass | 165 |
| `create-only-vs-evict-both`, `create-only-vs-evict-lagging` | a create-only put racing the eviction that writes the stub | pass | 437; 978 |
| `create-only-deleted-cold`, `put-deleted-cold` | a create-only or plain put over a `gone` marker whose cold copy is not yet removed | pass | 1,348; 1,348 |
| `copy-back-vs-put` | a plain put racing the copy-back that replaces a stub | pass | 1,370 |
| `heavy-mix` | puts, create-only puts, delete, reads, copier, eviction and copy-back together | pass | 2,370,830 |
| `ghost-hot-delete`, `ghost-hot-delete-damage`, `ghost-hot-create`, `ghost-hot-replace` | a crashed request's write landing late, as PWL's `ghost/*`: the same verdicts as those (A8; A1 with A8 off; A7; A7, repaired by the sweep), so the one-wave put made none worse | fail, as required | 1,778; 14,150; 25; 27 |
| `negative/no-pending-check` | `pending_check` off | fails A7, as required | 59 |
| `negative/bump-drops-put` | `cas_keeps_put` off | fails A7, as required | 1,099 |
| `negative/plain-delete` | `cond_delete` off | fails A1, as required | 75 |
| `negative/plain-evict` | `cond_evict` off with stubs | fails A1, as required | 62 |
| `negative/no-stubs` | stubs off: the one-wave create-only put answers 200 over a cold-only key | fails A5, as required | 3 |

The new states these reach that no scenario of PWL reaches: a marker naming a put whose object has not landed while hot holds another put's object; a plain put's object landing under another actor's `LOCK`; a stub under each of the delete, the copy-back, the create-only put and the plain put; and an `If-Match` DELETE or stub write refused because a put landed after the compare.

**Sweep** (`newput-sweep`): every passing marker scenario of PWL, 44 of them (not those of a cold-landing put or of the previous release's operations), run under `newput`: 42 pass, and `heavy/two-crashes` and `heavy/crashes-and-ambiguity` fail A2 by counterexample 3. **Totals** of `all`: 123 scenarios before, 3,265,239 states; with the new ones, 151 scenarios, each with its required verdict, 6,349,593 states and 20,164,013 transitions; the existing 123 lines are unchanged.

## 5. Create-only puts: who says "not in cold"

A create-only put must answer 412 when the key exists in either tier (PWL I15). The hot store's own create-only write answers for hot. Today "not in cold" costs a cold HEAD on the answer path (with a marker GET beside it for `gone`), in wave 1 before the write: about one S3 Standard request, 24 ms at p50 in this run (`elb-4k-miss` over Standard; a HEAD was not timed apart), and a 503 while cold is down. It cannot be sent beside the object write: the object would land in hot before the answer is known, and a create-only put that answers 412 must have had no effect (a reader could have seen its object).

| Option | Answer path | Extra requests | Cost (us-east-1 list prices) | What it costs otherwise |
|---|---|---|---|---|
| **A.** Keep the cold HEAD, for create-only puts only | 2 waves: (cold HEAD ∥ marker GET), then (object ∥ marker): about 24 + 7 ms on this run's figures (24.1 ms is the p50 of `elb-4k-miss` read from S3 Standard directly, measured, standing in for a HEAD, which the run did not time apart; 7 ms is one Express request directly) | 1 Standard HEAD and 1 Express GET per create-only put | $0.40 per million create-only puts (Standard HEAD at $0.0004 per 1,000) + $0.03 (Express GET) | a create-only put is 503 while cold is down; the `read_window` pair rule stays on the put path |
| **B. (recommended) A stub at the key.** Eviction replaces the hot object by a zero-byte **stub** object at the same key (metadata `x-amz-meta-tierstore-stub` naming the evicted object's token and ETag) instead of deleting it. Every key held only in cold has one. | 1 wave: the hot store's own create-only write is refused for an object or a stub | none per put; per eviction, the DELETE (free) becomes a PUT with `If-Match` ($1.13 per million evictions) | storage: one stub per evicted key, about its key and metadata; Express publishes no per-object overhead, so as an **estimate** at most 1 KiB a stub, $0.11 per GB-month: at most $0.11 a month per million evicted keys, against $0.023 per GB-month for the evicted bytes in Standard (for evicted objects of 1 MiB and more the stubs add under 0.5% of the cold bill; for 4 KiB objects they can double it) | a backfill: every key held only in cold before the stubs gets its stub (one LIST of cold, one create-only PUT per key not in hot, once; with no format phase, section 11, it is the operator's verb `tierstore stub-backfill`, run once the nodes write stubs); a stub is a new kind of hot object every reader of hot must recognise (below) |
| **C.** A record of cold-only keys in the marks bucket (a permanent marker per evicted key) | 2 waves: (GET the record) then (object ∥ marker): about 5 + 7 ms with session signing (estimate) | 1 Express GET per create-only put | as B for storage; +$0.03 per million create-only puts | the record must be read before the write for the reason above, so it saves the cold HEAD's time but not the wave |
| **D.** A filter of cold-only keys in each proxy's memory | 1 wave | none | memory per key | wrong across nodes: another node's eviction is not in this node's filter until it is told, so a create-only put can be acknowledged over a key that exists. Rejected. |

**Recommendation: B.** It is the only option that keeps a create-only put at one wave, it takes the cold tier off the answer path of every put (a cold outage then refuses nothing but cold reads), and it costs one cheap PUT per eviction instead of a request per put. What it changes:

- **Eviction:** after its compare and lock, a PUT of the stub with `If-Match` on the compared tag (one request, atomic: no moment where hot is empty while cold holds the truth, so PWL's `evict_min_age` rule for create-only puts, A21, has nothing left to guard).
- **Copy-back:** its hot write is `If-Match` on the stub's tag instead of create-only; a put or a delete that changed the key first makes it fail.
- **Client delete:** its HEAD under the lock finds the object or the stub, and its `If-Match` DELETE removes either (4.3).
- **Reads:** a hot GET that returns a stub (by its metadata) is a hot miss: the marker and cold are read as today (PWL 5.7), the same two waves a hot 404 costs now. A ranged GET of a zero-byte stub is answered 416 by the store; the proxy reads the stub's metadata with one HEAD on a 416 and continues as a miss (only evicted keys pay it).
- **Listing:** the hot page shows a stub as a zero-byte entry; a zero-byte hot entry that the cold page also lists is resolved by one hot HEAD (a real empty object is rare); otherwise the cold entry is listed.
- **Usage and the sweep:** a stub counts zero bytes and is never "a hot object with no marker".
- **Absence from hot alone (later, not in this design):** with every cold-only key stubbed, a hot 404 means the key is absent, so a read of an absent key would need no marker read and no cold read. That removes the doubled hot load of PWL 6.2 and the read pair's `read_window`, but it changes the delete and the tombstone hold and needs its own model work (Q6).

## 6. `If-Match` puts

Over two tiers `If-Match` is 501 today, because the ETag changes when an object moves between tiers (PWL Q4). With the write token in every object's metadata (section 4.1) and copied to cold by the copier (an `x-amz-meta-` header on the cold PUT), an object has one identity in both tiers. The client-facing ETag becomes that identity on both tiers (the hot ETag stops being shown), which is Q4's tier-independent ETag; Q2 asks whether a client that expects S3's own ETag form is harmed. *Built by step 10 behind `hot_store.stable_etags`, off by default (section 11); without it the ETag is the tier's and `If-Match` stays 501. A listing shows the tier's tag (an S3 listing carries no metadata), as does an object written without a token (a completed multipart upload), and the completion with `If-Match` stays 501.*

The put keeps PWL 5.4 (b): wave 1 reads hot (a HEAD gives the token of the object or of a stub's evicted object) and the marker; absent is 404, another token 412; the lock; the HEAD under the lock; the replace with `If-Match` on the hot ETag read under the lock (atomic in the store); 409 when the key changed under the lock; the release after the answer. With plain puts no longer taking the lock, a plain put that lands between the HEAD under the lock and the replace makes the store refuse the replace, and the answer is 409, which S3 gives for a conditional write that meets a concurrent write. Racing `If-Match` puts: one takes the lock first and wins, the others resolve under their own lock, find another token and answer 409 (their retry gets 412). It is four to five waves; a one-wave form (`If-Match` sent straight to the store beside a marker write) needs the client tag to be the store's tag and is left open (Q2).

## 7. The local cache in front

The cache writes through: it answers a put once the proxy has answered, and keeps a copy in the background. With section 4 and 5 the proxy answers a create-only put of an existing key from the hot store's own refusal, before any marker work, so **the cache's HEAD before a create-only put saves nothing** and is removed: `Proxy::refuses_held_key_after_body` answers `false` when the format is `active-marks` (it answers `true` today whatever the format), so `head_before_put` left out sends no HEAD; an operator who sets it keeps it. A create-only put through the cache is then the proxy's one wave and nothing else.

The HEAD also spared bandwidth for a large body of a key that exists: the hot store reads the whole body before it refuses it (S3 evaluates the condition at the end, PWL C-4; Express's behaviour with `Expect: 100-continue` is Q3). The proxy keeps that saving for create-only puts with large bodies only: above `create_head_min_bytes` (estimate 64 MiB: a HEAD costs about one Express request, 4.7 ms directly, about 1% of the 544.8 ms of a 64 MiB put directly, both measured; at 8 MiB it would be about 6%) the proxy sends one hot HEAD first. This is the one place a put sends a request before its writes, and only when the body is large.

Plain and `If-Match` puts through the cache already send no HEAD (`local_cache/keep.rs`, `write.rs`, read). The cache's keep of a put is unchanged.

## 8. Reads

A first read already sends one request upstream and answers with its first bytes; what is wrong is the cost of that request (section 3, step 1), the second fetch of every object, and the range fill.

**First read of a whole object.** The tee keeps its copy when the upstream says the tag is not an MD5: a backend answers whether its tags are content digests (`false` for the proxy over an Express hot tier, and for an `s3` store configured as a directory bucket), and the tee then checks the copy by the object's identity (the write token, or the tag and size the answer gave, as today's fill does) instead of an MD5 it cannot have. Each first read is then one Express GET in all, not two GETs and two HEADs.

**First range read: the asked bytes first, the rest after.**

1. The cache sends exactly the asked range upstream and answers with its first bytes (as today).
2. It tees those bytes into a **partial entry** of the object: a data file of the object's full size (sparse) and a sidecar that records the object's identity (token or tag, size) and which byte ranges are held. Fills work in **cells** of 1 MiB aligned to the object (the fetch engine's cell, `CELL_SHIFT = 20`); the asked range is held from the answer on, even where it covers a cell only in part. Today an `obj/` entry is whole or absent, and the `extents-v1/` entries that hold ranges need a SHA-256 per range, which an S3 range has none of; the partial entry is an `extents-v1/` entry whose ranges are checked by the object's identity on every fetch instead.
3. After the answer, a background fill fetches only the bytes not held: for an object of at most `whole_fill_limit` (64 MiB) the rest of the object, for a larger one the rest of the cells the range touched and `fill_ahead_cells` after them (estimate 4). A cell the range covers in part is completed by a ranged GET of its missing bytes alone, so no byte is fetched twice. Each fetch is a ranged GET that names the identity (`If-Match` on the tag, or the proxy's check of the token): if the object changed, the fetch fails and the entry is dropped, so a cached object never mixes two versions. No HEAD before or after (today's fill makes two).
4. A read whose range is held is a hit from the entry; a read that is partly held is served from the entry and the upstream together, the held part first; when every cell is held the entry becomes a whole `obj/` entry (its SHA-256 computed on the way, as a fill does today).

What changes in the cache's cells: the S3 front's `obj/` path gains partial entries with a cell map (today only the fetch engine of a cache node has cells, and only whole objects are kept on the S3 front's path); the range read stops costing the whole object plus the asked bytes plus two HEADs, and costs the object once; a range of a 1 GiB object keeps its cells, so a second read of it is a hit (today 21.9 ms, a miss again).

## 9. Targets, and how they are measured

The target of a row is its p50 through tierstore within **10% plus 2 ms** of the same request sent to S3 Express directly, and p99 within 10% plus 5 ms; the 2 ms is tierstore's own work (the front's signature check, the copy to the cache), which must be measured apart, on the farm (below). Rows of this run:

| Row | direct today | tierstore today | Target (p50) | What reaches it |
|---|---|---|---|---|
| `create` (200 B, create-only) | 7.2 | 96.4 | ≤ 9.9 | steps 1, 3, 5, 6, 8 (session signing, no format read, one wave, no HEAD) |
| `elb-4k-put`, `elb-64k-put` (plain) | 7.0, 7.6 | 49.7, 49.2 | ≤ 9.7, ≤ 10.4 | steps 1, 3, 5, 6, 7 |
| `put-1m`, `put-8m` (plain) | 12.6, 75.4 | 53.4, 118.1 | ≤ 15.9, ≤ 84.9 | the same |
| `put-64m`, `put-256m` | 544.8, 2158.0 | 590.0, 2196.9 | ≤ 601.3, ≤ 2375.8 (met today) | kept |
| `pair` (8 MiB + 200 B create-only) | 82.6 | 261.7 | ≤ 92.9 | steps 1, 3, 5, 6, 8 |
| `consume-1`, `elb-4k-miss` (first read) | 55.3, 4.7 | 68.3, 23.8 | ≤ 62.8, ≤ 7.2 | step 1 (and step 4 for the load) |
| `seg-range-1`, `big1g-range-256k-1` (first range) | 5.2, 6.5 | 23.6, 26.0 | ≤ 7.7, ≤ 9.2 | step 1; step 9 for what is kept |
| `big1g-range-256k-2` (second read of the same range) | 5.2 | 21.9 | a hit, under 1 ms | step 9 |
| `consume-2`, `seg-range-2`, hits | 54.9, 5.0 | 11.8, 0.86 | unchanged | |

**Load targets** (counted, not timed): a plain or create-only put makes exactly two hot requests in one wave on its answer path (three for a create-only put above `create_head_min_bytes`, none of this run's rows); a first read makes one upstream GET and no HEAD on the answer path and fetches the object once in all; a range read of an object of at most 64 MiB fetches its bytes once in all.

**How they are measured.**

- **On AWS, by the maintainers, outside the pull-request checks**, with the same shapes as this run (the rows of section 3, tierstore against direct, one i4i.xlarge, Express hot, Standard cold), after each of steps 1, 4, 7, 8 and 9, adding: the p99 of each row; the per-store request histogram of step 1 (`tierstore_store_request_seconds{tier,op}`), which splits tierstore's time from the store's; a probe of two parallel 4 KiB Express PUTs against one (the price of the marker beside the object, unmeasured); a probe of a create-only PUT of an existing 64 MiB key with `Expect: 100-continue` (Q3); a probe of a conditional DELETE of an absent key (section 1).
- **On the farm, as Buck2 targets**, where there is no S3 (the farm has no network but loopback): `//crates/tierstore-blackbox:passthrough_bench` and a new pass of it against the fake S3 (whose answers are held a fixed delay) that runs the cache over a two-tier proxy with a marks bucket. A farm target judges no time (T10). It asserts the counts and the waves: the fake records, per request, which others were in flight, so "two hot writes in one wave and nothing before them" and "one GET and no HEAD per first read" are assertions; the bench prints each pass's time for a person to read. The fake needs `If-None-Match`, `If-Match` on PUT and DELETE, a refused `start-after` and unsorted listings to stand in for Express (step 2).

## 10. The steps, one pull request each

Each step names the test that fails before it and passes after (T5). Steps 0a, 1 to 4 and 6 change no format and help every configuration; step 5 adds an optional field (section 11); 7 and 8 change the behaviour with no format phase (section 11); 10 changes the ETag a client sees (section 11).

| # | Step | Package | Tests that fail first |
|---|---|---|---|
| 0 | **The model** (section 4.4): the switches `one_wave`, `pending_check`, `cas_keeps_put`, `cond_delete`, `cond_evict`, `stubs`, the scenarios `one-wave/*`, the verb `newput-sweep` with a test, and the LIST order of counterexample 3. Lands before any code that relies on it (P7). | `tierstore-model` | the scenarios of 4.4 as `holds_in_…` and `rejects_…_in_…` tests in `tests/scenarios.rs`; `a_list_never_returns_an_object_overwritten_before_it_began` (`ColdOnly`, [Put, Delete] against [List]: fails A2 today) |
| 0a | **LIST reads hot before the marker page** (counterexample 3; a fix to today's protocol, needed with or without the rest) | `tierstore` | `a_list_that_races_a_put_and_a_delete_never_shows_the_overwritten_object` (a gated hot page) |
| 1 | **Express session signing** in the S3 client: for a directory bucket (`--x-s3` names), `CreateSession` and signing as `s3express` with `x-amz-s3session-token`, renewed before its five minutes end; a per-request time histogram per store and operation. | `objstore-s3`, `tierstore` | `a_directory_bucket_request_carries_a_session_token_and_is_signed_for_s3express`, `a_session_is_renewed_before_it_expires_and_never_on_a_request_path` (fake that refuses an unsigned session), `every_store_request_is_counted_in_the_request_histogram` |
| 2 | **Listings on a directory bucket**: no `start-after` (continuation tokens only, and a listing that resumes keeps its token instead of a key); no merge-join that assumes sorted pages (the stray sweep reads the marker of each hot object it checks, or sorts a bounded page in memory). | `tierstore` | `the_leaders_listings_never_send_start_after_to_a_store_that_refuses_it`, `the_stray_sweep_finds_an_unmarked_object_when_listings_come_unsorted` (fake listing unsorted, `start-after` 501) |
| 3 | **The format refresh off the answer path**: the background task refreshes it before `format_refresh` passes; a put reads only the cached state. | `tierstore` | `a_put_after_format_refresh_has_passed_sends_no_format_read` (request log) |
| 4 | **The cache's tee over a tag that is not an MD5**: the backend says whether its tags are content digests; the tee checks the copy by identity otherwise. | `tierstore` | `a_first_read_from_a_store_whose_tags_are_not_md5_keeps_its_copy_and_reads_once` (fake that answers 32-hex non-MD5 tags; today: `fills_skipped` 1 and a second fetch) |
| 5 | **The marker names its object**: the optional marker field `put` (additive), written by the parallel create and kept by every other CAS but the copier's; the copier's rule of 4.2. | `tierstore` | `a_copier_does_not_clear_a_marker_whose_object_has_not_landed` (a gated object write after the marker), `an_overwrite_whose_object_lands_after_the_copier_read_hot_is_copied`, `a_bump_lock_or_reap_keeps_the_put_the_marker_names` |
| 6 | **Conditional DELETE for eviction and client delete** where the plain put is one wave: `hot_store.conditional_delete = true`, and the client delete's hot DELETE `If-Match` on what its HEAD found; a start of a node over that hot tier checks once that the store refuses a DELETE with a wrong `If-Match` (a probe object under `_tiering/probe/` in the hot bucket; built in step 6 as a check of the activation and moved to the start in step 7, section 11). | `tierstore` | `a_store_that_ignores_if_match_refuses_the_start_and_keeps_no_object`, `an_eviction_never_deletes_an_object_put_after_its_compare`, `a_delete_never_removes_a_put_that_landed_after_it_wrote_gone` |
| 7 | **The one-wave plain put** (section 4.1), with no format phase (section 11); the locked overwrite of PWL 5.3 stays for a hot store without conditional DELETE. | `tierstore` | `a_plain_put_sends_its_object_and_its_marker_in_one_wave_and_nothing_before`, `two_plain_puts_of_one_key_from_two_proxies_both_succeed_and_cold_ends_with_the_one_hot_kept`, `a_plain_put_that_meets_a_delete_lock_waits_and_answers_200`, `a_plain_put_keeps_gone_when_it_meets_a_tombstone` |
| 8 | **Stubs and the one-wave create-only put** (section 5): eviction writes stubs, copy-back replaces them, delete removes them, reads, lists and usage recognise them; the backfill verb; the cache's HEAD removed (section 7). | `tierstore` | `a_create_only_put_of_an_evicted_key_is_412_without_a_cold_request`, `a_create_only_put_sends_one_wave_when_its_body_is_small`, `a_ranged_read_of_an_evicted_key_reads_cold`, `a_listing_shows_the_cold_entry_of_an_evicted_key`, `a_put_through_the_cache_over_a_marker_proxy_sends_no_head` (today it sends one) |
| 9 | **Partial entries for range reads** (section 8): the tee of a range into cells, the background fill of the missing cells by identity, partial hits. | `tierstore` | `a_first_range_read_fetches_each_byte_of_the_object_once`, `a_second_read_of_a_range_of_a_large_object_is_a_hit`, `a_fill_that_meets_an_overwrite_drops_its_entry_and_never_mixes_versions` |
| 10 | **`If-Match` over two tiers** (section 6): the token as the object's identity in both tiers, copied to cold; the client-facing ETag. | `tierstore` | `racing_if_match_puts_over_two_tiers_give_one_200`, `an_if_match_put_of_an_evicted_key_compares_the_token_of_its_stub` |

Steps 0a and 1 to 4 can land in any order and are worth having alone; on the run's figures they take about one wave (13 to 19 ms) off every Express request and the second fetch off every first read. Step 0 lands before 5 to 8.

## 11. Compatibility and rollout (B8)

- **Additive:** the marker field `put` (a reader keeps fields it does not know, PWL 4.1); the object metadata (S3 metadata, ignored by older releases); the stub's metadata.
- **Not additive:** a stub is a hot object a previous release would serve as an empty object, and a previous release's leader would clear a marker that names an object that has not landed (it does not read `put`). This page first proposed to turn the one-wave put (step 7) and the stubs (step 8) on by a format phase, as `active-marks` was (an activation verb refused while an older release runs, a new phase word, a rollback verb that drains), with compatibility tests of the previous release against it. That is not built (below): the steps change the behaviour of the release that has them, and a mixed fleet of this release and an older one over one hot store is not supported for them.
- **Decided 2026-12-04 (Q7): no format phase.** The owner, asked about the phase: "I don't understand release switch. Why just change the behavior. Nothing is using it in production anyway." The two-tier proxy runs nowhere in production, so there is no fleet to roll over and no older release to fence. Step 7 therefore has no activation verb, no phase word, no rollback drain and no compatibility tests against the previous release: a proxy takes the one-wave plain put whenever its hot tier is set `hot_store.conditional_delete = true` and keeps write tokens, and the locked overwrite of PWL 5.3 otherwise. The one check the activation was to make, that the hot store refuses a DELETE whose `If-Match` names another tag, is made once by every start of a node over such a hot tier, which refuses to start, naming the store, when it does not. Step 8 is the same: a leader writes stubs, and a proxy puts create-only in one wave, whenever the hot tier is that tier; there is no phase to turn them on and no drain that removes them, and the keys held only in cold before them are given theirs by the operator's `tierstore stub-backfill`, run once.
- **The client-facing ETag of step 10** is a change a client sees (section 6): it is turned on by its own setting, off by default, and is not part of this exception (Q2).

## 12. What this changes in other documents

- **put-without-lock.md:** 5.1 and 5.3 (the plain put is one wave on a hot store with conditional DELETE; the locked overwrite stays for one without), 5.4 (a) (the shortcut is removed), 5.4 (c) and I15 (no cold request on a create-only put), 5.8 (the LIST's order, step 0a), 5.9 (the copier's rule of 4.2), 5.10 (the stub), 5.11 (the delete's `If-Match` DELETE), 5.16 (the HEAD before a create-only put), I8 and Appendix A's A8, 6.1 (the prices), Q5 (the one-wave put was "not planned"; section 3 is what changed: on Express the waves cost about 23 ms each, not MinIO's 1.4 ms of proxy work plus a few ms). Each is rewritten by the step that builds it.
- **ack-levels.md:** section 13 ("S3 Express One Zone as a tier", a separate decision) is answered by this page for the `hot` level; its write-behind outbox is unchanged.
- **`crates/tierstore/docs/configuration.md`:** `head_before_put` (its "left out" rule over a marker proxy), `hot_store.conditional_delete` (required for the one-wave put), and the keys this page adds: `create_head_min_bytes`, `fill_ahead_cells`.

## 13. Open questions

- **Q1. Is the fixed cost the session?** Section 3 infers it; step 1 measures it with the request histogram. If it is not the session (a connection that is not reused, or Express's own first-byte time for unsigned-session requests), step 1's measurement names what is, before steps 5 to 8 are judged against the targets.
- **Q2. The client-facing ETag.** Showing the write token as the ETag on both tiers gives `If-Match` one identity (section 6) and ends PWL Q4. A client that compares the ETag with an MD5 of the body is already wrong on Express; is there a client of ours that does? **Answered with step 10: none found.** The clients of this project's other repositories read an ETag only to pass it back (`If-Match`, `If-None-Match`) or to tell versions apart; none computes an MD5 to compare with it. The one comparison of an ETag with an MD5 is tierstore's own local cache, which checks a body against an ETag only when its upstream says its tags are MD5s (`Backend::tags_are_md5`); the proxy says they are not while it shows tokens. The one-wave form stays open.
- **Q3. Does Express refuse a create-only PUT of an existing key before the body with `Expect: 100-continue`?** If it does, `create_head_min_bytes` and the HEAD of section 7 go away.
- **Q4. Two writes in parallel on Express.** The answer of a one-wave put waits for the slower of two PUTs; their cost together against one is unmeasured on Express (on the farm's MinIO, 1.26 times one, PWL 6).
- **Q5. The cache and writers on other nodes.** Through caches on two nodes, a node serves its own cached put until `revalidate_after` (section 2). Keep the exception as PWL decided, or make `revalidate_after` a per-prefix policy key, so a prefix that several nodes write is revalidated on every hit (one hot HEAD, about the cost of an Express request) and a content-addressed prefix never is? **Decided (CEO, 2026-12-04):** "on 2 nodes caching the same key, B is the right shape": `revalidate_after` is a key of `[[policy]]` too, and a key takes its policy's setting, else `local_cache.revalidate_after`; an object named by its hash is never checked, whatever either says; a front GET of a hit is checked once (the HEAD that sizes it). Built by komira-ai/tierstore#756. The compiled default of `local_cache.revalidate_after` stays unset (never check), because the farm's build nodes cache `cas/` and `tools/` beyond the objects named by their hash, and `"0s"` would add one upstream HEAD to each of those hits; whether the default becomes `"0s"` is still open.
- **Q6. Absence from hot alone.** With stubs, a hot 404 means absent (section 5). Taking the marker read and the cold read off every miss of an absent key halves the hot load of misses (PWL 6.2); it needs the delete's tombstone rules and the model redone. A separate design, after step 8?
- **Q7. The format floor** of section 11: answered 2026-12-04, no format phase (section 11).
- **Q8. The S3 front's LIST over an Express hot tier.** The tiered listing merges a hot page with a cold page by key order, and a client's `start-after` or continuation is passed down; on a directory bucket the hot page is unsorted and refuses `start-after`. This run's `list` row answered (189.2 ms against 101.8 direct), but whether its order and its pages are right was not checked. It needs its own design (a listing of the hot tier sorted in the proxy, bounded by the page) before a LIST through tierstore over Express can be called S3's.
