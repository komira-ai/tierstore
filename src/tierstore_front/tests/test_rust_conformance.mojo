# =============================================================================
# test_rust_conformance.mojo: the beta check of the S3 front
# (docs/design/mojo-tierstore.md, section 5.3, item 3): the Rust release's
# object-store conformance runner (crates/objstore-conformance) against the
# Mojo front, over real TCP on loopback.
#
# The front is started as a service starts it (a cache node's file, its
# sockets, two threads) over an upstream of the in-memory store, and checks
# signatures at the time of the system's clock, which the runner signs at.
# The in-memory store keeps no time of an object (-1), so s3_server sends no
# Last-Modified, which the Rust client needs on every HEAD; an S3 upstream
# sends one. `Stamped` gives the store's answers a fixed time where the
# store has none (`STAMP_MS`), and passes every call on unchanged: the
# stand-in for S3 is then whole, and the front itself is not touched.
# The runner is given by BUCK (`--runner=<path>`, the `program` target
# //crates/objstore-conformance:runner); it runs at most `RUN_LIMIT_MS` and
# must exit 0 with a `PASS` line for each of its cases, in its order, then
# its `ETAG` line. S3 refuses a create of the bytes a key already holds
# (412), and so does the front, so the runner is told `--identical refused`.
#
# It is the mojo_test //src/tierstore_front:rust_conformance, which no pull
# request runs: beta-front.yml runs it on the farm on each push to main
# (`buck2 test //src/tierstore_front:rust_conformance`).
# =============================================================================

from std.os.path import realpath
from std.sys import argv
from std.testing import assert_equal, assert_true

from aws_core import SystemAwsClock
from clock import ManualClock
from containers.slab import Slab
from libc.at_calls import at_cwd, fchmodat
from objectstore import (
    ChunkSink,
    ChunkSource,
    CompletedPart,
    GetRange,
    ListCursor,
    ListPage,
    ObjectMeta,
    Path,
    PutOptions,
    RefinedStore,
    SharedInMemoryConditionalStore,
    UploadId,
    WritePrecondition,
)
from objectstore.store import CloneableConditionalWriteStore, ConditionalWriteStore, ObjectStore
from objectstore.types import CoalescePolicy, ListResult
from supervisor import ChildSpec, run_with_timeout
from tierstore_config import RunFlags
from tierstore_front import start_front
from tierstore_front.testing import BUCKET, KEY_ID, SECRET, WRITES, fixture_build
from tierstore_upstream import Upstream, UpstreamTuning
from tierstore_service import start_service
from tierstore_service.testing import HeldJob, RequestTask, node_file, node_host, port_of, scratch

comptime RUN_LIMIT_MS = 300_000
# The time `Stamped` gives an object whose store keeps none.
comptime STAMP_MS: Int64 = 1_790_000_000_000
comptime OUTPUT_BYTES = 1 << 20
comptime ALL_PASS = (
    "PASS claims\n"
    + "PASS create-only\n"
    + "PASS identical-put\n"
    + "PASS create-race\n"
    + "PASS streamed\n"
    + "PASS range\n"
    + "PASS head\n"
    + "PASS delete\n"
    + "PASS list\n"
    + "PASS pages\n"
)


def _stamped(var meta: ObjectMeta) -> ObjectMeta:
    if meta.last_modified_unix_ms < 0:
        meta.last_modified_unix_ms = STAMP_MS
    return meta^


def _stamped_all(metas: List[ObjectMeta]) -> List[ObjectMeta]:
    var out = List[ObjectMeta](capacity=len(metas))
    for i in range(len(metas)):
        out.append(_stamped(metas[i].copy()))
    return out^


