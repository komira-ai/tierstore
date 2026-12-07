# tierstore

A generic hot/cold object store over S3-compatible backends. Its normal dependencies include no
other crate of this workspace unless the `s3` feature is on.

- The library: the `Backend` trait (create-only put, `If-Match` put, ranged get, head, delete, list,
  multipart), an in-memory and a directory backend, `Proxy` (every write on the entry of its key, a
  get that asks for a cold hit to be copied back, a full hot tier sending puts to the cold tier),
  `EntryReconciler` (copies puts to the cold tier, finishes deletes, does the copy-backs, evicts what
  the cold tier holds, publishes usage) and `CachedStore`.
- Feature `s3`: `S3Backend`, a bucket of an S3-compatible store as a `Backend`.
- Feature `server` (turns `s3` on): `server`, the S3 API front of a proxy, and the `tierstore`
  binary that runs a proxy, that front and an entry reconciler in one process.
  `packaging/README.md` has the keys and the unit.

An S3 front over a hot and a cold tier. It serves one bucket, path-style or (with `server.domains`) virtual-hosted-style, and checks SigV4 in the
`Authorization` header (and presigned GET and PUT URLs). The packaging notes and the key files
are in `packaging/README.md`; the roles of a key are in `src/server/keys.rs`.

The operator guide (install, keys and roles, configuration, operations, troubleshooting, limits) is in `docs/`; a test of the crate (`src/server/docs_tests.rs`) holds every page of it to the code, and the site's docs pages are made from it.

## The configuration file

The settings that describe the data path are in one TOML file given with `--config <path>`:
`[[interface]]` (the fronts: `type = "s3"` or `"oci"`, with `params`), `[server]`, `[hot_store]`,
`[cold_store]`, `[local_cache]` and `[[policy]]` (`src/server/config.rs`). The binary takes no flag
for any of it; the flag of a run is `--config` (`--check-config` and `--capabilities` are for a host
updater's hook, and the two flags of the drain are kept for old units; the drain is
`server.drain_lb_wait` and `server.drain_deadline`), and a flag that used to hold a setting is refused with the key that replaces it. A
file holds no secret, only the paths of key files, and refuses a key or a table it does not know.
The format and the rules are in `docs/configuration.md`.

## When the puts are at their limit

At most `server.max_concurrent_puts` request bodies are taken at once: put bodies and upload parts,
and the bodies read whole (a completion of an upload, a DeleteObjects, a CreateBucket; at most
8 MiB each), which take their slot when their first bytes arrive. A put or a part that
arrives when all are taken waits for a slot, without reading its body. The waiting bodies queue
by client, the address their connection comes from, first come first served within a client, and
a slot that is freed goes to the waiting client that holds the fewest (of clients that hold as
many, to the one whose first waiting body came earliest): a burst of one client's bodies takes
every slot only while no other client waits. A body waits as long as the server keeps finishing
bodies; it is answered 503 `SlowDown` with `Retry-After: 1`, its body never read, only once
`server.put_permit_wait` (15s by default) has passed with no slot freed, counted from when it began
to wait or from the last slot freed, whichever is later. With a tier that is slow to take a body,
clients queue here instead of retrying at once. `0s` answers 503 at once. The requests that are
refused for their head (411, 413) do not wait. `tierstore_s3_bodies_waiting` on `/metricz` is the
bodies waiting now.

What waiting costs, as the code does it:

- A waiting request holds a connection and its task, and no permit and no body memory. It has
  been authenticated (a valid signature) before it waits. The number of waiters is bounded only by
  the number of connections the server accepts.
- A waiter counts as a request in flight. During a drain the server waits for it, so a drain can
  take longer than without waiting, while the server still finishes bodies, and never longer than
  `server.drain_deadline`.
- A waiter does not notice that its client went away: the connection is looked at again when the
  body is first read, after a permit is given.
- A client should retry the 503, and a connection that broke while it was still
  sending the body of a refused PUT, with jittered waits. A client should not retry
  429, 500, 502 or 504, which do not mean a full put queue.
- The 503 is sent before the body is read, so the front may close the connection under a client
  that is still sending a large body. A client that sees the reset instead of the 503 has to treat
  it as one.

## A cache node: a read cache

A file with `[local_cache]` and `[cold_store]` and no `[hot_store]` runs the same binary as a read
cache in front of one upstream (`src/server/local_cache/`, the file's tables in
`src/server/config_cache.rs`): GET and HEAD of the keys a `[[policy]]` with `cache = true` holds are
served from a directory of raw files (`<path>/obj/<aa>/<bb>/<hex>`), filled from the upstream on a
miss, hashed as they are filled and evicted oldest-use first under a byte budget and a free-space
floor; every other call is refused 403. It has no entries and no lease. The keys of the table and
the rules are in "A cache node" in `packaging/README.md`; `GET /metricz` shows its
counters.

