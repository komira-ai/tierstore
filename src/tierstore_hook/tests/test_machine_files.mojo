# =============================================================================
# test_machine_files.mojo: the files of the real machine's ports over a scratch
# root: the start markers, the state directory with its lock and its record, the
# programs and files a first install looks for, and the node's file (the Rust
# release's machine/markers.rs, state.rs, lookup.rs and the `config` of host.rs,
# and their tests).
# =============================================================================

from std.collections import Optional
from std.os import makedirs
from std.testing import assert_equal, assert_false, assert_true

from libc.at_calls import at_cwd, fchmodat, symlinkat
from libc.process_calls import geteuid
from libc.path_calls import lstat
from tierstore_hook.machine import Machine, MachineConfig
from tierstore_hook.machine_files import under
from tierstore_hook.ports import Instance
from tierstore_hook.report import Done, Reason
from tierstore_hook.runner import Runner
from tierstore_hook.testing_runner import FakeRunner, make_dir, put_file, scratch_machine, scratch_root


def _bytes(text: String) -> List[UInt8]:
    var out = List[UInt8]()
    out.extend(text.as_bytes())
    return out^


def _text(bytes: List[UInt8]) -> String:
    return String(unsafe_from_utf8=Span(bytes))


# ------------------------------------------------------------------ the markers


def test_a_marker_is_set_and_cleared_and_both_are_idempotent() raises:
    """`set_marker` makes `<root>/var/lib/tierstore/run-a` (the directory with
    mode 0700), a second call changes nothing, `clear_marker` removes it and a
    second call is no error. Catches: a marker that cannot be set twice, or a
    clear of an absent marker that fails."""
    var root = scratch_root("markers_idempotent")
    make_dir(String(root, "/var/lib"))
    var machine = scratch_machine(root)
    assert_false(machine.marker_present(Instance.A))
    machine.set_marker(Instance.A)
    machine.set_marker(Instance.A)
    assert_true(machine.marker_present(Instance.A))
    assert_false(machine.marker_present(Instance.B))
    var found = lstat(String(root, "/var/lib/tierstore/run-a"))
    assert_true(Bool(found))
    assert_equal(found.value().mode, 0o644)
    assert_equal(lstat(String(root, "/var/lib/tierstore")).value().mode, 0o700)
    machine.clear_marker(Instance.A)
    machine.clear_marker(Instance.A)
    assert_false(machine.marker_present(Instance.A))


def test_the_second_templates_marker_is_only_looked_at() raises:
    """`fs_marker_present` looks at `run-fs-b`, and no port sets or clears it.
    Catches: a look at the store's marker for the fs unit."""
    var root = scratch_root("markers_fs")
    var machine = scratch_machine(root)
    assert_false(machine.fs_marker_present(Instance.B))
    put_file(String(root, "/var/lib/tierstore/run-fs-b"), "")
    assert_true(machine.fs_marker_present(Instance.B))
    assert_false(machine.marker_present(Instance.B))


def test_a_marker_that_is_not_a_regular_file_is_refused_and_a_link_is_not_followed() raises:
    """A directory at the marker's name, and a link to a file, are each an
    error of the `markers` port (`is not a regular file`; `set_marker` of a link
    is refused, not followed). Catches: a marker made through a link."""
    var root = scratch_root("markers_kind")
    var machine = scratch_machine(root)
    make_dir(String(root, "/var/lib/tierstore/run-a"))
    var raised = False
    try:
        _ = machine.marker_present(Instance.A)
    except done:
        raised = True
        assert_equal(
            done.detail_text(),
            String("markers: look at ", root, "/var/lib/tierstore/run-a: is not a regular file"),
        )
        assert_true(done.report.reason.value() == Reason.STATE_IO)
    assert_true(raised)
    put_file(String(root, "/var/lib/tierstore/target"), "x")
    symlinkat("target", at_cwd(), String(root, "/var/lib/tierstore/run-b"))
    var refused = False
    try:
        machine.set_marker(Instance.B)
    except done:
        refused = True
        assert_true(done.detail_text().startswith(String("markers: make ", root, "/var/lib/tierstore/run-b: ")))
    assert_true(refused)
    assert_equal(lstat(String(root, "/var/lib/tierstore/target")).value().size, 1)


# --------------------------------------------------------------- the state directory