struct Stamped[S: RefinedStore](
    CloneableConditionalWriteStore,
    ConditionalWriteStore,
    ObjectStore,
    RefinedStore,
    Movable,
    Deinitable,
):
    """The wrapped store, its answers given `STAMP_MS` where it keeps no
    time (module header)."""

    var _inner: Self.S

    def __init__(out self, var inner: Self.S):
        self._inner = inner^

    def clone(self) -> Self:
        return Self(self._inner.clone())

    def head(self, path: Path) raises -> ObjectMeta:
        return _stamped(self._inner.head(path))

    def list_with_delimiter(self, prefix: Path) raises -> ListResult:
        var got = self._inner.list_with_delimiter(prefix)
        return ListResult(_stamped_all(got.objects.copy()), got.common_prefixes.copy())

    def coalesce_policy(self) -> CoalescePolicy:
        return self._inner.coalesce_policy()

    def conditional_put(self, path: Path, bytes: List[UInt8], precond: WritePrecondition) raises -> ObjectMeta:
        return _stamped(self._inner.conditional_put(path, bytes, precond))

    def compare_and_swap(self, path: Path, bytes: List[UInt8], expected_version: String) raises -> ObjectMeta:
        return _stamped(self._inner.compare_and_swap(path, bytes, expected_version))

    def put(self, path: Path, bytes: List[UInt8]) raises -> ObjectMeta:
        return _stamped(self._inner.put(path, bytes))

    def get_range(self, path: Path, start: Int64, length: Int64) raises -> List[UInt8]:
        return self._inner.get_range(path, start, length)

    def get(self, path: Path) raises -> List[UInt8]:
        return self._inner.get(path)

    def delete(self, path: Path) raises -> None:
        self._inner.delete(path)

    def get_stream[K: ChunkSink](
        self, path: Path, byte_range: Optional[GetRange], chunk_bytes: Int, mut sink: K
    ) raises -> ObjectMeta:
        return _stamped(self._inner.get_stream(path, byte_range, chunk_bytes, sink))

    def put_stream[B: ChunkSource](
        self,
        path: Path,
        precond: WritePrecondition,
        chunk_bytes: Int,
        mut body: B,
        opts: PutOptions = PutOptions(),
    ) raises -> ObjectMeta:
        return _stamped(self._inner.put_stream(path, precond, chunk_bytes, body, opts))

    def list_page(self, prefix: Path, start: Optional[ListCursor], max_keys: Int) raises -> ListPage:
        var got = self._inner.list_page(prefix, start, max_keys)
        return ListPage(_stamped_all(got.objects.copy()), got.next.copy())

    def delete_if_match(self, path: Path, etag: String) raises:
        self._inner.delete_if_match(path, etag)

    def create_upload(self, path: Path, opts: PutOptions = PutOptions()) raises -> UploadId:
        return self._inner.create_upload(path, opts)

    def upload_part[B: ChunkSource](
        self, path: Path, upload: UploadId, number: Int, chunk_bytes: Int, mut body: B
    ) raises -> String:
        return self._inner.upload_part(path, upload, number, chunk_bytes, body)

    def complete_upload(
        self, path: Path, upload: UploadId, parts: List[CompletedPart], precond: WritePrecondition
    ) raises -> ObjectMeta:
        return _stamped(self._inner.complete_upload(path, upload, parts, precond))

    def abort_upload(self, path: Path, upload: UploadId) raises:
        self._inner.abort_upload(path, upload)

    def copy_object(self, source: Path, source_etag: String, dest: Path) raises -> ObjectMeta:
        return _stamped(self._inner.copy_object(source, source_etag, dest))


comptime StampedMemory = Stamped[SharedInMemoryConditionalStore]


def _upstreams(mem: SharedInMemoryConditionalStore, count: Int) raises -> Slab[Upstream[StampedMemory, ManualClock]]:
    """`count` upstreams, each over a stamped handle on `mem`."""
    var out = Slab[Upstream[StampedMemory, ManualClock]](capacity=count)
    for i in range(count):
        var endpoints = Slab[StampedMemory]()
        endpoints.append(StampedMemory(mem.clone()))
        out.append(Upstream[StampedMemory, ManualClock](endpoints^, ManualClock(), UpstreamTuning(seed=UInt64(i + 1))))
    return out^


def _runner() raises -> String:
    """The path BUCK gives as `--runner=<path>`, made absolute."""
    var want = String("--runner=")
    var args = argv()
    for i in range(1, len(args)):
        var a = String(args[i])
        if a.startswith(want):
            return realpath(String(a[byte = want.byte_length() :]))
    raise Error("missing flag --runner=<path> (the mojo_test's args in BUCK give it)")


def test_the_rust_runner_passes_every_case_against_the_front() raises:
    """Every case of the Rust release's runner passes against the front, it
    exits 0, and the run leaves nothing in the upstream's store. Catches:
    any answer of the front that a Rust S3 client reads otherwise than an S3
    store's."""
    var runner = _runner()
    var dir = scratch("rust-conformance")
    var secret_file = String(dir, "/runner.secret")
    with open(secret_file, "w") as f:
        f.write(String(SECRET, "\n"))
    fchmodat(at_cwd(), secret_file, 0o600)
    var file = node_file("rust-conformance", cache=WRITES)
    var host = node_host(file)
    var service = start_service[RequestTask, HeldJob](file, host, RunFlags.none())
    var port = port_of(service.addresses()[0])
    var mem = SharedInMemoryConditionalStore()
    var front = start_front(service, _upstreams(mem, 2), SystemAwsClock(), host, fixture_build())
    var spec = ChildSpec(runner)
    spec.with_arg(String("--endpoint=http://127.0.0.1:", Int(port)))
    spec.with_arg(String("--bucket=", BUCKET))
    spec.with_arg(String("--access-key-id=", KEY_ID))
    spec.with_arg(String("--secret-access-key-file=", secret_file))
    spec.with_arg(String("--prefix=conformance/"))
    spec.with_arg(String("--identical=refused"))
    var run = run_with_timeout(spec^, RUN_LIMIT_MS, OUTPUT_BYTES)
    var counts = front^.stop(service)
    var said = String("stdout:\n", run.stdout, "\nstderr:\n", run.stderr)
    assert_true(not run.timed_out, String("the runner ran past ", RUN_LIMIT_MS, " ms\n", said))
    assert_equal(Int(run.exit.exit_code), 0, said)
    assert_true(run.stdout.startswith(String(ALL_PASS)), said)
    var rest = String(run.stdout[byte = String(ALL_PASS).byte_length() :])
    assert_true(rest.startswith("ETAG ") and rest.count("\n") == 1, said)
    assert_true(counts.answered > 0)
    assert_equal(len(mem.list_with_delimiter(Path.parse("conformance/")).objects), 0, "the run left objects behind")
    print("PASS test_the_rust_runner_passes_every_case_against_the_front")


def main() raises:
    test_the_rust_runner_passes_every_case_against_the_front()
