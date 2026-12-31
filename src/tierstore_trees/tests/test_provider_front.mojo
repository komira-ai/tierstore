# =============================================================================
# test_provider_front.mojo: the mount provider as gRPC calls, under its two
# package names, `tierstore.mount.v1` and `jobscheduler.provider.v1`, through
# the komira dispatcher's entry point (`dispatch_grpc`, what komira's
# HttpServer calls for a gRPC request). It ports the tests of the Rust
# release's crates/tierstore/src/server/provider/serve_tests.rs,
# listener_tests.rs and service_tests.rs that need no socket: the calls of
# either name reach one provider and are answered the same, any other path
# is UNIMPLEMENTED, and a refusal is its status and its reason.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from connect import grpc_decode_unary, grpc_encode_unary
from http_core.transport.grpc_emit import GRPC_KIND_UNARY, GrpcResponse
from http_core.transport.grpc_metadata import GrpcMetadata
from tierstore_cache import TreeStore as NodeTrees, TreesConfig
from tierstore_cache.tree_store_testing import AllHeld
from tierstore_trees.folder_tree import tree_from_folder
from tierstore_trees.memory_store import MemoryStore
from tierstore_trees.provider import MountProvider, ProviderSettings
from tierstore_trees.provider_front import ProviderFront, is_method, method_of
from tierstore_trees.provider_testing import AGENT, START_MS, make_folder, path_of, place_of, source
from tierstore_trees.provider_wire import (
    KeptAttempt,
    MountResponse,
    PrepareRequest,
    PrepareStep,
    Source,
    SourceRequest,
    SweepRequest,
    sweep_released,
)
from tierstore_trees.seams import VirtualTicks
from tierstore_trees.testing import scratch
from tstr_codec import TreeDigest

comptime Front = ProviderFront[MemoryStore, VirtualTicks]

comptime CURRENT = "/tierstore.mount.v1.MountProvider/"
comptime LEGACY = "/jobscheduler.provider.v1.MountProvider/"
comptime GRPC = "application/grpc"


def _front(name: String, mut key: String, folder_name: String = "cas/") raises -> Front:
    """A front over a provider whose store holds the rig's tree in the
    content-addressed folder `folder_name`; `key` is set to its ref."""
    var root = scratch(name)
    var folder = String(root, "/folder")
    make_folder(folder)
    var tree = tree_from_folder(folder, folder_name)
    key = String(folder_name, "l/", tree.id.hex())
    var store = MemoryStore()
    store.plant(key, tree.list.copy())
    store.plant(String(folder_name, "l2/", tree.id.hex()), tree.manifest.copy())
    var config = TreesConfig(objects_prefix=String(folder_name, "l/"))
    var trees = NodeTrees.open(String(root, "/cache"), config, True, START_MS, AllHeld())
    return Front(
        MountProvider[MemoryStore, VirtualTicks](store^, trees^, VirtualTicks(START_MS), ProviderSettings.defaults())
    )


def _call(mut front: Front, path: String, message: List[UInt8], content_type: String = GRPC) -> GrpcResponse:
    return front.dispatch_grpc(path, content_type, GrpcMetadata(), grpc_encode_unary(Span(message)))


def _said(answer: GrpcResponse) raises -> String:
    """An answer as the tests write it: `<status> <message>`, and for OK the
    length of the message it carries, or `-` for none."""
    assert_equal(answer.http_status, UInt16(200))
    assert_true(answer.emit_trailer)
    assert_equal(answer.content_type, "application/grpc+proto")
    if answer.grpc_status != 0:
        assert_equal(len(answer.body), 0)
        return String(answer.grpc_status, " ", answer.grpc_message)
    var message = List[UInt8]()
    message.extend(grpc_decode_unary(Span(answer.body)))
    return String("0 ", len(message))


def _mount_path(answer: GrpcResponse) raises -> String:
    assert_equal(answer.grpc_status, UInt8(0))
    var message = List[UInt8]()
    message.extend(grpc_decode_unary(Span(answer.body)))
    var read = MountResponse.decode(Span(message))
    assert_equal(read.prepare_ms, UInt64(0))
    assert_equal(len(read.prepare_steps), 0)
    return read.path


def _prepare(src: Optional[Source], key: String, mode: Int32 = 1) -> List[UInt8]:
    return PrepareRequest(src.copy(), key, mode, "host-1").encode()


def _source(src: Optional[Source]) -> List[UInt8]:
    return SourceRequest(src.copy()).encode()


