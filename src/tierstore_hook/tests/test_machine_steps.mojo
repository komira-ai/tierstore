# =============================================================================
# test_machine_steps.mojo: the update hook on the real host ports in a fake
# root (step T19a of docs/design/mojo-tierstore.md): `prepare` and `rollback`
# run through the verb and `SystemdArm` over `Machine`, whose files are under a
# scratch directory and whose programs (`systemctl`, the releases' binaries) are
# a fake runner. What the steps ask of the machine is the argument vectors the
# runner was given, and what they leave is the files under the root: the record
# in the state directory, the markers, the copy of the binary the units run.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from libc.at_calls import at_cwd, symlinkat
from libc.path_calls import lstat
from tierstore_hook.machine import Machine
from tierstore_hook.ports import Instance
from tierstore_hook.record import Record
from tierstore_hook.report import Outcome, Reason
from tierstore_hook.testing import CONFIG, NEW, OLD, WITH_SOCKET, params_text
from tierstore_hook.testing_runner import (
    FakeRunner,
    make_release,
    put_file,
    scratch_machine,
    scratch_root,
)
from tierstore_hook.verb import SystemdArm, run_update_hook

comptime _CTL = "/usr/bin/systemctl"


def _cmd(step_line: String, file: String) -> List[String]:
    var out: List[String] = ["tierstore", "update-hook"]
    for word in step_line.split(" "):
        out.append(String(word))
    out.append("--params")
    out.append(file)
    return out^


def _record(root: String) raises -> Record:
    """The record under the root, decoded."""
    var bytes: List[UInt8]
    with open(String(root, "/var/lib/tierstore-hook/state.json"), "r") as file:
        bytes = file.read_bytes()
    return Record.decode(Span(bytes))


def _first_install_root(name: String) raises -> String:
    """A root with the staged release `NEW` and nothing else of a node."""
    var root = scratch_root(name)
    _ = make_release(root, NEW, "new")
    put_file(String(root, "/params.toml"), params_text(String(NEW), Optional[String](), ""))
    return root^


def test_prepare_of_a_first_install_records_the_update_through_the_real_ports() raises:
    """`prepare` of a first install over the real ports: the staged binary is
    asked for its capabilities by its path under the root, both instances'
    states are asked of `systemctl`, and the record is written to the state
    directory of the root, naming the update and the instance to start, with the
    lock given back. Catches: a step whose ports reach the host's own files, or
    a record that is not on the disk."""
    var root = _first_install_root("steps_first")
    var machine = scratch_machine(root)
    machine.runner.ends(String(root, NEW, "/bin/tierstore --capabilities"), 0, "handoff-socket-v1\n")
    machine.runner.ends(String(_CTL, " show"), 0, "inactive\n")
    var arm = SystemdArm(machine^)
    var got = run_update_hook(_cmd(String("prepare ", NEW), String(root, "/params.toml")), arm)
    assert_equal(got.code, 0, got.err)
    assert_equal(got.err, "")
    var lines = arm.ports.runner.lines()
    # As in the Rust release, the fs units are asked first (the two-process
    # layout is refused before anything is asked of a release), then the
    # staged binary, then the units of the node.
    var capabilities = -1
    for i in range(len(lines)):
        if lines[i] == String(root, NEW, "/bin/tierstore --capabilities"):
            capabilities = i
        else:
            assert_true(lines[i].startswith(String(_CTL, " show --property=ActiveState --value -- tierstore")), lines[i])
    assert_true(capabilities > 0, "the staged binary is asked after the fs units")
    for i in range(capabilities):
        assert_true(lines[i].startswith(String(_CTL, " show --property=ActiveState --value -- tierstore-fs@")), lines[i])
    var record = _record(root)
    assert_true(record.updating)
    assert_equal(record.to.value(), String(NEW))
    assert_true(record.next.value() == Instance.A)
    assert_false(Bool(record.live))
    # The lock was given back: another step may take it now.
    var other = scratch_machine(root)
    other.lock()
    other.unlock()


