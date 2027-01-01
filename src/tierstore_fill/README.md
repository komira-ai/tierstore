# tierstore_fill

The cache's fill of the Mojo tierstore (`docs/design/mojo-tierstore.md`, step T19a of section 6, sections 2.3
and 3). It is the real `PackSpans` of the mount's tree core, the cache's `SpanCheck`, and the cached reads of the
S3 front: a service of threads that puts the bytes of an object of the upstream into the cache's `packs-v2/`
entries, on the fetch engine (`src/tierstore_fetch`), the entries (`src/tierstore_cache`) and the S3 upstream
(`src/tierstore_upstream`).

- `FillService.start(cache_dir, upstreams, config, clock)` opens the entry store under `cache_dir` and runs ONE
  engine thread, which owns the fetch engine, the open entries and the budget, and the GET workers, one for each
  upstream but one (the engine thread keeps that one for HEADs). It needs at least two upstreams. `client()`
  hands out the handle; `stop()` ends the threads and answers every call that waits.
- `FillClient` is a handle on the shared state of the service: its copies are one service, and its calls may run
  on several threads at once, each blocking its own thread for at most `fetch_timeout_ms`.
  - `span(sha256, size, pack, offset)` is the `PackSpans` call: `pack` is an object key of the upstream (a pack,
    or a whole object `cas/l/<hex>` at offset 0); the range `[offset, offset + size)` of it is filled into the
    object's entry, read back from the `.pack` file and hashed, and only bytes that hash to `sha256` are given
    (`HeldSpan(<the .pack path>, offset)`). A mismatch, a miss and a timeout raise one line, `FillError: ...`.
  - `holds_span(key, offset, size)` is the `SpanCheck`, and is always true: the fill is on demand, so a tree whose
    files are not in the cache is still served (its first read fills them).
  - `fetch(key, offset, length)` is for the S3 front's cached reads: no digest to check; the `.pack` path, the
    offset of the range in it, its length (cut at the end of the object) and the object's size. It raises a
    `FillError` whose `kind` tells a miss (`FILL_MISS`: the store has no such object) from the other failures.
- A pack is `PackId(key, PackRoot.etag(<16 bytes of the object's ETag>))`: one HEAD names it (the Rust release's
  rule: 32 hex digits are the 16 bytes they spell, any other tag is the first 16 bytes of its SHA-256), and the
  node keeps what it learned of a key.
- The budget is a fixed number of permits (`local_cache.max_concurrent_fills`, never more than the workers),
  handed out demand before prepare before background, the oldest first (the Rust release's `FetchBudget`).
- komira's `get_stream` has no `If-Match`, so the bytes of a part are not pinned to the generation LOCATE found
  (the Rust part sends the tag): the generation of the store's answer is checked at the end of the body, and the
  client's SHA-256 check of the range is what stops another object's bytes from being served.

Not in this step: there is no journal (a `PackEntry` starts every cell absent at each start, so nothing survives a
restart: a range filled before is filled again), and no eviction (the evictor needs a hold on each entry for as
long as a reader has it open, and a `HeldSpan` has no release to give back: the cache directory grows).

A fill over an in-memory store (`tierstore_fill.testing` is what the tests run on: the store behind a
`ManualClock`): a file of a pack is asked for, filled, hashed and read back from the path the client names; asked
again, it does not reach the store.

<!-- mojo-hidden
from std.testing import assert_equal, assert_true
-->
```mojo
from tierstore_fill.testing import Rig, file_bytes
from tierstore_upstream import bytes_of
from tstr_codec import TreeDigest

var rig = Rig("readme_fill")
var pack = bytes_of(3 * 1048576, 7)
rig.put("packs/p", pack)
var client = rig.client()
var file = List[UInt8]()
for i in range(1_000_000, 1_000_000 + 2_000_000):
    file.append(pack[i])
var digest = TreeDigest.of(Span(file))
var held = client.span(digest, 2_000_000, "packs/p", 1_000_000)
assert_equal(held.offset, UInt64(1_000_000))
var bytes = file_bytes(held.path)
for i in range(2_000_000):
    assert_true(bytes[1_000_000 + i] == file[i])
var gets = rig.gets()
_ = client.span(digest, 2_000_000, "packs/p", 1_000_000)
assert_equal(rig.gets(), gets)
rig.stop()
```

A miss is told from the other failures (the S3 front answers `NoSuchKey`, not a 5xx):

<!-- mojo-hidden
from std.testing import assert_equal, assert_true
-->
```mojo
from tierstore_fill import FillError
from tierstore_fill.testing import Rig

var rig = Rig("readme_miss")
var client = rig.client()
var caught = Optional[FillError]()
try:
    _ = client.fetch("packs/none", 0, 10)
except e:
    caught = Optional[FillError](e^)
assert_true(caught.value().is_miss())
assert_equal(caught.value().message, "FillError: `packs/none` is not in the upstream")
rig.stop()
```
