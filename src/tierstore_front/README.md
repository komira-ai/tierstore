# tierstore_front

The S3 front of the Mojo tierstore with no cache (`docs/design/mojo-tierstore.md`, step T5 of section 6): komira's
`s3_server` over the tierstore upstream (`tierstore_upstream`), served from threads of its own on the sockets of a
started service (`tierstore_service`). Every request passes through to the upstream; nothing is kept between them.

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
- `start_front(service, upstreams, clock, host)` serves the service's sockets from a thread for each upstream
  (`front_threads`: one for each worker CPU, at least one for each socket); each thread has its own HTTP server,
  reactor and upstream. It reads the node file's `server.bucket`, `server.region`, `server.access_key_file`,
  `server.domains`, `server.body_idle_timeout`, `server.header_timeout`, `server.max_connections` (shared among
  the threads) and `server.drain_deadline`. It refuses a node with `local_cache.write_through = false`, given or
  left out (its default): a read cache, whose refusal of writes comes with the cache; and names in its `notes` the key files it does not serve yet
  (`server.read_only_key_files`, `server.scoped_key_files`, `server.presign_key_files`, `server.gc_key_files`),
  whose keys are refused.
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
