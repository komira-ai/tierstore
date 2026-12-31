# =============================================================================
# test_attachments_verb.mojo: the command `tierstore attachments --config
# PATH` (the Rust release's crates/tierstore/src/server/verbs/
# attachments_tests.rs): the control socket it reads from the fs interface of
# the node file, the lines it prints, what it says and exits with when the
# socket cannot be asked, answers an error or answers what it should not, and
# its page of the command reference.
#
# The control socket is a Unix socket under the test's scratch folder, served
# by a thread of the test that answers each connection from a script and
# keeps the request lines it read; nothing waits on a clock. The answers the
# scripts give are the JSON lines the Rust control socket gives for the state
# each test names (crates/tierstore/src/server/treefs/control.rs).
# =============================================================================

from std.pathlib import Path
from std.os import makedirs
from std.testing import assert_equal, assert_false, assert_true

from tierstore_config import HostFacts
from tierstore_config.host import effective_uid
from tierstore_trees.seams import LinesSpeaker
from tierstore_trees.testing import scratch, write_file

from tierstore_fs.attachments_verb import (
    MOST_ANSWER,
    attachments_main,
    attachments_main_with,
    help_page,
)
from tierstore_fs.attachments_verb_testing import answers, serve

comptime REFERENCE = "crates/tierstore/tests/command_reference.md"
comptime ROOT = "704da45d28e77b0205d40810455f478caa92ca0b7d31271b49c0794ae901d899"
comptime NO_FS = 'tierstore attachments: the file has no [[interface]] with type = "fs": there is no file system whose attachments could be listed'
comptime STORED = "tierstore attachments: the control socket "


def _this_host() -> HostFacts:
    """This process as the host: the owner of the files it writes."""
    return HostFacts(euid=effective_uid(), memory_bytes=0)


def _bytes(text: String) -> List[UInt8]:
    var out = List[UInt8]()
    for b in text.as_bytes():
        out.append(b)
    return out^


def _words(text: String) -> List[String]:
    """`tierstore attachments` and the space-separated `text`."""
    var out = List[String]()
    out.append("tierstore")
    out.append("attachments")
    for word in text.split(" "):
        if word.byte_length() > 0:
            out.append(String(word))
    return out^


@fieldwise_init
struct Run(Movable):
    """What the verb did: its exit status and its two streams, line by line."""

    var code: Int
    var out: List[String]
    var err: List[String]


def _run(argv: List[String]) -> Run:
    var speaker = LinesSpeaker()
    var code = attachments_main_with(argv, _this_host, speaker.copy())
    return Run(code, speaker.out_lines(), speaker.err_lines())


# ---- the node file ----------------------------------------------------------


def _node(root: String, socket: String, fs: Bool) raises -> String:
    """A cache node file in the folder `root`, with its key files, whose fs
    interface (when `fs`) names the control socket `socket`; its path."""
    makedirs(String(root, "/cache"), exist_ok=True)
    for key in ["access", "upstream"]:
        write_file(String(root, "/", key, ".key"), _bytes(String("AKIDFIXTURE\nfixture-secret-of-", key, "\n")), 0o600)
    var front = String('[[interface]]\ntype = "s3"\nparams = { addresses = ["127.0.0.1:0"] }\n\n')
    if fs:
        front += String(
            '[[interface]]\ntype = "fs"\n[interface.params]\nmountpoint = "', root, '/mnt"\nruntime_dir = "', root,
            '/run"\ncontrol_socket = "', socket, '"\nclient_group = "0"\nowner = "0:0"\n\n',
        )
    var text = String(
        front,
        "[server]\n",
        'proxy_id = "tierstore-node-1"\n',
        'bucket = "build-cas"\n',
        'access_key_file = "', root, '/access.key"\n',
        "\n[local_cache]\n",
        'path = "', root, '/cache"\n',
        'budget = "1GiB"\n',
        "\n[cold_store]\n",
        'kind = "s3"\n',
        'bucket = "build-cas"\n',
        'endpoint = "http://127.0.0.1:8333"\n',
        'credentials_file = "', root, '/upstream.key"\n',
        "\n[[policy]]\n",
        'prefix = ""\n',
        "cache = true\n",
    )
    var file = String(root, "/node.toml")
    write_file(file, _bytes(text), 0o600)
    return file^


# ---- the control socket's side -----------------------------------------------


def _listing(*runs: String) -> String:
    """The answer of the control socket that holds the tree `ROOT` attached
    for each of `runs`, in the order given."""
    var text = String('{"ok":true,"attachments":[')
    var first = True
    for run in runs:
        if not first:
            text += ","
        first = False
        text += String('{"tree":"', ROOT, '","run":"', run, '"}')
    return String(text, "]}\n")


