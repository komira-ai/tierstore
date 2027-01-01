# =============================================================================
# test_mount_verb.mojo: the verbs `tierstore mount` and `tierstore unmount`
# against the real mount provider, called in process through its gRPC front
# (mount_testing.ProviderCalls: each call encoded with provider_wire, dispatched
# into `dispatch_grpc`, its answer and status decoded), with a fake mounter
# that keeps its binds in a table and waits that never sleep and run what a
# test asks at their n-th look at the path. It ports the tests of the Rust
# release's crates/tierstore/src/server/verbs/mount_tests.rs: the source of a
# path, each refusal by its exact words, the renewal and what follows one not
# answered with the directory, a bind refused, a stop, an unmount from another
# shell. The step's named test is here: a mount of an id the store has no list
# of is refused (`test_an_unknown_id_is_no_tree_in_this_store_and_leaves_nothing`).
# =============================================================================

from std.os import listdir
from std.os import makedirs
from std.testing import assert_equal, assert_false, assert_true

from libc.at_calls import at_cwd, fchmodat, symlinkat
from tierstore_trees.mount_args import parse_mount
from tierstore_trees.mount_waits import SystemWaits
from tierstore_trees.mount_node import absolute, refusal, source_of
from tierstore_trees.mount_testing import (
    Fake,
    ProviderCalls,
    STEP_NOT_PREPARED,
    STEP_RELEASE,
    STEP_STOP,
    STEP_UNMOUNT,
    Served,
    Steps,
    dir_of,
    lines_text,
    listed,
    mounted_line,
    mounting,
    unknown,
)
from tierstore_config import HostFacts
from tierstore_config.host import effective_uid
from tierstore_trees.mount_testing import ScriptedCalls
from tierstore_trees.mount_verb import mount_main_with, unmount, unmount_main_with
from tierstore_trees.seams import LinesSpeaker
from tierstore_trees.testing import scratch

comptime HOUR_MS: UInt64 = 3_600_000
comptime THIRD_OF_TWO_LOOKS: UInt64 = 30_000
"""A `trees.ttl_max` of 30 s: a third of it is two looks (of 5 s) at the path."""
comptime THIRD_OF_ONE_LOOK: UInt64 = 15_000
"""A `trees.ttl_max` of 15 s: a third of it is one look at the path."""

comptime ServedSteps = Steps[ProviderCalls, Fake]


def _steps(served: Served, fake: Fake, at: String) -> ServedSteps:
    return ServedSteps(served.calls.copy(), fake.copy(), at)


def _held(path: String) -> String:
    return String("tierstore mount: ", path)


def test_the_source_of_a_path_is_tierstore_mount_and_the_hash_of_the_absolute_path() raises:
    """The source of an absolute path is the agent `tierstore-mount`, the run
    `path.` and the first 32 hex digits of the SHA-256 of its bytes (a value
    taken from an independent SHA-256), index 0, attempt 0; the same path
    written relative, with a `.`, with a slash at its end or through a link in
    its parent is the same absolute path and source; another path is another
    source; `/` and an unresolvable parent are refused in the Rust release's
    words. Catches a source that differs from the Rust release's (a mount
    that `unmount` of the Rust release cannot release), or a path spelling
    that gives another source."""
    var wanted = source_of("/mnt/model")
    assert_equal(wanted.agent, "tierstore-mount")
    assert_equal(wanted.run, "path.971d9754c3491a138ca59e6d9c7f49bb")
    assert_equal(wanted.index, UInt32(0))
    assert_equal(wanted.attempt, UInt64(0))
    assert_equal(source_of("/srv/models/tree").run, "path.2ca6aafe5a234c5378a4f100cfa9e045")

    var root = scratch("mount_source")
    makedirs(String(root, "/mnt"), exist_ok=True)
    var path = absolute(String(root, "/mnt"))
    var real = String(path[byte = 0 : path.byte_length() - 4])
    symlinkat(real, at_cwd(), String(real, "/link"))
    var source = source_of(path)
    var spellings = List[String]()
    spellings.append(String(real, "/mnt/"))
    spellings.append(String(real, "/./mnt"))
    spellings.append(String(real, "/mnt/."))
    spellings.append(String(real, "/link/mnt"))
    spellings.append(String(real, "//mnt"))
    for written in spellings:
        assert_equal(absolute(written), path, written)
        assert_true(source_of(absolute(written)) == source, written)
    assert_false(source_of(String(real, "/other")) == source)

    var said = String()
    try:
        _ = absolute("/")
    except e:
        said = String(e)
    assert_equal(said, "/ names no directory")
    var missing = String(real, "/no/such/mnt")
    try:
        _ = absolute(missing)
    except e:
        said = String(e)
    assert_equal(said, String(missing, ": No such file or directory (os error 2)"))
    try:
        _ = absolute(String(real, "/.."))
    except e:
        said = String(e)
    assert_equal(said, String(real, "/.. names no directory"))


