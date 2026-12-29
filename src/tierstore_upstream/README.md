# tierstore_upstream

The upstream of the Mojo tierstore (docs/design/mojo-tierstore.md, step T3
of section 6, section 2.3): the store tierstore reads from and writes to,
over the endpoints of one logical store, each a komira `objectstore`
RefinedStore. It ports the Rust release's endpoint failover and health
(crates/objstore-s3/src/s3/failover.rs, health.rs), its repair of cut PUTs
(cut_put.rs) and its clean-up of failed multipart uploads (cleanup.rs).

- `Upstream[S, C]` holds the endpoints and a clock. `head`, `get_stream`,
  `delete_if_match` and `write` send a request to the endpoint in turn. A
  request that never reached a store (`NOT_SENT`) is sent on to the next
  endpoint, and so is a `head` that stalled, or a `get_stream` that stalled
  before its sink had a byte; at most `endpoint_attempts` sends in all. A
  write whose body was read, a write or a delete that stalled, and anything
  cut, is not sent again: it may have landed.
- `write` makes an object of a length the caller states: one PUT up to
  `single_put_max`, else a multipart upload whose parts follow S3's rules
  (`part_size_of`). Every single PUT carries a token of its own (the user
  metadata `write-token`) and names `Content-Type: application/octet-stream`
  (`OBJECT_TYPE`), as the Rust release's does, so a store that sniffs the
  type of an untyped PUT does not keep one cut short.
- `Health` sets an endpoint aside after it failed (2 s, doubling, at most
  30 s, jittered), never the last one in turn, and names a probe of it when
  its time is up; an answered probe puts it back.
- After a PUT that got no answer, a look removes the short object the store
  may have kept, if it is the PUT's own; a create-only PUT of a key whose
  look failed repairs first. A multipart upload that failed is aborted; an
  abort that fails is kept (at most 1024) and sent again in passes after
  the store answers. The looks, the aborts and the passes wait in the
  upstream, at most 16 of them, and `run_pending` runs those that are due:
  no request waits on them.
- `cut_puts` and `cleanups` count what the looks and the clean-up did;
  `set_aside` says which endpoints are aside.
- `testing.mojo` has the bodies (`Held`, `Failing`), the sink (`Collected`)
  and the store that cuts and stalls requests (`CutStore`) that the tests
  use; `CutStore.content_types` says which `Content-Type` each write that
  reached it named.

A write to two endpoints, the first refusing its connection: the write lands
through the second, and the first is set aside:

<!-- mojo-hidden
from std.testing import assert_equal
-->
```mojo
from clock import ManualClock
from containers.slab import Slab
from objectstore import (
    FaultStore, Path, STORE_OP_PUT, SharedInMemoryConditionalStore, StoreError, WritePrecondition,
)
from tierstore_upstream import CutStore, Held, Upstream, UpstreamTuning, bytes_of

comptime Mem = SharedInMemoryConditionalStore
comptime Endpoint = FaultStore[CutStore[Mem]]

var mem = Mem()
var first = Endpoint(CutStore[Mem](mem.clone()))
var second = Endpoint(CutStore[Mem](mem.clone()))
var endpoints = Slab[Endpoint]()
endpoints.append(first.clone())
endpoints.append(second.clone())
var up = Upstream[Endpoint, ManualClock](endpoints^, ManualClock(), UpstreamTuning(seed=1))

first.fail_next_with(STORE_OP_PUT, StoreError.not_sent(String("connect refused")))
var body = Held(bytes_of(5))
_ = up.write(Path.parse("models/a"), 5, WritePrecondition.if_none_match_star(), body)
assert_equal(mem.get(Path.parse("models/a")), bytes_of(5))
assert_equal(second.calls(STORE_OP_PUT), Int64(1))
assert_equal(up.set_aside()[0], True)
```

A single PUT names `Content-Type: application/octet-stream`, and the store
that took it says so:

<!-- mojo-hidden
from std.testing import assert_equal
-->
```mojo
from clock import ManualClock
from containers.slab import Slab
from objectstore import Path, STORE_OP_PUT, SharedInMemoryConditionalStore, WritePrecondition
from tierstore_upstream import CutStore, Held, OBJECT_TYPE, Upstream, UpstreamTuning, bytes_of

comptime Mem = SharedInMemoryConditionalStore

var mem = Mem()
var store = CutStore[Mem](mem.clone())
var endpoints = Slab[CutStore[Mem]]()
endpoints.append(store.clone())
var up = Upstream[CutStore[Mem], ManualClock](endpoints^, ManualClock(), UpstreamTuning(seed=1))

var body = Held(bytes_of(3))
_ = up.write(Path.parse("models/b"), 3, WritePrecondition.none(), body)
var types = store.content_types(STORE_OP_PUT)
assert_equal(len(types), 1)
assert_equal(types[0], String("application/octet-stream"))
assert_equal(types[0], String(OBJECT_TYPE))
```

## What is left to later steps

The S3 binding (an `Upstream` over komira's `objectstore_s3`, from the node
file), the RAM cache and the verbs of listing and copying come with the
steps that use them (section 6). The Rust release's logs of the looks and
the clean-up are not ported; their counts are what this package keeps.
