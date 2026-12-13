# tierstore metrics and PromQL reference

This page lists every series tierstore exports, says exactly what increments each one and what it
does not count, and gives the PromQL queries used to measure tierstore. It is written for operators who scrape a node and for anyone who repeats those measurements.

Every series is on `GET /metricz`, on the S3 listener, in the Prometheus text format. The path is
not signed, like `/healthz`, and a bucket cannot be called `metricz`. Point a scrape job at it:

```yaml ignore (a scrape configuration for a live Prometheus)
scrape_configs:
  - job_name: tierstore
    metrics_path: /metricz
    static_configs:
      - targets: ["localhost:9000"]
```

## The two deployments

**v1: a cache-node cache in front of the cold store.** One tierstore process runs on a cache node
with a local directory as a read-through cache over one upstream tierstore. It has no hot tier, no
entries and no reconciler. A read the cache holds is answered from disk; any other read goes to
the upstream, and a key the cache is set to keep is filled into the directory on the way. This is
the only tierstore hop in v1, and its series describe the cache's own work and its calls to the
upstream.

**v2: storage nodes with hot and cold tiers.** A storage node runs a proxy over a hot store and a
cold store. A read asks the hot tier first, and on a miss the cold tier. A get without a range that finds the
object only in the cold tier reads the whole object, gives it to the client as it arrives, and, when the hot tier has room, asks for its copy into the hot tier on the entry of its key (the reconciler makes the copy, so the proxy counts none); a ranged get reads only its range and asks for nothing. Its series are one labelled family per measure, with the tier as a
label, so one query serves every tier.

A process runs a storage node, a cache-node cache, or both. A combined node (`[hot_store]`,
`[cold_store]` and `[local_cache]` in one file) exposes both blocks, the proxy's and the cache's, on its
`/metricz`. A process without one component has none of that component's series. A series that is
absent has not been counted at zero: a query over it returns nothing, not 0.

## Reading the series

- Every series except the gauges named as such is a counter since the process started. It never goes down while the process runs, and it restarts at 0 when the process does. Use `rate()` or `increase()` over a window at least four scrape intervals long; the queries on this page use `5m` for a 15 s scrape.
- Labels have a few fixed values each. None is a key, a bucket or a client, so the number of series stays small however busy the node is.
- Sum a ratio's numerator and denominator separately (`sum(rate(a)) / sum(rate(b))`), never average per-series ratios.

## The cache-node cache (v1)

Every name in this section starts with `tierstore_cache_`; the text below shortens a name to what follows the prefix (`hits_total` for `tierstore_cache_hits_total`) and the tables give it whole. The text of the cache's series has no `# TYPE` line, so Prometheus stores them as untyped; `rate()` works on them anyway. An S3 GET reaches the cache as one call (`open_read`): of a held key, it is answered from the index and the file; of a key that is not held, it is one GET of the upstream, so a GET of a missing key counts its miss and is answered 404 by that GET.

### Cache reads and bytes

| name | type | labels | increments when |
|---|---|---|---|
| `tierstore_cache_hits_total` | counter | none | a GET of an object the cache holds is answered from disk, whole or ranged |
| `tierstore_cache_misses_total` | counter | none | a GET of a key the cache is set to keep is not answered from disk: the key is not held, or its file could not be read. |
| `tierstore_cache_bytes_served_local_total` | counter | none | bytes of the answers that counted as hits |
| `tierstore_cache_bytes_served_upstream_total` | counter | none | bytes of every answer that was not a hit: a pass-through read, and the read from disk that follows a fill |

What they do not count:

- A fill that the file system asks of the cache (see [operations](operations.md#fills-for-the-file-system)), in this process, is counted as any fill is: in `fills_total`, in `fill_failures_total` under its reason, in `fills_skipped_total` when it finds no room, and in `upstream_reads_total` and `upstream_bytes_read_total`. It is a read of no client, so it counts no hit, miss or bytes served.
- A key the cache is not set to keep (outside every keep policy, or under a reserved prefix) is passed through to the upstream. It counts bytes under `bytes_served_upstream` and is neither a hit nor a miss.
- A miss counts once for each reader. Readers that share one fill each count a miss, and the fill counts once.
- A GET of the S3 front of a key that is not held counts its miss before its one GET of the upstream, whatever the upstream answers. A ranged GET that misses counts bytes under `bytes_served_upstream` and keeps its range in a partial entry, whose cells around it are filled after the answer (all of an object up to the whole-object limit): that fill counts under `extent_fills_total` and `extent_fill_bytes_total`, not `fills_total`. A later ranged GET whose first byte the entry holds is a hit. Any other GET of a key that is not held counts its miss before the fill starts, so a failed fill still shows as a miss. A file that could not be read from disk is a miss on the paths that count one.
- A range past the end of an object the cache holds is an error of the client: it is neither a hit nor a miss.
- A GET of the S3 front of a key the upstream does not have counts a miss: the miss is counted before the GET that answers 404. (Of `get_stream`, the OCI front's read, a ranged GET whose size HEAD fails counts none.)
- Bytes are counted when the cache hands them to the front, so a client that disconnects while they are sent still has them counted.
- `bytes_served_upstream` means "answered after going upstream", not "fetched". A read of `get_stream` that follows a fill is served from the file the fill just wrote, and counts here although it came from disk; a miss of the S3 front is the upstream's answer, given on as it arrives. The bytes the cache fetched from the upstream are not exported yet.
- A ranged miss of the S3 front reads only its range and answers it; then, for an object at or under the whole-object limit, the whole object is filled in the background. Its bytes served are the range; it fetches the range and then the object.

### Cache fills, failures and eviction

| name | type | labels | increments when |
|---|---|---|---|
| `tierstore_cache_fills_total` | counter | none | a fill wrote a new object into the cache |
| `tierstore_cache_fills_skipped_total` | counter | none | a fill was not started or not kept and nothing went wrong: every fill slot was running, there was no room, or the copy of an S3 GET that missed was dropped (see the two rows below) |
| `tierstore_cache_fills_skipped_busy_total` | counter | none | of the skipped fills, those that found every fill slot taken |
| `tierstore_cache_fills_skipped_cut_total` | counter | none | of the skipped fills, the copies of an S3 GET that missed whose reader went away before the last byte |
| `tierstore_cache_fills_skipped_slow_total` | counter | none | of the skipped fills, the copies of an S3 GET that missed that the disk fell behind (the read went on) |
| `tierstore_cache_fill_failures_total` | counter | `reason`: `hash_mismatch`, `upstream_error`, `short_body`, `local_io`, `changed`, `aborted` | a fill ended without leaving an object in the cache |
| `tierstore_cache_evictions_total` | counter | `reason`: `budget`, `floor`, `count` | an object was evicted: `count` is one removed for the bound on the number of objects (`tierstore_cache_objects_limit`) after the bytes and the floor were met |
| `tierstore_cache_pinned_skips_total` | counter | none | an eviction pass passed over an object because it has more than one hard link |
| `tierstore_cache_pin_skips_total` | counter | none | an eviction pass passed over an object because a tree pins it (see `local_cache.pin_limit`) |
| `tierstore_cache_scrubbed_objects_total` | counter | none | the scrub hashed an object again |
| `tierstore_cache_scrubbed_bytes_total` | counter | none | the bytes the scrub read for those objects |
| `tierstore_cache_scrub_mismatches_total` | counter | none | the scrub dropped an object whose bytes no longer matched its digest |
| `tierstore_cache_scrub_errors_total` | counter | none | the scrub could not judge an object because a read failed, or its check panicked |
| `tierstore_cache_discarded_at_start_total` | counter | none | a file was removed at start: a file the scan did not find whole, or what a fill left in the stage directory at the last stop |

The reasons of a failed fill:

- `hash_mismatch`: a key named by its content hashed to another name. The readers get an error and nothing is kept.
- `upstream_error`: the upstream failed with anything but "not found". A fill whose object does not exist counts nothing here.
- `short_body`: the upstream gave fewer bytes than the size it had said. The readers are served from the upstream.
- `local_io`: the cache directory could not be written.
- `changed`: the object was written over while it was read. Only keys not named by their content are checked for this.
- `aborted`: the fill task panicked or was cancelled before it ended. The readers that waited get a 503, and the failure counts once for the fill.

`fills_skipped_total` and `fill_failures_total` do not overlap: a short body, a local write error
and a changed object are failures, not skips. `evictions_total` counts objects, not bytes, and
`budget` is the share of an eviction pass that brings the cache under its low water mark while
`floor` is the share that restores the free space of the file system. `pinned_skips_total` goes
up once for each object with more than one hard link that a pass reaches, and `pin_skips_total`
once for each object that a tree pins (`local_cache.pin_limit`) that a pass reaches. A pass walks the
objects oldest first and stops once it has freed enough, so it does not reach every such object,
and each keeps rising while an object that the passes reach stays linked or pinned.
`discarded_at_start_total` is a counter that is set once, when the cache is opened, and stays
the same for the rest of the process.

### Cache gauges

These are gauges, measured when `/metricz` is read.

| name | type | what it is |
|---|---|---|
| `tierstore_cache_bytes` | gauge | bytes of objects in the cache |
| `tierstore_cache_objects` | gauge | objects in the cache |
| `tierstore_cache_objects_limit` | gauge | the bound on the objects and entries by extents the cache's index holds together, 16,777,216 (a constant of the release, not a key; about 6.7 GiB of index at 430 bytes each); above 90 percent of it (`high_water`) the eviction pass removes the least recently used objects down to 75 percent of it (`low_water`), as it does for bytes, and counts them in `tierstore_cache_evictions_total{reason="count"}` |
| `tierstore_cache_evict_names_most` | gauge | the most names one batch of an eviction pass has held since the process started, at most 1024; a pass with nothing due holds none |
| `tierstore_cache_scrub_names_most` | gauge | the most names one batch of the scrub has held since the process started, at most 4096 |
| `tierstore_cache_fs_free_bytes` | gauge | free bytes of the file system of the cache directory |
| `tierstore_cache_staging_files` | gauge | files in the stage directory now: fills that are running |

### Fills and extents

The fills that the file system and the S3 front share, and the entries by extents (see [fills for the file system](operations.md#fills-for-the-file-system)). The hydrate and release calls, the holds and the prefetch queue were removed with their series (see [operations](operations.md#the-hydrate-and-release-calls-were-removed)).

| name | type | labels | increments when |
|---|---|---|---|
| `tierstore_cache_fill_joins_total` | counter | `path`: `mount`, `s3` | a fill the file system asked of the cache (`mount`) or a read of the S3 front joined a fill that was running instead of starting one |
| `tierstore_cache_fill_socket_waiting` | gauge | none | fills the file system asks of the cache (blob, manifest and range fills) waiting now for a permit of `fill_socket_concurrency`; counts down when the request gets a permit, is answered `busy` or is dropped |
| `tierstore_cache_fill_socket_running` | gauge | none | fills that hold a permit of `fill_socket_concurrency` now (the size of the pool less its free permits) |
| `tierstore_cache_upstream_reads_in_flight` | gauge | none | HEADs and GETs the cache has sent the upstream and not had answered: a GET counts until its body has been read; a call that is dropped counts down. Requests waiting in `tierstore_cache_fill_socket_waiting` while this is 0 for a long time are a stall of the cache itself (see [fills for the file system](operations.md#fills-for-the-file-system)) |
| `tierstore_cache_fill_socket_busy_total` | counter | none | fills the file system asked of the cache answered `busy` because no permit of `fill_socket_concurrency` came free within `fill_socket_wait` |
| `tierstore_cache_tree_fills_running` | gauge | none | descents of a tree's new manifests (`fill-tree`) that hold one of the node's slots now |
| `tierstore_cache_tree_fills_waiting` | gauge | none | descents waiting for a slot now; a descent whose request runs out of time while it waits ends `spent`, and the file system reads the tree and fills its manifests one at a time |
| `tierstore_cache_tree_fills_limit` | gauge | none | the most descents that run at once: 8, each holding at most 1 GiB of manifests (16 manifests of 64 MiB), 8 GiB in all |
| `tierstore_cache_extent_entries` | gauge | none | the packs the cache holds only some ranges of (entries by extents, in `extents-v1/` beside `obj/`); `tierstore_cache_objects` does not count them |
| `tierstore_cache_extent_bytes` | gauge | none | the bytes those entries have filled, each counted once; they are in `tierstore_cache_bytes`, in the budget and in the marks |
| `tierstore_cache_extent_flights` | gauge | none | fills of ranges running now (each a task, whether it waits for a permit of `fill_socket_concurrency` or reads), at most 8,192 |
| `tierstore_cache_extent_fills_total` | counter | none | ranges filled from the upstream and hashed against the digest the caller gave |
| `tierstore_cache_extent_fill_bytes_total` | counter | none | the bytes those fills added to the cache (a byte a held range has is not added again) |
| `tierstore_cache_extent_fill_failures_total` | counter | `reason`: `upstream`, `mismatch`, `short`, `no_space`, `busy`, `read_only`, `io`, `changed`, `aborted` | a fill of a range left nothing: the upstream failed or has no such pack, the bytes did not hash to the digest, the upstream gave another length, the range does not fit the budget or the critical mark, no permit of the file system's fill pool came free in `fill_socket_wait`, this process does not hold the lock of the cache directory, the directory could not be written or its sync failed (the drive did not take the bytes), the entry was removed or replaced while it was read, or the task did not end |
| `tierstore_cache_extent_joins_total` | counter | none | a request for a range joined a fill of the same range that was running |
| `tierstore_cache_extent_held_total` | counter | none | a request for a range found it in the cache (an entry by extents or the whole pack) and asked the upstream nothing |
| `tierstore_cache_extent_promotions_total` | counter | none | an entry filled to the whole pack and was moved into `obj/` as an ordinary object |
| `tierstore_cache_extent_evictions_total` | counter | none | an entry was removed by the eviction pass (`tierstore_cache_evictions_total` counts objects only) |
| `tierstore_cache_extent_flights_refused_total` | counter | none | a request for a range was answered `busy` because 8,192 fills of ranges were running already; a request for a range that is being filled joins that fill and is never refused |
| `tierstore_cache_span_checks_total` | counter | none | a span of a pack (a file of a tree) was hashed from the disk before its first read in this process, against the SHA-256 of its file: a span the process did not fill itself, as one an earlier process filled |
| `tierstore_cache_span_check_bytes_total` | counter | none | the bytes read for those checks: the cost of the checks, at most each held span's bytes once a process |
| `tierstore_cache_scrubbed_spans_total` | counter | none | the scrub hashed a span of a tree again, against the SHA-256 of its file; its bytes are in `tierstore_cache_scrubbed_bytes_total` |
| `tierstore_cache_span_mismatches_total` | counter | `by`: `open`, `scrub` | a span did not hash to its file's digest (zeros where a lost write was, or bytes that rotted), found at its first read or by the scrub: its pack's entry was dropped, each is named on the standard error stream, and the span fills again from the upstream |
| `tierstore_cache_pin_edges` | gauge | none | pairs of an owner (a tree of a mount) and a blob it pins, now; at most `tierstore_cache_pin_edges_limit` |
| `tierstore_cache_pin_edges_limit` | gauge | none | the most pairs the pins hold: 4,194,304 (2^22), about 120 bytes each, 480 MiB at most |
| `tierstore_cache_pin_edges_refused_total` | counter | none | a pin of a new pair was refused because the pins held the most already; the answer is as for a pin past `pin_limit` (the blob stays in the cache, kept by recency only, and no job stops); a pair held already is never refused |

### The cache mode

A cache node's cache is read-write when its process holds the lock of the cache directory and read-only when another process does (see [operations](operations.md#the-cache-lock-and-read-only-mode)).

| name | type | labels | value |
|---|---|---|---|
| `tierstore_cache_mode` | gauge | `mode`: `read_only`, `read_write` | one series for each mode: 1 for the mode the cache is in now, 0 for the other |

In a read-only process the families of fills, evictions and pinned skips stay at 0, `tierstore_cache_staging_files` is 0, and `tierstore_cache_discarded_at_start_total` is 0 (a read-only start deletes nothing); it counts what the process deletes when it takes the lock. `tierstore_cache_bytes` and `tierstore_cache_objects` are the scan the process made until it takes the lock. Two processes over one directory count the same directory and the same file system twice in `tierstore_cache_bytes`, `tierstore_cache_objects` and `tierstore_cache_fs_free_bytes`: read the gauges of the directory from the process whose mode is `read_write`. The counters of hits, misses and bytes served are each process's own, and their sum is right.

### The check of an old hit

With a `revalidate_after` set for the key (of its `[[policy]]`, or of `[local_cache]`), a hit older than it is checked by one HEAD to the upstream (see [configuration](configuration.md)); an object named by its hash is never checked, and with no setting the series stay at 0.

| name | type | labels | increments when |
|---|---|---|---|
| `tierstore_cache_revalidations_total` | counter | `result`: `same`, `changed`, `gone`, `failed` | a check of a hit ended: `same`, the upstream holds the version the entry stands for and the hit was served from the disk; `changed`, it holds another version and the entry was dropped; `gone`, it has no such object and the entry was dropped; `failed`, the HEAD failed and the cached copy was served |

### Cache writes

These series count the writes of a cache node that sends them to the upstream (`local_cache.write_through`). Without it, the cache takes no writes and they stay 0.

| name | type | labels | increments when |
|---|---|---|---|
| `tierstore_cache_writes_through_total` | counter | none | the upstream took a whole-body create-only or plain put (not a completion) |
| `tierstore_cache_write_exists_total` | counter | none | a put was answered "already exists" |
| `tierstore_cache_keeps_expired_total` | counter | none | a put was answered before the copy kept on the node finished, because the copy took longer than `local_cache.keep_wait`; with the wait at its default, `0s`, the put never waits and nothing is counted |
| `tierstore_cache_write_keep_skipped_total` | counter | `reason`: `budget`, `io`, `busy`, `head`, `deleted`, `slow`, `deadline`, `read_only` | the upstream took a put and the node did not keep a copy (`head`: the upstream's answer to the put gave no tag and the HEAD after it failed or gave another size; `deleted`: the object was deleted or replaced meanwhile, or another put of the key ran at the same time as a plain put); `read_only` is a node whose cache does not hold the lock of its directory, or lost it while the copy was made (see [operations](operations.md#the-cache-lock-and-read-only-mode)) |

A key that the HEAD before a create-only put finds is answered "already exists" without a put reaching the upstream, and counts in `write_exists_total` as the upstream's own "already exists" does.

## The hot and cold tiers (v2)

The text of these series has no `# TYPE` line, so Prometheus stores them as untyped; `rate()` works on them anyway.

One labelled family per measure. `tier` is `hot` or `cold`, and `op` is `get` or `head`. The
value `local` of `tier` is reserved for the cache node's cache.

| name | type | labels | increments when |
|---|---|---|---|
| `tierstore_hits_total` | counter | `tier`, `op` | the tier had the object |
| `tierstore_misses_total` | counter | `tier`, `op` | the tier answered "not found" (a hot miss goes on to the cold tier) |
| `tierstore_read_errors_total` | counter | `tier`, `op` | the tier failed with anything but "not found": it is down, refused, or timed out |
| `tierstore_reads_total` | counter | `tier`, `op` | a read reached the tier: its hits, misses and errors added up. For `tier="cold"`, the reads that had to go to the cold store |
| `tierstore_bytes_served_total` | counter | `tier` | bytes of object data that gets answered, by the tier that gave them, after a range is applied |
| `tierstore_bytes_read_total` | counter | `tier` | bytes of object data that gets read from the tier. For `cold`, the whole object for a get without a range, and the range alone for a ranged get |
| `tierstore_promotions_total` | counter | none | always 0: the proxy no longer copies an object into the hot tier (kept so a query on it keeps a sample) |
| `tierstore_promoted_bytes_total` | counter | none | always 0, for the same reason |
| `tierstore_promotions_skipped_total` | counter | `reason`: `critical`, `full`, `raced`, `failed` | a get found the object in the cold tier and asked for no copy-back. Only `critical` counts; `full`, `raced` and `failed` are always 0 |

What they do not count, and how to read them:

- An S3 GET reaches the proxy as one open read (the object's meta and its body in one call), counted under `op="get"` whatever its outcome: a key that exists in neither tier, a conditional request answered 304 or 412 and a range that cannot be satisfied are each a hit or a miss at `op="get"`, and none of them is counted at `op="head"`. So `op="head"` counts the clients' HEADs alone. A GET answered 304 or 412 has counted its hit and its bytes read and served although the body was never sent, and one answered 416 has counted its hit and zero bytes read and served; with the hot tier at its critical mark it counts a `critical` skip, which is counted when the read opens, before the body is known to be unread.
- An error is neither a hit nor a miss. A tier that is down does not lower its hit rate; it shows in `read_errors_total`. A hot-tier error ends the read: the cold tier is not asked, so a hot outage does not show as cold reads.
- Bytes are counted when the proxy hands the read to the front (for a read of the hot tier, when it opens, from the window it covers), so a client that disconnects while they are sent still has them counted. A range that cannot be satisfied counts the hit (cold, if the hot tier missed) but zero bytes read and zero bytes served, unlike a conditional response, whose resolved window can hold bytes.
- A ranged GET that misses the hot tier asks the cold tier for the range alone and asks for no copy-back, so its `bytes_read` and `bytes_served` are both the range. While the hot tier is at its critical mark it also counts a `critical` skip.
- A HEAD asks for no copy-back.
- `critical` is a skip because the hot tier is at or above its critical mark by the usage the reconciler last published, and also while the proxy takes the hot tier to be full because it answered an earlier put with "full" a moment ago. It is the one reason that counts: a read that is not skipped asks for the copy-back with a create-only entry in a task of its own and copies nothing, so the proxy no longer counts promotions, promoted bytes or the reasons `full`, `raced` and `failed`: those series of the earlier releases are still rendered, at 0. The copy-backs are the entry reconciler's work.
- A cold body that fails part way counts a cold error as well as its cold hit (the hit is counted when the read opens), whether the read was of the whole object or of a range.

### Tier queries

All of these use a `5m` window. Every `sum` is outside the `rate`. Shorten the window to see a
change sooner and lengthen it to smooth a quiet node; keep it at least four scrape intervals.

### Tier hit rates

The hot tier, over the reads that fetch data:

```promql ignore (queries need a live Prometheus)
sum(rate(tierstore_hits_total{tier="hot",op="get"}[5m]))
  /
(sum(rate(tierstore_hits_total{tier="hot",op="get"}[5m]))
  + sum(rate(tierstore_misses_total{tier="hot",op="get"}[5m])))
```

The cold tier is asked only after a hot miss, so its hit rate is the share of those that the
cold store had:

```promql ignore (queries need a live Prometheus)
sum(rate(tierstore_hits_total{tier="cold",op="get"}[5m]))
  /
(sum(rate(tierstore_hits_total{tier="cold",op="get"}[5m]))
  + sum(rate(tierstore_misses_total{tier="cold",op="get"}[5m])))
```

To count errors as non-hits, divide by `tierstore_reads_total` for the tier instead.

### Cold-read share of GETs

Every GET asks the hot tier first, so the share of GETs that had to read the cold tier is the
cold reads over the hot reads:

```promql ignore (queries need a live Prometheus)
sum(rate(tierstore_reads_total{tier="cold",op="get"}[5m]))
  /
sum(rate(tierstore_reads_total{tier="hot",op="get"}[5m]))
```

A hot error ends the read before the cold tier, so it is in the denominator and not the
numerator. For the share of GETs that the cold tier answered, use its hits:

```promql ignore (queries need a live Prometheus)
sum(rate(tierstore_hits_total{tier="cold",op="get"}[5m]))
  /
sum(rate(tierstore_hits_total{op="get"}[5m]))
```

### Tier read amplification

Bytes read from the tier divided by bytes served.

For the cold tier, and then for all gets:

```promql ignore (queries need a live Prometheus)
sum(rate(tierstore_bytes_read_total{tier="cold"}[5m]))
  /
sum(rate(tierstore_bytes_served_total{tier="cold"}[5m]))
```

```promql ignore (queries need a live Prometheus)
sum(rate(tierstore_bytes_read_total[5m]))
  /
sum(rate(tierstore_bytes_served_total[5m]))
```

On the hot tier the two byte counters are equal, so the second query is 1 plus the extra bytes
that whole-object cold reads cost.

### Reads with no copy-back asked per cold hit

```promql ignore (queries need a live Prometheus)
sum by (reason) (rate(tierstore_promotions_skipped_total[5m]))
  /
ignoring (reason) group_left
sum(rate(tierstore_hits_total{tier="cold",op="get"}[5m]))
```

This is the share of cold hits that asked for no copy-back because the hot tier was at its
critical mark.

## On `/metricz` today

`/metricz` shows the blocks of the sources a process has, one after the other: the proxy's (the
hot and cold tier series above), then the OCI read front's, then the cache's. A source a process
does not have shows nothing. When it has none, the whole text is one line, "this server has no
proxy, no OCI read front and no local cache". The OCI read front, when it is enabled, exports
these series:

| name | type | labels | what it counts |
|---|---|---|---|
| `tierstore_oci_requests_total` | counter | `route`: `ping`, `manifest`, `blob`, `tags`, `upload`, `other`; `outcome`: `ok`, `created`, `accepted`, `no_content`, `partial`, `not_found`, `invalid`, `not_allowed`, `range_not_satisfiable`, `unauthorized`, `denied`, `failed`, `conflict` | requests, by the status they were answered with (`ok` 200, `created` 201, `accepted` 202, `no_content` 204, `partial` 206, `not_found` 404, `invalid` 400, 411 or 413, `not_allowed` 405, `range_not_satisfiable` 416, `unauthorized` 401, `denied` 403, `failed` 5xx, `conflict` 409). The `upload` route is the paths of blob uploads; a manifest `PUT` is counted under `manifest` |
| `tierstore_oci_bytes_served_total` | counter | none | bytes of blobs read for responses |
| `tierstore_oci_digest_mismatches_total` | counter | none | objects whose bytes were not the digest they are named by |
| `tierstore_oci_tag_recheck_failures_total` | counter | none | a pull of a stored tag whose re-check against the upstream registry failed or took longer than `recheck_timeout`, so the stored tag was served (see [configuration](configuration.md#paramsupstream)); 0 on a front with no `upstream` |
| `tierstore_oci_front_info` | gauge | `mode`: `https`, `http` | always 1; the label is the mode the front runs in |
| `tierstore_oci_detached_in_flight` | gauge | none | the calls of the OCI front's pushes and pulls that run on a task of their own and hold one of its 1024 slots now (a chunk, the end of an upload, a manifest, a blob filled from the upstream); a task holds its slot until its call ends, even if its client has left |
| `tierstore_oci_detached_refused_total` | counter | none | requests answered 503 `UNAVAILABLE` with `Retry-After: 1` because every slot of the detached calls was taken; nothing was stored |
| `tierstore_oci_upload_chunks_most` | gauge | none | the most chunks an upload has been seen to hold, at a `PATCH` or at its end; at 50000 a further `PATCH` is refused |
| `tierstore_oci_upload_chunks_refused_total` | counter | none | `PATCH` requests answered 400 `BLOB_UPLOAD_INVALID` because their upload held 50000 chunks; the chunk was not stored and the upload can be ended with a `PUT` |

### The drain

After the blocks of the sources, every `/metricz` shows one series of the server itself, with a
`# TYPE` line, whatever sources the node has:

| name | type | labels | increments when |
|---|---|---|---|
| `tierstore_drain_late_requests_total` | counter | none | in a drain, the server had shut its end of a connection for writing and its peer wrote after that: counted once for each such connection, not for each read |

It is 0 until a drain. After a restart it is the number of connections whose client sent a
request within one round trip of the end of the stream: the request was read, dropped and not
answered (see "Drain and restart" in [operations](operations.md)). A request that was on the wire
before the server shut its end is served and is not counted.

The OCI read front drains the same way, and its block has one more series that counts the same
thing for the front's own connections (the series above counts only those of the S3 listener):

| name | type | labels | increments when |
|---|---|---|---|
| `tierstore_oci_drain_late_requests_total` | counter | none | in a drain, the OCI front had shut its end of a connection for writing and its client wrote after that: counted once for each such connection, not for each read |

The two together are the requests that came too late in a drain.

### The build

Every `/metricz`, with or without the front, ends with the build gauge, and, for a process started from a file (`--config`), the gauge of that file after it:

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_build_info` | gauge | `version`: the crate version; `commit`: the commit the binary was built from, twelve hex digits, or `unknown` outside a git checkout; `slot`: the port `server.slot` names, only when `server.slot` is given (otherwise the gauge has no such label) | always 1; says which build answered |
| `tierstore_config_info` | gauge | `sha256`: the SHA-256 of the bytes of the configuration file the process read at its start (for the next image of a hand-over, at the start of that image), 64 lowercase hex digits | always 1; says which file the process that answered serves. Two processes of one build that read different files differ here; the update hook of a Mac reads it in a config update |

## Not in a release yet

Everything below is on main and not in a released tierstore yet; this page is updated when it
ships. Do not build alerts on these series until they are in a release.

### The read path of `[cache]`

A cache node with a read path (one over an `s3` cold store, with `[cache]` or without it: see
[configuration](configuration.md#cache)) shows, after
the cache's own series, the families of section 12 of `docs/design/fetch-cache-serve.md` for the
fetch engine and its budget (`gets_total`, `bytes_fetched_total`, `budget_ceiling_parts`,
`parts_in_flight`, `budget_reason` and the rest of the group, with
`store_copy_generation_mismatch_total`) and for the node cache (`holds`, `evictions_total`,
`punched_bytes_total` and the rest), each named with the prefix `tierstore_` and with a `# TYPE`
line. The engine's GET counts, the bytes it fetched, the copies it found at
another generation, and the budget's ceiling, parts in flight and reason are copied in each time
the page is read; the evictor counts into its families as it runs. Over an S3 store the budget's
ceiling is the process's `s3_connections` budget and does not move, and its reason is always
`steady`: it has no pacing and no ladder, and grants a connection let go to the waiting part of
the best class, demand, then prepare, then background (`local_cache/large/fetch_budget.rs`), so
`budget_ladder_step` is 0. A part's wait for its permit counts into
`part_permit_wait_seconds{class}`, and its pre-first-byte timeout runs from when its GET takes a
connection of the store's pool, not from when it asked for one. A family no
part of this release counts into yet stays at 0.

The node cache's `cache_budget_bytes` is the budget the evictor keeps `packs-v2/` within:
`cache.budget`, halved while a file of the release before's layout is under `local_cache.path`;
without `[cache]`, `local_cache.budget`, not halved, of which the evictor keeps `packs-v2/` to what
the local cache leaves. `cache_free_floor_ratio` is `local_cache.free_floor` as a share (0.1 for 10
percent): the share of the file system of `packs-v2/` the evictor keeps free. The start says both
on stderr.

The node cache's `closed_bytes` is the bytes on the disk of the entries of `packs-v2/` that no
process has open (let go of, or left by an earlier process): they count against the budget and the
eviction removes them first. A value that stays high while `tierstore_cache_fs_free_bytes` is below the free
floor means those entries cannot be removed: another process has them open (the other side of a
hand-over), or their files cannot be unlinked.

Before those families, the path shows its pool of read buffers: the buffers a GET of the S3 front
reads the cells of a large object into from disk, `local_cache.read_buffers` of them (128 by
default, two to a GET). A GET takes its two when it reads its first cell and gives them back when
its body is done; a GET that finds fewer free waits for them, as long as it takes, and is never
refused for want of one.

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_cache_read_buffer_waits_total` | counter | none | the GETs that found too few buffers of the pool free and waited for theirs |
| `tierstore_cache_read_buffers_in_use` | gauge | none | the buffers of the pool held now by GETs, at most `local_cache.read_buffers` |

GETs that have waited for read buffers in the last ten minutes: raise `local_cache.read_buffers`
if they are many and the node has the memory (1 MiB a buffer).

```promql ignore (queries need a live Prometheus)
increase(tierstore_cache_read_buffer_waits_total[10m]) > 0
```

The cells the engine's fills want are bounded at 4,194,304 (about 170 MB; [limits](limits.md)), and
the engine shows them beside its families of section 12; a cache with no engine shows them at 0, with the limit. A mount's `Prepare` wants every cell of its plan; at
the bound, a want of a cell nothing wants yet is declined and counted, and the file is read when a
job first opens it. A read's own want is never declined.

| name | type | labels | value |
|---|---|---|---|
| `tierstore_fetch_fills` | gauge | none | the fills the engine holds now: the packs with a want, a wait or a part in progress |
| `tierstore_fetch_wants` | gauge | none | the cells the fills want now, from the `ensure` that wanted them until their cell is published or the fill fails or is lost; reads past the bound are counted here too, so it may pass the limit |
| `tierstore_fetch_wants_declined_total` | counter | none | the wants of a cell, other than a read's, that were declined because `tierstore_fetch_wants` was at its limit |
| `tierstore_fetch_wants_limit` | gauge | none | the bound of the wants, 4194304 |

The path's entry store has no bound of its own on the count of entries it holds open at once, on
Linux and on macOS: each open entry holds its pack's data file under `cache/packs-v2` open, and a
mount holds the entry of every pack of its tree for as long as it is mounted. The entries are
charged on the process's budgets of descriptors and memory instead ([the budgets of the
resources](metrics.md#the-budgets-of-the-resources)): an open whose entry does not fit lets go of the least
recently used entries nothing uses and waits for a close in flight, and is refused only when every
entry holding the budget is in use. The limit shows the entries the budget of descriptors holds:
the budget over the descriptors of an entry (three on Linux, one on macOS); a cache with no read
path shows the families at 0, with the limit its budget would give. An entry nothing uses stays
open until the budget of descriptors or memory passes its high mark (90%), where the manager's
sweep lets go of the least recently used down to 80%; the evictor's pass folds in place, and keeps
open, the entries nothing uses that have been idle for 10 minutes or whose journal is long, at most
64 a pass.
A refused open is logged as a warning, the first and each after it whose count is a power of two
(`a pack's entry was not opened: <pack>: not opened: descriptors: budget <n>, held <n> (<n> in use), needed <n>: every item that holds it is in use`,
with the count, `refused`, as a field).

| name | type | labels | value |
|---|---|---|---|
| `tierstore_cache_entries_open` | gauge | none | the entries whose data file is open now, those a let-go is still closing included |
| `tierstore_cache_entries_open_limit` | gauge | none | the entries the budget of descriptors holds: the budget over the descriptors of an open entry (three on Linux, one on macOS); the store has no bound of the count of its own |
| `tierstore_cache_entries_open_refused_total` | counter | none | the opens refused at the budget because every open entry holding it was in use |

```promql ignore (queries need a live Prometheus)
# Opens refused for want of room: reads hold every entry open at once.
increase(tierstore_cache_entries_open_refused_total[5m]) > 0
```

### v1: changes in the next release

The series of "The cache-node cache (v1)" above change as follows, and the cache gains the series
of the sections after this one. They all start with `tierstore_cache_`.

- Each family gets one `# TYPE` line, before its samples: a counter, or a gauge for `tierstore_cache_bytes`, `tierstore_cache_objects`, `tierstore_cache_objects_limit`, `tierstore_cache_evict_names_most`, `tierstore_cache_scrub_names_most`, `tierstore_cache_fs_free_bytes`, `tierstore_cache_staging_files`, `tierstore_cache_pin_edges`, `tierstore_cache_pin_edges_limit`, `tierstore_cache_fill_socket_waiting`, `tierstore_cache_fill_socket_running`, `tierstore_cache_tree_fills_running`, `tierstore_cache_tree_fills_waiting`, `tierstore_cache_tree_fills_limit`, `tierstore_cache_upstream_reads_in_flight` and `tierstore_cache_mode`. `tierstore_cache_discarded_at_start_total` is declared a counter that is set once, when the cache is opened.
- A read of a kept key that the cache does not serve is one miss on every path, counted right after the lookup and before any call the read itself makes to the upstream (only the HEAD that checks an old hit, with a `revalidate_after` for the key, comes before the lookup): a ranged GET whose size HEAD to the upstream then fails, a ranged GET of an object over the whole-object limit, a fill that then fails, and every miss of a read-only cache. So a ranged GET whose HEAD fails now counts a miss. A range past the end of a held object is still neither a hit nor a miss.
- The bytes the cache fetched from the upstream are `tierstore_cache_upstream_bytes_read_total`, in the next section.

### v1: the cache's calls to the upstream

| name | type | labels | increments when |
|---|---|---|---|
| `tierstore_cache_upstream_reads_total` | counter | `op`: `get`, `head`, `list`, `list_uploads` | the cache sends one such call to the upstream |
| `tierstore_cache_upstream_bytes_read_total` | counter | none | bytes that the cache's upstream GETs brought back |
| `tierstore_cache_head_hits_total` | counter | none | a HEAD the cache is asked for is answered from its index: a client's HEAD, or the S3 front's HEAD before a GET |
| `tierstore_cache_head_misses_total` | counter | none | the same HEADs, answered by the upstream |
| `tierstore_upstream_answer_limit_bytes` | gauge | `kind`: `list`, `parts`, `uploads`, `create`, `complete`, `copy`, `object` | always: 0 for an upstream that is not an S3 store, else the most bytes the S3 client reads of one answer of that kind (16 MiB, 16 MiB, 16 MiB, 1 MiB, 1 MiB, 1 MiB, 256 MiB) |
| `tierstore_upstream_answers_refused_total` | counter | `kind`: the same | the upstream's answer of that kind was larger than its limit and was refused (the call fails as an unavailable upstream; the rest of the answer is not read) |

What they do not count:

- A miss of the S3 front, whole or ranged, and its pass-through reads (a key the cache does not keep, a range over the whole-object limit, a key whose copy or fill is running) are one GET each, and no HEAD. A fill (of `get_stream`, of a range's whole object, of the core) reads the upstream in ranged chunks, so `op="get"` counts calls, not objects: an object of 350 bytes filled in chunks of 100 is four GET calls. A pass-through read of `get_stream` is read in chunks of the same size, one GET each.
- `op="head"` counts the cache's own HEADs as well as the clients': the size before a ranged fill, the HEAD of a fill before its GETs and, for a key not named by its content, a second one after them, the HEAD that checks an old hit (`revalidate_after` of the key's `[[policy]]` or of `[local_cache]`; one for a GET of the S3 front, made by its HEAD), the two HEADs that hold a pass-through read to one version (before the first chunk and after the last: every pass-through read without a range makes them, and a ranged one whose range is over one chunk), the HEAD before a create-only put, and the HEAD after a put is acknowledged only when the upstream's answer to the put gave no tag (an S3 upstream's answer has the `ETag`, so a put to one makes no HEAD after it). These HEADs of a fill and of a pass-through are made by `get_stream` and by fills, never by a miss of the S3 front. `head_hits_total` and `head_misses_total` count only the HEADs the cache is asked for, which include the HEAD that the S3 front makes before a GET of a held key (a GET that misses makes none). So `head_hits_total + head_misses_total` is a lookup rate, not a rate of HEAD requests from clients.
- A HEAD of an old hit that the check finds the same, or cannot make, is a head hit; one the check finds changed or gone is a head miss, answered by the check's HEAD. A HEAD of a held key that a read-only cache finds changed on disk (the holder of the directory put the object again) is a head miss, answered by an upstream HEAD. A HEAD of a key the cache does not keep is a miss, and one of a reserved key is refused and is neither.
- A listing without pages counts one `list` call, and a paged listing counts one for each page it asks the upstream for, the pages that make up for reserved keys left out included. Each page of `list_uploads` counts one. A listing under a reserved prefix asks the upstream nothing and counts nothing.
- Not counted at all: deletes, creating and aborting uploads, sending a part, listing the parts of an upload, the start-up probe, and retries made inside a backend wrapper.
- `upstream_bytes_read_total` counts a GET that returned. The bytes of a GET that failed are not counted, and the bytes of a GET that returned are counted even if the fill then fails (a short body, a hash mismatch, a changed object) or is dropped.

### v1: writes through the cache

These series count the writes of a cache node that sends them to the upstream
(`local_cache.write_through`). Without it, the cache takes no writes and they stay 0.

| name | type | labels | increments when |
|---|---|---|---|
| `tierstore_cache_upstream_puts_total` | counter | none | the upstream accepted a create-only or plain put, or the completion of a multipart upload |
| `tierstore_cache_upstream_put_bytes_total` | counter | none | bytes of the puts the upstream accepted, and of each part it accepted |
| `tierstore_cache_upstream_put_failures_total` | counter | `reason`: `exists`, `unavailable`, `full`, `bad_digest`, `other` | a put or a completion reached the upstream and failed, or the HEAD before a put failed |

The reasons of a failed put:

- `exists`: the upstream's create-only put or completion found the object (412).
- `unavailable`: the upstream did not answer.
- `full`: the upstream had no room (507).
- `bad_digest`: the body did not hash to the name of the object. When the upstream had already taken the put (it stopped reading the body before its end), it counts as a put, with the bytes the upstream was given, and as a `bad_digest` failure.
- `other`: any other failure.

A body that fails part way, such as that of a client that goes away, fails the put, and counts under the reason of its error (`unavailable` for a client that went away).

What they do not count:

- Before sending a create-only put, the cache sends the upstream a HEAD when `local_cache.head_before_put` is `true`, or is left out and the upstream is a proxy of two tiers in the process under the entry protocol (not an `s3` upstream, nor a proxy on markers); a plain put sends none. A key the HEAD finds is answered "already exists" without a put reaching the upstream: it counts in `write_exists_total` only, not as `put_failures` with reason `exists`. That reason counts the races the HEAD did not see.
- A HEAD before a put that fails with anything but "not found" fails the put although no put was sent. It counts under `put_failures` with the reason its error maps to (`unavailable`, `full`, `other`), and in `upstream_reads_total{op="head"}`.
- A part that fails, a delete, an abort and a part's retry are not failures here. A part that is accepted counts its bytes even if the upload is never completed, and a client's retry of an accepted part counts them twice.
- A completion counts one put and no bytes of its own: the bytes are those of its parts.
- A put that failed at the upstream, or at the HEAD before it, counts no bytes, whatever part of its body was sent. The one put the client is told failed that counts bytes is a `bad_digest` put the upstream had already taken (above).
- `writes_through_total` counts whole-body puts only, `upstream_puts_total` counts those and completions, and `write_exists_total` counts the HEAD's answer and the upstream's together.

### Failed puts and the short objects they leave

Two families count the puts of an object that fail, and what is done about an object of the wrong
length a failed put can leave in the upstream S3 store (some stores keep a PUT whose body was cut
short as an object of the bytes that came, 0 of them for a body that failed before its first byte).

| name | type | labels | increments when |
|---|---|---|---|
| `tierstore_s3_put_failures_total` | counter | `reason`: `timeout`, `incomplete`, `bad_digest`, `too_large`, `busy`, `exists`, `upstream`, `other` | a `PUT` of an object on the S3 listener whose body the front streams (no `If-Match`, no `If-None-Match` but `*`) was answered with an error, by the code of the answer |
| `tierstore_cache_upstream_short_objects_total` | counter | `result`: `removed`, `left`, `failed`, `skipped` | a single PUT the cache sent its S3 upstream got no answer (its body or its connection failed) and the one HEAD of the key after it found an object of another length than the put declared, or could not be made, or was not made |
| `tierstore_cache_upstream_failed_aborts` | gauge | none | the multipart uploads of the cache's S3 upstream whose abort failed (or found no room to run), kept to be aborted again when the store next answers; at most 1024 |
| `tierstore_cache_upstream_failed_aborts_dropped_total` | counter | none | a failed abort was dropped from that list (it was full, or the abort was sent 8 times) and is left to the bucket's lifecycle rule (`AbortIncompleteMultipartUpload`) |

The reasons of a failed put on the front:

- `timeout`: no byte of the body came within `server.body_idle_timeout`, or the body came slower than `server.put_min_bytes_per_sec` (`RequestTimeout`).
- `incomplete`: the body ended before its length or could not be read, as when the client goes away (`IncompleteBody`).
- `bad_digest`: the body is not the digest its request named (`BadDigest`, `XAmzContentSHA256Mismatch`, `InvalidDigest`).
- `too_large`: the body is over the limit (`EntityTooLarge`).
- `busy`: the server was taking as many bodies as it may, or the store had no room (`SlowDown`).
- `exists`: a create-only put of a key that exists (`PreconditionFailed`).
- `upstream`: the store did not answer, or failed (`ServiceUnavailable`, `InternalError`).
- `other`: any other refusal.

The results of the look after a single PUT that got no answer:

- `removed`: the object carried the token that PUT sent as its metadata `x-amz-meta-write-token`, so the PUT made it; it was deleted on its entity tag.
- `left`: the object did not carry that token: it was there before the put began (the store refused a create-only PUT on it), or another writer made it. It is left as it is.
- `failed`: the HEAD or the DELETE failed, they did not end within 10 s, or the object had no entity tag; an object of the wrong length may have stayed.
- `skipped`: the look was not made: 16 looks and aborts after failed writes were running already. An object of the wrong length may have stayed.

An object of the length the put declared, or no object, counts nothing. A put the store answered
(even with an error) is not looked after, nor is one that never reached it (the connection could not
be made), and a body sent as a multipart upload never leaves an object of a failed put. The series
stay 0 for an upstream that is not an S3 store.

The look, and the abort of a multipart upload that failed, run after the put has given its error, so
the put's write permit is free as soon as the error is known: at most 16 of them run at once, each
ends within 10 s, and an abort that fails is kept, at most 1024 of them, and sent again when the store
next answers a request (after a pass that failed, the next waits 1 s, doubling to at most 60 s).
A `tierstore_cache_upstream_failed_aborts` that stays above 0 says the store answers other requests
but refuses the aborts.

### Cache node: the reads the mount provider queues

The mount provider's `Prepare` queues a read of every file of a source's tree (unless
`trees.prepare_prefetch = "none"`), and the queue drains only as fast as the node's
`trees.fill_concurrency` reads go. A queued read holds about a hundred bytes of heap for each file until it is made or dropped.
While the upstream does not answer, the reads drain at a few a minute, so the queues of every
source prepared meanwhile stay in memory. The reads of every source together are held under a
bound of 256 MiB: a source whose reads do not fit queues none, and its files are read when they
are first opened, as with `"none"`. A release of a source drops its queued reads at once.

| name | type | labels | value |
|---|---|---|---|
| `tierstore_provider_prefetch_queued_bytes` | gauge | none | the bytes of heap the reads queued by every source's `Prepare` hold now (the reads and their spans; not the pack names they share) |
| `tierstore_provider_prefetch_queued_bytes_limit` | gauge | none | the bound those bytes are held under, 268435456 (256 MiB); shown once the node's mount provider has started (a node with no `[trees]` table has none) |
| `tierstore_provider_prefetch_skipped_total` | counter | none | the sources whose reads were not queued because they did not fit under the bound |

```promql ignore (queries need a live Prometheus)
# The queued reads near their bound: the upstream is slow to answer the node's reads.
tierstore_provider_prefetch_queued_bytes > 0.8 * tierstore_provider_prefetch_queued_bytes_limit
# Sources prepared with no read queued: their files are read when first opened.
increase(tierstore_provider_prefetch_skipped_total[10m]) > 0
```

### Cache node: the sources and preparations of the mount provider

The mount provider holds a source from its `Prepare` to its `Release` or a `Sweep`, at most
`trees.max_sources` of them: a `Prepare` of a new source past that is answered `UNAVAILABLE`. A
preparation holds its tree's list whole (at most 256 MiB) and the walk of it while it reads the list
and makes the tree, so it does that only once admitted by the list's bytes in the account of the
tree lists (`resource="tree_lists"` of the resource families below: its budget, the bytes held, the
waits and the refusals); the others wait for admission, and a `Mount` of their source waits for
them as for any preparation.

| name | type | labels | value |
|---|---|---|---|
| `tierstore_provider_sources` | gauge | none | the sources the provider holds now |
| `tierstore_provider_sources_limit` | gauge | none | the most it holds, `trees.max_sources` as the node started with it |
| `tierstore_provider_preparing` | gauge | none | the preparations admitted that read their list or make their tree now |
| `tierstore_provider_prepare_refused_total` | counter | none | the `Prepare` calls of a new source refused because the provider held `trees.max_sources` |

The limit is shown once the node's mount provider has started, as is the limit of the queued reads
above; a node with no `[trees]` table has neither. The preparations have no limit of their number,
so no gauge of one is shown: what bounds them is the budget of `tree_lists` above.

```promql ignore (queries need a live Prometheus)
# Sources that jobs prepare and never release or sweep: the table fills toward its bound.
tierstore_provider_sources > 0.8 * tierstore_provider_sources_limit
# Preparations waiting for the admission of their list: Mounts wait for them.
increase(tierstore_resource_waits_total{resource="tree_lists"}[10m]) > 0
```

### Cache node: the connections to the upstream

The S3 client of a cache node's upstream (the `[cold_store]` of a Mac: the storage nodes' S3
servers) keeps a fixed pool of connections for each endpoint of the upstream: at most 64 carry a
request at once, and each request holds its connection until its answer, body and all, is read or
dropped. A request that finds every connection of its endpoint in use is sent to the next endpoint
in turn that has one free (the endpoints serve the same objects); only when none has, it waits for
one of its own endpoint, in a queue of at most 4096 requests for the whole upstream, and for at
most `server.s3_request_timeout`. A
request that finds the queue full, or that waited that long, is not sent: it fails as a request to
an upstream that does not answer does, and it is counted. The client keeps at most 64 idle connections of an endpoint
besides, each closed once idle for `server.s3_pool_idle_timeout`. The read path of `[cache]`
reaches the same upstream through a client of its own, which takes its connections from the same
pools, so the series count both. Both bounds are constants of the release, not keys. So a cache
node holds at most 64 connections in use to each endpoint, and 128 idle (64 for each client),
whatever its clients do: a Mac whose upstream has five endpoints holds at most 320 in use and 960
in all. An upstream
that is not an S3 store shows each family with no endpoint and every value 0.

The pools also time the requests of both clients, on the process's clock, in four histograms:
each request's wait for a connection, in all and by its class (none for one that found one free; a
request refused is not in it), its time from just before it is signed until its answer's headers arrived or it failed, by
operation and outcome, and how long it held its connection, by operation, counted when the
connection is let go: when the request failed, or when its answer was dropped, body and all. So a
wait that grows says the connections are all taken, and a held time far past the request's time
says the answers' bodies are slow to come or to be read. The held time and the request time show
their `_bucket`, `_sum` and `_count` series for each operation (and outcome) only once it has had a
request, so a node that has sent none shows only their `# TYPE` lines; an upstream that is not an
S3 store shows the four `# TYPE` lines and the series of the waits at 0.

The wait is also shown by the class of the request, the order in which waiting requests take the
connections let go (`metadata`, a read of what a tree is, first; then `demand`, `prepare`,
`background`): `tierstore_upstream_class_connection_wait_seconds{class}`, with every class always
shown, its classes adding up to `tierstore_upstream_connection_wait_seconds`, which stays
unlabelled as before. Beside it, `tierstore_upstream_class_requests_waiting{class}` is the number
of each class waiting now, adding up to `tierstore_upstream_requests_waiting`. So the wait of a
tree's metadata reads behind pack fills is read from the `metadata` class alone: a metadata read
waits only for a connection to be let go, never behind a queued read of another class.

| name | type | labels | value |
|---|---|---|---|
| `tierstore_upstream_class_connection_wait_seconds` | histogram | `class`: `metadata`, `demand`, `prepare`, `background`; `le` on `_bucket` as below | one sample per request that took a connection, under the class of the request: the seconds from asking for one to taking it |
| `tierstore_upstream_class_connection_wait_seconds_bucket` | counter | `class`, `le` | the requests of that class that waited at most `le` seconds |
| `tierstore_upstream_class_connection_wait_seconds_sum` | counter | `class` | their seconds |
| `tierstore_upstream_class_connection_wait_seconds_count` | counter | `class` | the requests of that class |
| `tierstore_upstream_class_requests_waiting` | gauge | `class` as above | the requests of that class that wait for a connection now, every endpoint together |
| `tierstore_upstream_connection_held_seconds` | histogram | `op`: `get`, `head`, `put`, `copy`, `delete`, `list`, `multipart`, `session`; `le` on `_bucket`: 0.001, 0.002, 0.003, 0.005, 0.007, 0.01, 0.015, 0.02, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5, 10, 30, 60, `+Inf` | one sample per request that took a connection, when the connection is let go: the seconds it held it |
| `tierstore_upstream_connection_wait_seconds` | histogram | `le` on `_bucket`: 0.001, 0.002, 0.003, 0.005, 0.007, 0.01, 0.015, 0.02, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5, 10, 30, 60, `+Inf` | one sample per request that took a connection: the seconds from asking for one to taking it |
| `tierstore_upstream_connection_wait_seconds_bucket` | counter | `le` | the requests that waited at most `le` seconds |
| `tierstore_upstream_connection_wait_seconds_sum` | counter | none | their seconds |
| `tierstore_upstream_connection_wait_seconds_count` | counter | none | the requests |
| `tierstore_upstream_connections_in_use` | gauge | `endpoint`: the address of `[cold_store]`'s `endpoints` as the file gives it | the requests that hold a connection of that endpoint now, from before the request is sent until its answer is dropped |
| `tierstore_upstream_connections_limit` | gauge | none | the most that may, for each endpoint: 64, a constant of the release |
| `tierstore_upstream_request_seconds` | histogram | `op` as above; `outcome`: `2xx`, `3xx`, `4xx`, `5xx`, `other` (the answer's status class), `failed` (no answer); `le` as above | one sample per request sent: the seconds from just before it was signed until its answer's headers arrived, or it failed |
| `tierstore_upstream_requests_waiting` | gauge | none | the requests that wait for a connection now, every endpoint and class together |
| `tierstore_upstream_requests_waiting_limit` | gauge | none | the most of one class that may wait (metadata, demand, prepare, background, each a queue of its own): 4096, a constant of the release |
| `tierstore_upstream_requests_refused_total` | counter | `reason`: `queue_full`, `waited_out` | a request got no connection and was not sent: the queue of its class held 4096 already, or no connection of its endpoint came free in `server.s3_request_timeout` |

The process also logs the refusals, the first of each reason and each after it whose count is a
power of two (1, 2, 4, 8, ...), as a warning: `a request got no connection to the store: not sent:
s3_connections of its endpoint: budget 64, held 64, needed 1: 4096 prepare requests already wait
for a connection to the store` (or `... needed 1: no connection to the store came free for this
background request in 60s`), with the count (`refused`), the bound of each class's queue
(`waiting`) and the pool's size (`per_endpoint`) as fields: the class is the refused request's, the
budget is the places of the request's endpoint, held those taken when it was refused.

```promql ignore (queries need a live Prometheus)
# An endpoint at its pool: its requests wait; slow answers or answers held unread by their readers.
tierstore_upstream_connections_in_use >= on() group_left tierstore_upstream_connections_limit
# Requests not sent for want of a connection.
increase(tierstore_upstream_requests_refused_total[5m]) > 0
# The 99th percentile of the wait for a connection.
histogram_quantile(0.99, sum by (le) (rate(tierstore_upstream_connection_wait_seconds_bucket[5m])))
# The 99th percentile of the wait of a tree's metadata reads, and their mean wait.
histogram_quantile(0.99, sum by (le) (rate(tierstore_upstream_class_connection_wait_seconds_bucket{class="metadata"}[5m])))
sum(rate(tierstore_upstream_class_connection_wait_seconds_sum{class="metadata"}[5m]))
  / sum(rate(tierstore_upstream_class_connection_wait_seconds_count{class="metadata"}[5m]))
# The requests of each class that wait now.
tierstore_upstream_class_requests_waiting
```

### The bounds of the S3 front

The S3 front holds at most `server.max_connections` connections open (past it, it accepts no more
until one closes), streams at most `server.max_concurrent_reads` GETs of objects at once (past it,
a GET is answered 503 `SlowDown`), and takes at most `server.max_concurrent_puts` request bodies
at once, streamed or read whole (past it, a body waits for a slot, and is answered 503
`SlowDown` once `server.put_permit_wait` passes with no slot freed). Every process with an S3 front has these series.

| name | type | labels | value |
|---|---|---|---|
| `tierstore_s3_connections_open` | gauge | none | the connections of the S3 front open now, those waiting for a request included |
| `tierstore_s3_connections_limit` | gauge | none | the most that may be open, `server.max_connections` as the process started with it |
| `tierstore_s3_reads_in_flight` | gauge | none | the GETs of objects whose answers hold a permit now, from before the object is opened until the answer is over |
| `tierstore_s3_reads_limit` | gauge | none | the most that may hold one, `server.max_concurrent_reads` as the process started with it |
| `tierstore_s3_reads_refused_total` | counter | none | the GETs answered 503 `SlowDown` because every permit of the reads was taken |
| `tierstore_s3_bodies_in_flight` | gauge | none | the request bodies, streamed or read whole, that hold a permit now |
| `tierstore_s3_bodies_waiting` | gauge | none | the request bodies that wait for a permit now, with no byte of them read (a refused put is counted in `tierstore_s3_put_failures_total{reason="busy"}`) |
| `tierstore_s3_bodies_limit` | gauge | none | the most that may hold one, `server.max_concurrent_puts` as the process started with it |
| `tierstore_s3_detached_in_flight` | gauge | none | the calls (DeleteObject, DeleteObjects, CompleteMultipartUpload, copy) that run on a task of their own and hold one of the 1024 slots now; a task holds its slot until its call ends, even if its client has left |
| `tierstore_s3_detached_refused_total` | counter | none | requests answered 503 `SlowDown` with `Retry-After: 1` because every slot of the detached calls was taken; nothing was called |

```promql ignore (queries need a live Prometheus)
# Reads refused for want of a permit: raise server.max_concurrent_reads, or add nodes.
increase(tierstore_s3_reads_refused_total[5m]) > 0
# Reads near their bound: the next GETs will be refused.
tierstore_s3_reads_in_flight > 0.9 * tierstore_s3_reads_limit
# Connections near their bound: new clients wait in the listen queue.
tierstore_s3_connections_open > 0.9 * tierstore_s3_connections_limit
# Bodies near their bound: the next puts wait for a permit.
tierstore_s3_bodies_in_flight > 0.9 * tierstore_s3_bodies_limit
# Bodies queued for a permit: puts take longer; they are refused only if none ends for the wait.
tierstore_s3_bodies_waiting > 0
```

The control socket of the hand-off (`server.handoff_socket`) bounds its open conversations and its silent peers; only a process with a hand-off has these series (`handoff/sessions.rs`).

| name | type | labels | value |
|---|---|---|---|
| `tierstore_handoff_sessions_open` | gauge | none | the conversations of the hand-off's control socket open now (`server.handoff_socket`); only a process with a hand-off has it |
| `tierstore_handoff_sessions_limit` | gauge | none | the most that may be open, 16, a constant of the release |
| `tierstore_handoff_sessions_full_total` | counter | none | the times the control socket stopped accepting because 16 were open; a connection that comes meanwhile waits in its listen queue and is served when one ends |
| `tierstore_handoff_sessions_expired_total` | counter | none | the conversations closed because the peer was silent: 30 seconds with no request, or 5 minutes with no answer to the offer |

### The blocking calls of the process

The process runs at most `server.max_blocking_threads` (64) blocking threads, the threads that
read, write, hash and sync files, where tokio's default is 512. Each blocking call of tierstore
first takes a slot of a lane: `work`, half the threads, for a call that does its own work and
waits for nothing else; `wait`, a quarter, for a call that waits for other work of the process
while it holds its thread (a fill or a lookup of the NFS frontend, a write of a `dir` tier that
waits for the lock of its entry). The rest are for the calls of `tokio::fs` and a few calls made
once at a start or a hand-over. A call past the slots of its lane waits for one, holding no
thread; none is refused. Every process with an S3 front has these series.

| name | type | labels | value |
|---|---|---|---|
| `tierstore_blocking_threads` | gauge | none | the blocking threads of the process that run now, busy or idle (an idle one ends after 10 seconds); never more than the limit |
| `tierstore_blocking_threads_limit` | gauge | none | the most that may run, `server.max_blocking_threads` as the process started with it |
| `tierstore_blocking_calls_running` | gauge | `lane` (`work`, `wait`) | the blocking calls that hold a slot of the lane now |
| `tierstore_blocking_calls_waiting` | gauge | `lane` (`work`, `wait`) | the blocking calls that wait for a slot of the lane now |
| `tierstore_blocking_calls_limit` | gauge | `lane` (`work`, `wait`) | the slots of the lane: half `server.max_blocking_threads` for `work`, a quarter for `wait` |

```promql ignore (queries need a live Prometheus)
# Blocking calls queue for a slot: the disk, or a fill the calls wait for, is the limit.
tierstore_blocking_calls_waiting > 0
# A lane in full use: its next calls wait.
tierstore_blocking_calls_running >= tierstore_blocking_calls_limit
```

### The budgets of the resources

A start reads the real limits of the machine once, before any role starts, and makes them the
budgets of the process's resources (`src/server/limits.rs`). It first raises its soft
`RLIMIT_NOFILE` to the most the machine allows: the hard limit, lowered on macOS to
`kern.maxfilesperproc` and on Linux to the lower of `/proc/sys/fs/file-max` and
`/proc/sys/fs/nr_open` (a soft limit already there or above is kept). The log line of the
descriptors says the soft limit before and after and what stopped it there (`soft_was`, `soft`,
`soft_stop`: `hard`, `maxfilesperproc`, `file-max`, or `not raised (<why>)`); a raise the system
refuses keeps the soft limit the process was started with, and the budget's source is then
`rlimit (not raised: <why>)`. The descriptors are that soft
`RLIMIT_NOFILE`, or the lower `kern.maxfilesperproc` (macOS) or `/proc/sys/fs/file-max` and `/proc/sys/fs/nr_open`
(Linux), and to the process's share of the machine's table of open files (`kern.maxfiles` on macOS, `/proc/sys/fs/file-max` on Linux, which every process shares): a quarter of it, half for tierstore split between the two processes of a hand-over, so that the jobs and the system keep the other half (source `table-share`; the line logs `file_table` and `share`), less the carve-outs and a headroom of 1% (256 at least), 64 at the least; the memory is
half the lower of the RAM and the cgroup's memory limit. A value that cannot be read falls back to
1,024 descriptors or 1 GiB of RAM, and the start's log line of that budget says
`fallback (unread: <why>)`. The carve-outs are the descriptors of users bounded by a constant, which are never let
go: two per S3 connection slot of every store (`s3`), the S3 front's `server.max_connections`
(`front`), the OCI front's `max_connections` (`oci_front`), the hand-off's 16 sessions
(`handoff`) and the put directory's staged files, the lower of 131,072 and an eighth of the
descriptors (`staged_files`). Every process started by the binary has these series.

The tree store's placements, the mount provider's sources and the file system's attachments of
runs are charged, one slot each, and each of their accounts is shown whole from the moment its
holder starts: `resource="placements"` (budget `trees.max_placements`), `resource="sources"`
(budget `trees.max_sources`) and `resource="attachments"` (budget 65,536). Each item of the three
is in use for as long as it is held (a placement until it ends and nothing holds it, a source
until its `Release` or a `Sweep`, an attachment until its run detaches), so `in_use` equals
`held` and `unused` is 0; a start charges the placements and attachments it reads back whatever
the budget, so `held` may be above `budget` after a start, and a new one is refused until enough
end. A refusal names the resource, its budget, what is held and what was needed, and is counted
in `tierstore_resource_refusals_total`.

The tree lists the mount provider's preparations hold are charged by their bytes, and the account is
shown whole from the provider's start: `resource="tree_lists"`, its budget an eighth of the memory
budget, or the largest list a preparation reads (256 MiB) if that is more, logged at start with its
source (`memory` or `the largest tree list`); a file that sets `trees.tree_lists_bytes` sets the
budget in bytes instead, logged at the provider's start with that key as its source. A preparation is charged its list whole, by the size
the store's answer gives before any of it is read, from its admission until its tree is made or
refused, and is in use all that time. One that does not fit waits first in, first out
(`tierstore_resource_waits_total`), holding nothing of its list, and past the bound of the queue is
refused (`tierstore_resource_refusals_total`).

The S3 and the front connections are two more resources, whose budgets are the bounds their
carve-outs are made of: the S3 connection slots of every store (`s3_connections`, in requests) and
the S3 front's and the OCI front's most connections (`front_connections`). What they hold is read
from their holders when the page is rendered (each endpoint's pool of connection places; the
fronts' open connections, all in use), and a take or an accept makes no call to the manager. A
request that waited for a place of an endpoint, and each accept loop's wait for room, is a wait; a
request not sent for want of a connection (the queue full, or the wait run out) is a refusal. A
front's wait is never a refusal: its client waits in the listening socket's backlog. Their rows
appear once a store's pools or a front report to the process's manager.

The other bounded tables and memory users are read from their holders when the page is rendered,
each with its own bound as the budget, and none of their requests calls the manager unless it is
refused or waits. The detached calls of the fronts (`detached_slots`, budget 1,024 for the S3 front
and as many again for an OCI front): the slots taken, a call refused for want of one is a refusal.
The bytes of the S3 front's GETs (`concurrent_read_bytes`): the budget is
`server.max_concurrent_reads` times 16 MiB, two 8 MiB chunks of a cache's fill, and what is held
the permits taken times the same, an estimate from above rather than a count; a GET refused is a
refusal. The fs core's spans and pins of a tree (`tree_spans`, 65,536, and `tree_pins`, 262,144,
each the bound of one tree): what the fullest tree in memory holds; the spans of a closed pack
file are the unused part, which the bound drops first, and a span or a pin not kept at the bound is
a refusal. The directories the fs core knows (`known_dirs`, 65,536): the map is cleared whole at
its bound, which is no refusal (`tierstore_fs_known_dirs_cleared_total` counts it). The reads of
trees of manifests (`tree_reads`, 32 permits): a read that waits for a permit is a wait. The bytes
of the trees nothing holds (`idle_tree_bytes`, 4 GiB): what the fs core last summed, all unused;
a tree taken out for the bound is not a refusal (`tierstore_fs_holder_refused_total` counts it).
The put directory's record of the directories let go of (`let_go_record`, 524,288). The tree
store's trees of records (`record_bytes`, 4 GiB): the account of
`tierstore_trees_record_bytes`, read from it, and a create refused for it is a refusal. The fetch
engine's cell buffers (`fetch_buffer_bytes`, the engine's pool): the buffers in use, and as
`in_use_peak` the most the engine has seen in use at once, between two scrapes too. The files of
the cache the fs core holds open are the carve-out `fs_core` of the descriptors, set to what it
holds at each of its looks around: no constant bounds them. The lanes of the blocking threads and
the bodies of `server.max_concurrent_puts` have no resource of their own and keep their families
(`tierstore_blocking_calls_*`, `tierstore_s3_bodies_*`).

A node with a read path (a cache node) charges the entries of its store on the same manager, and
shows what they hold of three resources: each open entry holds its descriptors (three on Linux: its
data file, the read-only descriptor it passes to mounts and its state memfd; one on macOS) and the
memory of its cells, and is charged a whole cell (1 MiB) of `cache_disk` for each cell that counts as
use (`present`, `claimed`, `recheck`); each closed entry is charged the bytes of its files, until its
pack is opened again or it is removed. An entry a mount holds is in use exactly; one held only by a
reference (a fill, a read) is counted in use at the manager's last census; the rest is unused, what
the entry's let-go would free. That is so of the descriptors and the memory; `cache_disk` is an
account of holds: what is in use of it is the groups of 16 cells the mounts hold, each once
however many mounts hold it, at its size (the last group of a pack by what is left of the pack),
whether its cells are on disk yet or not, and its `held` is the cells and the closed entries'
files besides. The read path adopts the three resources, so their accounts are shown whole under
the same families as the accounts below. The budget of `cache_disk` is the budget of `packs-v2/`
(`cache_budget_bytes`) at the start; each pass of the evictor then sets it to the target the pass
keeps the store under (that budget, less what the local cache holds when the two share it, less
what the file system lacks of `local_cache.free_floor`), and a move of more than one percent is
said on stderr. On Linux a mount's tree is admitted with its holds: the holds may take 800
thousandths of the budget (the low mark), less what the pass found cannot be let go of (the closed
entries another process has open, the cells being fetched or rechecked); every tree of a job (the
sources of one agent's run and attempt) is admitted together or not at all, and a job past the
limit waits in the manager's queue or is refused with the manager's refusal,
`cache_disk: budget <n>, held <n> (<n> in use), needed <n>: <why>`, counted in
`tierstore_resource_refusals_total{resource="cache_disk"}` as well as in the cache's
`admission_refusals_total{reason="budget"}`.

The read path's trees read in this process (macOS) charge a fourth resource, `cache_reserved`: the
bytes a tree reserves (the cells it needs less those present), held until the tree is released, all
in use. Its budget is the budget of `packs-v2/`, and reservations may hold 900 thousandths of it; a
tree past that is refused with the manager's refusal,
`cache_reserved: budget <n>, held <n> (<n> in use), needed <n>: every item that holds it is in use`, counted in
`tierstore_resource_refusals_total{resource="cache_reserved"}` as well as in the cache's
`admission_refusals_total{reason="budget"}`.

| name | type | labels | value |
|---|---|---|---|
| `tierstore_resource_budget` | gauge | `resource` (`descriptors`, `memory`, and the charged or reported `cache_disk`, `cache_reserved`, `s3_connections`, `front_connections`, `placements`, `sources`, `attachments`, `tree_lists`, `tree_spans`, `tree_pins`, `known_dirs`, `let_go_record`, `tree_reads`, `detached_slots`, `record_bytes`, `idle_tree_bytes`, `concurrent_read_bytes`, `fetch_buffer_bytes`) | the budget of the resource: what is left of the limit read at start after the carve-outs and the headroom (descriptors), half the lower of RAM and the cgroup's limit (memory, bytes); the budget of `packs-v2/` the evictor's last pass set (`cache_disk`, bytes); the bound the settings give (connections); `trees.max_placements`, `trees.max_sources` and 65,536 for the placements, the sources and the attachments; an eighth of the memory budget, and never under 256 MiB, or `trees.tree_lists_bytes` when set, for the tree lists; the holder's own bound for the rest (above) |
| `tierstore_resource_carved` | gauge | `resource` (`descriptors`), `user` (`s3`, `front`, `oci_front`, `handoff`, `staged_files`, `fs_core`) | what is taken out of the budget for the user; a user the process does not have has no series; `fs_core` is what the fs core holds open at its last look around |
| `tierstore_resource_held` | gauge | `resource` (every resource but `descriptors` and `memory`, and those two on a node with a read path) | what is charged against the budget, or read from its holders at this scrape: the read path's pack entries (descriptors, memory and `cache_disk` in bytes, on a node with a read path), the bytes the trees it admitted reserve (`cache_reserved`), the places of the S3 pools taken, the fronts' open connections, the placements the tree store holds, the sources of the provider's table, the attachments of runs, and the rest as above |
| `tierstore_resource_in_use` | gauge | `resource` | what of `held` cannot be let go: for the pack entries' descriptors and memory, exact for the closed ones and those a mount holds, sampled at the last census for those held through a reference; for `cache_disk`, the bytes of the groups the mounts hold, each counted once (an account of holds); all of it for the connections, these three and the rest, but the spans of closed pack files and the idle tree bytes |
| `tierstore_resource_in_use_peak` | gauge | `resource` | the highest `in_use` since the start, as seen at a scrape or, for `fetch_buffer_bytes`, recorded by the engine |
| `tierstore_resource_refusals_total` | counter | `resource` | the requests refused for want of the resource: an S3 request not sent for want of a connection (`queue_full` and `waited_out` together), a create of a placement, a `Prepare` of a new source, an attach of a run, a detached call, a GET for want of a read permit, a span or a pin not kept, a create of a tree of records, a job whose holds do not fit under the held limit of `packs-v2/` (`cache_disk`), a tree's reservation past 900 thousandths of the budget of `packs-v2/` (`cache_reserved`), an open of a pack entry whose descriptors or memory do not fit while every entry that holds them is in use (`descriptors` or `memory`); the fronts refuse none |
| `tierstore_resource_sweep_stuck` | gauge | `resource` | 1 while the sweep of the resource backs off, having let go of nothing; always 0 for the resources read from their holders and these three, which have no sweep, and for the pack entries' resources, whose sweep nothing runs yet |
| `tierstore_resource_unused` | gauge | `resource` | `held` less `in_use` |
| `tierstore_resource_waits_total` | counter | `resource` | the requests that waited for room: an S3 request that waited for a place of its endpoint, a front's accept loop that waited for room, a read of a tree of manifests that waited for a permit, a preparation that waited for the admission of its tree's list; none waits for the three charged tables, which are refused at once, nor for a pack entry, which nothing bounds yet |

The descriptors the process really has open, `process_open_fds`, stay under the soft
limit; what the budget's account holds may be above or below that count, since a reservation is
held before its descriptors are open.

### The requests of the stores

A storage node (one with a proxy) times every request its S3 client sends to each of its stores,
from just before the request is signed until its answer's headers arrive, by store and operation:
a request sent again after a failed one, a refused one and a CreateSession of a directory bucket
of S3 Express One Zone each count once. A store that is not over S3 shows every series at zero.
The family is on every process with a proxy (every `tierstore` binary is built with S3 stores), with a `# TYPE` line. It does not count the requests
of a cache node's cache to its upstream, nor those of a process with no proxy.

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_store_request_seconds` | histogram | `tier`: `hot`, `cold`, `marks` (the marks bucket of the hot store, shown only when the proxy has one); `op`: `get`, `head`, `put`, `copy`, `delete`, `list`, `multipart` (every call of a multipart upload), `session` (a CreateSession); `le` on `_bucket`: 0.001, 0.002, 0.003, 0.005, 0.007, 0.01, 0.015, 0.02, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5, 10, 30, 60, `+Inf` | one sample per request a store sent: the seconds from its signing to its answer's headers, whatever the answer |
| `tierstore_store_request_seconds_bucket` | counter | `tier`, `op`, `le` | the requests at or under `le` seconds |
| `tierstore_store_request_seconds_sum` | counter | `tier`, `op` | their seconds |
| `tierstore_store_request_seconds_count` | counter | `tier`, `op` | the requests |

The median and the 99th percentile of a GET of the hot store over five minutes:

```promql ignore (queries need a live Prometheus)
histogram_quantile(0.5, sum by (le) (rate(tierstore_store_request_seconds_bucket{tier="hot",op="get"}[5m])))
histogram_quantile(0.99, sum by (le) (rate(tierstore_store_request_seconds_bucket{tier="hot",op="get"}[5m])))
```

### The process

The `/metricz` of the `tierstore` binary has the process's own figures, after the families of
the S3 front and before `tierstore_build_info`, under the names the standard Prometheus clients
give them, so that any dashboard or alert written for those (the "process" panels of most
Prometheus and Grafana setups, `process-exporter`-style queries) reads tierstore's. They are not
`tierstore_` series: a scrape sees them beside the series of every other program that exports them,
and they need no tierstore-specific rule.

| name | type | labels | value |
|---|---|---|---|
| `process_resident_memory_bytes` | gauge | none | the bytes of memory resident now: what the kernel holds for the process in RAM, which a watch on a node's memory reads |
| `process_virtual_memory_bytes` | gauge | none | the bytes of its virtual address space now |
| `process_start_time_seconds` | gauge | none | when it started, in seconds since the Unix epoch, told in whole seconds of the boot or start time and so up to a second early; read at the first scrape and kept for the life of the process, so a change is a restart |
| `process_cpu_seconds_total` | counter | none | the CPU time it has used, user and system together, in seconds |
| `process_open_fds` | gauge | none | the file descriptors it has open now |

Where each comes from, and what each system cannot give:

| figure | Linux | macOS |
|---|---|---|
| resident memory | `rss` of `/proc/self/stat` (field 24), in pages, times the page size | not shown |
| virtual memory | `vsize` of `/proc/self/stat` (field 23) | not shown |
| start | `starttime` of `/proc/self/stat` (field 22), in clock ticks after the boot, plus `btime` of `/proc/stat`, as read at the first scrape (the kernel moves `btime` when the wall clock is stepped) | not shown |
| CPU time | `utime` and `stime` of `/proc/self/stat` (fields 14 and 15), in clock ticks | not shown |
| open descriptors | the entries of `/proc/self/fd`, the one the list is read through included, as the standard clients count them | the entries of `/dev/fd`, counted the same way |

On macOS the memory, the start and the CPU time of a process come only from `proc_pidinfo` and the
task's information, calls that need `unsafe` code, which tierstore does not add, or a crate this
release does not build with; so a Mac shows `process_open_fds` alone, and a watch of a Mac's memory
reads the host's own exporter until those lines are added.

A figure that cannot be read (a file of procfs missing or not in the form above, a call that
fails, a count that does not fit) has no line, neither its `# TYPE` line nor a sample: it is never
printed as a number it is not. So is a resident or virtual memory or a start of zero, which a
running process cannot have. On another system there is none of them. A server that a program
builds with `Server::new` (the library; the tests of this crate) shows none either: the binary's
servers read their own process.

```promql ignore (queries need a live Prometheus)
# A tierstore over 20 GiB resident: the watch of a node's memory.
process_resident_memory_bytes{job="tierstore"} > 20 * 1024 * 1024 * 1024
# Its growth over an hour, which a leak shows as a slope that does not level off.
deriv(process_resident_memory_bytes{job="tierstore"}[1h])
# The cores it keeps busy.
rate(process_cpu_seconds_total{job="tierstore"}[5m])
# A restart in the last hour.
changes(process_start_time_seconds{job="tierstore"}[1h]) > 0
```

### The heap

The `tierstore` binary allocates its memory with mimalloc, which gives a page freed by any of
the process's threads back to the kernel once it has stayed free for about a second. glibc's
`malloc`, which earlier releases used, kept what a thread freed in that thread's arena: a node
reads into fresh 1 MiB buffers on its many blocking threads, so its resident memory rose with
its load and did not come back down after it. The heap has one gauge, after the process's
figures and before `tierstore_build_info`, on every system the binary runs on:

| name | type | labels | value |
|---|---|---|---|
| `tierstore_heap_resident_bytes` | gauge | none | the bytes of memory the allocator has committed from the system now (mimalloc's `commit_current`, what `mi_process_info` gives as `current_commit`): the heap alone, without the process's mapped files and stacks, which `process_resident_memory_bytes` includes |

There is no gauge of the bytes allocated: a release build of mimalloc keeps no count of them
(its statistics build does, at a cost on every allocation). A gauge that cannot be read has no
line. The heap's committed bytes follow what the node holds: they rise with a burst of reads
and fall within seconds of its end.

```promql ignore (queries need a live Prometheus)
# The heap of a node over an hour: a slope that does not level off is memory something holds.
deriv(tierstore_heap_resident_bytes{job="tierstore"}[1h])
# What the process holds beyond its heap: mapped files, stacks and the allocator's own pages.
process_resident_memory_bytes{job="tierstore"} - tierstore_heap_resident_bytes{job="tierstore"}
```

### Cache node: the put ingest queue

What the put ingest (`local_cache.put_ingest`) queues in memory is bounded, and the bound has its
series. Every process with a local cache has them; they read 0 on a node with no put ingest. The
queue of files waiting for one of the 8 puts holds at most 4096. A file past it is not queued and
is counted; it stays on disk, and the next whole scan (every 30 seconds) finds it again and puts
it once a put is free. The ledger and a whole scan are not bounded (see [limits](limits.md)).

| name | type | labels | value |
|---|---|---|---|
| `tierstore_put_ingest_queue_full_total` | counter | none | the files not queued for a put, because the queue was at its bound |
| `tierstore_put_ingest_queued` | gauge | none | the files waiting for one of the puts to end |

```promql ignore (queries need a live Prometheus)
# Files past the bound of the queue: an upstream that does not drain.
increase(tierstore_put_ingest_queue_full_total[5m]) > 0
```

### Cache node: the trees of records of the tree store

What the tree store (`[trees]`) keeps in memory for each placed tree of records (a version 1 tree: where
each of its records is and where each file's bytes are fetched from; a version 2 tree is an image
and keeps none of it) is bounded in bytes, not only in placements (`trees.max_placements`). The
bytes are an estimate made when a tree is made or read, 64 per record, 96 per distinct file and 128
per pack, and the bound is 4 GiB, a constant of the release. A placement of a tree of records the
store does not hold yet that would take the sum past the bound is refused and counted: a `Prepare`
of such a tree is answered as one past `trees.max_placements`, `UNAVAILABLE`. A tree the store holds
already (another location, a refreshed lease) and every image is taken at the bound. The bytes of a
tree are freed when the last placement that reaches it ends. Every process with a local cache has
the series; they read 0 on a node with no tree store.

| name | type | labels | value |
|---|---|---|---|
| `tierstore_trees_record_bytes` | gauge | none | the estimated bytes the trees of records the store holds keep in memory |
| `tierstore_trees_record_bytes_limit` | gauge | none | the most it holds, 4294967296 |
| `tierstore_trees_record_refused_total` | counter | none | the placements of a new tree of records refused because the bound would be passed |

```promql ignore (queries need a live Prometheus)
# The store near its budget of trees of records.
tierstore_trees_record_bytes > 0.8 * tierstore_trees_record_bytes_limit
# Placements refused for it.
increase(tierstore_trees_record_refused_total[5m]) > 0
```

### Cache node: request to start

A cache node whose cache has a tree store and serves jobscheduler's mount provider (the
`mount-provider` interface) times each run from its request to the start of its command, for the
launch budget of the fetch, cache and serve design (`docs/design/fetch-cache-serve.md`, sections 1
and 12: under 200 ms, aiming for 100). The family is in the cache's block, with a `# TYPE` line, on
every process with a cache, and stays at zero on one that serves no provider.

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_request_to_start_seconds` | histogram | `le` (on `_bucket`): `0.005`, `0.01`, `0.025`, `0.05`, `0.1`, `0.2`, `0.5`, `1`, `2.5`, `5`, `10`, `30`, `60`, `120`, `300`, `900`, `+Inf` | one sample per run: the seconds from the first `Prepare` of any of the run's sources to the first lookup or listing that `tierstore fs` serves inside any of the run's trees |
| `tierstore_request_to_start_seconds_bucket` | counter | `le` | the runs sampled at or under `le` seconds |
| `tierstore_request_to_start_seconds_sum` | counter | none | the seconds of every sample, to the millisecond |
| `tierstore_request_to_start_seconds_count` | counter | none | the runs sampled |

The two ends:

- **Request.** jobscheduler's agent sends `Prepare` for a job's sources the moment it has the job. The first `Prepare` of a run that the process takes starts its span; a `Prepare` of another source of the run, or the same one again, does not move it.
- **Start.** The agent opens each tree's root, and the kernel looks the roots up when it mounts the job's overlay; neither reads below a root. The first lookup in a directory of one of the run's trees, or listing of one, is the container runtime making the job's root, or the command itself. The file system reports it to the node's cache, in this process, so the request it serves does not wait for the report.

What it does not count:

- A run whose command never looks inside its trees, and a run released or swept first.
- A run whose `Prepare` this process did not take. This happens when the process started after it, when the run's request was forgotten because 4096 runs were kept at once (the oldest is forgotten first), or when an `fs` report was lost. A report is lost when 1024 reports wait at once, or when the cache is not answering the mount.

A report that waits while the cache is not answering the mount (an update of the node's tierstore) ends its
span when the node takes it, so such a span is longer than the real start of the run.

The span is on the node's wall clock: a span across a step of the clock back is 0. Fraction of
runs within the budget, over a day:

```promql ignore (queries need a live Prometheus)
sum(increase(tierstore_request_to_start_seconds_bucket{le="0.2"}[1d])) / sum(increase(tierstore_request_to_start_seconds_count[1d]))
```

The 99th percentile, over an hour:

```promql ignore (queries need a live Prometheus)
histogram_quantile(0.99, sum by (le) (rate(tierstore_request_to_start_seconds_bucket[1h])))
```

### Cache node: the steps of a preparation

The mount provider times each preparation of a source on the node's clock, to the millisecond,
from the `Prepare` that began it: the admission of its list (`turn`: from the step before, the
store's answer that gives the list's size and the wait in the queue of the tree lists), the read of
the tree's L2 sidecar, the read of its list when the sidecar is not there, the parse
(the check of what was read and the walk of it, with the wait for the thread that does them) and
the place (the tree store's create). The two families are in the cache's block, with a `# TYPE`
line, on every process with a cache, and stay at zero on one that serves no provider. The same
times are in the answer to `Mount` (`MountResponse.prepare_ms` and `prepare_steps`, named as the
`step` label), for a tree this process placed.

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_prepare_seconds` | histogram | `le` (on `_bucket`): `0.001`, `0.002`, `0.005`, `0.01`, `0.025`, `0.05`, `0.1`, `0.25`, `0.5`, `1`, `2.5`, `5`, `10`, `30`, `60`, `+Inf` | one sample per tree placed: the seconds from the `Prepare` that began its preparation to the tree placed |
| `tierstore_prepare_seconds_bucket` | counter | `le` | the trees placed at or under `le` seconds |
| `tierstore_prepare_seconds_sum` | counter | none | the seconds of every sample, to the millisecond |
| `tierstore_prepare_seconds_count` | counter | none | the trees placed |
| `tierstore_prepare_step_seconds` | histogram | `step`: `turn`, `sidecar`, `list`, `parse`, `place`; `le` (on `_bucket`) as above | one sample per step a preparation ended: the seconds the step took |
| `tierstore_prepare_step_seconds_bucket` | counter | `step`, `le` | the steps at or under `le` seconds |
| `tierstore_prepare_step_seconds_sum` | counter | `step` | the seconds of every sample of the step, to the millisecond |
| `tierstore_prepare_step_seconds_count` | counter | `step` | the steps ended |

A step is sampled when it ends: a read whatever it found (the object, none, a failure), the parse
once the list is checked and walked, the place once the tree is placed. What it does not count:

- A step a release of the source cut short, and a parse or place that refused the tree.
- The read of a sidecar of a tree this process placed from its list for want of one: the provider remembers up to 4096 such trees, the oldest forgotten first, and reads their list at once. Such a preparation still counts in `tierstore_l2_sidecar_missing_total` (below).

The median of each step, over an hour:

```promql ignore (queries need a live Prometheus)
histogram_quantile(0.5, sum by (step, le) (rate(tierstore_prepare_step_seconds_bucket[1h])))
```

### Cache node: tree lists the mount provider refused

The mount provider reads a tree's L2 sidecar, `cas/l2/<id>`, and refuses a tree whose sidecar is
there and not of a version it reads with `tree list not supported: <reason>`
(`ListVersionUnsupported`, `docs/design/fetch-cache-serve.md`, 3.5). A tree whose sidecar is not
there is not refused: the provider places it from its list `cas/l/<id>`, as the release before
the sidecar did ([operations](operations.md#the-mount-provider)). The three families are in the
cache's block, with a `# TYPE` line, on every process with a cache, and stay at zero on one that
serves no provider.

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_list_refused_total` | counter | `reason`: `v1_list`, `missing_sidecar`, `unknown_cell_digest`, `unknown_version` | the preparations refused because the object at the sidecar's key is a version 1 or 2 list (`v1_list`) or an L2 list of a major version or a cell digest function this release does not read; `missing_sidecar` is kept and stays at zero, since a tree with no sidecar is placed from its list |
| `tierstore_l2_sidecar_missing_total` | counter | none | the preparations that found no sidecar of their tree, whether its list was then placed or refused: the one the rollout watches |
| `tierstore_l2_sidecar_fallback_total` | counter | none | the trees placed from their list `cas/l/<id>` for want of a sidecar; the preparations it is below `tierstore_l2_sidecar_missing_total` by are those whose list was not there, not read or refused |

What it does not count:

- A sidecar that is there and refused as malformed (another tree's, a projection that does not hash to the id, a cell shift other than 20): the provider's log line names it.
- A `Mount` asked again of a refused source: a preparation is counted once.

Trees with no sidecar, over a day, which must stay at zero for 7 days before the CAS service stops
writing version 2 lists:

```promql ignore (queries need a live Prometheus)
sum(increase(tierstore_l2_sidecar_missing_total[1d]))
```

Preparations with no sidecar whose list did not place the tree either, over an hour: a list not
there or refused, which fails the job's start, or one not read, which the next `Mount` reads
again:

```promql ignore (queries need a live Prometheus)
sum(increase(tierstore_l2_sidecar_missing_total[1h])) - sum(increase(tierstore_l2_sidecar_fallback_total[1h]))
```

### Cache node: the mount provider's answers UNAVAILABLE

The job agent asks the mount provider again after each `UNAVAILABLE` until its
--mount-provider-wait has passed (120 s by default), and then fails the start
`input-unavailable` with the last reason it was given. The family counts every such answer of
the provider once, under its reason, so a node's own `/metricz` says why its starts wait or fail
on the provider's side without a look at the jobs
([operations](operations.md#the-mount-provider)). It is in the cache's block, with a `# TYPE`
line and every reason, on every process with a cache, and stays at zero on one that serves no
provider.

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_provider_unavailable_total` | counter | `reason`: `no_fs`, `not_ready`, `not_prepared_here`, `tree_gone`, `read_failed`, `store_failed`, `not_released` | the provider's answers `UNAVAILABLE`: a `Prepare` or `Mount` of a provider whose mount no process serves (`no_fs`; a file with a mount provider and no `fs` interface is refused at load, so a node that started does not count it); a `Mount` whose tree was not placed within its wait, or a call during a live update asked of the instance that handed the node over or of a successor that did not take the cache's write role within the call's wait (`not_ready`), of a source this process has no preparation and finds no placement of, as after a restart between the agent's `Prepare` and `Mount` (`not_prepared_here`), whose placement ended without a release (`tree_gone`), whose preparation could not read the tree's sidecar or list (`read_failed`) or whose tree the store could not make now, such as at `trees.max_placements` (`store_failed`); a `Release` or `Sweep` whose placement the store could not remove now (`not_released`). A `Prepare` refused at `trees.max_sources` is counted in `tierstore_provider_prepare_refused_total` instead |

What it does not count: a start the agent fails on its own look at the directory the provider
answered (the agent's failure text says so), and the waits a `Mount` ends with its directory.

Starts held by a provider whose mount no process serves, over an hour (a node whose file has a
mount provider and no `fs` interface does not start, so this stays at zero; any value above zero
would mean every start through that node's provider fails):

```promql ignore (queries need a live Prometheus)
sum by (instance) (increase(tierstore_provider_unavailable_total{reason="no_fs"}[1h]))
```

### Cache node: tree attach on a lookup

A lookup of `trees/<digest>` that no run has attached reads the tree's manifests (or the one tree
list it is) and attaches it
(see [the virtual build file system](operations.md#the-virtual-build-file-system)). the file system of the node's `fs` interface
reports to the node's cache how long each such attach took, where the manifests of
each read of a tree came from and how many levels and rounds of fills each read took, and the node's
cache counts the reports in its block; the node also times each fill of a manifest it makes itself.
The families are on every process with a cache, with a `# TYPE` line, and stay at zero on a node
whose mount reports nothing. The buckets of the histograms are `0.001`, `0.002`, `0.005`, `0.01`, `0.025`,
`0.05`, `0.1`, `0.25`, `0.5`, `1`, `2.5`, `5`, `10`, `30`, `60`, `300` and `+Inf` seconds.

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_fs_tree_attach_seconds` | histogram | `outcome`: `ok`, `absent`, `failed`; `le` on `_bucket` | one sample per lookup that attached a tree, or tried to: the seconds from the lookup's start to its answer on the mount's clock, to the millisecond. `absent` is a tree whose root manifest the upstream does not have (`ENOENT`); `failed` is any other that could not be read or numbered (`EIO`) |
| `tierstore_fs_tree_attach_seconds_bucket` | counter | `outcome`, `le` | the attaches of that outcome at or under `le` seconds |
| `tierstore_fs_tree_attach_seconds_sum` | counter | `outcome` | their seconds |
| `tierstore_fs_tree_attach_seconds_count` | counter | `outcome` | the attaches of that outcome |
| `tierstore_fs_manifest_fetch_total` | counter | `result`: `cache`, `fill`, `error` | a manifest a read of a tree fetched: read from the cache directory, filled through the cache and then read, or not had (the fill failed, or the file was not there after it). A read of a tree attached for a run, or read again into memory, counts too |
| `tierstore_fs_manifest_fill_seconds` | histogram | `le` on `_bucket` | one sample per manifest a read asked the cache for, whatever the answer: the seconds of the call on the mount's clock, to the millisecond |
| `tierstore_fs_manifest_fill_seconds_bucket` | counter | `le` | the fills at or under `le` seconds |
| `tierstore_fs_manifest_fill_seconds_sum` | counter | none | their seconds |
| `tierstore_fs_manifest_fill_seconds_count` | counter | none | the fills |
| `tierstore_fs_tree_levels_total` | counter | none | the levels of the trees read from their manifests (a tree that is a root alone has 1), summed over the reads; one `levels` report per read |
| `tierstore_fs_tree_fill_rounds_total` | counter | none | the rounds of fills those reads waited for one after another: one for each level in which a read filled a manifest, and one for each fill of a tree it asked, summed |
| `tierstore_cache_manifest_fill_seconds` | histogram | `via`: `fill`, `tree`; `le` on `_bucket` | one sample per fill of a manifest this node made: the seconds from the request to its answer on the node's own clock (a permit of the file system's fill pool, the upstream's answers, the write into the cache), to the millisecond. `fill` is a fill of a manifest asked by the file system or by a read of the S3 front; `tree` is a manifest filled for a fill of a tree |
| `tierstore_cache_manifest_fill_seconds_bucket` | counter | `via`, `le` | those fills at or under `le` seconds |
| `tierstore_cache_manifest_fill_seconds_sum` | counter | `via` | their seconds |
| `tierstore_cache_manifest_fill_seconds_count` | counter | `via` | those fills |

A read of a tree whose root manifest the cache does not hold first asks the node to fill the tree's
new manifests itself (a fill of a tree, see [fills for the file system](operations.md#fills-for-the-file-system)): the node
goes down the tree in its cache, a level at a time, and answers once, so the call is made once
for the tree. The read then fetches the manifests of a level of the tree at once, up to 16, before
the level below, filling through the cache what it does not find there, so the attach of a tree whose manifests
the cache does not hold takes about one fill for each level, not one for each directory. The fills of a level
overlap, so their seconds add up to more than the attach took.

What they do not count: a report that was lost, as a `started` is lost (above); a lookup of a tree
that was attached already; a placement's tree, which is read whole with no manifest. Each attach is
also said on stderr, with the levels of the read, the fills of each and the slowest of them, and
the `fill-tree` if the read asked one:
`tierstore fs: lookup of <digest>: ok in 12 ms; 40 manifests: 40 from the cache, 0 filled, 0 not had; 4 levels; fills by level: 0 0 0 0, slowest ms by level: 0 0 0 0; fill-tree ok in 9 ms, 8 ms at the node, fills by level: 1 1 1 0`.
Any other answer
is said as `fill-tree failed in <ms> ms: <words>`.

The share of the manifests read that needed a fill of the read's own, over an hour (a manifest the
node filled for a fill of a tree is read from the cache, and counts as `cache`):

```promql ignore (queries need a live Prometheus)
sum(increase(tierstore_fs_manifest_fetch_total{result="fill"}[1h])) / sum(increase(tierstore_fs_manifest_fetch_total[1h]))
```

The median attach, over an hour:

```promql ignore (queries need a live Prometheus)
histogram_quantile(0.5, sum by (le) (rate(tierstore_fs_tree_attach_seconds_bucket{outcome="ok"}[1h])))
```

The rounds of fills an attach waited for, on average, over an hour: one for each
level with a new manifest where the node fills them one at a time, about one where it fills the
tree's new manifests itself:

```promql ignore (queries need a live Prometheus)
sum(increase(tierstore_fs_tree_fill_rounds_total[1h])) / sum(increase(tierstore_fs_tree_attach_seconds_count[1h]))
```

What the file system's call adds to a fill of a manifest, over an hour: the mount's mean time for its
fills, less the node's for the same fills.

```promql ignore (queries need a live Prometheus)
sum(increase(tierstore_fs_manifest_fill_seconds_sum[1h])) / sum(increase(tierstore_fs_manifest_fill_seconds_count[1h])) - sum(increase(tierstore_cache_manifest_fill_seconds_sum{via="fill"}[1h])) / sum(increase(tierstore_cache_manifest_fill_seconds_count{via="fill"}[1h]))
```

### Cache node: the mount's descriptors

The file system of the `fs` interface shares one descriptor per cache file (a blob or a pack) across all its open handles,
and at each look for idle trees (every quarter of `fs.tree_idle_secs`, at most a minute apart: a
minute by default) reports to the node's cache how many cache files it holds open and
how many opens failed for lack of descriptors since its previous report (the cache file could not
be opened, or the call of the cache could not be made). The families are on
every process with a cache, with a `# TYPE` line, and have no series until a mount reports. The
node keeps at most 64 mounts; a report of a 65th mount is answered `ok` and dropped, so a client
that makes up mount ids cannot grow the node's memory. The fs unit's descriptor limit is 1,048,576.

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_fs_cache_descriptors` | gauge | `mount`: the mount's id | the cache files that mount's fs process held open at its last report |
| `tierstore_fs_open_descriptor_failures_total` | counter | `mount` | opens of files of that mount that failed for lack of descriptors (`EMFILE`, `ENFILE`), summed over its reports. It keeps counting across restarts of the mount process, since each report carries only the failures since the previous one |

What they do not count: a report that was lost, as a `started` is lost (above), so the gauge may be
a minute old and a failure whose report was lost is never counted; the store process's own
descriptors; descriptors that are not cache files, such as the copies of the FUSE device, the
splice pipes and the sockets.

An alert when a mount holds more than nine tenths of the limit:

```promql ignore (queries need a live Prometheus)
tierstore_fs_cache_descriptors > 0.9 * 1048576
```

Any open that found no descriptor in the last hour:

```promql ignore (queries need a live Prometheus)
increase(tierstore_fs_open_descriptor_failures_total[1h]) > 0
```

### Cache node: the opens of files

The file system of the `fs` interface times every open of a file of a tree, from the arrival of its request to its answer
on the mount's clock, to the millisecond, and counts the opens waiting for an answer. Over FUSE that
is an `OPEN`, answered at once by the reader that read it or parked until the node answers a fill;
over NFS, which has no open, it is the fill of the file's descriptor that the first read of the file
starts, from that read's arrival. The mount reports the counts to the node's cache at
each look for idle trees (every quarter of `fs.tree_idle_secs`, at most a minute apart: a minute by
default) and when its readers stop for a hand-over or a restart, as running totals of the process;
the node adds what each process's totals grew by since its previous report, so a report that was
lost loses nothing the next one carries, and the two instances of a hand-over, reporting in turns,
are each counted once. The families are on every process with a cache, with a `# TYPE` line, and
stay at zero on a node whose mount reports nothing. The buckets are those of the attach histogram
above. The node keeps at most 64 mounts, as for the descriptors.

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_fs_open_seconds` | histogram | `outcome`: `ok`, `error`; `source`: `cached`, `filled`; `le` on `_bucket` | one sample per open of a file of a tree: the seconds from its request's arrival to its answer. `ok` is an open answered with a handle, `error` one answered with an error (`EIO` for a fill that failed, `EISDIR`, `EROFS` and the like). `filled` is an open that asked the node for the file's bytes (a fill of its blob, or the span of a pack) and waited for the answer; `cached` is one that had them without asking the node |
| `tierstore_fs_open_seconds_bucket` | counter | `outcome`, `source`, `le` | the opens of that outcome and source at or under `le` seconds |
| `tierstore_fs_open_seconds_sum` | counter | `outcome`, `source` | their seconds |
| `tierstore_fs_open_seconds_count` | counter | `outcome`, `source` | the opens of that outcome and source |
| `tierstore_fs_opens_waiting` | gauge | none | the opens begun and not yet answered at the mount's last report, summed over the mounts |

What they do not count: a report that was lost, as a `started` is lost (above), so the gauge may be
a minute old and the histogram behind by the opens since the last report that arrived; a read of a
file that is open, which is answered from the descriptor it holds; a read of a handle the process
before a hand-over gave out, which opens the file again for that read. A node of an earlier release
answers the report `refused unknown request`, which the mount ignores, and no open waits for it: the
report is sent by a thread of its own, and an open only adds to counters of its process.

A high p99 of `source="filled"` with a growing `tierstore_fs_opens_waiting` is a build that waits on
the node's fills: the processes held in an open are those opens (see
[operations](operations.md#the-virtual-build-file-system)).

The 99th percentile of an open over five minutes, by source:

```promql ignore (queries need a live Prometheus)
histogram_quantile(0.99, sum by (source, le) (rate(tierstore_fs_open_seconds_bucket[5m])))
```

### Cache node: the mapped tree lists

The file system of the `fs` interface reads the tree of a placement that is a version 2 tree list from a read-only mapping
of its image file, one mapping per list however many of its trees show it, shared with the node's
tree store, as the mount runs in the node's process. It keeps the bytes of those mappings, in
whole pages and each list once, under `fs.tree_list_ram_bytes` (512 MiB by default): before a list
is attached it releases, the least recently used first, the lists that no run attaches and no
request is reading, and a list that still does not fit is mapped past the cap and counted (see
[operations](operations.md#the-virtual-build-file-system)). The mount reports to the node's cache at
each look for idle trees (every quarter of `fs.tree_idle_secs`, at most a minute
apart: a minute by default) and when its readers stop for a hand-over or a restart, the lists mapped
in its process now and their bytes, the cap, and as running totals of the process the lists it
released and those it mapped past the cap; the node adds what each process's totals grew by since
its previous report, so a report that was lost loses no release the next one carries. The families
are on every process with a cache, with a `# TYPE` line, and have no series until a mount reports.
The node keeps at most 64 mounts, as for the descriptors.

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_fs_tree_lists_mapped` | gauge | `mount`: the mount's id | the tree lists mapped in that mount's process at its last report, each once (the tree store's too, where it is in that process) |
| `tierstore_fs_tree_list_mapped_bytes` | gauge | `mount` | the bytes of those mappings, in whole pages: what is budgeted against the cap |
| `tierstore_fs_tree_list_ram_bytes` | gauge | `mount` | the cap, `fs.tree_list_ram_bytes`, or the one the control socket set since the start (reported at once) |
| `tierstore_fs_tree_list_releases_total` | counter | `mount`; `why`: `cap`, `idle` | the lists that mount released: `cap` to make room for a list under the cap, `idle` at the sweep for idle trees |
| `tierstore_fs_tree_list_over_cap_total` | counter | `mount` | the lists mapped past the cap because every list mapped was held (a run attaches it, or a request reads it) |

What they do not count: a report that was lost, so a gauge may be a minute old; the trees of
manifests, whose memory is in the line of the trees in memory
([operations](operations.md#the-virtual-build-file-system)); the lists the tree store of the node
maps, which are mapped in the node's process, are counted
nowhere. A release of a list the tree store also holds (its placement still
has a lease or another holder) frees no bytes until the store lets it go too. A node of an earlier
release answers the report `refused unknown request`, which the mount ignores.

A mount whose held lists alone pass its cap, over the last hour:

```promql ignore (queries need a live Prometheus)
increase(tierstore_fs_tree_list_over_cap_total[1h]) > 0
```

### Cache node: the maps and permits of the file system core

`tierstore fs` bounds more of what it keeps by construction: the directories above the fs
locations that lookups found, the buffers it reads the replies to READ into, the counts of the
reads of each tree that its log line says, and the reads of trees of manifests that run at once. The mount reports them at each look for idle trees,
with a `# TYPE` line on every process with a cache and no series until a mount reports; the node
adds what each process's totals grew by since its previous report, as for the tree lists, and keeps
at most 64 mounts. A report that was lost makes a gauge up to a minute old.

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_fs_known_dirs` | gauge | `mount`: the mount's id | the directories above the fs locations the core holds the paths of, at most 65536 |
| `tierstore_fs_known_dirs_cleared_total` | counter | `mount` | the times the map of directories was cleared at its bound; a path is found again from the locations there are |
| `tierstore_fs_read_buffer_waits_total` | counter | `mount` | the READs of a file of the cache that found no buffer of the pool free and waited for one; a READ is never refused for want of one |
| `tierstore_fs_read_buffers_in_use` | gauge | `mount` | the buffers of the pool held now by READs, from the read of the file to the reply, at most `fs.read_buffers` |
| `tierstore_fs_tree_read_counts` | gauge | `mount` | the trees the core counts the reads of, at most 65536 |
| `tierstore_fs_tree_read_counts_cleared_total` | counter | `mount` | the times the map of read counts was cleared at its bound; a tree whose count was cleared is said to be read for the first time |
| `tierstore_fs_tree_reads_running` | gauge | `mount` | the reads of trees of manifests, and of placed trees of records (version 1) that the node flattens and the core copies, that run now, at most 32 |
| `tierstore_fs_tree_reads_waiting` | gauge | `mount` | the reads of those kinds waiting now for one of the 32 permits; a read that finds none free waits for one and is never refused; a read of a placed image takes none |

A mount whose reads of trees of manifests have been at the 32 permits for ten minutes:

```promql ignore (queries need a live Prometheus)
min_over_time(tierstore_fs_tree_reads_running[10m]) >= 32
```

The registry of the tree lists in memory (`tierstore_fs_tree_lists_mapped` above) forgets a list that
no holder has each time another is kept, so it holds no more entries than the lists held, and has no
gauge of its own.

### Cache node: the trees in memory

`tierstore fs` keeps the trees it has read in memory, and bounds three of what they hold: the
heap bytes of the trees that no run holds (those only a lookup attached included), the spans a tree
keeps of the files it opened, and the blobs it records as pinned. It also reports the trees in
memory, their bytes and the tree numbers given, which are not bounded. The mount reports them at
each look for idle trees, in the three
families it reports every holder it bounds by a count in, `tierstore_fs_holder_held` and
`tierstore_fs_holder_limit` (gauges) and `tierstore_fs_holder_refused_total` (a counter, grown by
what each process's total grew by), each with the labels `mount`, the mount's id, and `holder`. The
node keeps at most 64 mounts.

| `holder` | `held` | `limit` | `refused_total` |
|---|---|---|---|
| `idle_tree_bytes` | the bytes of the trees in memory that no run has attached and no request is on, with the spans and pins they record (those only a lookup attached included) | the bound of the idle trees, 4 GiB | the trees taken out of memory for the bound, the one named longest ago first |
| `implicit_tree_bytes` | the part of `idle_tree_bytes` held by trees that only a lookup attached | the bound of the idle trees, 4 GiB | the trees only a lookup attached that were taken out of memory for the bound, their attachment ended (a subset of `idle_tree_bytes`' count) |
| `tree_heap_bytes` | the bytes of every tree in memory, a run's included, as `idle_tree_bytes` counts them | 0: no limit, what runs attach is bounded by the `attachments` limit | always 0 |
| `tree_numbers` | the tree numbers the table has given (an attach or a lookup of a tree new to the mount gives one) | 549755813887 (2^39 - 1), the numbers there are | always 0: no number is taken back |
| `tree_pins` | the most blobs recorded as pinned by one tree in memory | 262144 | the pins not recorded because a tree's set was full (the pin is asked again at the next open of the blob) |
| `tree_spans` | the most spans kept by one tree in memory | 65536 | the spans not kept because a tree's map was full (the next open of the file asks the node for the span again) |
| `trees_in_memory` | the trees in memory | 0: no limit | always 0 |

A tree taken out for the bound is read again by the next request that names it, as after the
sweep; one that only a lookup attached has that attachment ended, as at the sweep, and is attached
again by the next lookup. A tree a run has attached, one a request is on, or one a request named
within the last 60 seconds is never taken out for it, so `held` of `idle_tree_bytes` is at or under
`limit` after a sweep, but for the trees of that window, while what runs attach is not counted in
it. The numbers of `tree_numbers` are inode numbers the kernel and NFS clients may hold as long as
the mount lives, so none is taken back and the table is not bounded; the gauge shows how far it is
from its end. A report that was lost makes a gauge up to a minute old.

A mount that takes trees out of memory for the bound, over the last hour:

```promql ignore (queries need a live Prometheus)
increase(tierstore_fs_holder_refused_total{holder="idle_tree_bytes"}[1h]) > 0
```

### Cache node: the connections, threads, failures and commits of the mount

`tierstore fs` bounds these holders by a count, and reports each to the node's cache whenever
its count or its refusals change (`attach_failures`, whose count falls at a detach, at a look for idle trees and when a failure is not kept; `attachments`, when an attach is refused), in the families of
[the trees in memory](metrics.md#cache-node-the-trees-in-memory): `tierstore_fs_holder_held`,
`tierstore_fs_holder_limit` and `tierstore_fs_holder_refused_total`, with the labels `mount` and
`holder`.

| `holder` | `held` | `limit` | `refused_total` |
|---|---|---|---|
| `attach_failures` | the most failures any one tree holds for its attachments, of runs and of a lookup, which keep them once between them | 1000 | the failures not kept because the tree held the limit already, once for each attachment of the tree (a failure of a path it holds is replaced, not counted) |
| `attachments` | the attachments of runs, a tree each | 65536 | the attaches refused because the limit was reached (the control socket answers `ok: false` with the reason; an attach of a tree the run has is never refused) |
| `control_connections` | the connections of the control socket served now, a thread each | 256 | always 0: at the limit the socket accepts no more until a connection closes, and the next waits in the backlog |
| `prefetch_threads` | the prefetch threads that run now | 256 | the attaches with `prefetch all` whose tree was not prefetched because the limit ran (the attach was answered) |
| `put_commits` | the commits of renames counted now, which run on a thread of their own | 256 | always 0: a rename past the limit runs on the thread of its request |
| `put_committed` | the committed names the put directory's store shows until their TTL | 262144 | the committed names evicted, oldest first: for a commit at the limit (one and up to 16 more, never below 80 % of the limit), and at a sweep that finds more than 90 % of the limit (down to 80 %) (a commit is never refused; an evicted name is answered as an expired one) |
| `put_dirs` | the directories the put directory has told the kernel of and neither the kernel forgot nor the put directory let go of | 65536 | the lookups of a new directory answered "not there" (`ENOENT`) and the `mkdir`s answered `EDQUOT` because the limit was held and none could go |
| `put_dirs_let_go` | the directories the put directory let go of while the kernel may hold them (those no request named for the stage TTL, at a sweep; the least recently named that may go, at a sweep that finds `put_dirs` above 90 % of its limit, down to 80 %; and the least recently named that may go, one and up to 16 more, for a new one at the `put_dirs` limit) and keeps a record of, so that a request by number tells of them again; each is kept 48 hours | 524288 | every directory let go of |
| `put_readdir_items` | the most entries one listing call of a put directory has given since the start (`.` and `..` included) | 4096 | the listing calls that gave the limit and stopped there, a short page that is not the end (the kernel asks again from the last position) |
| `put_staged` | the staged files of the put directory's store, an open descriptor each | 131072, or the descriptors the process carved out for staged files when fewer | the creates refused with `EDQUOT` because the store held the limit, before any file or journal line was written |

The put directory's holders (`put_committed`, `put_dirs`, `put_dirs_let_go`, `put_readdir_items` and `put_staged`) are told to the node when a
table refuses or evicts, when a listing sets a new most, after each commit and at each 60-second sweep, so a gauge may be up to a minute old. A mount whose
put directory refused creates over the last hour:

```promql ignore (queries need a live Prometheus)
increase(tierstore_fs_holder_refused_total{holder="put_staged"}[1h]) > 0
```

A mount whose control socket has been at its limit for ten minutes:

```promql ignore (queries need a live Prometheus)
min_over_time(tierstore_fs_holder_held{holder="control_connections"}[10m]) >= 256
```

### Cache node: the requests of the mount

The file system of the `fs` interface times every request its frontend answers, from the request's arrival to its answer
on the mount's clock, to the millisecond, by its kind, for the requests by kind and their latency
of the Q-B measurement (`docs/design/virtual-build-fs.md`, section 11). Over FUSE a request is
one the session hands the frontend, by its opcode, answered at once by the reader that read it or
parked until the node answers; over NFS it is a call of the protocol layer into the file system,
so the attributes a LOOKUP or a READ also reads are a `getattr` of their own. The mount reports the
counts to the node's cache, by a call in the process, at each look for idle trees (every quarter of
`fs.tree_idle_secs`, at most a minute apart: a minute by default) and when its readers stop for a
hand-over or a restart, as running totals of the process, and only when it answered a request
since its previous report; the node adds what each process's totals grew by, as for the opens
above, so a report that was lost loses nothing the next one carries. The family is on every
process with a cache, with a `# TYPE` line, and stays at zero on a node whose mount reports
nothing. The buckets are those of the attach histogram above. The node keeps at most 64 mounts, as
for the descriptors.

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_fs_request_seconds` | histogram | `kind`: `lookup`, `getattr`, `access`, `open`, `read`, `readdir`, `readlink`, `other`; `le` on `_bucket` | one sample per request of the mount's frontend: the seconds from its arrival to its answer, whatever the answer. `lookup` is FUSE's and NFS's LOOKUP; `getattr` FUSE's GETATTR and NFS's GETATTR and the attributes NFS reads for its other procedures; `access` NFS's ACCESS; `open` FUSE's OPEN; `read` FUSE's and NFS's READ; `readdir` FUSE's READDIR and READDIRPLUS and NFS's READDIR and READDIRPLUS; `readlink` FUSE's and NFS's READLINK; `other` any other request: a RELEASE, an OPENDIR, a STATFS, NFS's FSINFO, a change refused with `EROFS`, an opcode the frontend does not serve, a request too short for its opcode |
| `tierstore_fs_request_seconds_bucket` | counter | `kind`, `le` | the requests of that kind at or under `le` seconds |
| `tierstore_fs_request_seconds_sum` | counter | `kind` | their seconds |
| `tierstore_fs_request_seconds_count` | counter | `kind` | the requests of that kind |

What it does not count: a report that was lost, so the histogram may be behind by the requests
since the last report that arrived; the requests of the put directory (`put/`); FORGET and
BATCH_FORGET, which have no answer; what the FUSE session or the NFS protocol layer answers itself
with no call into the file system (INIT, INTERRUPT, an opcode the session does not know, NFS's
NULL and an unknown procedure); a parked request that is never answered. A node of an earlier
release answers the report `refused unknown request`, which the mount ignores, and no request
waits for it: the report is sent by a thread of its own, and a request only adds to counters of
its process.

The 99th percentile of a request over five minutes, by kind:

```promql ignore (queries need a live Prometheus)
histogram_quantile(0.99, sum by (kind, le) (rate(tierstore_fs_request_seconds_bucket[5m])))
```

### Cache node: the kernel's queue of the mount

The requests above are timed from the moment the mount's reader reads them. A request also waits
before that, in the kernel's queue of the mount's FUSE connection, and that wait is in no
histogram. So a Linux node that serves a mount shows the figures the kernel keeps of the
connection (`/sys/fs/fuse/connections/<n>/`, where `<n>` is the minor number of the mount's
device). Each scrape reads them again. Reading them makes no request of the mount, and needs no
privilege: the kernel gives the directory to the user the mount was made for.

A figure the kernel does not show has no line. A node with no mount of this file system at its
mount point when the start got it (a node with no `fs` interface, a Mac, a node with the NFS
frontend) has none of these series.

| name | type | labels | value |
|---|---|---|---|
| `tierstore_fuse_kernel_waiting` | gauge | none | the requests of the connection that wait for an answer now: those the process has not read yet and those it read and has not answered |
| `tierstore_fuse_kernel_max_background` | gauge | none | the most requests the kernel keeps in the background (reads ahead, writes back, the releases of files): what the process's answer to `INIT` asked, at most the kernel's `max_user_bgreq` |
| `tierstore_fuse_kernel_congestion_threshold` | gauge | none | the number of requests in the background at which the kernel counts the connection as congested; a newer kernel may not act on it |

`tierstore_fuse_kernel_waiting` counts the requests being answered too. A count in the hundreds
while `tierstore_fs_request_seconds` stays under a millisecond is a wait in front of the process
(too few readers, or a full background queue), not in it. During a hand-over both instances serve
the same connection and show the same figures, so a sum over instances counts them twice.

```promql ignore (queries need a live Prometheus)
# Requests wait on the mount's connection now.
tierstore_fuse_kernel_waiting > 100
```

### Cache node: the attaches and detaches of runs

The file system of the `fs` interface times each `attach <digest> for <run>` and each `detach <run>` of its control
socket, from the request to its answer on the mount's clock, to the millisecond, and splits each
attach into three parts that add up to it, the `attach_ms` and `detach_ms` of the Q-B measurement
(`docs/design/virtual-build-fs.md`, section 11): the **fetch**, to the end of the last manifest
the attach's read of the tree fetched from the cache directory or filled through the cache
(its `fill-tree` included); the **flatten**, from there to the end of the read (the entries made
of the manifests, or the tree list mapped); and the **append**, from there to the answer (the
tree's number in the table of tree numbers, the tree kept in memory, the attachments file
written). A tree in memory already, or one another request is reading, or one read again into
memory under the number it has, has its whole read under the fetch; an attach refused before its
read (a digest or a run that is not one, a process being replaced) has no fetch and no flatten.
The mount reports each to the node's cache, by a call in the process, when it ends; the families are on
every process with a cache, with a `# TYPE` line, and stay at zero on a node whose mount reports
nothing. The buckets are those of the attach histogram above.

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_fs_run_attach_seconds` | histogram | `outcome`: `ok`, `failed`; `le` on `_bucket` | one sample per attach of a tree for a run: the seconds from the request to its answer. `ok` is an attach that answered the run's path, `failed` one refused, whatever the reason |
| `tierstore_fs_run_attach_seconds_bucket` | counter | `outcome`, `le` | the attaches of that outcome at or under `le` seconds |
| `tierstore_fs_run_attach_seconds_sum` | counter | `outcome` | their seconds |
| `tierstore_fs_run_attach_seconds_count` | counter | `outcome` | the attaches of that outcome |
| `tierstore_fs_run_attach_part_seconds` | histogram | `part`: `fetch`, `flatten`, `append`; `outcome`: `ok`, `failed`; `le` on `_bucket` | one sample of each part per attach of a tree for a run, under the attach's outcome: the seconds of that part. A failed attach has the parts it ran, and 0 for those it did not |
| `tierstore_fs_run_attach_part_seconds_bucket` | counter | `part`, `outcome`, `le` | those parts at or under `le` seconds |
| `tierstore_fs_run_attach_part_seconds_sum` | counter | `part`, `outcome` | their seconds |
| `tierstore_fs_run_attach_part_seconds_count` | counter | `part`, `outcome` | those parts: the attaches of that outcome |
| `tierstore_fs_run_detach_seconds` | histogram | `outcome`: `ok`, `failed`; `le` on `_bucket` | one sample per detach of a run (and per run that `detach-all-except` detaches): the seconds from the request to its answer, the unpins of the trees it freed included. `ok` is a detach that ended the run's attachments, `failed` one of a run that attached nothing, or refused while the process is being replaced |
| `tierstore_fs_run_detach_seconds_bucket` | counter | `outcome`, `le` | the detaches of that outcome at or under `le` seconds |
| `tierstore_fs_run_detach_seconds_sum` | counter | `outcome` | their seconds |
| `tierstore_fs_run_detach_seconds_count` | counter | `outcome` | the detaches of that outcome |

What they do not count: a report that was lost, as a `started` is lost (above); an attach of a tree
on a lookup, which is `tierstore_fs_tree_attach_seconds`. A node of an earlier release answers
the reports `refused unknown request`, which the mount ignores.

The share of an attach's time that is its fetch, over an hour:

```promql ignore (queries need a live Prometheus)
sum(increase(tierstore_fs_run_attach_part_seconds_sum{part="fetch",outcome="ok"}[1h])) / sum(increase(tierstore_fs_run_attach_seconds_sum{outcome="ok"}[1h]))
```

### Commits of the put directory

A commit is a rename of a `.part` name of the put directory to a final one, which uploads the
staged file through the node's cache (`local_cache/commits.rs`). It is timed on the put directory's
clock from the rename to its answer, and split into four parts that add up to it: the **wait** for
another commit of the file or of the key to end; the **hash**, the check of the staged file and
its SHA-256 (nothing to read when every write to the file was the next one, the whole file read
again when one was not); the **upload**, the put through the cache, asked again while the answer
allows (the PUT, and the link of the file into the cache; the copy the cache keeps is finished on a
task of its own, which the commit does not wait for); and the **record**, the answer written to the
put directory's journal and the staged name removed. A commit is reported once its upload has begun;
a rename refused before it is not. The buckets are those of the attach histogram above.

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_fs_put_commit_seconds` | histogram | `outcome`: `ok`, `failed`; `le` on `_bucket` | one sample per commit: the seconds from the rename to its answer. `ok` is a commit that answered success, `failed` one that did not (the upstream refused the bytes, or did not take them by the commit deadline) |
| `tierstore_fs_put_commit_seconds_bucket` | counter | `outcome`, `le` | the commits of that outcome at or under `le` seconds |
| `tierstore_fs_put_commit_seconds_sum` | counter | `outcome` | their seconds |
| `tierstore_fs_put_commit_seconds_count` | counter | `outcome` | the commits of that outcome |
| `tierstore_fs_put_commit_part_seconds` | histogram | `part`: `wait`, `hash`, `upload`, `record`; `outcome`: `ok`, `failed`; `le` on `_bucket` | one sample of each part per commit, under the commit's outcome: the seconds of that part |
| `tierstore_fs_put_commit_part_seconds_bucket` | counter | `part`, `outcome`, `le` | those parts at or under `le` seconds |
| `tierstore_fs_put_commit_part_seconds_sum` | counter | `part`, `outcome` | their seconds |
| `tierstore_fs_put_commit_part_seconds_count` | counter | `part`, `outcome` | those parts: the commits of that outcome |

The share of the commits' time that is their upload, over an hour:

```promql ignore (queries need a live Prometheus)
sum(increase(tierstore_fs_put_commit_part_seconds_sum{part="upload",outcome="ok"}[1h])) / sum(increase(tierstore_fs_put_commit_seconds_sum{outcome="ok"}[1h]))
```

### Cache node: the outbox

A cache node with `[local_cache.outbox]` shows these families in the cache's block, each with a
`# TYPE` line and a sample for every value of its label, whether or not anything has been counted.
A node without an outbox shows none of them. The outbox holds the writes a node has answered at
`page` or `disk` and not yet copied to its upstream (its records), and copies them in the order
they were written. No prefix is open to write-behind in this release (`writers = "node"` is still
refused at load), so the gauges stay at 0 and the counters of copies, losses and barriers stay at
0 too; the answers and the writes that went through are counted from the first write.

| name | type | labels | what it says |
|---|---|---|---|
| `tierstore_outbox_acks_total` | counter | `level`: `page`, `disk`, `hot`, `cold` | the `PUT`s and `DELETE`s of an object answered 2xx, by the level the answer's `x-tierstore-ack` names; an answer that names none is counted at the level the node's writes reach. A part of a multipart upload, a `DeleteObjects` call as a whole and an answer that is not 2xx are not counted; each key of a `DeleteObjects` that is deleted is counted |
| `tierstore_outbox_unpassed_records` | gauge | none | the records not yet copied to the upstream, those kept for the operator included |
| `tierstore_outbox_unpassed_bytes` | gauge | none | the bytes of the bodies of those records: what is left to copy |
| `tierstore_outbox_lane_bytes` | gauge | none | the bytes of the outbox's lane files on disk, which the outbox's byte bound (`local_cache.outbox.budget`, `high_water`) is judged on |
| `tierstore_outbox_oldest_unpassed_seconds` | gauge | none | the age of the oldest record not yet copied: how far the copies lag behind the answers; 0 when none is held |
| `tierstore_outbox_copy_seconds` | histogram | `le` on `_bucket` | one sample per record that reached the upstream (created, found the same, or a delete that landed): the seconds from its commit to the upstream's answer; a record found at the start counts from the start |
| `tierstore_outbox_copy_seconds_bucket` | counter | `le` | the copies at or under `le` seconds; the buckets are those of `tierstore_request_to_start_seconds` |
| `tierstore_outbox_copy_seconds_sum` | counter | none | their seconds |
| `tierstore_outbox_copy_seconds_count` | counter | none | the copies sampled |
| `tierstore_outbox_passed_total` | counter | `outcome`: `created`, `same`, `cancelled`, `deleted` | the records that left the outbox without loss: copied as a new key (`created`), found the same bytes already upstream (`same`), a put made needless by a delete of its key behind it (`cancelled`), a delete that landed upstream (`deleted`). A record that is dropped or lost is not passed: it counts in `tierstore_outbox_lost_records_total` |
| `tierstore_outbox_copy_failures_total` | counter | `reason`: `unavailable`, `slow_down`, `upstream_conflict`, `full`, `not_found`, `refused`, `read_back`, `exists` | the attempts to copy a record that failed, each counted once, by the reason: the upstream did not answer (`unavailable`), asked to slow down (`slow_down`), answered 409 (`upstream_conflict`), had no room (`full`), did not find what the copy needed (`not_found`), refused it for good (`refused`); the record's body did not read back from the lane (`read_back`); a copy that must create the key found other bytes there (`exists`, the record is kept as a conflict). The retried reasons count each retry |
| `tierstore_outbox_kept_records` | gauge | none | the records kept for the operator: a conflict or a refusal, which no retry changes, holding the barriers of its order group until it is dropped |
| `tierstore_outbox_written_through_total` | counter | `reason`: `bytes`, `records`, `age`, `sync_failed`, `not_open`, `unreadable`, `unclaimed` | the writes that asked for `page` or `disk` and were written through to the upstream and answered at `hot` instead: the lane files are past `high_water` (`bytes`), the records are at `max_records` (`records`), the oldest record is older than `max_age` (`age`), a sync of a lane file failed (`sync_failed`), the key is under no prefix open to write-behind (`not_open`: today every such write), the outbox holds a record of a kind this release cannot read (`unreadable`), or the key is under a prefix with `claim_segments` and the node holds no live claim on its claimable prefix, or it has none (`unclaimed`: such a write goes through after its barrier, as a write at `hot` does) |
| `tierstore_outbox_barrier_waits_total` | counter | `outcome`: `passed`, `deadline`, `kept` | the barriers and flushes that waited for the records before them: every record passed (`passed`), the deadline (`outbox.barrier_wait`, or the flush's) came first (`deadline`), a record they waited for is kept for the operator (`kept`) |
| `tierstore_outbox_dropped_total` | counter | `why`: `torn` | the lane files cut at a bad record when the outbox was opened; the records before the cut are kept |
| `tierstore_outbox_lost_records_total` | counter | `why`: `sync_failed`, `read_back`, `missing_at_start`, `dropped`, `fenced` | the records the node had answered and lost: those a failed sync left suspect and that did not read back (`sync_failed`), whose body did not read back when copied (`read_back`), that the last report lists and the outbox at start lacked (`missing_at_start`), that the operator dropped (`dropped`); `fenced` is kept at 0, since no record is fenced before the claims of a prefix exist |
| `tierstore_claims` | gauge | `state`: `held`, `lapsed`, `released_unpassed` | the claims of claimable prefixes the node keeps in memory (`docs/design/write-behind-ownership.md` 4.2): live, so the node answers writes under them at `page` and `disk` (`held`); past their deadline on the machine's boot clock, which counts a suspension (`lapsed`); released while records of the node under them have not passed (`released_unpassed`). A released claim with nothing left is not counted |
| `tierstore_claim_answers_total` | counter | `outcome`: `granted`, `renewed`, `refused` | the answers of the claim calls: a claim granted, written to its claim object or found there already (`granted`); a claim or a renewal of a generation the node held live, answered from memory with no request to the upstream (`renewed`); a claim refused because the stored claim is of a higher generation or of another node, or does not read, and a renewal of a claim the node does not hold live (`refused`) |

What they do not count:

- A read of the outbox, a write that is not a `PUT` or `DELETE` of an object, and a write refused before it is answered.
- A write that goes through for a reason of the table above is still an answer: it is counted in `tierstore_outbox_acks_total` at the level it was answered, `hot`.

Records waiting to be copied, and the age of the oldest, which a healthy node keeps low:

```promql ignore (queries need a live Prometheus)
max by (instance) (tierstore_outbox_oldest_unpassed_seconds)
```

Records lost, over a day, which must stay at 0:

```promql ignore (queries need a live Prometheus)
sum by (instance, why) (increase(tierstore_outbox_lost_records_total[1d]))
```

## Cache queries (v1)

All of these use a `5m` window. Every `sum` is outside the `rate`. Shorten the window to see a
change sooner and lengthen it to smooth a quiet node; keep it at least four scrape intervals.
The queries over `tierstore_cache_upstream_bytes_read_total`, `tierstore_cache_upstream_reads_total`
and the `upstream_put` series need the release that adds them (see "Not in a release yet"); the
others work on a released tierstore.

### Query: cache hit rate (v1)

The v1 local cache, from the cache's own series. Errors are not in either term, so a failing
upstream does not lower the rate:

```promql ignore (queries need a live Prometheus)
sum(rate(tierstore_cache_hits_total[5m]))
  /
(sum(rate(tierstore_cache_hits_total[5m])) + sum(rate(tierstore_cache_misses_total[5m])))
```

The same by bytes, the share of answered bytes that came from the local directory:

```promql ignore (queries need a live Prometheus)
sum(rate(tierstore_cache_bytes_served_local_total[5m]))
  /
(sum(rate(tierstore_cache_bytes_served_local_total[5m]))
  + sum(rate(tierstore_cache_bytes_served_upstream_total[5m])))
```

### Query: one dashboard for both, the v1 cache as tier="local"

The shared series have `tier` and `op` labels and the cache's do not. `label_replace` adds the
label, and `or` joins the two shapes, so one panel, `sum by (tier)`, reads either deployment.
Hit rate by tier:

```promql ignore (queries need a live Prometheus)
(
  sum by (tier) (rate(tierstore_hits_total{op="get"}[5m]))
  or
  label_replace(sum(rate(tierstore_cache_hits_total[5m])), "tier", "local", "", "")
)
/
(
  sum by (tier) (rate(tierstore_hits_total{op="get"}[5m]) + rate(tierstore_misses_total{op="get"}[5m]))
  or
  label_replace(
    sum(rate(tierstore_cache_hits_total[5m]) + rate(tierstore_cache_misses_total[5m])),
    "tier", "local", "", ""
  )
)
```

Bytes served by tier:

```promql ignore (queries need a live Prometheus)
sum by (tier) (rate(tierstore_bytes_served_total[5m]))
or
label_replace(sum(rate(tierstore_cache_bytes_served_local_total[5m])), "tier", "local", "", "")
```

The mapping, series by series:

| shared series | the cache's series |
|---|---|
| `tierstore_hits_total{tier="local",op="get"}` | `tierstore_cache_hits_total` |
| `tierstore_misses_total{tier="local",op="get"}` | `tierstore_cache_misses_total` |
| `tierstore_bytes_served_total{tier="local"}` | `tierstore_cache_bytes_served_local_total` |

Only these three map to `tier="local"`. The cache's `upstream` series are not local: they
measure the cache's calls to the cold store, so on a cache node they are the cold-side numbers
and map to `tier="cold"`:

| shared series | the cache's series | how they differ |
|---|---|---|
| `tierstore_bytes_read_total{tier="cold"}` | `tierstore_cache_upstream_bytes_read_total` | the cache's counts the chunks of fills and pass-through reads that returned, whole objects or not |
| `tierstore_reads_total{tier="cold",op="get"}` | `tierstore_cache_upstream_reads_total{op="get"}` | the cache's counts calls, and a fill makes one per chunk, so it is not a count of objects |
| `tierstore_reads_total{tier="cold",op="head"}` | `tierstore_cache_upstream_reads_total{op="head"}` | the cache's includes its own HEADs (fills, puts) |

Cold-side bytes read, one query for both deployments:

```promql ignore (queries need a live Prometheus)
sum by (tier) (rate(tierstore_bytes_read_total{tier="cold"}[5m]))
or
label_replace(sum(rate(tierstore_cache_upstream_bytes_read_total[5m])), "tier", "cold", "", "")
```

The write-through counters (`upstream_puts`, `upstream_put_bytes`, `upstream_put_failures`) are
also toward the cold store and have no shared counterpart. `tierstore_cache_bytes_served_upstream_total`,
the fills and the evictions have none either, and `tierstore_cache_head_hits_total` counts
the HEADs the cache is asked for (the S3 front's HEAD before each GET included), not `op="head"` of the shared family. The `local` values count a GET once per reader at the cache, and the `hot` and `cold`
values once per GET at the proxy, so compare the rates, not the totals.

### Query: cache read amplification (v1)

Bytes fetched from the upstream divided by bytes served. For the v1 cache, over all answers, and over the
answers that went upstream:

```promql ignore (queries need a live Prometheus)
sum(rate(tierstore_cache_upstream_bytes_read_total[5m]))
  /
(sum(rate(tierstore_cache_bytes_served_local_total[5m]))
  + sum(rate(tierstore_cache_bytes_served_upstream_total[5m])))
```

```promql ignore (queries need a live Prometheus)
sum(rate(tierstore_cache_upstream_bytes_read_total[5m]))
  /
sum(rate(tierstore_cache_bytes_served_upstream_total[5m]))
```

The second is the fill amplification: it is above 1 when ranged misses fill whole objects, and
close to 1 when clients read whole objects. It is not exactly 1 for whole reads, because the read
that follows a fill counts its bytes under `bytes_served_upstream` and the fill's chunks under
`upstream_bytes_read`, and a fill that fails counts bytes fetched and none served.

### Query: write-through put failure rate by reason (v1)

Failures per second, by reason:

```promql ignore (queries need a live Prometheus)
sum by (reason) (rate(tierstore_cache_upstream_put_failures_total[5m]))
```

As a share of the puts attempted (accepted, or failed at the upstream or at the HEAD before the
send):

```promql ignore (queries need a live Prometheus)
sum by (reason) (rate(tierstore_cache_upstream_put_failures_total[5m]))
  /
ignoring (reason) group_left
(sum(rate(tierstore_cache_upstream_puts_total[5m]))
  + sum(rate(tierstore_cache_upstream_put_failures_total[5m])))
```

The denominator counts a bad-digest put that the upstream took twice, once as a put and once as
a failure, and does not count puts refused because the HEAD before the send found the key (see
"v1: writes through the cache"). A completion that fails with "exists" counts in `put_failures` with reason `exists` and not in
`write_exists_total`, which only whole-body puts feed. The share above counts such a completion as
a failure, and the share below leaves it out, so they differ slightly when completions race. For the share of puts refused because the key exists, add
`write_exists_total`:

```promql ignore (queries need a live Prometheus)
sum(rate(tierstore_cache_write_exists_total[5m]))
  /
(sum(rate(tierstore_cache_upstream_puts_total[5m]))
  + sum(rate(tierstore_cache_write_exists_total[5m]))
  + sum(rate(tierstore_cache_upstream_put_failures_total{reason!="exists"}[5m])))
```