With `write_through = true` in `[local_cache]`
the node also takes create-only puts, presigned PUTs, multipart uploads and deletes, and sends
each to the upstream (`src/server/local_cache/write.rs`) before it answers; a create-only put
under a `cache = true` policy is also kept on the node (`src/server/local_cache/keep.rs`), a
multipart upload is not. The roles of the keys apply as on a storage node. The start does not test the
upstream (tierstore verifies nothing of the stores it is given but the conditional delete of an S3 hot tier that says it has one; see "What tierstore requires of a
store" in `docs/operations.md`), so the upstream key must be one that writes, or the first write fails.
A host updater's hook checks a file as a start does, without touching the network, with
`tierstore --config <path> --check-config`; an operator writes the file and enables the service.

## Metrics

`GET /metricz` on the S3 listener (not signed; a bucket cannot be called `metricz`) is the
Prometheus text of the counters of the process. All are counters since the process started.
`/metricz` renders whichever blocks the process has: the proxy's (a storage node, with a hot and
a cold tier; the block below), the OCI read front's, and the local cache's `tierstore_cache_*`
block (a cache node, or a storage node with a cache in front of its proxy; see "Local cache"
below). A file with `[local_cache]`, `[hot_store]` and `[cold_store]` is one process with both the
proxy's block and the cache's. After the blocks come the gauges of the S3 front's bounds, each
with its limit, and the `tierstore` binary's own figures under the names the standard Prometheus
clients give them: `process_resident_memory_bytes`, `process_virtual_memory_bytes`,
`process_start_time_seconds`, `process_cpu_seconds_total` and `process_open_fds` (on Linux; a
Mac shows `process_open_fds` alone; docs/metrics.md says where each comes from), then
`tierstore_heap_resident_bytes`, the bytes the binary's allocator (mimalloc) has committed.

