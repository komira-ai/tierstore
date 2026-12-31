# =============================================================================
# test_tree_verb.mojo: the command `tierstore tree put` around the put: its
# arguments, the node file it reads, the key it signs with, the warnings and
# the report it prints, and the exit status (crates/tierstore/src/server/
# verbs/tree_tests.rs).
#
# The whole command runs here twice through komira's S3 client on a scripted
# connection, so no socket is opened: once refused 403 at its first request,
# the create of its lock, and once stopped before any request by a bad
# argument. Everything after the store is built runs against the store in
# memory of the other tests.
# =============================================================================

from std.collections import Optional
from std.io import RawFileDescriptor
from std.pathlib import Path
from std.testing import assert_equal, assert_false, assert_true

from http_core.transport.scripted import ScriptedConnector, ScriptedStream
from tierstore_config import HostFacts
from tierstore_config.host import effective_uid

from tierstore_trees.folder_tree import tree_from_folder
from tierstore_trees.memory_store import MemoryStore
from tierstore_trees.seams import (
    CountingDice,
    LinesSpeaker,
    SystemDice,
    SystemSpeaker,
    SystemTicks,
    VirtualTicks,
    little_endian,
)
from tierstore_trees.testing import scratch, write_file
from tierstore_trees.tree_lock import LockKind
from tierstore_trees.tree_put import Put
from tierstore_trees.tree_verb import (
    Limits,
    finish_put,
    loopback,
    parse_ttl,
    passed,
    read_node,
    tree_main,
    tree_main_with,
    utc_seconds,
    warn_limits,
)

comptime MODEL = "crates/tierstore/examples/trees/model"
comptime FOLDER = ".tierstore/"


def _bytes(text: String) -> List[UInt8]:
    var out = List[UInt8]()
    for b in text.as_bytes():
        out.append(b)
    return out^


def _this_host() -> HostFacts:
    """This process as the host: the owner of the files it writes."""
    return HostFacts(euid=effective_uid(), memory_bytes=0)


def _node(dir: String, front: String, folder: String) raises -> String:
    """A cold-tier node file in `dir` whose S3 front is `front`, with the
    content-addressed folder `folder` (none for the default), and its key
    file of mode 0600."""
    var text = String(
        "[[interface]]\n",
        'type = "s3"\n',
        "params = { ",
        front,
        " }\n\n",
        "[server]\n",
        'proxy_id = "tierstore-node-1"\n',
        'bucket = "tier-bucket"\n',
        'access_key_file = "',
        dir,
        '/access.key"\n',
        "\n[local_cache]\n",
        'path = "',
        dir,
        '/cache"\n',
        'budget = "1GiB"\n',
        "\n[cold_store]\n",
        'kind = "s3"\n',
        'bucket = "build-cas"\n',
        'endpoint = "http://127.0.0.1:8333"\n',
        'credentials_file = "',
        dir,
        '/upstream.key"\n',
        "\n[[policy]]\n",
        'prefix = ""\n',
        "cache = true\n",
    )
    if folder.byte_length() > 0:
        text += String('\n[content_addressed]\nprefix = "', folder, '"\n')
    var file = String(dir, "/node.toml")
    write_file(file, _bytes(text), 0o644)
    write_file(String(dir, "/access.key"), _bytes("AKIDTREEPUT\nsecretsecretsecret\n"), 0o600)
    return file^


def _argv(*args: String) -> List[String]:
    var out = List[String]()
    out.append("tierstore")
    out.append("tree")
    for arg in args:
        out.append(String(arg))
    return out^


def _no_connection() raises -> ScriptedConnector:
    return ScriptedConnector.with_stream(ScriptedStream.empty())