# ---- tests -------------------------------------------------------------------


def test_attachments_reads_the_control_socket_from_the_fs_interface() raises:
    """With a control socket that the node file names (not the one in the
    runtime directory), nothing attached lists nothing and exits 0; with the
    tree attached for run-b and then run-a the lines are the digest and the
    run, in the order of the runs the socket gives (the answer the Rust
    control socket gives for that state), and the request on the wire is
    `attachments` and a line feed. Catches: a verb that ignores the file's
    control_socket, a request without its line feed, a listing out of order or
    with stdout noise."""
    var root = scratch("attach-list")
    var socket = String(root, "/named.sock")
    var file = _node(root, socket, True)
    var server = serve(socket, answers('{"ok":true,"attachments":[]}\n', _listing("run-a", "run-b")))
    var none = _run(_words(String("--config ", file)))
    assert_equal(none.code, 0)
    assert_equal(len(none.out), 0)
    assert_equal(len(none.err), 0)
    var two = _run(_words(String("--config ", file)))
    assert_equal(two.code, 0)
    assert_equal(len(two.err), 0)
    assert_equal(len(two.out), 2)
    assert_equal(two.out[0], String(ROOT, " run-a"))
    assert_equal(two.out[1], String(ROOT, " run-b"))
    var done = server.join()
    assert_equal(len(done.requests), 2)
    assert_equal(done.requests[0], "attachments\n")
    assert_equal(done.requests[1], "attachments\n")


def test_attachments_refuses_a_file_with_no_fs_interface() raises:
    """A node file that loads but has no fs interface is exit 2, nothing on
    stdout and the one line that names `[[interface]] with type = "fs"`.
    Catches: an empty list that exits 0 for a node with no file system, or a
    socket path made up from a default."""
    var root = scratch("attach-nofs")
    var file = _node(root, String(root, "/none.sock"), False)
    var got = _run(_words(String("--config ", file)))
    assert_equal(got.code, 2)
    assert_equal(len(got.out), 0)
    assert_equal(len(got.err), 1)
    assert_equal(got.err[0], NO_FS)


def test_attachments_of_a_socket_that_does_not_answer_are_an_error() raises:
    """A control socket that is not there, one that answers what is not JSON
    and one that hangs up are each exit 1 with nothing on stdout, and the
    line names the socket's path and that it could not be asked (komira's
    words, checked by their start, not Rust's `No such file or directory (os
    error 2)`). Catches: a failed request that lists nothing and exits 0, or
    an error line that does not name the socket."""
    var root = scratch("attach-nolist")
    var socket = String(root, "/named.sock")
    var file = _node(root, socket, True)
    var absent = _run(_words(String("--config ", file)))
    assert_equal(absent.code, 1)
    assert_equal(len(absent.out), 0)
    assert_equal(len(absent.err), 1)
    assert_true(absent.err[0].startswith(String(STORED, socket, ": unix_connect('", socket, "'): ")), absent.err[0])
    var script = answers("not json\n")
    script.append(None)
    var server = serve(socket, script^)
    var not_json = _run(_words(String("--config ", file)))
    assert_equal(not_json.code, 1)
    assert_equal(len(not_json.out), 0)
    assert_true(not_json.err[0].startswith(String(STORED, socket, ": JsonError")), not_json.err[0])
    var hung_up = _run(_words(String("--config ", file)))
    assert_equal(hung_up.code, 1)
    assert_equal(len(hung_up.out), 0)
    assert_equal(hung_up.err[0], String(STORED, socket, ": the socket hung up before it answered"))
    _ = server.join()


def test_attachments_of_an_answer_that_is_an_error_is_status_one_with_its_error() raises:
    """An answer of `{"ok":false,"error":"unknown request"}` (what the Rust
    control socket answers a request it does not know) is exit 1 with its
    error on stderr and nothing on stdout, and the server read exactly
    `attachments` and a line feed; one with no error says `no reason given`.
    Catches: an error answer taken for an empty list (status 0), or its
    reason lost."""
    var root = scratch("attach-refused")
    var socket = String(root, "/named.sock")
    var file = _node(root, socket, True)
    var server = serve(
        socket, answers('{"ok":false,"error":"unknown request"}\n', '{"ok":false}\n', '{"ok":false,"error":7}\n')
    )
    var named = _run(_words(String("--config ", file)))
    assert_equal(named.code, 1)
    assert_equal(len(named.out), 0)
    assert_equal(len(named.err), 1)
    assert_equal(named.err[0], String(STORED, socket, ": unknown request"))
    var unnamed = _run(_words(String("--config ", file)))
    assert_equal(unnamed.code, 1)
    assert_equal(unnamed.err[0], String(STORED, socket, ": no reason given"))
    var odd = _run(_words(String("--config ", file)))
    assert_equal(odd.code, 1)
    assert_equal(odd.err[0], String(STORED, socket, ": no reason given"))
    var done = server.join()
    assert_equal(done.requests[0], "attachments\n")


