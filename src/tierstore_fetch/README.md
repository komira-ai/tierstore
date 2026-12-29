# tierstore_fetch

The fetch engine of the Mojo tierstore (docs/design/mojo-tierstore.md, step
T10 of section 6, section 2.3): it fills a node's cache entries from the
upstream. It ports the Rust release's crates/tierstore-fetch, and the types
and traits of crates/tierstore-fetch-api it needs.

- `FetchEngine[B, C, E]` runs one fill per pack (single flight). A fill
  LOCATEs the pack once, pins the generation LOCATE answered, plans the
  pack's parts from the budget's `P` with a ramp, and claims cells before it
  fetches them, so no cell is fetched twice. `ensure` asks for cells
  (prepare and demand classes); `wait` asks for a byte range and gives a
  ticket whose `outcome` is ready, eio or lost.
- Parts are queued by class, demand first, with deficit round robin across
  clients. A demand on a part not started is fetched alone as a sub-range,
  or promotes the part to the demand class. A demand part with no first
  byte by its trigger is hedged to another hot copy (or to a degraded read of
  a cold range whose source drives are idle), at most `hedge_permits` at
  once. A failed or stalled GET is retried on another copy, up to
  `max_attempts`, with timeouts from the latency baselines.
- A part that finds its copy gone (404) or runs out of attempts starts the
  lost path: one more LOCATE, single flight; a definitive miss answers the
  waiters lost, and the fill is kept lost for `lost_ttl_ms`.
- The bytes handed to publish and not yet written are bound by
  `dirty_cap_bytes` (the dirty-byte gate), the buffers by `buffer_bytes`
  (komira `BufferPool`, sized once at start), and the cells wanted at once
  by `most_wants`.
- The engine does no I/O. It hands its caller actions from `poll()` (OPEN,
  LOCATE, GET, CANCEL, VERIFY, PUBLISH, RECHECK, REPORT) and takes their
  results back as events (`opened`, `located`, `get_answer`, `get_chunk`,
  `get_end`, `verified`, `published`, ...). Time is read from an injected
  komira `Clock`; the timers live in the engine and fire in `poll()`.
- `Budget` (permits and charges, what each GET observed) and `Entry` (a
  pack's entry: cell states, claims, holds) are traits the caller gives.
- `testing.mojo` has the doubles the tests use (`TestBudget`, `MemEntry`,
  `TestUpstream`) and `Rig`, which drives the engine with them on a
  `ManualClock` until nothing more can happen.

Readers of one pack, together with an ensure of the whole pack: one fill,
one LOCATE, and every cell fetched once:

<!-- mojo-hidden
from std.testing import assert_equal, assert_true
-->
```mojo
from tierstore_fetch import Class, ClientId, EngineConfig, Rank, WaitOutcome
from tierstore_fetch.testing import MIB, Pack, Rig, all_cells, total_len

var pack = Pack.new("readme", 8 * MIB, 2)
var rig = Rig.for_pack(pack, 64, EngineConfig())
rig.ensure(pack, all_cells(pack), Class.PREPARE, ClientId(1), Rank(0))
var first = rig.wait(pack, pack.range(0, 4 * MIB), ClientId(2))
var whole = rig.wait(pack, pack.range(0, 8 * MIB), ClientId(3))
rig.run()
assert_true(rig.outcome(first).value() == WaitOutcome.ready())
assert_true(rig.outcome(whole).value() == WaitOutcome.ready())
assert_equal(rig.stats().fills, 1)
assert_equal(rig.stats().locates, 1)
assert_equal(total_len(rig.get_ranges(pack)), 8 * MIB)
assert_true(rig.entry_bytes(pack, 0, 8 * MIB) == pack.bytes())
```

The engine without the Rig: its caller takes each action `poll()` hands
out, does it, and answers with the action's event. One wait for a pack of
one cell: the caller opens the entry, answers the LOCATE, serves the GET in
one chunk, checks the cell's SHA-256 the VERIFY hands it, and writes the
cell the PUBLISH hands it:

```mojo module
from clock import ManualClock
from crypto import sha256
from std.testing import assert_equal, assert_true
from tierstore_fetch import (
    ACTION_GET, ACTION_LOCATE, ACTION_OPEN, ACTION_PUBLISH, ACTION_VERIFY, VERDICT_MATCH, VERDICT_MISMATCH, ClientId, DriveSignals, EngineConfig,
    FetchEngine, JobReader, Located, Source, WaitOutcome,
)
from tierstore_fetch.testing import (
    MIB, MemEntry, MemEntryStore, Pack, TestBudget, generation, hot, location, same_digest,
)


struct Copied(JobReader):
    var bytes: List[UInt8]

    def __init__(out self):
        self.bytes = List[UInt8]()

    def read[o: Origin](mut self, bytes: Span[UInt8, o]):
        self.bytes.extend(bytes)


def main() raises:
    var pack = Pack.new("by-hand", MIB, 5)
    var store = MemEntryStore()
    var engine = FetchEngine[TestBudget, ManualClock, MemEntry](TestBudget(8), ManualClock(start_ns=0), EngineConfig())
    var id = engine.wait(pack.spec, pack.all(), ClientId(1))
    var kinds = List[UInt8]()
    while True:
        var next = engine.poll()
        if not next:
            break
        var a = next.value().copy()
        kinds.append(a.kind)
        if a.kind == ACTION_OPEN:
            engine.opened(a.id, store.open(a.pack.value(), a.size))
        elif a.kind == ACTION_LOCATE:
            var sources: List[Source] = [hot(1, pack.size())]
            engine.located(a.id, Located.found(location(generation(1), pack.size(), sources^)))
        elif a.kind == ACTION_GET:
            engine.get_answer(a.id, a.request.value().generation, DriveSignals.none())
            var body = pack.bytes()
            assert_equal(engine.get_chunk(a.id, Span(body)), len(body))
            engine.get_end(a.id)
        elif a.kind == ACTION_VERIFY:
            var copied = Copied()
            engine.read_job(a.id, copied)
            var same = same_digest(sha256(Span(copied.bytes)), a.expected.value())
            engine.verified(a.id, VERDICT_MATCH if same else VERDICT_MISMATCH)
        elif a.kind == ACTION_PUBLISH:
            var copied = Copied()
            engine.read_job(a.id, copied)
            store.get(a.pack.value()).value().publish(a.cell, Span(copied.bytes))
            engine.published(a.id, True)
    assert_equal(kinds, [ACTION_OPEN, ACTION_LOCATE, ACTION_GET, ACTION_VERIFY, ACTION_PUBLISH])
    assert_true(engine.outcome(id).value() == WaitOutcome.ready())
    assert_equal(engine.budget().free(), 8)
    engine.end_wait(id)
```

## What is left to later steps

The engine's caller over real I/O (the upstream of T3, the cache entries of
T9, the async runtime) comes with the node of a later step (section 6). The
Rust release's crates/tierstore-plan and crates/tierstore-budget, and the
wire types of crates/tierstore-fetch-api, are not ported here: the engine
does not use them. The writeback-stall histogram and the cache gauge of the
Rust engine are not ported; there is no metrics family in the Mojo port yet.