def test_the_record_is_made_with_its_directory_and_read_back_whole() raises:
    """With no state directory, `load` finds none and makes the directory
    (mode 0700); `save` writes the bytes, `load` reads exactly them, a second
    `save` replaces the first whole, and no temporary file is left. Catches: a
    record read back in part, or a replace that leaves its temporary file."""
    var root = scratch_root("state_roundtrip")
    var machine = scratch_machine(root)
    assert_false(Bool(machine.load()))
    var dir = String(root, "/var/lib/tierstore-hook")
    assert_equal(lstat(dir).value().mode, 0o700)
    var first = _bytes("{\"a\":1}")
    machine.save(Span(first))
    assert_equal(_text(machine.load().value()), "{\"a\":1}")
    var second = _bytes("{\"b\":22222222}")
    machine.save(Span(second))
    assert_equal(_text(machine.load().value()), "{\"b\":22222222}")
    assert_false(Bool(lstat(String(dir, "/state.json.tmp"))))
    assert_equal(lstat(String(dir, "/state.json")).value().mode & 0o022, 0)


def test_a_temporary_file_a_crash_left_is_replaced() raises:
    """A `state.json.tmp` left by a crashed step is removed and written anew;
    the record is the new bytes. Catches: a save that fails for a leftover."""
    var root = scratch_root("state_leftover")
    var machine = scratch_machine(root)
    _ = machine.load()
    put_file(String(root, "/var/lib/tierstore-hook/state.json.tmp"), "half a rec", 0o600)
    var bytes = _bytes("whole")
    machine.save(Span(bytes))
    assert_equal(_text(machine.load().value()), "whole")
    assert_false(Bool(lstat(String(root, "/var/lib/tierstore-hook/state.json.tmp"))))


def test_the_lock_is_refused_to_a_second_holder_and_given_back() raises:
    """While one machine holds the lock another over the same root gets the
    `locked` failure (exit status 75's reason, `locked`, with the Rust words);
    after `unlock` the second takes it. Catches: two steps in the record at
    once, or a lock that outlives its step."""
    var root = scratch_root("state_lock")
    var first = scratch_machine(root)
    var second = scratch_machine(root)
    first.lock()
    var refused = False
    try:
        second.lock()
    except done:
        refused = True
        assert_true(done.report.reason.value() == Reason.LOCKED)
        assert_equal(done.detail_text(), "another step holds the lock of the state directory")
    assert_true(refused)
    first.unlock()
    second.lock()
    second.unlock()


def test_a_state_directory_that_is_not_the_hooks_own_is_refused() raises:
    """A directory with mode 0755, one owned by another user, and a link, each
    fail every call of the `state` port with the Rust words. Catches: a record
    the service could forge."""
    var wide = scratch_root("state_wide")
    make_dir(String(wide, "/var/lib/tierstore-hook"), 0o755)
    var machine = scratch_machine(wide)
    var raised = False
    try:
        _ = machine.load()
    except done:
        raised = True
        assert_equal(
            done.detail_text(),
            String("state: state directory: ", wide, "/var/lib/tierstore-hook has mode 0755, not 0700"),
        )
        assert_true(done.report.reason.value() == Reason.STATE_IO)
    assert_true(raised)

    var other = scratch_root("state_owner")
    make_dir(String(other, "/var/lib/tierstore-hook"), 0o700)
    var uid = geteuid()
    var strange = Machine(MachineConfig(other, uid + UInt32(1), uid, UInt32(1000)), FakeRunner())
    var foreign = False
    try:
        _ = strange.load()
    except done:
        foreign = True
        assert_equal(
            done.detail_text(),
            String(
                "state: state directory: ",
                other,
                "/var/lib/tierstore-hook is owned by user ",
                Int(uid),
                ", not ",
                Int(uid + UInt32(1)),
            ),
        )
    assert_true(foreign)

    var linked = scratch_root("state_link")
    make_dir(String(linked, "/var/lib/real"), 0o700)
    symlinkat("real", at_cwd(), String(linked, "/var/lib/tierstore-hook"))
    var via = scratch_machine(linked)
    var link_refused = False
    try:
        _ = via.load()
    except done:
        link_refused = True
        assert_equal(
            done.detail_text(),
            String("state: state directory: ", linked, "/var/lib/tierstore-hook is a symbolic link"),
        )
    assert_true(link_refused)