def test_a_relative_path_is_taken_from_the_working_directory() raises:
    """A relative path is made absolute against the working directory, the
    directory's links resolved. Catches a relative path taken from the root,
    or kept relative (a source that depends on where the verb was run)."""
    var name = "a-name-the-directory-does-not-hold"
    var from_here = absolute(name)
    var from_cwd = absolute(String(scratch("mount_relative"), "/", name))
    assert_true(from_here.startswith("/"))
    assert_true(from_here.endswith(String("/", name)))
    # The same name under the same directory, reached by its absolute path.
    var parent = String(from_here[byte = 0 : from_here.byte_length() - name.byte_length() - 1])
    assert_equal(absolute(String(parent, "/", name)), from_here)
    assert_true(from_cwd.endswith(String("/", name)))


def test_a_refusal_is_told_as_no_tree_expired_or_refused_with_the_reason() raises:
    """A tree the store has no list of is `no tree <id> in this store`, an
    expired tree is told as the provider says it, and any other refusal is
    `tree <id> is refused: <reason>`. Catches a refusal told in the provider's
    words (a person told `no tree list at cas/l/<id>`)."""
    var id = unknown()
    assert_equal(refusal(id, String("no tree list at cas/l/", id)), String("no tree ", id, " in this store"))
    assert_equal(refusal(id, String("tree ", id, " has expired")), String("tree ", id, " has expired"))
    assert_equal(
        refusal(id, "the tree is refused: too deep"), String("tree ", id, " is refused: the tree is refused: too deep")
    )


def test_a_mount_binds_the_tree_and_a_stop_unmounts_and_releases() raises:
    """A mount places the tree, binds the directory the provider answers at
    the path, says so, and at a stop removes the bind, releases the source and
    says that too. Catches a bind of another directory, a bind left at the
    stop, or a source left held."""
    var served = Served("mount_stop")
    var at = served.at
    var fake = Fake()
    var steps = _steps(served, fake, at)
    steps.at(2, STEP_STOP)
    var said = mounting(served.node(HOUR_MS), served.id, at, served.calls, fake, steps)
    assert_false(Bool(said.done))
    assert_equal(lines_text(fake.calls()), lines_text(listed(String("Bind ", dir_of(at), " ", at), String("Unmount ", at))))
    assert_equal(
        lines_text(said.err), lines_text(listed(mounted_line(served.id, at), String("tierstore mount: unmounted ", at)))
    )
    assert_false(Bool(served.released(at)))


def test_a_renewal_answered_with_the_directory_keeps_the_bind() raises:
    """Renewals answered with the directory the bind shows leave the bind as it
    is, to the stop: with a third of `trees.ttl_max` two looks long, the
    renewals are after the second and the fourth look, the stop at the fifth.
    Catches a bind removed and made again at each renewal, or a renewal that
    is never asked."""
    var served = Served("mount_renew")
    var at = served.at
    var fake = Fake()
    var steps = _steps(served, fake, at)
    steps.at(5, STEP_STOP)
    var said = mounting(served.node(THIRD_OF_TWO_LOOKS), served.id, at, served.calls, fake, steps)
    assert_false(Bool(said.done))
    assert_equal(len(fake.calls()), 2)
    assert_equal(steps.looks(), 5)
    assert_equal(
        lines_text(served.calls.calls()),
        lines_text(listed("Prepare", "Prepare", "Mount", "Mount", "Mount", "Release")),
    )
    assert_false(Bool(served.released(at)))