The block of the proxy is one labelled family per measure, so one query serves every tier. The
labels have a few fixed values, never a key or a client: `tier` is `hot` or `cold` here (`local`
is the tier of the cache node's cache), `op` is `get` or `head`.

| name | labels | meaning |
|---|---|---|
| `tierstore_hits_total` | `tier`, `op` | reads the tier had the object for |
| `tierstore_misses_total` | `tier`, `op` | reads the tier did not have it for (a hot miss goes on to the cold tier) |
| `tierstore_read_errors_total` | `tier`, `op` | reads the tier failed with anything but "not found" (the tier is down, refused, timed out) |
| `tierstore_reads_total` | `tier`, `op` | reads that reached the tier: hits, misses and errors. For `tier="cold"` these are the reads that had to go to the cold store |
| `tierstore_bytes_served_total` | `tier` | bytes of object data that gets answered, by the tier that gave them (the range, if one was asked) |
| `tierstore_bytes_read_total` | `tier` | bytes of object data gets read from the tier: for `cold`, the whole object for a get without a range and the range alone for a ranged get |
| `tierstore_promotions_total`, `tierstore_promoted_bytes_total` | none | always 0 (the proxy no longer copies into the hot tier) |
| `tierstore_promotions_skipped_total` | `reason` = `critical` (`full`, `raced` and `failed` stay at 0) | cold hits for which no copy-back was asked, by reason |

What the counts mean:

- An S3 GET reaches the proxy as one open read (the object's meta and its body in one call),
  counted under `op="get"` whatever its outcome: a key that exists nowhere, a conditional that
  answers 304 or 412 and a range that cannot be satisfied are each a hit or a miss at `op="get"`,
  and none is counted at `op="head"`. So `op="head"` counts the client's HEADs alone.
- A hit or a miss is counted when the tier answers, an error when it fails with anything but
  "not found"; an error is neither a hit nor a miss, so a tier that is down does not lower its
  hit rate and shows in `read_errors_total`.
- Bytes served are counted when the proxy hands them to the front, so a client that
  disconnects while they are sent still has them counted.
- `critical` is a skip because the hot tier is at or above its critical mark by the usage the
  reconciler published (the budget included), and also while the proxy takes the hot tier to be
  full because it answered an earlier put with "full" a moment ago. A read of a cold object that
  is not skipped asks for its copy-back on the entry of its key and copies nothing itself: the
  copy is the reconciler's, so the proxy counts no promotion. The releases before this one counted
  promotions, promoted bytes and the skips `full`, `raced` and `failed`; those series are still
  rendered, at 0, since the proxy no longer makes the copy.
- A ranged get while the hot tier is at or above its critical mark reads only the range from the
  cold tier: `bytes_read` is the range, no copy-back is asked, and a `critical` skip is counted.
- A head asks for no copy-back.

PromQL, over the reads that fetch data (`op="get"`):

```
# hot hit rate
sum(rate(tierstore_hits_total{tier="hot",op="get"}[5m]))
  / sum(rate(tierstore_reads_total{tier="hot",op="get"}[5m]))
# the same with errors left out of the denominator
sum(rate(tierstore_hits_total{tier="hot",op="get"}[5m]))
  / (sum(rate(tierstore_hits_total{tier="hot",op="get"}[5m])) + sum(rate(tierstore_misses_total{tier="hot",op="get"}[5m])))
# share of gets answered by the cold tier
sum(rate(tierstore_hits_total{tier="cold",op="get"}[5m]))
  / sum(rate(tierstore_hits_total{op="get"}[5m]))
# cold reads per second
sum(rate(tierstore_reads_total{tier="cold",op="get"}[5m]))
# errors per second of a tier
sum by (tier) (rate(tierstore_read_errors_total[5m]))
# bytes read from the cold tier per byte answered from it
rate(tierstore_bytes_read_total{tier="cold"}[5m]) / rate(tierstore_bytes_served_total{tier="cold"}[5m])
```

### Local cache

When the cache-node cache (`local_cache`, see "A cache node: a read cache" above) is configured,
its block of `tierstore_cache_*` series renders, after the proxy's and the OCI front's. Until those
series take the shared names, a query over every tier reads them as follows:

| shared series | `tierstore_cache_*` series |
|---|---|
| `tierstore_hits_total{tier="local",op="get"}` | `tierstore_cache_hits_total` |
| `tierstore_misses_total{tier="local",op="get"}` | `tierstore_cache_misses_total` |
| `tierstore_bytes_served_total{tier="local"}` | `tierstore_cache_bytes_served_local_total` |
| `tierstore_bytes_served_total{tier="cold"}` (the cache's upstream is the cold store) | `tierstore_cache_bytes_served_upstream_total` |

Its hit rate is `rate(tierstore_cache_hits_total[5m]) / (rate(tierstore_cache_hits_total[5m]) +
rate(tierstore_cache_misses_total[5m]))`. The cache's fills, skips and evictions have no
counterpart here.

## Roles of a key

| role | key of the file | may do |
|---|---|---|
| full | `server.access_key_file` | everything the front serves |
| read-only | `server.read_only_key_files` | get, head, list |
| presigning | `server.presign_key_files` | sign presigned PUT URLs for one object each under a prefix |
| GC | `server.gc_key_files` | list, head, delete and abort uploads under one prefix |
| scoped | `server.scoped_key_files` | read, create and delete under the prefixes of three lists |

The full, read-only and scoped keys also sign presigned GET URLs (`server::presign_get`): a client
that holds the URL and no key may GET or HEAD one object, with any `Range`, with the rights of the
key that signed it, until it expires (at most `server.presign_max_expires`, 15 minutes by default). A URL
is a bearer credential: use TLS where that matters. See "Presigned GET URLs" in
`packaging/README.md`.

### Scoped keys

A scoped key's file is JSON of exactly `access_key_id`, `secret_access_key`, `read_prefixes`,
`write_prefixes` and `delete_prefixes`; the lists may be empty, but not all, and every prefix
ends in `/`, is not, or under, or over `_journal/` or `_tiering/`, and has neither as a segment.

A call whose key or listing `prefix` has a path segment (text between `/`) that is exactly `.` or `..`, or a character XML 1.0
forbids (U+0000-U+0008, U+000B, U+000C, U+000E-U+001F, U+FFFE, U+FFFF), is refused, even inside a prefix. The path is
percent-decoded first, so `%2e%2e` is a `..` segment. A name that only has dots in it (`a..b`, `.hidden`) is a name.
The server library does not itself force the access key ids of its keys to differ (`ServerConfig`
is plain data); the command line does, and exits 2.

- `read_prefixes`: GetObject, HeadObject, ListObjectsV2 and ListMultipartUploads (a listing's
  `prefix` parameter must be inside one);
- `write_prefixes`: create-only PutObject (`If-None-Match: *` or no condition; `412` if the key
  exists) and the calls of a multipart upload (create, part, complete, abort);
- `delete_prefixes`: DeleteObject (not AbortMultipartUpload: a delete prefix cannot cancel an upload).

A scoped key never replaces (`If-Match`). It copies (`x-amz-copy-source`, CopyObject create-only
and UploadPartCopy) only from a key a `read_prefixes` entry covers into one a `write_prefixes` entry
covers. Everything else is `403 AccessDenied`. Two uses:

- a client that writes only its own objects, a pack store for example: `read_prefixes: ["data/"]`,
  `write_prefixes: ["data/writers/<writer>/"]`, `delete_prefixes: []` (add the writer prefix to the
  delete list to let the client remove its self-test object and the object of a failed write);
- an append-only history store, `--history-objects 's3://<bucket>/history?endpoint=...&conditional-put=true'`
  (without the last parameter a retried chunk gets `412` for good): `read_prefixes`
  and `write_prefixes` of `["history/"]`, `delete_prefixes: []`.

See "Scoped keys" in `packaging/README.md` for the table of calls.

## HTTPS on the S3 front

The keys `server.tls_cert_file` and `server.tls_key_file` of the
configuration file make every socket of the S3 front serve HTTPS. Without them it serves plain
HTTP, the default; off loopback the start then prints one warning line on stderr, naming the
non-loopback addresses. The certificate may name the front by a DNS name, by an IP address, or both
(a DNS name is enough whatever the listen address; with none, each listen address needs an IP name).
A key file that any user can read, a key that is not the certificate's, an expired certificate, one
of the two keys without the other (exit 2) and a file that cannot be read (exit 1) stop the start.
The files are read once; a new certificate takes a restart. A tier's `endpoint` may be `https://`, verified against the system's CA certificates.

## The OCI read front

With an `oci` interface in the file (`type = "oci"`) the binary also serves the objects of the store
as a container registry (`server::oci`; read-only unless it asks for keys), so that podman and other registry clients pull an
image by digest from the same tiers. It runs in one of two modes:

- **HTTPS**, with the `tls_cert_file` and `tls_key_file` params, at any address.
- **Plain HTTP**, with neither, at any address. A node's own container engine pulls from the
  front of its own store over loopback (127/8 or `::1`), so the traffic never leaves the host.
  Off loopback (`0.0.0.0` and `::` included) the front still starts, and prints one warning line
  on stderr saying it serves plain HTTP on a non-loopback address, since a plain connection can be
  read and changed on its path: give the certificate and key there. One of the two params without
  the other is refused (exit 2).

The start line and `/metricz` say which mode runs.

The params of an `oci` interface are `port` or `addresses` (where it listens), `tls_cert_file`,
`tls_key_file`, `prefix`, `max_connections`, `connection_lifetime`, `require_auth`, `stage_read`
(the most bytes of a stored chunk a push reads in one call), `max_manifest_bytes` (4 MiB), `read_chunk_bytes`
(4 MiB) and `echo_bytes` (256), `upstream`: the certificate and the key go together
and `max_connections`, `stage_read` and the three sizes are at least 1. Several `oci` interfaces make one front on
every address of theirs and must agree on all but the addresses.

The front runs on both shapes of the file. On a storage node it reads through the proxy. On a
cache node (`[local_cache]` and `[cold_store]`, see above) the same interfaces, with the same
params and rules, start the front beside the S3 listener over the node's local cache: a blob or a
manifest is a hit on the disk when the cache holds it, and a miss under a `[[policy]]` prefix with
`cache = true` is filled from the upstream, as an S3 GET is. The start line ends with
` oci-listen=<address> (http|https)`, and `/metricz` shows the OCI block and the cache block.

- `GET` and `HEAD` of `/v2/`, `/v2/<name>/manifests/sha256:<hex>` and
  `/v2/<name>/blobs/sha256:<hex>`; anything else is 404, and any other method 405. A front that
  asks for keys (`params.require_auth`) also takes pushes: monolithic and chunked blob uploads and
  `PUT` of a manifest, each blob hashed as it is stored.
- An object is at `<prefix>blobs/sha256/<hex>` (`oci/` by default), manifests included. The
  repository name in a URL is checked against the distribution grammar and then ignored: one
  content-addressed namespace.
- Anonymous unless `params.require_auth` is true: then Basic login with an access key of the server is required. Otherwise no token is asked for and `Authorization` is ignored. Only digest-named objects under
  the prefix can be read.
- A manifest is checked against its digest before it is sent; a blob is hashed as it is read and cut
  short, not delivered whole, if it is not its digest. Tags are not served. A manifest is measured
  and then read in two store calls, so one replaced between them can be answered 500
  `DIGEST_INVALID` once; a retry succeeds.
- Memory is bounded by `max_connections` (64 by default) times the buffer a connection holds,
  up to 4 MiB (a blob chunk or a manifest).
- In HTTPS mode the certificate must carry an IP subjectAltName for each address of the interface (clients dial
  an IP), checked at start. The files are read once: a new certificate takes a restart. The
  connection limits, timeouts and drain are the same in both modes (a plain connection has no
  handshake to time).
- `GET /metricz` on the S3 listener has the counters.

Putting an image in, and pulling it with podman and js-oci, are in `packaging/README.md`
("The OCI read front"); the behaviour is specified by the tests in `tests/oci_front` (over real TLS and over plain HTTP, both
on loopback) and `src/server/oci`.