def test_a_record_the_service_could_have_written_is_neither_read_nor_replaced() raises:
    """A `state.json` writable by its group is refused by `load` and by `save`
    (and `save` leaves no temporary file), with the Rust words; the same file
    with mode 0600 is read. Catches: a forged record trusted."""
    var root = scratch_root("state_forged")
    var machine = scratch_machine(root)
    _ = machine.load()
    var path = String(root, "/var/lib/tierstore-hook/state.json")
    put_file(path, "forged", 0o664)
    var load_refused = False
    try:
        _ = machine.load()
    except done:
        load_refused = True
        assert_equal(done.detail_text(), String("state: read ", path, ": can be written by a group or others"))
    assert_true(load_refused)
    var bytes = _bytes("new")
    var save_refused = False
    try:
        machine.save(Span(bytes))
    except done:
        save_refused = True
        assert_equal(done.detail_text(), String("state: write ", path, ": can be written by a group or others"))
    assert_true(save_refused)
    assert_false(Bool(lstat(String(path, ".tmp"))))
    fchmodat(at_cwd(), path, 0o600)
    assert_equal(_text(machine.load().value()), "forged")


def test_a_record_that_is_a_directory_is_refused() raises:
    """A directory at `state.json` is not a regular file: `load` fails with the
    Rust words. Catches: a directory read as a record."""
    var root = scratch_root("state_dir_record")
    var machine = scratch_machine(root)
    _ = machine.load()
    var path = String(root, "/var/lib/tierstore-hook/state.json")
    make_dir(path, 0o700)
    var raised = False
    try:
        _ = machine.load()
    except done:
        raised = True
        assert_equal(done.detail_text(), String("state: read ", path, ": is not a regular file"))
    assert_true(raised)


# ------------------------------------------------------------------ the lookups


def test_a_program_is_looked_for_on_the_fixed_path_under_the_root() raises:
    """`program` finds a file in `/usr/sbin`, then `/usr/bin`, `/sbin`, `/bin`,
    in that order, and answers the path on the host (not under the root); a
    directory of that name, and a name that is nowhere, are none. Catches: a
    lookup in the environment's `PATH`, or the root leaked into the answer."""
    var root = scratch_root("lookup_program")
    var machine = scratch_machine(root)
    assert_false(Bool(machine.program("mkfs.xfs")))
    put_file(String(root, "/bin/mkfs.xfs"), "", 0o755)
    assert_equal(machine.program("mkfs.xfs").value(), "/bin/mkfs.xfs")
    put_file(String(root, "/usr/bin/mkfs.xfs"), "", 0o755)
    assert_equal(machine.program("mkfs.xfs").value(), "/usr/bin/mkfs.xfs")
    put_file(String(root, "/usr/sbin/mkfs.xfs"), "", 0o755)
    assert_equal(machine.program("mkfs.xfs").value(), "/usr/sbin/mkfs.xfs")
    make_dir(String(root, "/usr/sbin/nft"))
    assert_false(Bool(machine.program("nft")))


def test_exists_looks_at_the_name_and_follows_no_link() raises:
    """`exists` is true for a file, a directory, and a link whose target is
    gone, and false for nothing. Catches: a dangling link taken for absent."""
    var root = scratch_root("lookup_exists")
    var machine = scratch_machine(root)
    assert_false(machine.exists("/etc/tierstore/guard.nft"))
    put_file(String(root, "/etc/tierstore/guard.nft"), "")
    assert_true(machine.exists("/etc/tierstore/guard.nft"))
    assert_true(machine.exists("/etc/tierstore"))
    symlinkat("nowhere", at_cwd(), String(root, "/etc/dangling"))
    assert_true(machine.exists("/etc/dangling"))


# ---------------------------------------------------------------- the node file


def test_the_node_file_is_read_under_the_root_and_a_missing_one_is_none() raises:
    """`config` reads `<root>/etc/tierstore/config.toml`; no file is none.
    Catches: a read of the host's own file instead of the root's."""
    var root = scratch_root("config_read")
    var machine = scratch_machine(root)
    assert_false(Bool(machine.config("/etc/tierstore/config.toml")))
    put_file(String(root, "/etc/tierstore/config.toml"), "[server]\nproxy_id = \"p\"\n")
    assert_equal(machine.config("/etc/tierstore/config.toml").value(), "[server]\nproxy_id = \"p\"\n")


