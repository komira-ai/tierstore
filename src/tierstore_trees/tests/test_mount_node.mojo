# =============================================================================
# test_mount_node.mojo: `tierstore mount` and `tierstore unmount` as commands:
# the node file they read, their command lines, what they print and their exit
# statuses (the Rust release's crates/tierstore/src/server/verbs/
# mount_node_tests.rs). The service is the real mount provider called in
# process (mount_testing.ProviderCalls), the mounter a fake that keeps its
# binds in a table, the waits never sleep; the node file is a real file the
# real loader reads. The step's named test is here: a mount of an unknown id
# is refused (`test_a_mount_of_an_unknown_id_is_refused`).
# =============================================================================

from std.os import listdir
from std.testing import assert_equal, assert_false, assert_true

from tierstore_config import HostFacts
from tierstore_config.host import effective_uid
from tierstore_trees.mount_node import read_node, source_of
from tierstore_trees.mount_testing import (
    Fake,
    ProviderCalls,
    STEP_STOP,
    Served,
    Steps,
    dir_of,
    lines_text,
    listed,
    mounted_line,
    unknown,
)
from tierstore_trees.mount_verb import mount_main_with, unmount_main_with
from tierstore_trees.seams import LinesSpeaker
from tierstore_trees.testing import write_file

comptime ServedSteps = Steps[ProviderCalls, Fake]


def _this_host() -> HostFacts:
    """This process as the host: the owner of the files it writes."""
    return HostFacts(euid=effective_uid(), memory_bytes=64 * 1024 * 1024 * 1024)


def _bytes(text: String) -> List[UInt8]:
    var out = List[UInt8]()
    for b in text.as_bytes():
        out.append(b)
    return out^


def _node(dir: String, interface: String, rest: String) raises -> String:
    """The file of a cache node in `dir` whose interfaces are an S3 front and
    `interface` (the text of more `[[interface]]` tables), with `rest` added
    at its end; its key files are of mode 0600."""
    var text = String(
        '[[interface]]\ntype = "s3"\nparams = { addresses = ["127.0.0.1:0"] }\n\n',
        interface,
        "[server]\n",
        'proxy_id = "tierstore-node-1"\n',
        'bucket = "build-cas"\n',
        'access_key_file = "', dir, '/access.key"\n',
        "\n[local_cache]\n",
        'path = "', dir, '/cache"\n',
        'budget = "1GiB"\n',
        "\n[cold_store]\n",
        'kind = "s3"\n',
        'bucket = "build-cas"\n',
        'endpoint = "http://127.0.0.1:8333"\n',
        'credentials_file = "', dir, '/upstream.key"\n',
        "\n[[policy]]\n",
        'prefix = ""\n',
        "cache = true\n",
        rest,
    )
    var file = String(dir, "/node.toml")
    write_file(file, _bytes(text), 0o644)
    write_file(String(dir, "/access.key"), _bytes("AKIDMOUNT\nsecretsecretsecret\n"), 0o600)
    write_file(String(dir, "/upstream.key"), _bytes("AKIDUP\nsecretsecretsecret\n"), 0o600)
    return file^


def _provider(dir: String) -> String:
    return String(
        '[[interface]]\ntype = "mount-provider"\nparams = { socket = "', dir, '/p.sock" }\n\n',
        '[[interface]]\ntype = "fs"\n[interface.params]\nmountpoint = "', dir, '/fsmnt"\n',
        'runtime_dir = "', dir, '/run"\nclient_group = "0"\nowner = "0:0"\n\n',
    )


def _argv(*args: String) -> List[String]:
    var out = List[String]()
    out.append("tierstore")
    for arg in args:
        out.append(String(arg))
    return out^