def _sweep(agent: String, keep: String) -> List[UInt8]:
    var kept = List[String]()
    if keep.byte_length() > 0:
        kept.append(keep)
    return SweepRequest(agent, kept^, List[KeptAttempt]()).encode()


def _a_tree_is_mounted_under(prefix: String, name: String) raises:
    var key = String()
    var front = _front(name, key)
    assert_equal(_said(_call(front, String(prefix, "Prepare"), _prepare(source("js.1", 0), key))), "0 0")
    assert_equal(_mount_path(_call(front, String(prefix, "Mount"), _source(source("js.1", 0)))), path_of("js.1", 0))
    assert_equal(_said(_call(front, String(prefix, "Release"), _source(source("js.1", 0)))), "0 0")
    assert_equal(
        _said(_call(front, String(prefix, "Mount"), _source(source("js.1", 0)))), "14 the source is not prepared here"
    )


def test_a_client_of_the_tierstore_name_mounts_a_tree() raises:
    """Prepare, Mount and Release under `tierstore.mount.v1`: an empty
    PrepareResponse, the source's directory with no timings, an empty
    ReleaseResponse, and then `not prepared here`. Catches a provider that
    does not serve its own name."""
    _a_tree_is_mounted_under(CURRENT, "front-current")


def test_a_client_of_the_jobscheduler_name_still_mounts_a_tree() raises:
    """The same calls under `jobscheduler.provider.v1` are answered the same.
    Catches an agent of the name before the move left with no provider."""
    _a_tree_is_mounted_under(LEGACY, "front-legacy")


def test_both_names_reach_one_provider() raises:
    """A source prepared by the old name is mounted by the new and one
    prepared by the new is mounted by the old; a Prepare again by the other
    name is the same source. Catches two providers behind the two names."""
    var key = String()
    var front = _front("front-both", key)
    assert_equal(_said(_call(front, String(LEGACY, "Prepare"), _prepare(source("js.1", 0), key))), "0 0")
    assert_equal(_said(_call(front, String(CURRENT, "Prepare"), _prepare(source("js.2", 0), key))), "0 0")
    assert_equal(_mount_path(_call(front, String(CURRENT, "Mount"), _source(source("js.1", 0)))), path_of("js.1", 0))
    assert_equal(_mount_path(_call(front, String(LEGACY, "Mount"), _source(source("js.2", 0)))), path_of("js.2", 0))
    assert_equal(_said(_call(front, String(CURRENT, "Prepare"), _prepare(source("js.1", 0), key))), "0 0")
    assert_equal(front.provider.held(), 2)


def test_the_two_names_answer_the_same_for_the_same_call() raises:
    """Each call sent under both names gets the same answer: a Prepare and
    its repeat OK; another ref FAILED_PRECONDITION naming the first; a ref
    not of a list and no source INVALID_ARGUMENT; READ_WRITE refused; the
    Mount its directory; a Mount of js.9 UNAVAILABLE `not prepared here`; a
    Sweep keeping js.1 none released; a Release and its repeat OK. Catches a
    name whose refusals differ from the other's."""
    var key = String()
    var front = _front("front-same", key)
    var other = String("cas/l/", TreeDigest().hex())
    var calls = List[String]()
    var messages = List[List[UInt8]]()
    var expected = List[String]()
    calls.append("Prepare")
    messages.append(_prepare(source("js.1", 0), key))
    expected.append("0 0")
    calls.append("Prepare")
    messages.append(_prepare(source("js.1", 0), other))
    expected.append(String("9 the source was prepared with another ref, ", key))
    calls.append("Prepare")
    messages.append(_prepare(source("js.1", 0), "cas/l/other"))
    expected.append("3 the ref is not the key of a tree list: cas/l/ and 64 lowercase hex digits")
    calls.append("Prepare")
    messages.append(_prepare(source("js.1", 0), key, 2))
    expected.append("9 tierstore makes read-only trees: the mode must be READ_ONLY")
    calls.append("Prepare")
    messages.append(_prepare(None, key))
    expected.append("3 no source")
    calls.append("Mount")
    messages.append(_source(source("js.1", 0)))
    expected.append(String("0 ", len(MountResponse(path_of("js.1", 0), 0, List[PrepareStep]()).encode())))
    calls.append("Mount")
    messages.append(_source(source("js.9", 0)))
    expected.append("14 the source is not prepared here")
    calls.append("Sweep")
    messages.append(_sweep(AGENT, "js.1"))
    expected.append("0 0")
    calls.append("Release")
    messages.append(_source(source("js.1", 0)))
    expected.append("0 0")
    calls.append("Release")
    messages.append(_source(source("js.1", 0)))
    expected.append("0 0")
    for i in range(len(calls)):
        var current = _said(_call(front, String(CURRENT, calls[i]), messages[i]))
        var legacy = _said(_call(front, String(LEGACY, calls[i]), messages[i]))
        assert_equal(current, expected[i])
        assert_equal(legacy, expected[i])