def test_a_node_file_over_a_mebibyte_or_not_utf8_is_an_error() raises:
    """A file of 1 MiB is read whole; one byte more is refused naming the cap;
    bytes that are not UTF-8 are refused. Catches: a cap that is off by one, or
    a file read into text that is not text."""
    var root = scratch_root("config_limits")
    var machine = scratch_machine(root)
    var edge = String()
    for _ in range(1048576):
        edge += "x"
    put_file(String(root, "/etc/edge.toml"), edge)
    assert_equal(machine.config("/etc/edge.toml").value().byte_length(), 1048576)
    put_file(String(root, "/etc/big.toml"), String(edge, "x"))
    var big = False
    try:
        _ = machine.config("/etc/big.toml")
    except done:
        big = True
        assert_equal(done.detail_text(), String("host: read ", root, "/etc/big.toml: is larger than 1048576 bytes"))
    assert_true(big)
    var raw = List[UInt8]()
    raw.append(0xFF)
    raw.append(0xFE)
    with open(String(root, "/etc/bad.toml"), "w") as file:
        file.write_bytes(Span(raw))
    var bad = False
    try:
        _ = machine.config("/etc/bad.toml")
    except done:
        bad = True
        assert_equal(
            done.detail_text(),
            String("host: read ", root, "/etc/bad.toml: stream did not contain valid UTF-8"),
        )
    assert_true(bad)


def test_a_marker_that_cannot_be_removed_or_looked_at_is_a_failure_of_the_markers_port() raises:
    """A directory at the store marker's name cannot be removed, and one at the
    fs marker's name cannot be looked at: each is an error of the `markers`
    port that names the marker. Catches: a failed removal passed over, which
    would leave an instance marked as running."""
    var root = scratch_root("markers_unremovable")
    var machine = scratch_machine(root)
    make_dir(String(root, "/var/lib/tierstore/run-a"))
    make_dir(String(root, "/var/lib/tierstore/run-fs-a"))
    var cleared = False
    try:
        machine.clear_marker(Instance.A)
    except done:
        cleared = True
        assert_true(done.detail_text().startswith(String("markers: remove ", root, "/var/lib/tierstore/run-a: ")))
    assert_true(cleared)
    var looked = False
    try:
        _ = machine.fs_marker_present(Instance.A)
    except done:
        looked = True
        assert_equal(
            done.detail_text(),
            String("markers: look at ", root, "/var/lib/tierstore/run-fs-a: is not a regular file"),
        )
    assert_true(looked)


def test_a_lock_file_that_cannot_be_opened_and_a_record_that_is_a_link_are_failures_of_the_state_port() raises:
    """A directory at the lock file's name fails `lock`, and a link at the
    record's name fails `load` (the record is opened without following a
    link); each says which file. Catches: a lock taken on something that is not
    the lock file, or a record read through a link."""
    var root = scratch_root("state_unopenable")
    make_dir(String(root, "/var/lib/tierstore-hook"), 0o700)
    make_dir(String(root, "/var/lib/tierstore-hook/lock"))
    var machine = scratch_machine(root)
    var locked = False
    try:
        machine.lock()
    except done:
        locked = True
        assert_true(done.detail_text().startswith(String("state: open ", root, "/var/lib/tierstore-hook/lock: ")))
    assert_true(locked)
    put_file(String(root, "/var/lib/tierstore-hook/target"), "{}")
    symlinkat("target", at_cwd(), String(root, "/var/lib/tierstore-hook/state.json"))
    var loaded = False
    try:
        _ = machine.load()
    except done:
        loaded = True
        assert_true(
            done.detail_text().startswith(String("state: read ", root, "/var/lib/tierstore-hook/state.json: "))
        )
    assert_true(loaded)


def test_a_state_directory_that_is_a_file_or_cannot_be_reached_or_opened_is_refused() raises:
    """A file at the state directory's name is `is not a directory`; a file
    where one of its parents should be, and a directory the hook cannot open
    (mode 0000: refused by the system for a user that is not root, and for root
    by its mode), are each refused by the `state` port. Catches: a state
    directory that is not one taken for the hook's own."""
    var file_root = scratch_root("state_is_file")
    put_file(String(file_root, "/var/lib/tierstore-hook"), "x")
    var as_file = scratch_machine(file_root)
    var file_refused = False
    try:
        _ = as_file.load()
    except done:
        file_refused = True
        assert_equal(
            done.detail_text(),
            String("state: state directory: ", file_root, "/var/lib/tierstore-hook is not a directory"),
        )
    assert_true(file_refused)
    var parent_root = scratch_root("state_parent_is_file")
    put_file(String(parent_root, "/var/lib"), "x")
    var below = scratch_machine(parent_root)
    var parent_refused = False
    try:
        _ = below.load()
    except done:
        parent_refused = True
        assert_true(done.detail_text().startswith("state: state directory: "))
    assert_true(parent_refused)
    var shut_root = scratch_root("state_shut")
    var shut = String(shut_root, "/var/lib/tierstore-hook")
    make_dir(shut, 0o000)
    var closed = scratch_machine(shut_root)
    var shut_refused = False
    try:
        _ = closed.load()
    except done:
        shut_refused = True
        if geteuid() == UInt32(0):
            assert_equal(
                done.detail_text(), String("state: state directory: ", shut, " has mode 0000, not 0700")
            )
        else:
            assert_true(done.detail_text().startswith("state: state directory: "))
    fchmodat(at_cwd(), shut, 0o700)
    assert_true(shut_refused)