def test_a_node_file_gives_the_socket_the_lease_and_the_folder() raises:
    """The node file's `mount-provider` socket, its `trees.ttl_max` in
    milliseconds and its content-addressed folder are what a mount uses; the
    defaults are a day and `cas/`. Catches a socket, a lease or a folder read
    from the wrong key."""
    var served = Served("node_facts")
    var file = _node(served.root, _provider(served.root), "\n[trees]\nttl = \"30s\"\nttl_max = \"90s\"\n")
    var node = read_node(file, _this_host())
    assert_equal(node.socket, String(served.root, "/p.sock"))
    assert_equal(node.ttl_max_ms, UInt64(90_000))
    assert_equal(node.folder, "cas/")
    assert_equal(node.reference(String("a" * 64)), String("cas/l/", "a" * 64))
    assert_equal(node.digest_of(node.reference(String("a" * 64))).value(), String("a" * 64))
    assert_false(Bool(node.digest_of("cas/l2/" + String("a" * 64))))
    file = _node(served.root, _provider(served.root), "\n[content_addressed]\nprefix = \"trees/\"\n")
    node = read_node(file, _this_host())
    assert_equal(node.ttl_max_ms, UInt64(86_400_000))
    assert_equal(node.folder, "trees/")


def test_a_node_file_without_a_mount_service_or_that_cannot_be_read_is_refused() raises:
    """A node file with no `mount-provider` interface is refused as `no mount
    service: <file> has no mount-provider interface, which a cache node that
    serves trees has`; a file that is not there is `<file>: cannot read: <why>`.
    Catches a mount that guesses a socket, or hides why the file was not
    read."""
    var served = Served("node_none")
    var file = _node(served.root, "", "")
    var said = String()
    try:
        _ = read_node(file, _this_host())
    except e:
        said = String(e)
    assert_equal(
        said,
        String("no mount service: ", file, " has no mount-provider interface, which a cache node that serves trees has"),
    )
    var absent = String(served.root, "/absent.toml")
    try:
        _ = read_node(absent, _this_host())
    except e:
        said = String(e)
    assert_true(said.startswith(String(absent, ": cannot read: ")), said)


def test_a_mount_of_an_unknown_id_is_refused() raises:
    """The step's named test, on the real provider: `tierstore mount <id>
    <path>` of an id the store has no list of exits 1, prints exactly `tierstore
    mount: no tree <id> in this store` on stderr and nothing on stdout (no
    waiting line), binds nothing, leaves the path an empty directory and
    releases its source. Catches the provider's words told to the person, a
    bind made before the tree is placed, or a source left held."""
    var served = Served("node_unknown")
    var file = _node(served.root, _provider(served.root), "")
    var fake = Fake()
    var steps = ServedSteps(served.calls.copy(), fake.copy(), served.at)
    var speaker = LinesSpeaker()
    var code = mount_main_with(
        _argv("mount", "--config", file, unknown(), served.at),
        served.calls.copy(),
        _this_host,
        fake.copy(),
        steps.copy(),
        speaker.copy(),
    )
    assert_equal(code, 1)
    assert_equal(lines_text(speaker.err_lines()), String("tierstore mount: no tree ", unknown(), " in this store"))
    assert_equal(len(speaker.out_lines()), 0)
    assert_equal(len(fake.calls()), 0)
    assert_equal(len(listdir(served.at)), 0)
    assert_false(Bool(served.released(served.at)))
    assert_equal(steps.looks(), 0)


