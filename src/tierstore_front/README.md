# tierstore_front

The S3 front of the Mojo tierstore (`docs/design/mojo-tierstore.md`, steps T5 and T19a of section 6): komira's
`s3_server` over the tierstore upstream (`tierstore_upstream`), served from threads of its own on the sockets of a
started service (`tierstore_service`). Every request passes through to the upstream, but for a GET of a key the
node caches, when the front is started with the node's fill (`CachedReads`, below).

- `is_reserved(key)`: the prefixes the proxy keeps for itself, `_journal/`, `_tiering/` and `_entries/`, matched
  byte for byte at the start of the key, as the Rust release's `RESERVED_PREFIXES` are. A key under `pins/` is an
  ordinary object.
- `FrontStore[S, C]` is the store `s3_server` serves from: each verb passes through to the upstream. A verb on a
  reserved key (a copy from or to one) is refused before the upstream is called and before a byte of a body is
  read, and `s3_server` answers it 403 `AccessDenied` (for DeleteObjects, that key's own error in a 200 answer). A
  listing leaves out the reserved keys, before `s3_server` folds common prefixes; a listing of a reserved prefix is
  empty and calls no store.
- `FrontHandler` is one request: it is counted by the service's `RequestGate` until its answer is made, so a drain
  waits for it, and the length of its body's data (`x-amz-decoded-content-length`, else `Content-Length`) is
  declared to the store, which a write needs before its first byte goes upstream.
- `GET /healthz`, `GET /readyz` and `GET /metricz` (and a HEAD of each) on a host that is not a bucket's are
  answered before `s3_server`, as the Rust release answers them: not signed, `text/plain`, and for a HEAD the
  length and no body (handler.mojo). `/healthz` is 200 `ok`. `/readyz` is 200 with the ready body the front was
  started with (`ready`, `ready read-write` or `ready read-only`, which the update hook reads) until the service's
  drain begins (`Service.begin_drain`), then 503 `draining`. `/metricz` is the page of the thread: each thread holds
  a page of its own (tierstore_service's `Service.metricz`) with the build gauge of the `build` the front is started
  with and the config gauge of the node file, and none of the blocks of families on, since the front counts none
  of them itself. Started with a `LiveGauges` handle (tierstore_service) the page also has the blocks `provider`,
  `resources` and `blocking`, and each thread sets `tierstore_provider_preparing`, `tierstore_resource_held` and
  `tierstore_resource_budget` of the resource `sources`, and `tierstore_blocking_threads` and
  `tierstore_blocking_threads_limit` from the handle just before it renders the page; the other families of those
  blocks are rendered as the Rust release renders them when it has the source (counters and fixed-label gauges at
  zero). On a bucket's virtual host these paths are keys; any other method is an S3 request.
- `CachedReads(fill, prefixes)` (cached.mojo) is the node's fill (tierstore_fill's `FillClient`) and the prefixes
  of the node file's `[[policy]]` entries with `cache = true` (`cached_prefixes(settings)`). A `FrontStore` started
  with one serves a GET of a key under one of them from the cache: the object's head from the upstream, the range
  the request selects (`range_of`) filled into the object's entry of `packs-v2/` if the cache does not hold it, and
  then streamed from the entry's `.pack` file in pieces of `PIECE_BYTES` (1 MiB, `stream_range`). A miss of the
  fill is NOT_FOUND (404 NoSuchKey); any other failure of the fill is the GET's error (500), with no pass-through
  in its place. Every cached object goes into `packs-v2/`, whatever its size (the Rust release keeps a small one
  whole under `obj/`), and the head is asked of the upstream for each GET.
- `start_front(service, upstreams, clock, host, build, ready_body="ready", gauges=None, cached=None)` serves the service's sockets from a thread for each upstream
  (`front_threads`: one for each worker CPU, at least one for each socket); each thread has its own HTTP server,
  reactor and upstream. It reads the node file's `server.bucket`, `server.region`, `server.access_key_file`,
  `server.domains`, `server.body_idle_timeout`, `server.header_timeout`, `server.max_connections` (shared among
  the threads), `server.drain_deadline` and `server.accept_pause`. A node with `local_cache.write_through = false`, given or
  left out (its default), is a read cache, as in the Rust release: GET and HEAD are served and every other method is answered 403
  `AccessDenied` with the Rust release's words. It names in its `notes` the key files it does not serve yet
  (`server.read_only_key_files`, `server.scoped_key_files`, `server.presign_key_files`, `server.gc_key_files`),
  whose keys are refused.
- A poll of a thread's reactor that fails is logged as a warning and counted (`FrontCounts.failed_polls`), and the
  thread waits `server.accept_pause` before its next poll, as the Rust release's accept loop waits after an accept
  that failed; a settle or a stop ends the wait. The threads borrow the service's sockets and never close them: the
  service closes each once, at `close_listeners`, after the threads have ended or after a start that failed.
- Once the service settles, each thread stops taking connections, closes its idle ones and ends when its
  connections have (a busy one closes after its answer; one open at `server.drain_deadline` is cut).
  `Front.join(service)` waits for every thread, then closes the sockets; until then they stay open. A request that
  comes after the settle, before its thread has seen it, is served, as the Rust release's door serves the
  connections queued at the settle.

A store over one in-memory endpoint: an ordinary key passes through, a reserved one is refused before the upstream
sees it:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from clock import ManualClock
from containers.slab import Slab
from objectstore import Path, STORE_ERR_PERMISSION_DENIED, SharedInMemoryConditionalStore, StoreError
from tierstore_front import FrontStore, is_reserved
from tierstore_front.testing import MemoryEndpoint, MemoryUpstream, memory_endpoint
from tierstore_upstream import UpstreamTuning, bytes_of

var mem = SharedInMemoryConditionalStore()
_ = mem.put(Path.parse("data/a"), bytes_of(3))
_ = mem.put(Path.parse("_journal/a"), bytes_of(3))
var endpoint = memory_endpoint(mem)
var endpoints = Slab[MemoryEndpoint]()
endpoints.append(endpoint.clone())
var store = FrontStore[MemoryEndpoint, ManualClock](MemoryUpstream(endpoints^, ManualClock(), UpstreamTuning(seed=1)))

assert_equal(store.head(Path.parse("data/a")).size, Int64(3))
assert_equal(is_reserved("_journal/a"), True)
var kind = UInt8(0)
try:
    _ = store.head(Path.parse("_journal/a"))
except e:
    kind = StoreError.kind_of(String(e))
assert_equal(kind, STORE_ERR_PERMISSION_DENIED)
assert_equal(len(endpoint.call_log()), 1)  # the HEAD of data/a alone
```

A front started on a service's sockets, over an in-memory upstream: a PUT and a GET through it, then the service's
drain, which the front's threads end with, and `join`, which closes the sockets they borrowed:

<!-- mojo-hidden from std.testing import assert_equal, assert_false, assert_true -->
```mojo
from aws_core import FixedClock
from objectstore import SharedInMemoryConditionalStore
from tierstore_config import RunFlags
from tierstore_front import FrontCounts, start_front
from tierstore_front.testing import NOW, WRITES, Client, body_of, fixture_build, memory_endpoint, memory_upstreams, status_of
from tierstore_service import start_service
from tierstore_service.testing import HeldJob, RequestTask, connects, node_file, node_host, port_of

comptime MS: UInt64 = 1_000_000
var file = node_file("readme-front", 'drain_lb_wait = "1s"\n', cache=WRITES)
var host = node_host(file)
var service = start_service[RequestTask, HeldJob](file, host, RunFlags.none())
var port = port_of(service.addresses()[0])
var mem = SharedInMemoryConditionalStore()
var front = start_front(service, memory_upstreams(memory_endpoint(mem), 1), FixedClock(NOW), host, fixture_build())
assert_equal(len(front.notes()), 0)  # every key file of this node is served

var client = Client(port)
assert_equal(status_of(client.send("PUT", "/build-cas/data/a", body="abc")), "200 OK")
assert_equal(body_of(client.send("GET", "/build-cas/data/a")), "abc")
assert_equal(status_of(client.send("GET", "/build-cas/_journal/a")), "403 Forbidden")
var metricz = body_of(client.send("GET", "/metricz"))  # not signed: the probe of the metric families
assert_true('tierstore_build_info{version="1.2.3",commit="0123456789ab"} 1\n' in metricz)

service.begin_drain(0)
assert_true(Bool(service.drain_step(1_000 * MS)))  # the settle; no request is in flight, so the drain ends
assert_equal(front^.join(service), FrontCounts(3, 0))
assert_false(connects(port))
```

## How the two releases differ here

- A refusal of a reserved key says `Access Denied`, as `s3_server` words every refusal of its store; the Rust
  release's says `key <key> is under a reserved prefix`.
- A CompleteMultipartUpload of a reserved key with a part list that is not well formed is answered `MalformedXML`:
  `s3_server` reads the list before it calls the store.
- A listing whose pages hold only reserved keys is read on to its end, page by page, as `s3_server` reads a listing;
  the Rust release's cache reads at most 100 pages (`local_cache.listing_calls`) and jumps past a reserved range.
- `s3_server` buffers a GET whole, at most 64 MiB, and answers 501 past it; ListObjects (v1), ListMultipartUploads,
  ListParts, HeadBucket, GetBucketLocation and UploadPartCopy are 501.
- A thread serves the requests of its connections one at a time: komira's `http_server` runs its blocking loop on
  each thread, not on the work-stealing runtime.
- `/metricz` shows only the build and config gauges (and, with a `LiveGauges` handle, the blocks of the provider,
  the resources and the blocking calls), after the Rust release's line for a server with no source of counters: the Rust release's front also shows `tierstore_drain_late_requests_total` (its door counts the late
  requests of a drain, which this front does not), the bounds of its bodies, its resources, its blocking calls and
  the process's figures. Every family has a `# HELP` line and a `# TYPE` line, as komira's `metrics` writes them;
  the Rust release writes no `# HELP` line, and no `# TYPE` line for the cache's families.