def test_a_renewal_not_answered_with_the_directory_unmounts_places_again_and_binds_again() raises:
    """The renewal is asked after every third of `trees.ttl_max` (not before);
    one not answered with the directory (the source was released behind the
    mount's back, as a lease that ended would leave it) removes the bind, says
    so, places the tree again and binds it again, and the mount goes on until
    its stop. Catches a bind left pointing at a placement that is gone, a
    renewal asked early, or a placement again that is not bound again."""
    var served = Served("mount_again")
    var at = served.at
    var fake = Fake()
    var steps = _steps(served, fake, at)
    steps.at(1, STEP_RELEASE)
    # A third of `trees.ttl_max` is two looks: at the second look no renewal has placed it again.
    steps.at(2, STEP_NOT_PREPARED)
    steps.at(3, STEP_STOP)
    var said = mounting(served.node(THIRD_OF_TWO_LOOKS), served.id, at, served.calls, fake, steps)
    assert_false(Bool(said.done))
    var dir = dir_of(at)
    assert_equal(
        lines_text(fake.calls()),
        lines_text(
            listed(
                String("Bind ", dir, " ", at),
                String("Unmount ", at),
                String("Bind ", dir, " ", at),
                String("Unmount ", at),
            )
        ),
    )
    assert_equal(lines_text(steps.notes()), "14 the source is not prepared here")
    var socket = served.calls.socket()
    assert_equal(
        lines_text(said.err),
        lines_text(
            listed(
                mounted_line(served.id, at),
                String(
                    "tierstore mount: the renewal of ", at, " was answered the mount service at ", socket,
                    " answered Unavailable: the source is not prepared here; mounting it again",
                ),
                String("tierstore mount: unmounted ", at),
            )
        ),
    )
    assert_false(Bool(served.released(at)))


def test_an_unknown_id_is_no_tree_in_this_store_and_leaves_nothing() raises:
    """The step's test: a mount of an id the store has no list of, against the
    real provider, fails with exactly `no tree <id> in this store`, says
    nothing else on stderr, asks the mounter for nothing (no bind), leaves the
    path as it was (an empty directory), and releases the source. Catches the
    provider's words (`no tree list at cas/l/<id>`) told to the person, a bind
    made before the tree is placed, or a source left held after the refusal."""
    var served = Served("mount_unknown")
    var at = served.at
    var fake = Fake()
    var steps = _steps(served, fake, at)
    var said = mounting(served.node(HOUR_MS), unknown(), at, served.calls, fake, steps)
    assert_equal(said.done.value(), String("no tree ", unknown(), " in this store"))
    assert_equal(len(said.err), 0)
    assert_equal(len(fake.calls()), 0)
    assert_equal(len(listdir(at)), 0)
    assert_false(Bool(served.released(at)))
    assert_equal(
        lines_text(served.calls.calls()), lines_text(listed("Prepare", "Prepare", "Mount", "Release", "Mount"))
    )


def test_another_refusal_is_tree_refused_with_the_reason() raises:
    """A refusal of the tree other than a missing one is `tree <id> is
    refused:` and the provider's reason, and releases the source: here a
    sidecar that is not a manifest. Catches a refusal told as a missing tree
    or one that leaves the source held."""
    var served = Served("mount_refused")
    var at = served.at
    var id = String("1" * 64)
    served.calls.plant(String("cas/l2/", id), _bytes("not a manifest"))
    var fake = Fake()
    var steps = _steps(served, fake, at)
    var said = mounting(served.node(HOUR_MS), id, at, served.calls, fake, steps)
    var why = said.done.value()
    var wanted = String("tree ", id, " is refused: the L2 sidecar cas/l2/", id, " is refused: ")
    assert_true(why.startswith(wanted), why)
    assert_equal(len(fake.calls()), 0)
    assert_false(Bool(served.released(at)))