def test_a_mount_that_is_stopped_exits_0_and_an_unmount_removes_it() raises:
    """A mount of the rig's tree binds it, says `mounted`, ends at its stop
    with status 0 having unmounted and released; `tierstore unmount` of a path
    mounted by another process removes the bind, releases the source, says so
    and exits 0, nothing on stdout. Catches a stop that is an error, or an
    unmount that leaves the tree held."""
    var served = Served("node_main")
    var file = _node(served.root, _provider(served.root), "")
    var fake = Fake()
    var steps = ServedSteps(served.calls.copy(), fake.copy(), served.at)
    steps.at(1, STEP_STOP)
    var speaker = LinesSpeaker()
    var code = mount_main_with(
        _argv("mount", "--config", file, served.id, served.at),
        served.calls.copy(),
        _this_host,
        fake.copy(),
        steps.copy(),
        speaker.copy(),
    )
    assert_equal(code, 0)
    assert_equal(
        lines_text(speaker.err_lines()),
        lines_text(listed(mounted_line(served.id, served.at), String("tierstore mount: unmounted ", served.at))),
    )
    assert_equal(len(speaker.out_lines()), 0)
    assert_false(Bool(served.released(served.at)))

    var dir = served.placed(served.at)
    assert_equal(dir, dir_of(served.at))
    fake.mounted_before(dir, served.at)
    speaker = LinesSpeaker()
    code = unmount_main_with(
        _argv("unmount", "--config", file, served.at), served.calls.copy(), _this_host, fake.copy(), speaker.copy()
    )
    assert_equal(code, 0)
    assert_equal(lines_text(speaker.err_lines()), String("tierstore unmount: unmounted ", served.at))
    assert_equal(len(speaker.out_lines()), 0)
    assert_false(Bool(served.released(served.at)))


def test_a_node_file_that_has_no_mount_service_fails_the_command_with_status_1() raises:
    """A command on a node file with no mount service, or one that is not
    there, exits 1 with the refusal on stderr after `tierstore mount: ` (or
    `tierstore unmount: `), nothing on stdout. Catches an exit status that
    differs from the Rust release's (2 is for the command line alone)."""
    var served = Served("node_main_none")
    var file = _node(served.root, "", "")
    var fake = Fake()
    var steps = ServedSteps(served.calls.copy(), fake.copy(), served.at)
    var speaker = LinesSpeaker()
    var code = mount_main_with(
        _argv("mount", "--config", file, served.id, served.at),
        served.calls.copy(),
        _this_host,
        fake.copy(),
        steps.copy(),
        speaker.copy(),
    )
    var why = String(
        "no mount service: ", file, " has no mount-provider interface, which a cache node that serves trees has"
    )
    assert_equal(code, 1)
    assert_equal(lines_text(speaker.err_lines()), String("tierstore mount: ", why))
    speaker = LinesSpeaker()
    code = unmount_main_with(
        _argv("unmount", "--config", file, served.at), served.calls.copy(), _this_host, fake.copy(), speaker.copy()
    )
    assert_equal(code, 1)
    assert_equal(lines_text(speaker.err_lines()), String("tierstore unmount: ", why))
    assert_equal(len(speaker.out_lines()), 0)
    assert_equal(len(served.calls.calls()), 0)


def test_an_unmount_that_fails_exits_1_and_keeps_the_source() raises:
    """An unmount whose bind cannot be removed exits 1 saying `cannot unmount
    <path>: <why>` and keeps the source held. Catches a source released under
    a bind that is still there."""
    var served = Served("node_unmount_busy")
    var file = _node(served.root, _provider(served.root), "")
    var fake = Fake.refusing_unmount("Device or resource busy (os error 16)")
    var dir = served.placed(served.at)
    fake.mounted_before(dir, served.at)
    var speaker = LinesSpeaker()
    var code = unmount_main_with(
        _argv("unmount", "--config", file, served.at), served.calls.copy(), _this_host, fake.copy(), speaker.copy()
    )
    assert_equal(code, 1)
    assert_equal(
        lines_text(speaker.err_lines()),
        String("tierstore unmount: cannot unmount ", served.at, ": Device or resource busy (os error 16)"),
    )
    assert_equal(served.calls.mount(source_of(served.at)), dir)
    assert_equal(len(speaker.out_lines()), 0)


def main() raises:
    test_a_node_file_gives_the_socket_the_lease_and_the_folder()
    test_a_node_file_without_a_mount_service_or_that_cannot_be_read_is_refused()
    test_a_mount_of_an_unknown_id_is_refused()
    test_a_mount_that_is_stopped_exits_0_and_an_unmount_removes_it()
    test_a_node_file_that_has_no_mount_service_fails_the_command_with_status_1()
    test_an_unmount_that_fails_exits_1_and_keeps_the_source()
    print("test_mount_node: PASS")