def test_attachments_lists_what_an_answer_without_an_ok_or_with_odd_fields_holds() raises:
    """An answer with no `ok` is taken as ok (the Rust verb reads only
    `ok: false` as a refusal); an element with a field that is missing or not a
    string is a line with that field empty; an `attachments` that is not a
    list, and an answer that is not an object, list nothing; an answer with no
    line feed before the hang-up is read whole. Catches: a verb that insists
    on `ok`, that raises on an odd element, or that waits for a line feed that
    never comes."""
    var root = scratch("attach-odd")
    var socket = String(root, "/named.sock")
    var file = _node(root, socket, True)
    var server = serve(
        socket,
        answers(
            '{"attachments":[{"tree":"t1","run":"r1"},{"tree":3,"run":"r2"},{"run":"r3"},{"tree":"t4"},"x"]}\n',
            '{"ok":true,"attachments":"none"}\n',
            "[1,2]\n",
            '{"ok":true,"attachments":[{"tree":"t5","run":"r5"}]}',
        ),
    )
    var listed = _run(_words(String("--config ", file)))
    assert_equal(listed.code, 0)
    assert_equal(len(listed.out), 5)
    assert_equal(listed.out[0], "t1 r1")
    assert_equal(listed.out[1], " r2")
    assert_equal(listed.out[2], " r3")
    assert_equal(listed.out[3], "t4 ")
    assert_equal(listed.out[4], " ")
    for _ in range(2):
        var nothing = _run(_words(String("--config ", file)))
        assert_equal(nothing.code, 0)
        assert_equal(len(nothing.out), 0)
        assert_equal(len(nothing.err), 0)
    var bare = _run(_words(String("--config ", file)))
    assert_equal(bare.code, 0)
    assert_equal(len(bare.out), 1)
    assert_equal(bare.out[0], "t5 r5")
    _ = server.join()


def _padded(length: Int) -> String:
    """A line of JSON of exactly `length` bytes before its line feed, an empty
    list of attachments and a string of padding."""
    var head = String('{"ok":true,"attachments":[],"pad":"')
    var pad = length - head.byte_length() - 2
    return String(head, String("x") * pad, '"}\n')


def test_attachments_answers_of_64_kib_are_read_and_longer_ones_refused() raises:
    """A line of exactly 64 KiB (the most the control socket answers) is
    read and parsed; one byte more is refused with exit 1 and a message that
    names the limit, and nothing is listed. Catches: a cap that cuts the
    longest answer the server gives, or no cap (a peer that sends without
    end holds the verb's memory)."""
    var root = scratch("attach-long")
    var socket = String(root, "/named.sock")
    var file = _node(root, socket, True)
    var server = serve(socket, answers(_padded(MOST_ANSWER), _padded(MOST_ANSWER + 1)))
    var fits = _run(_words(String("--config ", file)))
    assert_equal(fits.code, 0)
    assert_equal(len(fits.out), 0)
    assert_equal(len(fits.err), 0)
    var long = _run(_words(String("--config ", file)))
    assert_equal(long.code, 1)
    assert_equal(len(long.out), 0)
    assert_equal(long.err[0], String(STORED, socket, ": the answer is a line of more than 65536 bytes"))
    _ = server.join()