def test_a_mount_at_a_path_holding_a_tree_is_refused_naming_it() raises:
    """A mount at a path whose source holds another tree is refused, naming
    that tree, and releases nothing; a mount at a path that is a mount already
    is refused the same way, naming the tree asked for, and releases nothing
    either. Catches a second mount that takes over or releases a running
    mount's tree."""
    var served = Served("mount_occupied")
    var at = served.at
    var other = String("2" * 64)
    var source = source_of(at)
    var other_key = String("cas/l/", other)
    served.calls.prepare(source, other_key)
    var fake = Fake()
    var steps = _steps(served, fake, at)
    var said = mounting(served.node(HOUR_MS), served.id, at, served.calls, fake, steps)
    assert_equal(said.done.value(), String(at, " has tree ", other, " mounted; unmount it first"))
    # Still the other tree's: a `Prepare` of its ref is taken.
    served.calls.prepare(source, other_key)
    served.calls.release(source)

    var first = served.placed(at)
    fake.mounted_before(first, at)
    said = mounting(served.node(HOUR_MS), served.id, at, served.calls, fake, steps)
    assert_equal(said.done.value(), String(at, " has tree ", served.id, " mounted; unmount it first"))
    assert_equal(served.calls.mount(source), first)
    assert_equal(len(fake.calls()), 0)


def test_a_path_that_is_not_an_empty_directory_is_refused() raises:
    """A path that does not exist, a file, a link to a directory and a path
    below a file are each refused naming the path, asking the service
    nothing; a directory that is not empty is refused and the source released.
    Catches a bind at a path that is not an empty directory, or a service
    asked about a path that can never be mounted."""
    var served = Served("mount_path")
    var node = served.node(HOUR_MS)
    var fake = Fake()
    var missing = served.path("missing")
    var steps = _steps(served, fake, missing)
    var said = mounting(node, served.id, missing, served.calls, fake, steps)
    assert_equal(said.done.value(), String(missing, " does not exist"))
    var file = served.path("file")
    with open(file, "w") as f:
        f.write("x")
    said = mounting(node, served.id, file, served.calls, fake, steps)
    assert_equal(said.done.value(), String(file, " is not a directory"))
    var link = served.path("link")
    symlinkat(served.at, at_cwd(), link)
    said = mounting(node, served.id, link, served.calls, fake, steps)
    assert_equal(said.done.value(), String(link, " is a link; name the directory it links to"))
    var below = String(file, "/inner")
    said = mounting(node, served.id, below, served.calls, fake, steps)
    assert_equal(said.done.value(), String(below, ": Not a directory (os error 20)"))
    assert_equal(len(served.calls.calls()), 0)

    var at = served.at
    with open(String(at, "/held"), "w") as f:
        f.write("x")
    _ = served.placed(at)
    said = mounting(node, served.id, at, served.calls, fake, _steps(served, fake, at))
    assert_equal(said.done.value(), String(at, " is not an empty directory"))
    assert_equal(len(fake.calls()), 0)
    assert_false(Bool(served.released(at)))


def test_a_directory_that_cannot_be_read_is_refused_and_the_source_released() raises:
    """A directory whose entries cannot be read is refused naming the path and
    the source released. A user who reads a directory of mode 000 anyway (root)
    cannot see this refusal, so there the test says so and skips. Catches a
    directory taken as empty because it could not be read."""
    var served = Served("mount_unreadable")
    var at = served.at
    fchmodat(at_cwd(), at, 0)
    var readable = True
    try:
        _ = listdir(at)
    except:
        readable = False
    if readable:
        fchmodat(at_cwd(), at, 0o755)
        print("skipped: this user reads a directory of mode 000, so it is never refused")
        return
    _ = served.placed(at)
    var fake = Fake()
    var steps = _steps(served, fake, at)
    steps.at(1, STEP_STOP)
    var said = mounting(served.node(HOUR_MS), served.id, at, served.calls, fake, steps)
    fchmodat(at_cwd(), at, 0o755)
    assert_true(said.done.value().startswith(String(at, ": ")), said.done.value())
    assert_equal(len(fake.calls()), 0)
    assert_false(Bool(served.released(at)))