def _refused_403() raises -> ScriptedConnector:
    var answer = _bytes(
        "HTTP/1.1 403 Forbidden\r\nContent-Type: application/xml\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    return ScriptedConnector.with_stream(ScriptedStream.from_read_script(answer^))


def _run(argv: List[String]) -> Tuple[Int, List[String], List[String]]:
    """`tree_main_with` of `argv` with no connection: its status, stdout and
    stderr lines."""
    var speaker = LinesSpeaker()
    var code = tree_main_with(argv, _no_connection, _this_host, VirtualTicks(0), CountingDice(1), speaker.copy())
    return (code, speaker.out_lines(), speaker.err_lines())


def test_a_time_to_live_is_a_number_and_a_unit() raises:
    """Seconds, minutes, hours and days; anything else is refused in the
    Rust release's words, the text quoted."""
    assert_equal(parse_ttl("45s"), UInt64(45))
    assert_equal(parse_ttl("30m"), UInt64(1800))
    assert_equal(parse_ttl("2h"), UInt64(7200))
    assert_equal(parse_ttl("7d"), UInt64(604_800))
    var bad = List[String]()
    bad.append("")
    bad.append("7")
    bad.append("d")
    bad.append("7w")
    bad.append("0s")
    bad.append("99999999999999999999d")
    bad.append("18446744073709551615d")
    for text in bad:
        var said = String("parsed")
        try:
            _ = parse_ttl(text)
        except e:
            said = String(e)
        assert_equal(
            said, String('"', text, '" is not a time to live; use a number above 0 and s, m, h or d, as in 7d')
        )
    # A quote, a backslash and control bytes are escaped as Rust's `{:?}`
    # escapes them; other text, `é` among it, stays as it is.
    var odd = String('7"\\\t\n\r', chr(0), chr(27), chr(127), "é")
    var said = String("parsed")
    try:
        _ = parse_ttl(odd)
    except e:
        said = String(e)
    assert_equal(
        said,
        '"7\\"\\\\\\t\\n\\r\\0\\u{1b}\\u{7f}é" is not a time to live; use a number above 0 and s, m, h or d, as in 7d',
    )


def test_the_command_line_is_checked_before_anything_is_read() raises:
    """`--help` prints the usage and exits 0; a bad `--ttl`, a missing folder,
    an unknown flag or verb, a flag given twice or without its value exit 2
    with the usage on stderr; after `--` every argument is a folder; a missing key file
    and a folder that is not there exit 1 naming them; `tree_main` runs the
    same checks on this process."""
    var dir = scratch("verb_args")
    var node = _node(dir, 'addresses = ["127.0.0.1:9300"]', FOLDER)
    var help = _run(_argv("put", "--help"))
    assert_equal(help[0], 0)
    assert_true(help[1][0].startswith("Usage: tierstore tree put"))
    var ttl = _run(_argv("put", "--config", node, "--ttl", "0d", MODEL))
    assert_equal(ttl[0], 2)
    assert_true(ttl[2][0].startswith("error: invalid value '0d' for '--ttl <DURATION>': "), ttl[2][0])
    assert_equal(_run(_argv("put", "--config", node))[0], 2)
    assert_equal(_run(_argv("put", "--config", node, "--fast", MODEL))[0], 2)
    assert_equal(_run(_argv("put", "--config", node, MODEL, MODEL))[0], 2)
    var no_value = _run(_argv("put", "--config"))
    assert_equal(no_value[0], 2)
    assert_equal(no_value[2][0], "error: a value is required for '--config <PATH>' but none was supplied")
    var twice = _run(_argv("put", "--ttl", "1d", "--ttl=2d", MODEL))
    assert_equal(twice[0], 2)
    assert_equal(twice[2][0], "error: the argument '--ttl <DURATION>' cannot be used multiple times")
    var two_keys = _run(_argv("put", "--key-file", "a", "--key-file", "b", MODEL))
    assert_equal(two_keys[2][0], "error: the argument '--key-file <PATH>' cannot be used multiple times")
    assert_equal(_run(_argv("send", MODEL))[0], 2)
    assert_equal(_run(_argv())[0], 2)
    var missing = String(dir, "/no.key")
    var key = _run(_argv("put", "--config", node, "--key-file", missing, MODEL))
    assert_equal(key[0], 1)
    assert_true(key[2][0].startswith(String("tierstore tree put: --key-file ", missing, ": ")), key[2][0])
    assert_equal(len(key[1]), 0)
    var gone = String(dir, "/gone")
    var folder = _run(_argv("put", "--config=" + node, gone))
    assert_equal(folder[0], 1)
    assert_true(folder[2][0].startswith(String("tierstore tree put: ", gone, ": cannot read: ")), folder[2][0])
    # After `--` a folder may start with `-`: here one that is not there.
    var dashed = _run(_argv("put", "--config", node, "--", "-gone"))
    assert_equal(dashed[0], 1)
    assert_true(dashed[2][0].startswith("tierstore tree put: -gone: cannot read: "), dashed[2][0])
    assert_equal(_run(_argv("put", "--config", node, "--", MODEL, MODEL))[0], 2)
    assert_equal(tree_main(_argv("put")), 2)


def test_a_key_that_may_not_write_the_folder_fails_with_403_naming_the_lock() raises:
    """The whole command through komira's S3 client: the create of its lock,
    the first request, is answered 403, so the put exits 1 naming the lock
    key and prints no id."""
    var dir = scratch("verb_403")
    var node = _node(dir, "port = 9300", FOLDER)
    var speaker = LinesSpeaker()
    var code = tree_main_with(
        _argv("put", "--config", node, MODEL), _refused_403, _this_host, VirtualTicks(0), CountingDice(1), speaker.copy()
    )
    assert_equal(code, 1)
    assert_equal(len(speaker.out_lines()), 0)
    var lock = String(FOLDER, "locks/put-00000000000001800000-0000000000000001")
    assert_true(speaker.err_lines()[0].startswith(String("tierstore tree put: ", lock, ": store answered 403")), speaker.err_lines()[0])


def test_a_node_file_gives_its_front_its_folder_and_its_key() raises:
    """The first address of the S3 front, on loopback when it is a wildcard,
    the bucket, the region (us-east-1 when none is set), the key file and the
    folder (`cas/` when none is set); a file that is not there is refused
    naming it."""
    var dir = scratch("verb_node")
    var named = read_node(_node(dir, 'addresses = ["127.0.0.1:9302", "127.0.0.1:9303"]', FOLDER), _this_host())
    assert_equal(named.endpoint, "http://127.0.0.1:9302")
    assert_equal(named.bucket, "tier-bucket")
    assert_equal(named.region, "us-east-1")
    assert_equal(named.key_file, String(dir, "/access.key"))
    assert_equal(named.prefix, FOLDER)
    var wildcard = read_node(_node(dir, "port = 9300", ""), _this_host())
    assert_equal(wildcard.endpoint, "http://127.0.0.1:9300")
    assert_equal(wildcard.prefix, "cas/")
    var gone = String(dir, "/gone.toml")
    var said = String("read")
    try:
        _ = read_node(gone, _this_host())
    except e:
        said = String(e)
    assert_true(gone in said, said)


def test_a_wildcard_front_is_reached_on_loopback() raises:
    """0.0.0.0 is reached at 127.0.0.1 and the IPv6 wildcard at ::1, on the
    same port; any other address is kept."""
    assert_equal(loopback("0.0.0.0:9300"), "127.0.0.1:9300")
    assert_equal(loopback("[0:0:0:0:0:0:0:0]:9300"), "[::1]:9300")
    assert_equal(loopback("192.0.2.1:9300"), "192.0.2.1:9300")
    assert_equal(loopback("[0:0:0:0:0:0:0:1]:9300"), "[0:0:0:0:0:0:0:1]:9300")


def test_a_time_is_said_in_utc_to_the_second() raises:
    """Milliseconds since 1970 as a UTC time, a leap day and the last second
    of a year included."""
    assert_equal(utc_seconds(1_797_661_815_000), "2026-12-19T06:30:15Z")
    assert_equal(utc_seconds(1_797_661_815_999), "2026-12-19T06:30:15Z")
    assert_equal(utc_seconds(1_798_761_599_000), "2026-12-31T23:59:59Z")
    assert_equal(utc_seconds(1_835_395_200_000), "2028-02-29T00:00:00Z")
    assert_equal(utc_seconds(4_107_585_600_000), "2100-03-01T12:00:00Z")


def test_every_limit_of_trees_is_named_when_a_tree_passes_it() raises:
    """With every limit at 1, the small tree passes the four of them, named in
    order; with the defaults it passes none; a put over a limit says so on
    stderr first and still succeeds."""
    var tree = tree_from_folder(MODEL, FOLDER)
    var tight = Limits(1, 1, 1, 1)
    var lines = passed(tree.list, tree.bytes, tight)
    assert_equal(len(lines), 4)
    assert_true(lines[0].startswith("the tree passes the [trees] limit trees.max_entries = 1: "), lines[0])
    assert_true(lines[1].startswith("the tree passes the [trees] limit trees.max_depth = 1: "), lines[1])
    assert_true(lines[2].startswith("the tree passes the [trees] limit trees.max_dir_entries = 1: "), lines[2])
    assert_equal(
        lines[3],
        "the tree passes the [trees] limit trees.max_bytes = 1: its files are 84 bytes; a node that keeps that limit refuses to mount it",
    )
    for i in range(3):
        assert_true(lines[i].endswith("; a node that keeps that limit refuses to mount it"), lines[i])
    assert_equal(len(passed(tree.list, tree.bytes, Limits.defaults())), 0)

    var speaker = LinesSpeaker()
    var put = Put(MemoryStore(), VirtualTicks(0), CountingDice(1), speaker.copy(), FOLDER, LockKind.PUT)
    warn_limits(put.speaker, tree, Limits(1, 4096, 1_000_000, 32 << 30))
    assert_equal(finish_put(put, MODEL, tree, None), 0)
    assert_equal(len(speaker.err_lines()), 2)
    assert_true(speaker.err_lines()[0].startswith("tierstore tree put: warning: the tree passes the [trees] limit trees.max_entries = 1: "))
    assert_equal(len(speaker.out_lines()), 1)


def test_a_put_that_fails_says_why_and_exits_1() raises:
    """A store that refuses every create: the put prints the refusal after its
    name, no id, and exits 1."""
    var tree = tree_from_folder(MODEL, FOLDER)
    var store = MemoryStore()
    store.refuse("CREATE", "", 403)
    var speaker = LinesSpeaker()
    var put = Put(store^, VirtualTicks(0), CountingDice(1), speaker.copy(), FOLDER, LockKind.PUT)
    assert_equal(finish_put(put, MODEL, tree, None), 1)
    assert_equal(len(speaker.out_lines()), 0)
    assert_equal(len(speaker.err_lines()), 1)
    assert_true(speaker.err_lines()[0].startswith(String("tierstore tree put: ", FOLDER, "locks/put-")), speaker.err_lines()[0])


def test_the_systems_clock_dice_and_output_answer() raises:
    """The system's clock reads a time after 1970 and sleeps 0 ms; its dice
    read 8 bytes least significant first, and draw; its output prints each
    line, ended by a line feed, to the descriptor of its kind and nothing to
    the other. Nothing here is timed."""
    var ticks = SystemTicks()
    assert_true(ticks.now_ms() > 0)
    ticks.sleep_ms(0)
    var bytes = List[UInt8]()
    for b in range(1, 10):
        bytes.append(UInt8(b))
    assert_equal(little_endian(Span(bytes)), UInt64(0x0807060504030201))
    bytes[7] = 0xFF
    assert_equal(little_endian(Span(bytes)), UInt64(0xFF07060504030201))
    var dice = SystemDice()
    _ = dice.draw()
    var dir = scratch("system_speaker")
    var out_path = String(dir, "/stdout.txt")
    var err_path = String(dir, "/stderr.txt")
    with open(out_path, "w") as out_file:
        with open(err_path, "w") as err_file:
            var speaker = SystemSpeaker(RawFileDescriptor(out_file), RawFileDescriptor(err_file))
            speaker.print_out("an id")
            speaker.print_err("a report")
            speaker.print_out("another id")
    assert_equal(Path(out_path).read_text(), "an id\nanother id\n")
    assert_equal(Path(err_path).read_text(), "a report\n")


def main() raises:
    test_a_time_to_live_is_a_number_and_a_unit()
    test_the_command_line_is_checked_before_anything_is_read()
    test_a_key_that_may_not_write_the_folder_fails_with_403_naming_the_lock()
    test_a_node_file_gives_its_front_its_folder_and_its_key()
    test_a_wildcard_front_is_reached_on_loopback()
    test_a_time_is_said_in_utc_to_the_second()
    test_every_limit_of_trees_is_named_when_a_tree_passes_it()
    test_a_put_that_fails_says_why_and_exits_1()
    test_the_systems_clock_dice_and_output_answer()
    print("test_tree_verb: PASS")