def test_a_path_of_neither_name_is_unimplemented() raises:
    """A method of neither name, a service that begins like the provider's,
    another version or package, no method, and no slash before it are each
    UNIMPLEMENTED with no message, and do nothing; a Mount by the new name
    after them is `not prepared here`. Catches a path matched by its prefix
    alone, or a call of another service sent to the provider."""
    var key = String()
    var front = _front("front-unimplemented", key)
    var paths = List[String]()
    paths.append("/tierstore.mount.v1.MountProvider/Unmount")
    paths.append("/jobscheduler.provider.v1.MountProvider/Unmount")
    paths.append("/tierstore.mount.v1.MountProviders/Prepare")
    paths.append("/jobscheduler.provider.v1.MountProviders/Prepare")
    paths.append("/jobscheduler.provider.v2.MountProvider/Prepare")
    paths.append("/other.v1.MountProvider/Prepare")
    paths.append("/jobscheduler.provider.v1.MountProvider/")
    paths.append("/jobscheduler.provider.v1.MountProviderPrepare")
    paths.append("/tierstore.mount.v1.MountProvider/prepare")
    paths.append("/tierstore.mount.v1.MountProvider/Prepare/")
    paths.append("tierstore.mount.v1.MountProvider/Prepare")
    for i in range(len(paths)):
        assert_equal(_said(_call(front, paths[i], _prepare(source("js.1", 0), key))), "12 ")
        assert_false(Bool(method_of(paths[i])), paths[i])
    assert_equal(front.provider.held(), 0)
    assert_equal(
        _said(_call(front, String(CURRENT, "Mount"), _source(source("js.1", 0)))), "14 the source is not prepared here"
    )


def test_the_methods_are_the_four_of_the_contract() raises:
    """Prepare, Mount, Release and Sweep are methods, under either name, and
    nothing else is. Catches a method of the contract left out."""
    assert_true(is_method("Prepare"))
    assert_true(is_method("Mount"))
    assert_true(is_method("Release"))
    assert_true(is_method("Sweep"))
    assert_false(is_method("Unmount"))
    assert_equal(method_of(String(LEGACY, "Sweep")).value(), "Sweep")
    assert_equal(method_of(String(CURRENT, "Release")).value(), "Release")


def test_a_sweep_answers_its_count() raises:
    """Two sources mounted; a Sweep of the agent keeping nothing answers
    released 2, and an empty agent is INVALID_ARGUMENT by name. Catches a
    count lost on the way to the agent."""
    var key = String()
    var front = _front("front-sweep", key)
    _ = _call(front, String(CURRENT, "Prepare"), _prepare(source("js.1", 0), key))
    _ = _call(front, String(CURRENT, "Prepare"), _prepare(source("js.2", 0), key))
    _ = _call(front, String(CURRENT, "Mount"), _source(source("js.1", 0)))
    _ = _call(front, String(CURRENT, "Mount"), _source(source("js.2", 0)))
    var answer = _call(front, String(LEGACY, "Sweep"), _sweep(AGENT, ""))
    assert_equal(answer.grpc_status, UInt8(0))
    var message = List[UInt8]()
    message.extend(grpc_decode_unary(Span(answer.body)))
    assert_equal(sweep_released(Span(message)), UInt32(2))
    assert_equal(_said(_call(front, String(CURRENT, "Sweep"), _sweep("", ""))), "3 the agent is 1 to 120 bytes")
    assert_equal(_said(_call(front, String(CURRENT, "Release"), _source(None))), "3 no source")