def test_a_mount_table_that_cannot_be_read_ends_the_mount() raises:
    """A mount table that cannot be read ends the mount with the system's
    error: before anything is prepared, nothing is taken; at a look at the
    path, and after a renewal that failed, the bind is removed and the source
    released. Catches a mount that goes on blind, or that leaves its bind or
    its source behind."""
    var served = Served("mount_table")
    var at = served.at
    var node = served.node(THIRD_OF_ONE_LOOK)
    var unreadable = String("cannot read the mount table: Input/output error (os error 5)")
    var mounted = listed(String("Bind ", dir_of(at), " ", at), String("Unmount ", at))
    # Looks at the table: before the mount, at the first look at the path, after the renewal.
    for look in range(1, 4):
        var fake = Fake.unreadable_at(look)
        var steps = _steps(served, fake, at)
        steps.at(1, STEP_RELEASE)
        var said = mounting(node, served.id, at, served.calls, fake, steps)
        assert_equal(said.done.value(), unreadable, String("look ", look))
        if look == 1:
            assert_equal(len(fake.calls()), 0)
        else:
            assert_equal(lines_text(fake.calls()), lines_text(mounted), String("look ", look))
        assert_false(Bool(served.released(at)), String("look ", look))


def test_a_bind_that_fails_releases_the_source() raises:
    """A bind the system refuses releases the source and says `cannot mount at
    <path>` with the system's error. Catches a source left held after a
    refused bind, or the error told without the path."""
    var served = Served("mount_bind")
    var at = served.at
    var fake = Fake.refusing("Operation not permitted (os error 1)")
    var steps = _steps(served, fake, at)
    var said = mounting(served.node(HOUR_MS), served.id, at, served.calls, fake, steps)
    assert_equal(said.done.value(), String("cannot mount at ", at, ": Operation not permitted (os error 1)"))
    assert_equal(len(said.err), 0)
    assert_false(Bool(served.released(at)))


def test_an_unmount_from_another_shell_ends_the_mount() raises:
    """`tierstore unmount` from another shell ends a mount: at its next look
    the path is no longer mounted, and the mount releases the source, says so
    and ends without binding again. Catches a mount that holds its tree with
    nothing at its path."""
    var served = Served("mount_elsewhere")
    var at = served.at
    var fake = Fake()
    var steps = _steps(served, fake, at)
    steps.at(1, STEP_UNMOUNT)
    var said = mounting(served.node(HOUR_MS), served.id, at, served.calls, fake, steps)
    assert_false(Bool(said.done))
    assert_equal(len(fake.calls()), 2)
    assert_equal(
        lines_text(said.err),
        lines_text(
            listed(mounted_line(served.id, at), String("tierstore mount: ", at, " was unmounted; the tree is released"))
        ),
    )
    assert_false(Bool(served.released(at)))


def test_a_bind_that_cannot_be_removed_keeps_the_source() raises:
    """A bind that cannot be removed, at the stop or after a failure, keeps the
    source (the path never shows a placement that is gone), fails and says how
    to finish it, after the failure when there is one. Catches a source
    released under a bind that is still there."""
    var served = Served("mount_stuck")
    var at = served.at
    var busy = String("Device or resource busy (os error 16)")
    var fake = Fake.refusing_unmount(busy)
    var steps = _steps(served, fake, at)
    steps.at(1, STEP_STOP)
    var node = served.node(HOUR_MS)
    var said = mounting(node, served.id, at, served.calls, fake, steps)
    var finish = String("the tree is kept until `tierstore unmount ", at, "` releases it")
    assert_equal(said.done.value(), String("cannot unmount ", at, ": ", busy, "; ", finish))
    assert_equal(served.calls.mount(source_of(at)), dir_of(at))
    served.calls.release(source_of(at))

    # A mount ended by a failure (here the mount table, unreadable at the first
    # look at the path) whose bind cannot be removed either says both, the
    # failure first, and keeps the source.
    var again = Fake.refusing_unmount(busy)
    again._mounts[].unreadable_at = 2
    said = mounting(node, served.id, at, served.calls, again, _steps(served, again, at))
    assert_equal(
        said.done.value(),
        String(
            "cannot read the mount table: Input/output error (os error 5); cannot unmount ", at, ": ", busy, "; ", finish
        ),
    )
    assert_equal(served.calls.mount(source_of(at)), dir_of(at))
    served.calls.release(source_of(at))