def test_prepare_of_an_update_asks_both_releases_and_has_each_check_the_node_file() raises:
    """`prepare` of an update from `OLD` to `NEW` on a node that serves from
    `a`: each release's binary lists its capabilities and checks the node's file
    (by the descriptor the hook opened, with `--config <file under the root>
    --check-config`), the instance that runs is the one `systemctl` says, and the
    record names the other as next, a hand-over. Catches: a release that is not
    asked, a check of the wrong file, or an instance picked wrongly."""
    var root = scratch_root("steps_update")
    _ = make_release(root, OLD, "old")
    _ = make_release(root, NEW, "new")
    put_file(String(root, CONFIG), WITH_SOCKET)
    put_file(
        String(root, "/params.toml"),
        params_text(String(NEW), Optional[String](String(OLD)), String('config_file = "', CONFIG, '"\n')),
    )
    var machine = scratch_machine(root)
    machine.runner.ends(String(root, NEW, "/bin/tierstore --capabilities"), 0, "handoff-socket-v1\n")
    machine.runner.ends(String(root, OLD, "/bin/tierstore --capabilities"), 0, "handoff-socket-v1\n")
    machine.runner.ends("/proc/self/fd/", 0)
    machine.runner.ends(String(_CTL, " show --property=ActiveState --value -- tierstore@a.service"), 0, "active\n")
    machine.runner.ends(String(_CTL, " show"), 0, "inactive\n")
    var arm = SystemdArm(machine^)
    var got = run_update_hook(_cmd(String("prepare ", NEW), String(root, "/params.toml")), arm)
    assert_equal(got.code, 0, got.err)
    var checks = 0
    for call in arm.ports.runner.calls:
        if call.program.startswith("/proc/self/fd/"):
            checks += 1
            assert_equal(call.args[1], String(root, CONFIG))
            assert_equal(call.args[2], "--check-config")
    assert_equal(checks, 2)
    var record = _record(root)
    assert_true(record.live.value() == Instance.A)
    assert_true(record.next.value() == Instance.B)
    assert_equal(record.from_release.value(), String(OLD))


def test_a_release_that_refuses_the_node_file_stops_prepare_with_its_line() raises:
    """A staged release whose check exits 2 fails `prepare` with the line it
    printed, and nothing is recorded. Catches: an update to a release that would
    refuse the file at its first start."""
    var root = scratch_root("steps_refused")
    _ = make_release(root, OLD, "old")
    _ = make_release(root, NEW, "new")
    put_file(String(root, CONFIG), WITH_SOCKET)
    put_file(
        String(root, "/params.toml"),
        params_text(String(NEW), Optional[String](String(OLD)), String('config_file = "', CONFIG, '"\n')),
    )
    var machine = scratch_machine(root)
    machine.runner.ends("/proc/self/fd/", 2, "", "server.listen is not an address\n")
    machine.runner.ends(String(root, NEW, "/bin/tierstore --capabilities"), 0, "handoff-socket-v1\n")
    machine.runner.ends(String(root, OLD, "/bin/tierstore --capabilities"), 0, "handoff-socket-v1\n")
    # The fs units are asked before any release is (as in the Rust release).
    machine.runner.ends(String(_CTL, " show"), 0, "inactive\n")
    var arm = SystemdArm(machine^)
    var got = run_update_hook(_cmd(String("prepare ", NEW), String(root, "/params.toml")), arm)
    assert_equal(got.code, 1)
    assert_true(got.err.endswith(String(" refuses ", CONFIG, ": server.listen is not an address\n")), got.err)
    assert_false(Bool(lstat(String(root, "/var/lib/tierstore-hook/state.json"))))


def test_a_step_that_finds_the_lock_taken_is_refused_and_touches_nothing() raises:
    """While another step holds the lock of the state directory, `prepare` ends
    with the reason `locked` and runs no program. Catches: two steps changing
    the record at once."""
    var root = _first_install_root("steps_locked")
    var holder = scratch_machine(root)
    holder.lock()
    var machine = scratch_machine(root)
    var arm = SystemdArm(machine^)
    var got = run_update_hook(_cmd(String("prepare ", NEW), String(root, "/params.toml")), arm)
    assert_equal(got.code, 1)
    assert_true(got.err.find("locked").or_else(-1) >= 0, got.err)
    assert_equal(len(arm.ports.runner.calls), 0)
    holder.unlock()