def test_a_program_that_is_a_link_to_a_file_is_a_program_and_one_that_cannot_be_looked_at_is_an_error() raises:
    """A link to a regular file in a program directory is found (a link to
    nothing is not), a path below the root is made of the root and a relative
    path alike, and a program directory that is a file makes `program` and
    `exists` fail on the `host` port. Catches: a program that is a link missed
    on a host where `/usr/bin` holds links, and a lookup error taken for
    absence."""
    assert_equal(under("/r", "a/b"), "/r/a/b")
    assert_equal(under("/r", "/a/b"), "/r/a/b")
    var root = scratch_root("lookup_links")
    var machine = scratch_machine(root)
    put_file(String(root, "/usr/bin/real"), "", 0o755)
    symlinkat("real", at_cwd(), String(root, "/usr/bin/alias"))
    symlinkat("nowhere", at_cwd(), String(root, "/usr/bin/dangling"))
    assert_equal(machine.program("alias").value(), "/usr/bin/alias")
    assert_false(Bool(machine.program("dangling")))
    var broken = scratch_root("lookup_broken")
    put_file(String(broken, "/usr/sbin"), "x")
    put_file(String(broken, "/etc"), "x")
    var lost = scratch_machine(broken)
    var program_failed = False
    try:
        _ = lost.program("nft")
    except done:
        program_failed = True
        assert_true(done.detail_text().startswith("host: lstat("))
    assert_true(program_failed)
    var exists_failed = False
    try:
        _ = lost.exists("/etc/tierstore/guard.nft")
    except done:
        exists_failed = True
        assert_true(done.detail_text().startswith("host: /etc/tierstore/guard.nft: lstat("))
    assert_true(exists_failed)


def test_a_node_file_that_is_a_directory_cannot_be_read() raises:
    """A directory at the node's file's name is an error of the `host` port
    that names the file, not an empty file. Catches: a read that fails taken
    for the end of the file."""
    var root = scratch_root("config_directory")
    make_dir(String(root, "/etc/tierstore/config.toml"))
    var machine = scratch_machine(root)
    var raised = False
    try:
        _ = machine.config("/etc/tierstore/config.toml")
    except done:
        raised = True
        assert_equal(
            done.detail_text(),
            String("host: read ", root, "/etc/tierstore/config.toml: a read failed"),
        )
    assert_true(raised)


def main() raises:
    test_a_marker_is_set_and_cleared_and_both_are_idempotent()
    test_the_second_templates_marker_is_only_looked_at()
    test_a_marker_that_is_not_a_regular_file_is_refused_and_a_link_is_not_followed()
    test_the_record_is_made_with_its_directory_and_read_back_whole()
    test_a_temporary_file_a_crash_left_is_replaced()
    test_the_lock_is_refused_to_a_second_holder_and_given_back()
    test_a_state_directory_that_is_not_the_hooks_own_is_refused()
    test_a_record_the_service_could_have_written_is_neither_read_nor_replaced()
    test_a_record_that_is_a_directory_is_refused()
    test_a_program_is_looked_for_on_the_fixed_path_under_the_root()
    test_exists_looks_at_the_name_and_follows_no_link()
    test_the_node_file_is_read_under_the_root_and_a_missing_one_is_none()
    test_a_node_file_over_a_mebibyte_or_not_utf8_is_an_error()
    test_a_marker_that_cannot_be_removed_or_looked_at_is_a_failure_of_the_markers_port()
    test_a_lock_file_that_cannot_be_opened_and_a_record_that_is_a_link_are_failures_of_the_state_port()
    test_a_state_directory_that_is_a_file_or_cannot_be_reached_or_opened_is_refused()
    test_a_program_that_is_a_link_to_a_file_is_a_program_and_one_that_cannot_be_looked_at_is_an_error()
    test_a_node_file_that_is_a_directory_cannot_be_read()