def test_a_renewal_failed_by_an_unmount_from_another_shell_ends_the_mount() raises:
    """A renewal that failed because another shell unmounted the path and
    released the source while it was asked ends the mount as that unmount,
    successfully, and neither unmounts nor binds again. Catches a mount that
    answers an unmount from another shell by placing its tree again."""
    var served = Served("mount_raced")
    var at = served.at
    # Looks at the table: before the mount, at the first look, after the renewal.
    var fake = Fake.gone_at(3)
    var steps = _steps(served, fake, at)
    steps.at(1, STEP_RELEASE)
    var said = mounting(served.node(THIRD_OF_ONE_LOOK), served.id, at, served.calls, fake, steps)
    assert_false(Bool(said.done))
    assert_equal(lines_text(fake.calls()), String("Bind ", dir_of(at), " ", at))
    assert_equal(
        lines_text(said.err),
        lines_text(
            listed(mounted_line(served.id, at), String("tierstore mount: ", at, " was unmounted; the tree is released"))
        ),
    )
    assert_false(Bool(served.released(at)))


def test_a_stop_before_the_mount_releases_the_source() raises:
    """A stop given before the tree is placed (here, before the mount starts)
    releases the source and says so, with no bind and no `Prepare`. Catches a
    stop that waits for the tree to be placed, or one that leaves the source
    held."""
    var served = Served("mount_early_stop")
    var at = served.at
    var fake = Fake()
    var steps = _steps(served, fake, at)
    steps.stop_now()
    var said = mounting(served.node(HOUR_MS), served.id, at, served.calls, fake, steps)
    assert_false(Bool(said.done))
    assert_equal(
        lines_text(said.err),
        String("tierstore mount: stopped before ", at, " was mounted; the tree is released"),
    )
    assert_equal(len(fake.calls()), 0)
    assert_equal(lines_text(served.calls.calls()), "Release", "the source is released, and nothing was prepared")
    assert_false(Bool(served.released(at)))


def test_unmount_removes_the_mount_and_succeeds_when_the_source_is_released() raises:
    """`tierstore unmount` removes the mount at the path and releases its
    source, and succeeds on a path whose source is released already and that
    is not mounted. Catches an unmount that fails for a tree released before,
    or one that leaves the source held."""
    var served = Served("mount_unmount")
    var at = served.at
    var fake = Fake()
    var dir = served.placed(at)
    fake.mounted_before(dir, at)
    var speaker = LinesSpeaker()
    unmount(at, served.calls.copy(), fake.copy(), speaker.copy())
    assert_equal(lines_text(fake.calls()), String("Unmount ", at))
    assert_false(Bool(served.released(at)))
    unmount(at, served.calls.copy(), fake.copy(), speaker.copy())
    var line = String("tierstore unmount: unmounted ", at)
    assert_equal(lines_text(speaker.err_lines()), lines_text(listed(line, line)))
    assert_equal(len(speaker.out_lines()), 0)

comptime REFERENCE = "crates/tierstore/tests/command_reference.md"


def _section(title: String) raises -> String:
    """The `text` block of the section `## <title>` of the command reference,
    a line each with its newline."""
    var text = String()
    with open(REFERENCE, "r") as file:
        text = file.read()
    var block = String()
    var state = 0  # 0 looking for the title, 1 for the fence, 2 inside
    for line in text.split("\n"):
        if state == 0:
            if line == String("## ", title):
                state = 1
        elif state == 1:
            if line == "```text":
                state = 2
        else:
            if line == "```":
                return block^
            block += String(line, "\n")
    raise Error(String("no section `", title, "` with a text block in ", REFERENCE))