def test_a_request_that_is_not_one_grpc_message_of_the_contract_is_refused() raises:
    """A content type of JSON is UNIMPLEMENTED `unsupported content-type`,
    and `application/grpc+proto` is served; a body of no frame is INTERNAL; a
    compressed frame is UNIMPLEMENTED; a Prepare whose ref is a varint is
    INTERNAL naming the field, and so is a field 1 of wire type varint in a
    Mount, a Release and a Sweep; nothing more is held. Catches a request read
    from bytes it cannot be, or a refusal of the transport answered as the
    provider's."""
    var key = String()
    var front = _front("front-malformed", key)
    var prepare = _prepare(source("js.1", 0), key)
    assert_equal(
        _said(_call(front, String(CURRENT, "Prepare"), prepare, "application/json")),
        "12 unsupported content-type",
    )
    assert_equal(_said(_call(front, String(CURRENT, "Prepare"), prepare, "application/grpc+proto")), "0 0")
    var empty = front.dispatch_grpc(String(CURRENT, "Mount"), GRPC, GrpcMetadata(), List[UInt8]())
    assert_equal(empty.grpc_status, UInt8(13))
    var compressed = grpc_encode_unary(Span(_source(source("js.1", 0))))
    compressed[0] = 1
    var squeezed = front.dispatch_grpc(String(CURRENT, "Mount"), GRPC, GrpcMetadata(), compressed^)
    assert_equal(squeezed.grpc_status, UInt8(12))
    var bad = List[UInt8]()
    bad.append(0x10)
    bad.append(0x01)
    assert_equal(
        _said(_call(front, String(CURRENT, "Prepare"), bad)),
        "13 the request is not a message of the contract: the field PrepareRequest.ref has wire type 0, not 2",
    )
    var methods = List[String]()
    methods.append("Mount")
    methods.append("Release")
    methods.append("Sweep")
    var first = List[UInt8]()
    first.append(0x08)
    first.append(0x01)
    for i in range(len(methods)):
        var answer = _said(_call(front, String(CURRENT, methods[i]), first))
        assert_true(answer.startswith("13 the request is not a message of the contract: "), answer)
    assert_equal(front.provider.held(), 1)


def test_a_reason_is_percent_encoded_in_its_trailer() raises:
    """With the folder `dossié/`, the refusal of a bad ref names the folder,
    and its `é` is written `%C3%A9` in `grpc-message`, as gRPC writes it; a
    reason of ASCII alone is written as it is. Catches a trailer of raw
    UTF-8, which an HTTP/2 header does not carry."""
    var key = String()
    var front = _front("front-encoded", key, "dossié/")
    var answer = _call(front, String(CURRENT, "Prepare"), _prepare(source("js.1", 0), "cas/l/x"))
    assert_equal(answer.grpc_status, UInt8(3))
    assert_equal(
        answer.grpc_message, "the ref is not the key of a tree list: dossi%C3%A9/l/ and 64 lowercase hex digits"
    )
    var missing = String("dossié/l/", TreeDigest.of("gone".as_bytes()).hex())
    _ = _call(front, String(CURRENT, "Prepare"), _prepare(source("js.2", 0), missing))
    var refused = _call(front, String(CURRENT, "Mount"), _source(source("js.2", 0)))
    assert_equal(refused.grpc_status, UInt8(9))
    assert_equal(
        refused.grpc_message, String("no tree list at dossi%C3%A9/l/", TreeDigest.of("gone".as_bytes()).hex())
    )
    _ = _call(front, String(CURRENT, "Prepare"), _prepare(source("js.3", 0), key))
    assert_equal(_mount_path(_call(front, String(CURRENT, "Mount"), _source(source("js.3", 0)))), path_of("js.3", 0))


def test_the_front_has_no_streams() raises:
    """Every path is a unary call, and a stream is UNIMPLEMENTED. Catches a
    front that answers a stream it does not serve."""
    var key = String()
    var front = _front("front-streams", key)
    assert_equal(front.grpc_stream_kind(String(CURRENT, "Mount")), GRPC_KIND_UNARY)
    var stream = front.dispatch_grpc_stream(
        String(CURRENT, "Mount"), GRPC, GRPC_KIND_UNARY, GrpcMetadata(), List[UInt8]()
    )
    assert_equal(stream.grpc_status, UInt8(12))


def main() raises:
    test_a_client_of_the_tierstore_name_mounts_a_tree()
    test_a_client_of_the_jobscheduler_name_still_mounts_a_tree()
    test_both_names_reach_one_provider()
    test_the_two_names_answer_the_same_for_the_same_call()
    test_a_path_of_neither_name_is_unimplemented()
    test_the_methods_are_the_four_of_the_contract()
    test_a_sweep_answers_its_count()
    test_a_request_that_is_not_one_grpc_message_of_the_contract_is_refused()
    test_a_reason_is_percent_encoded_in_its_trailer()
    test_the_front_has_no_streams()
