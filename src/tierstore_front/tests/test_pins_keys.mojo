# =============================================================================
# test_pins_keys.mojo: a key under `pins/` is an ordinary object.
#
# The front gives `pins/` no meaning of its own: a write of a key under it is
# stored and read back as a write of any other key is, whatever its body.
# Ported from the Rust release's tests (crates/tierstore/src/server/ops/
# pins_keys_tests.rs), through a started front over an in-memory store.
# =============================================================================

from std.testing import assert_equal

from aws_core import Header
from objectstore import SharedInMemoryConditionalStore
from tierstore_front.testing import BUCKET, Client, header, memory_endpoint, served, status_of, body_of

# The SHA-1 of no bytes, in lower-case hex: the pin of a key `pins/sha1/<hex>`.
comptime SHA1_HEX = "da39a3ee5e6b4b0d3255bfef95601890afd80709"
# The SHA-256 of no bytes: a body that names a blob no test here stores.
comptime UNSTORED_SHA256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"


def _uri(key: String) -> String:
    return String("/", BUCKET, "/", key)


def _read(client: Client, key: String) raises -> String:
    """The body the front reads back for `key`, or `<none>`."""
    var got = client.send("GET", _uri(key))
    if status_of(got) != "200 OK":
        return String("<none>")
    return body_of(got)


def test_a_put_under_pins_naming_no_stored_blob_is_stored_and_read_back() raises:
    """A PUT of `pins/sha1/<hex>` whose body names a blob the store does not
    hold is answered 200 and reads back its body, at the top of the bucket
    and under two prefixes. Catches: a front that checks such a key against
    a blob."""
    var mem = SharedInMemoryConditionalStore()
    var front = served("pins-unstored", memory_endpoint(mem))
    var client = Client(front.port)
    var prefixes = String(",ns/shared/,ns/private/principal-1/").split(",")
    for i in range(len(prefixes)):
        var key = String(prefixes[i], "pins/sha1/", SHA1_HEX)
        var reply = client.send("PUT", _uri(key), body=UNSTORED_SHA256)
        assert_equal(status_of(reply), "200 OK", key)
        assert_equal(_read(client, key), UNSTORED_SHA256, key)
    front.stop()


def test_a_key_under_pins_of_any_shape_takes_any_body() raises:
    """A key under `pins/` of any shape (a kind no hash has, a pin that is
    not hex, an upper-case pin, a segment more, no pin at all) takes a body
    of any bytes (empty, a trailing newline, free text). Catches: a front
    that refuses such a key or body by its form."""
    var mem = SharedInMemoryConditionalStore()
    var front = served("pins-shapes", memory_endpoint(mem))
    var client = Client(front.port)
    var keys = List[String]()
    keys.append(String("pins/md5/", SHA1_HEX))
    keys.append(String("pins/sha1/not-hex"))
    keys.append(String("pins/sha1/", SHA1_HEX.upper()))
    keys.append(String("pins/sha1/", SHA1_HEX, "/more"))
    keys.append(String("pins/sha512/"))
    var bodies = List[String]()
    bodies.append(String(""))
    bodies.append(String("a line\n"))
    bodies.append(String("any bytes at all"))
    for i in range(len(keys)):
        var body = bodies[i % len(bodies)]
        var reply = client.send("PUT", _uri(keys[i]), body=body)
        assert_equal(status_of(reply), "200 OK", keys[i])
        assert_equal(_read(client, keys[i]), body, keys[i])
    front.stop()


def _writes(client: Client, key: String, source: String) raises -> String:
    """The status of each write of a run to `key` (a first PUT, the same PUT
    again, a create-only PUT of another body, a PUT with If-Match, a copy
    from `source`, the start of a multipart upload), then the body it reads,
    one to a line."""
    var out = String()
    out += status_of(client.send("PUT", _uri(key), body="first")) + "\n"
    out += status_of(client.send("PUT", _uri(key), body="first")) + "\n"
    out += status_of(client.send("PUT", _uri(key), header("if-none-match", "*"), "second")) + "\n"
    out += status_of(client.send("PUT", _uri(key), header("if-match", '"abc"'), "third")) + "\n"
    out += status_of(client.send("PUT", _uri(key), header("x-amz-copy-source", _uri(source)))) + "\n"
    out += status_of(client.send("POST", _uri(key) + "?uploads")) + "\n"
    out += _read(client, key)
    return out^


def test_a_key_under_pins_is_answered_as_any_other_key() raises:
    """Every write a client could send to `pins/sha1/<hex>` (a repeat, a
    create-only overwrite, If-Match, a copy, a multipart start) is answered
    as the same write to `data/sha1/<hex>`, and leaves the same body; the
    run is the one S3 answers. Catches: a front that sends such a key down a
    path of its own."""
    var mem = SharedInMemoryConditionalStore()
    var front = served("pins-as-any", memory_endpoint(mem))
    var client = Client(front.port)
    var source = String("sources/blob")
    assert_equal(status_of(client.send("PUT", _uri(source), body="copied bytes")), "200 OK")
    var plain = _writes(client, String("data/sha1/", SHA1_HEX), source)
    var pinned = _writes(client, String("pins/sha1/", SHA1_HEX), source)
    assert_equal(pinned, plain)
    assert_equal(
        plain,
        "200 OK\n200 OK\n412 Precondition Failed\n412 Precondition Failed\n200 OK\n200 OK\ncopied bytes",
    )
    front.stop()


def main() raises:
    test_a_put_under_pins_naming_no_stored_blob_is_stored_and_read_back()
    test_a_key_under_pins_of_any_shape_takes_any_body()
    test_a_key_under_pins_is_answered_as_any_other_key()