def _bytes(text: String) -> List[UInt8]:
    var out = List[UInt8]()
    for b in text.as_bytes():
        out.append(b)
    return out^


def _this_host() -> HostFacts:
    return HostFacts(euid=effective_uid(), memory_bytes=0)


def _words(*args: String) -> List[String]:
    var out = List[String]()
    out.append("tierstore")
    for arg in args:
        out.append(String(arg))
    return out^


struct _Ran(Movable):
    var code: Int
    var out: String
    var err: String

    def __init__(out self, code: Int, var out_text: String, var err_text: String):
        self.code = code
        self.out = out_text^
        self.err = err_text^


def _run(argv: List[String], unmounting: Bool) raises -> _Ran:
    """The command of `argv` on a scripted service that is never asked: its
    status, stdout and stderr, each a line with its newline."""
    var calls = ScriptedCalls("/unused/p.sock")
    var fake = Fake()
    var speaker = LinesSpeaker()
    var code: Int
    if unmounting:
        code = unmount_main_with(argv, calls.copy(), _this_host, fake.copy(), speaker.copy())
    else:
        var steps = Steps[ScriptedCalls, Fake](calls.copy(), fake.copy(), "/unused")
        code = mount_main_with(argv, calls.copy(), _this_host, fake.copy(), steps^, speaker.copy())
    var out = String()
    for line in speaker.out_lines():
        out += String(line, "\n")
    var err = String()
    for line in speaker.err_lines():
        err += String(line, "\n")
    assert_equal(len(calls.calls()), 0)
    return _Ran(code, out^, err^)


def test_the_help_of_each_verb_is_its_section_of_the_reference() raises:
    """`tierstore mount --help` and `tierstore unmount --help` print, byte for
    byte, the block of their section of the command reference on stdout,
    exit 0, nothing on stderr (`-h` the same). Catches a help that drifts from
    the page the site publishes."""
    for spelling in listed("--help", "-h"):
        var mount_ran = _run(_words("mount", spelling), False)
        assert_equal(mount_ran.code, 0)
        assert_equal(mount_ran.err, "")
        assert_equal(mount_ran.out, _section("tierstore mount"))
        var unmount_ran = _run(_words("unmount", spelling), True)
        assert_equal(unmount_ran.code, 0)
        assert_equal(unmount_ran.err, "")
        assert_equal(unmount_ran.out, _section("tierstore unmount"))
    assert_true(_section("tierstore mount").byte_length() > 0)


def test_a_command_line_that_is_wrong_is_refused_with_status_2_in_clap_s_form() raises:
    """A missing argument, an unknown option, a third argument, a missing
    value of `--config`, a repeated `--config` and a `<ID>` that is not 64
    lower-case hex digits each exit 2 with clap's error and usage on stderr,
    nothing on stdout, and the service is never asked; the bad id says `not a
    tree id: <text>`. Catches a bad command line that reaches the service or
    exits 1."""
    var more = "For more information, try '--help'.\n"
    var usage = "Usage: tierstore mount [OPTIONS] <ID> <PATH>\n\n"
    var ran = _run(_words("mount"), False)
    assert_equal(ran.code, 2)
    assert_equal(ran.out, "")
    assert_equal(
        ran.err,
        String(
            "error: the following required arguments were not provided:\n  <ID>\n  <PATH>\n\n",
            "Usage: tierstore mount <ID> <PATH>\n\n",
            more,
        ),
    )
    ran = _run(_words("unmount"), True)
    assert_equal(ran.code, 2)
    assert_equal(
        ran.err,
        String(
            "error: the following required arguments were not provided:\n  <PATH>\n\n",
            "Usage: tierstore unmount <PATH>\n\n",
            more,
        ),
    )
    ran = _run(_words("mount", "--bogus", "a", "b"), False)
    assert_equal(ran.code, 2)
    assert_true(ran.err.startswith("error: unexpected argument '--bogus' found\n"), ran.err)
    assert_true(ran.err.endswith(String("\n", usage, more)), ran.err)
    ran = _run(_words("mount", unknown(), "/a", "/b"), False)
    assert_equal(ran.code, 2)
    assert_true(ran.err.startswith("error: unexpected argument '/b' found\n"), ran.err)
    ran = _run(_words("mount", "--config"), False)
    assert_equal(ran.code, 2)
    assert_true(ran.err.startswith("error: a value is required for '--config <PATH>' but none was supplied\n"), ran.err)
    ran = _run(_words("mount", "--config", "/a", "--config", "/b", unknown(), "/c"), False)
    assert_equal(ran.code, 2)
    assert_true(ran.err.startswith("error: the argument '--config <PATH>' cannot be used multiple times\n"), ran.err)
    ran = _run(_words("mount", "NOT-HEX", "/c"), False)
    assert_equal(ran.code, 2)
    assert_equal(
        ran.err,
        String("error: invalid value 'NOT-HEX' for '<ID>': not a tree id: NOT-HEX\n\n", more),
    )
    assert_equal(ran.out, "")
    ran = _run(_words("mount", String("A" * 64), "/c"), False)
    assert_equal(ran.code, 2)
    assert_true(ran.err.startswith("error: invalid value 'AAAA"), ran.err)