def test_the_rollback_of_a_first_install_stops_the_instance_and_takes_its_files_away() raises:
    """After `prepare` of a first install, with the instance started and its
    marker and the copy of the binary in place (what `cutover` leaves), the
    `rollback` runs `systemctl stop`, removes the marker and the copy under the
    root, and ends with `no_previous_release`, the update still on record.
    Catches: a rollback that leaves a unit running, or the files of a start
    behind."""
    var root = _first_install_root("steps_rollback")
    var machine = scratch_machine(root)
    machine.runner.ends(String(root, NEW, "/bin/tierstore --capabilities"), 0, "handoff-socket-v1\n")
    machine.runner.ends(String(_CTL, " show"), 0, "inactive\n")
    var arm = SystemdArm(machine^)
    var prepared = run_update_hook(_cmd(String("prepare ", NEW), String(root, "/params.toml")), arm)
    assert_equal(prepared.code, 0, prepared.err)
    # What a start leaves: the marker, the copy of the binary, the unit running.
    arm.ports.set_marker(Instance.A)
    arm.ports.install_binary(String(NEW))
    assert_true(Bool(lstat(String(root, "/usr/local/libexec/tierstore/tierstore"))))
    var before = len(arm.ports.runner.calls)
    arm.ports.runner.reset()
    arm.ports.runner.ends(String(_CTL, " show"), 0, "active\n")
    arm.ports.runner.ends(String(_CTL, " stop"), 0)
    var got = run_update_hook(_cmd("rollback", String(root, "/params.toml")), arm)
    assert_equal(got.code, 1)
    assert_true(got.err.find("no_previous_release").or_else(-1) >= 0, got.err)
    assert_true(got.err.find("nothing to go back to: stopped tierstore@a").or_else(-1) >= 0, got.err)
    var lines = arm.ports.runner.lines()
    assert_equal(lines[len(lines) - 1], String(_CTL, " stop -- tierstore@a.service"))
    assert_false(arm.ports.marker_present(Instance.A))
    assert_false(Bool(lstat(String(root, "/usr/local/libexec/tierstore/tierstore"))))
    assert_true(_record(root).updating)
    assert_true(len(lines) > before)


def test_the_steps_this_release_does_not_have_and_the_launchd_arm_are_refused_by_name() raises:
    """On the real ports `verify` is refused by name before the lock is taken or
    a program run, and a params file that names the `launchd` manager is refused
    by name. Catches: a step reported as done that was never run."""
    var root = _first_install_root("steps_refused_by_name")
    var machine = scratch_machine(root)
    var arm = SystemdArm(machine^)
    var got = run_update_hook(_cmd("verify", String(root, "/params.toml")), arm)
    assert_equal(got.code, 1)
    assert_true(
        got.err.find(
            "update-hook verify of the systemd arm is not in this release of the Mojo tierstore: only prepare and rollback are"
        ).or_else(-1)
        >= 0,
        got.err,
    )
    assert_equal(len(arm.ports.runner.calls), 0)
    assert_false(Bool(lstat(String(root, "/var/lib/tierstore-hook"))))
    put_file(
        String(root, "/launchd.toml"),
        params_text(String(NEW), Optional[String](), 'service_manager = "launchd"\nlaunchd_label = "tierstore"\n'),
    )
    var mac = run_update_hook(_cmd(String("prepare ", NEW), String(root, "/launchd.toml")), arm)
    assert_equal(mac.code, 1)
    assert_true(mac.err.find("launchd arm is not in this release of the Mojo tierstore").or_else(-1) >= 0, mac.err)


def main() raises:
    test_prepare_of_a_first_install_records_the_update_through_the_real_ports()
    test_prepare_of_an_update_asks_both_releases_and_has_each_check_the_node_file()
    test_a_release_that_refuses_the_node_file_stops_prepare_with_its_line()
    test_a_step_that_finds_the_lock_taken_is_refused_and_touches_nothing()
    test_the_rollback_of_a_first_install_stops_the_instance_and_takes_its_files_away()
    test_the_steps_this_release_does_not_have_and_the_launchd_arm_are_refused_by_name()