def test_attachments_of_arguments_or_a_file_that_is_wrong_is_status_two() raises:
    """No `--config` is exit 2 with `--config is needed`; a flag the verb does
    not take, a positional argument, a repeated `--config` and a `--config`
    with no value are clap's usage errors (error line, usage, hint) on stderr,
    exit 2; a file that is not there and a file that is not a node's file are
    exit 2 with the loader's reason, which names the file. Catches: a verb
    that starts without its file, or that takes a wrong argument for a right
    one, or that shows a file's contents."""
    var needed = _run(_words(""))
    assert_equal(needed.code, 2)
    assert_equal(len(needed.out), 0)
    assert_equal(len(needed.err), 1)
    assert_equal(needed.err[0], "tierstore attachments: --config is needed")
    var bogus = _run(_words("--bogus"))
    assert_equal(bogus.code, 2)
    assert_equal(len(bogus.out), 0)
    assert_equal(len(bogus.err), 5)
    assert_equal(bogus.err[0], "error: unexpected argument '--bogus' found")
    assert_equal(bogus.err[1], "")
    assert_equal(bogus.err[2], "Usage: tierstore attachments [OPTIONS]")
    assert_equal(bogus.err[3], "")
    assert_equal(bogus.err[4], "For more information, try '--help'.")
    assert_equal(_run(_words("stray")).err[0], "error: unexpected argument 'stray' found")
    assert_equal(_run(_words("-- --config")).err[0], "error: unexpected argument '--config' found")
    assert_equal(
        _run(_words("--config a --config b")).err[0],
        "error: the argument '--config <CONFIG>' cannot be used multiple times",
    )
    assert_equal(
        _run(_words("--config")).err[0], "error: a value is required for '--config <CONFIG>' but none was supplied"
    )
    assert_equal(
        _run(_words("--config --help")).err[0],
        "error: a value is required for '--config <CONFIG>' but none was supplied",
    )
    assert_equal(_run(_words("--config a --config b")).code, 2)
    var root = scratch("attach-wrong")
    var missing = String(root, "/none.toml")
    for form in [String("--config "), String("--config=")]:
        var gone = _run(_words(String(form, missing)))
        assert_equal(gone.code, 2)
        assert_equal(len(gone.out), 0)
        assert_true(gone.err[0].startswith("tierstore attachments: "), gone.err[0])
        assert_true("none.toml" in gone.err[0], gone.err[0])
    var bad = String(root, "/bad.toml")
    write_file(bad, _bytes(String('[fs]\nowner = "1:2"\n')), 0o600)
    var odd = _run(_words(String("--config ", bad)))
    assert_equal(odd.code, 2)
    assert_equal(len(odd.out), 0)
    assert_true(odd.err[0].startswith("tierstore attachments: "), odd.err[0])
    assert_true("bad.toml" in odd.err[0], odd.err[0])
    assert_false("owner" in odd.err[0] and "1:2" in odd.err[0], odd.err[0])


def _section(text: String, title: String) raises -> String:
    """The text block of the section `## <title>` of the command reference."""
    var heading = String("\n## ", title, "\n\n```text\n")
    var at = text.find(heading).or_else(-1)
    assert_true(at >= 0, String("the command reference has no section ", title))
    var start = at + heading.byte_length()
    var end = text.find("```\n", start).or_else(-1)
    assert_true(end > start, String("the section ", title, " is not closed"))
    return String(text[byte=start:end])


def test_the_verb_help_is_its_page_of_the_command_reference() raises:
    """`--help` and `-h` print, on stdout and exit 0, the section `## tierstore
    attachments` of the command reference byte for byte (the page the build
    writes from the Rust verb's `--help`), also when the file is given or an
    earlier flag is wrong only after it; the system's entry point answers the
    same. Catches: a help text that drifts from the checked-in reference, or
    help on stderr or with a wrong status."""
    var page = _section(Path(REFERENCE).read_text(), "tierstore attachments")
    assert_equal(String(help_page(), "\n"), page)
    for flag in ["--help", "-h", "--config x --help"]:
        var got = _run(_words(String(flag)))
        assert_equal(got.code, 0)
        assert_equal(len(got.err), 0)
        assert_equal(len(got.out), 1)
        assert_equal(String(got.out[0], "\n"), page)
    var bogus_first = _run(_words("--bogus --help"))
    assert_equal(bogus_first.code, 2)
    assert_equal(len(bogus_first.out), 0)
    assert_true("--config" in page and "needed" in page)
    var args = List[String]()
    args.append("tierstore")
    args.append("attachments")
    args.append("--help")
    assert_equal(attachments_main(args), 0)


def main() raises:
    test_attachments_reads_the_control_socket_from_the_fs_interface()
    test_attachments_refuses_a_file_with_no_fs_interface()
    test_attachments_of_a_socket_that_does_not_answer_are_an_error()
    test_attachments_of_an_answer_that_is_an_error_is_status_one_with_its_error()
    test_attachments_lists_what_an_answer_without_an_ok_or_with_odd_fields_holds()
    test_attachments_answers_of_64_kib_are_read_and_longer_ones_refused()
    test_attachments_of_arguments_or_a_file_that_is_wrong_is_status_two()
    test_the_verb_help_is_its_page_of_the_command_reference()
    print("test_attachments_verb: PASS")