def test_a_config_given_with_an_equals_sign_and_a_path_after_two_dashes_are_read() raises:
    """`--config=<PATH>` is the option and its value, and what follows `--` is
    an argument whatever it starts with: the id, then a path that begins
    with a dash. Catches an option text taken for the path, or a path that
    starts with a dash refused as an option."""
    var id = String("ab") * 32
    var argv = List[String]()
    argv.append("tierstore")
    argv.append("mount")
    argv.append("--config=node.toml")
    argv.append("--")
    argv.append(id)
    argv.append("-dash")
    var args = parse_mount(argv)
    assert_equal(args.config, "node.toml")
    assert_equal(args.id, id)
    assert_equal(args.path, "-dash")
    assert_false(args.help)


def test_the_system_waits_end_a_wait_of_no_stop_without_a_stop() raises:
    """A wait of the system's, with no stop signal come, ends reporting no
    stop, and a wait of no time too. Catches a wait that reports a stop that
    did not come."""
    var waits = SystemWaits()
    assert_false(waits.stopped())
    assert_false(waits.sleep_ms(0))
    assert_false(waits.sleep_ms(1))
    assert_false(waits.stopped())


def main() raises:
    test_the_source_of_a_path_is_tierstore_mount_and_the_hash_of_the_absolute_path()
    test_a_relative_path_is_taken_from_the_working_directory()
    test_a_refusal_is_told_as_no_tree_expired_or_refused_with_the_reason()
    test_a_mount_binds_the_tree_and_a_stop_unmounts_and_releases()
    test_a_renewal_answered_with_the_directory_keeps_the_bind()
    test_a_renewal_not_answered_with_the_directory_unmounts_places_again_and_binds_again()
    test_an_unknown_id_is_no_tree_in_this_store_and_leaves_nothing()
    test_another_refusal_is_tree_refused_with_the_reason()
    test_a_mount_at_a_path_holding_a_tree_is_refused_naming_it()
    test_a_path_that_is_not_an_empty_directory_is_refused()
    test_a_directory_that_cannot_be_read_is_refused_and_the_source_released()
    test_a_mount_table_that_cannot_be_read_ends_the_mount()
    test_a_bind_that_fails_releases_the_source()
    test_an_unmount_from_another_shell_ends_the_mount()
    test_a_bind_that_cannot_be_removed_keeps_the_source()
    test_a_renewal_failed_by_an_unmount_from_another_shell_ends_the_mount()
    test_a_stop_before_the_mount_releases_the_source()
    test_unmount_removes_the_mount_and_succeeds_when_the_source_is_released()
    test_the_help_of_each_verb_is_its_section_of_the_reference()
    test_a_command_line_that_is_wrong_is_refused_with_status_2_in_clap_s_form()
    test_a_config_given_with_an_equals_sign_and_a_path_after_two_dashes_are_read()
    test_the_system_waits_end_a_wait_of_no_stop_without_a_stop()
    print("test_mount_verb: PASS")
