# =============================================================================
# test_machine_binary.mojo: a release's binary on the real machine's ports: the
# capabilities it lists, the check of the node's file it makes, the checks the
# binary is held to, and the copy of the binary the units run (the Rust
# release's machine/host.rs and service_binary.rs, and their tests), over a
# scratch root and a fake runner.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from libc.at_calls import OpenFlags, at_cwd, fchmodat, openat, symlinkat
from libc.owned_fd import OwnedFd
from libc.path_calls import lstat
from libc.process_calls import geteuid
from tierstore_hook.machine import Machine, MachineConfig
from tierstore_hook.machine_binary import account_ids, install_service_binary, open_binary, version_dir
from tierstore_hook.runner import Ids
from tierstore_hook.testing_runner import (
    FakeRunner,
    make_dir,
    make_release,
    put_file,
    scratch_machine,
    scratch_root,
)

comptime _NEW = "/var/lib/hostkeeper/packages/tierstore/0.4.0"
comptime _OLD = "/var/lib/hostkeeper/packages/tierstore/0.3.0"
comptime _COPY = "/usr/local/libexec/tierstore/tierstore"


def _read(path: String) raises -> String:
    with open(path, "r") as file:
        return file.read()


# ------------------------------------------------------------------ capabilities


def test_capabilities_are_the_lines_the_binary_prints_one_each() raises:
    """`--capabilities` is run on the release's own binary (by its path under
    the root) within 10 s, and each non-blank line, trimmed, is a capability.
    Catches: a capability glued to the next, or a blank line taken for one."""
    var root = scratch_root("caps_lines")
    var binary = make_release(root, _NEW, "")
    var machine = scratch_machine(root)
    machine.runner.ends(binary, 0, "handoff-socket-v1\n\n  handoff-cache-v1  \nhandoff-exec-v1")
    var words = machine.capabilities(_NEW)
    assert_equal(len(words), 3)
    assert_equal(words[0], "handoff-socket-v1")
    assert_equal(words[1], "handoff-cache-v1")
    assert_equal(words[2], "handoff-exec-v1")
    assert_equal(machine.runner.lines()[0], String(binary, " --capabilities"))
    assert_equal(machine.runner.calls[0].timeout_ms, 10000)
    assert_false(Bool(machine.runner.calls[0].ids))


def test_exit_two_means_a_release_with_no_capabilities_and_other_exits_fail() raises:
    """Exit 2 (an unknown flag) is no capabilities; exit 1 fails with the
    command, the status and stderr; a binary that cannot start fails. Catches:
    an old release read as one that cannot be asked, or a broken binary read as
    one with no capabilities."""
    var root = scratch_root("caps_exit")
    var binary = make_release(root, _NEW, "")
    var machine = scratch_machine(root)
    machine.runner.ends(binary, 2, "", "unknown flag", 1)
    assert_equal(len(machine.capabilities(_NEW)), 0)
    machine.runner.ends(binary, 1, "", "boom\n", 1)
    var raised = False
    try:
        _ = machine.capabilities(_NEW)
    except done:
        raised = True
        assert_equal(done.detail_text(), String("host: ", binary, " --capabilities: exited 1: boom"))
    assert_true(raised)
    var gone = False
    try:
        _ = machine.capabilities(_NEW)
    except done:
        gone = True
        assert_equal(done.detail_text(), String("host: ", binary, " --capabilities: cannot run: ", binary, ": errno 2"))
    assert_true(gone)


def test_the_package_binary_is_used_when_the_archives_is_not_there() raises:
    """A release of the Debian or RPM package has its binary at
    `tree/usr/libexec/tierstore/tierstore`; nothing at either path is an error
    that names both. Catches: a package release refused for lacking `bin/`."""
    var root = scratch_root("caps_package")
    var binary = make_release(root, _NEW, "", True)
    var machine = scratch_machine(root)
    machine.runner.ends(binary, 0, "handoff-socket-v1\n")
    assert_equal(machine.capabilities(_NEW)[0], "handoff-socket-v1")
    var none = False
    try:
        _ = machine.capabilities(_OLD)
    except done:
        none = True
        assert_equal(
            done.detail_text(),
            String(
                "host: ",
                root,
                _OLD,
                "/bin/tierstore is not there, nor ",
                root,
                _OLD,
                "/tree/usr/libexec/tierstore/tierstore",
            ),
        )
    assert_true(none)
    assert_equal(len(machine.runner.calls), 1)


def test_a_binary_that_is_a_link_or_group_writable_or_not_the_owners_is_not_run() raises:
    """A binary that is a link, one a group can write, one whose directory a
    group can write, and one owned by another user are each refused, with the
    Rust words, before anything runs. Catches: a staged release a service could
    have changed being run as root."""
    var machine_root = scratch_root("caps_refused")
    var machine = scratch_machine(machine_root)
    # A link.
    var linked = String(machine_root, _NEW)
    make_dir(String(linked, "/bin"))
    put_file(String(machine_root, "/elsewhere"), "", 0o755)
    symlinkat(String(machine_root, "/elsewhere"), at_cwd(), String(linked, "/bin/tierstore"))
    var a = False
    try:
        _ = machine.capabilities(_NEW)
    except done:
        a = True
        assert_equal(done.detail_text(), String("host: ", linked, "/bin/tierstore is not a regular file"))
    assert_true(a)
    # Group-writable binary.
    var wide = scratch_root("caps_wide_binary")
    var binary = make_release(wide, _NEW, "")
    fchmodat(at_cwd(), binary, 0o775)
    var other = scratch_machine(wide)
    var b = False
    try:
        _ = other.capabilities(_NEW)
    except done:
        b = True
        assert_equal(done.detail_text(), String("host: ", binary, " can be written by a group or others"))
    assert_true(b)
    # Group-writable directory.
    var dir_root = scratch_root("caps_wide_dir")
    _ = make_release(dir_root, _NEW, "")
    fchmodat(at_cwd(), String(dir_root, _NEW, "/bin"), 0o775)
    var c = False
    var dir_machine = scratch_machine(dir_root)
    try:
        _ = dir_machine.capabilities(_NEW)
    except done:
        c = True
        assert_equal(
            done.detail_text(),
            String("host: ", dir_root, _NEW, "/bin can be written by a group or others"),
        )
    assert_true(c)
    # Another owner.
    var owner_root = scratch_root("caps_owner")
    _ = make_release(owner_root, _NEW, "")
    var uid = geteuid()
    var strange = Machine(MachineConfig(owner_root, uid, uid + UInt32(1), UInt32(1000)), FakeRunner())
    var d = False
    try:
        _ = strange.capabilities(_NEW)
    except done:
        d = True
        assert_equal(
            done.detail_text(),
            String("host: ", owner_root, _NEW, "/bin is owned by user ", Int(uid), ", not ", Int(uid + UInt32(1))),
        )
    assert_true(d)
    assert_equal(len(machine.runner.calls), 0)
    assert_equal(len(other.runner.calls), 0)
    assert_equal(len(strange.runner.calls), 0)


# ------------------------------------------------------------------ check-config


def test_check_config_has_three_outcomes() raises:
    """Exit 0 is a file the release takes (none); exit 2 is a refusal whose
    line is stderr; any other status fails and names the command, the user and
    the status. The command is the release's binary executed from the file the
    hook opened (`/proc/self/fd/<n>`), `--config <file under the root>
    --check-config`, within 10 s, as the hook's own user when it is not root.
    Catches: a release that cannot say taken for one that refuses."""
    var root = scratch_root("check_three")
    var binary = make_release(root, _NEW, "")
    var machine = scratch_machine(root)
    var config = "/etc/tierstore/config.toml"
    machine.runner.ends("/proc/self/fd/", 0, "", "", 1)
    machine.runner.ends("/proc/self/fd/", 2, "", " server.proxy_id is not set\n", 1)
    machine.runner.ends("/proc/self/fd/", 1, "", "boom", 1)
    assert_false(Bool(machine.check_config(_NEW, config)))
    var refusal = machine.check_config(_NEW, config)
    assert_equal(refusal.value(), "server.proxy_id is not set")
    var raised = False
    try:
        _ = machine.check_config(_NEW, config)
    except done:
        raised = True
        assert_equal(
            done.detail_text(),
            String(
                "host: ",
                binary,
                " --config ",
                root,
                config,
                " --check-config (executed from the file the hook opened), as the hook's own user (uid 1000): exited 1: boom",
            ),
        )
    assert_true(raised)
    ref call = machine.runner.calls[0]
    assert_true(call.program.startswith("/proc/self/fd/"))
    assert_equal(len(call.args), 3)
    assert_equal(call.args[0], "--config")
    assert_equal(call.args[1], String(root, config))
    assert_equal(call.args[2], "--check-config")
    assert_equal(call.timeout_ms, 10000)
    assert_false(Bool(call.ids))


def test_a_root_hook_checks_the_file_as_the_service_account() raises:
    """When the hook runs as root the check runs with the user and group ids of
    `tierstore` in `etc/passwd` under the root; the message says who. An account
    that is not in the file fails before anything runs. Catches: a check run as
    root, which would pass key files the service cannot read."""
    var root = scratch_root("check_root")
    _ = make_release(root, _NEW, "")
    put_file(
        String(root, "/etc/passwd"),
        "root:x:0:0:root:/root:/bin/sh\ntierstore:x:990:991:tierstore:/var/lib/tierstore:/usr/sbin/nologin\n",
    )
    var uid = geteuid()
    var machine = Machine(MachineConfig(root, uid, uid, UInt32(0)), FakeRunner())
    machine.runner.ends("/proc/self/fd/", 1, "", "no key", 1)
    var raised = False
    try:
        _ = machine.check_config(_NEW, "/etc/tierstore/config.toml")
    except done:
        raised = True
        assert_true(done.detail_text().endswith(", as tierstore (uid 990, gid 991): exited 1: no key"))
    assert_true(raised)
    assert_true(machine.runner.calls[0].ids.value() == Ids(UInt32(990), UInt32(991)))

    var empty = scratch_root("check_root_no_account")
    _ = make_release(empty, _NEW, "")
    put_file(String(empty, "/etc/passwd"), "root:x:0:0:root:/root:/bin/sh\n")
    var lacking = Machine(MachineConfig(empty, uid, uid, UInt32(0)), FakeRunner())
    var missing = False
    try:
        _ = lacking.check_config(_NEW, "/etc/tierstore/config.toml")
    except done:
        missing = True
        assert_equal(done.detail_text(), String("host: ", empty, "/etc/passwd has no account tierstore"))
    assert_true(missing)
    assert_equal(len(lacking.runner.calls), 0)


def test_a_check_that_never_ends_fails_with_the_command_and_the_limit() raises:
    """A check still running at its limit is killed and fails; the message
    carries the command and the user. Catches: a hung check that blocks the
    update, or one reported without its command."""
    var root = scratch_root("check_timeout")
    var binary = make_release(root, _NEW, "")
    var machine = scratch_machine(root)
    machine.runner.never_ends("/proc/self/fd/")
    var raised = False
    try:
        _ = machine.check_config(_NEW, "/etc/c.toml")
    except done:
        raised = True
        assert_equal(
            done.detail_text(),
            String(
                "host: ",
                binary,
                " --config ",
                root,
                "/etc/c.toml --check-config (executed from the file the hook opened), as the hook's own user (uid 1000): no end after 10s, killed",
            ),
        )
    assert_true(raised)


# --------------------------------------------------------- the copy the units run


def test_install_copies_the_archive_binary_and_a_second_install_replaces_it() raises:
    """`install_binary` puts the bytes of `bin/tierstore` at
    `<root>/usr/local/libexec/tierstore/tierstore` with mode 0755, making the
    directories (0755); a later install of another release replaces the bytes,
    and no temporary file is left. Catches: a copy with the wrong mode, one that
    keeps the old bytes, or one that leaves `.tierstore.new`."""
    var root = scratch_root("install_copy")
    _ = make_release(root, _OLD, "old binary")
    _ = make_release(root, _NEW, "new binary, longer")
    var machine = scratch_machine(root)
    machine.install_binary(_OLD)
    var copy = String(root, _COPY)
    assert_equal(_read(copy), "old binary")
    assert_equal(lstat(copy).value().mode, 0o755)
    assert_equal(lstat(String(root, "/usr/local/libexec/tierstore")).value().mode, 0o755)
    machine.install_binary(_NEW)
    assert_equal(_read(copy), "new binary, longer")
    assert_false(Bool(lstat(String(root, "/usr/local/libexec/tierstore/.tierstore.new"))))


def test_a_release_of_the_package_is_left_to_its_package_manager() raises:
    """A release with nothing at `bin/tierstore` has no binary to put:
    `install_binary` does nothing and makes no directory. Catches: a package
    release refused or copied."""
    var root = scratch_root("install_package")
    _ = make_release(root, _NEW, "x", True)
    var machine = scratch_machine(root)
    machine.install_binary(_NEW)
    assert_false(Bool(lstat(String(root, "/usr"))))


def test_install_refuses_a_binary_that_is_a_link_and_says_where_it_was_to_go() raises:
    """A `bin/tierstore` that is a link is refused, with the words of the Rust
    release, and the copy is not made. Catches: a release a service could have
    swapped for a link being copied as root."""
    var root = scratch_root("install_link")
    make_dir(String(root, _NEW, "/bin"))
    put_file(String(root, "/target"), "x", 0o755)
    symlinkat(String(root, "/target"), at_cwd(), String(root, _NEW, "/bin/tierstore"))
    var machine = scratch_machine(root)
    var raised = False
    try:
        machine.install_binary(_NEW)
    except done:
        raised = True
        assert_equal(
            done.detail_text(),
            String(
                "host: the binary of ",
                _NEW,
                " cannot be put at /usr/local/libexec/tierstore/tierstore: ",
                root,
                _NEW,
                "/bin/tierstore is not a regular file",
            ),
        )
    assert_true(raised)
    assert_false(Bool(lstat(String(root, _COPY))))


def test_the_directories_of_the_copy_are_held_to_their_rules() raises:
    """A directory above the copy that a group can write is accepted (as
    `/usr/local` is on a host with `staff`), one that others can write is
    refused, and the copy's own directory is refused when its group can write
    it. Catches: a copy that anyone could replace."""
    var root = scratch_root("install_dirs")
    _ = make_release(root, _NEW, "bin")
    var machine = scratch_machine(root)
    machine.install_binary(_NEW)
    fchmodat(at_cwd(), String(root, "/usr/local"), 0o775)
    machine.install_binary(_NEW)
    fchmodat(at_cwd(), String(root, "/usr/local"), 0o777)
    var others = False
    try:
        machine.install_binary(_NEW)
    except done:
        others = True
        assert_true(done.detail_text().endswith(String(root, "/usr/local can be written by others")))
    assert_true(others)
    fchmodat(at_cwd(), String(root, "/usr/local"), 0o755)
    fchmodat(at_cwd(), String(root, "/usr/local/libexec/tierstore"), 0o775)
    var group = False
    try:
        machine.install_binary(_NEW)
    except done:
        group = True
        assert_true(done.detail_text().endswith(String(root, "/usr/local/libexec/tierstore can be written by its group")))
    assert_true(group)


def test_remove_takes_the_copy_and_a_leftover_and_is_idempotent() raises:
    """`remove_binary` removes the copy and a `.tierstore.new` a crash left,
    twice in a row is no error, and with nothing there looks at nothing (a
    directory a group can write goes unremarked). Catches: a remove that fails
    on a host that never had a copy."""
    var root = scratch_root("remove")
    _ = make_release(root, _NEW, "bin")
    var machine = scratch_machine(root)
    machine.remove_binary()
    machine.install_binary(_NEW)
    put_file(String(root, "/usr/local/libexec/tierstore/.tierstore.new"), "half", 0o700)
    machine.remove_binary()
    assert_false(Bool(lstat(String(root, _COPY))))
    assert_false(Bool(lstat(String(root, "/usr/local/libexec/tierstore/.tierstore.new"))))
    fchmodat(at_cwd(), String(root, "/usr/local/libexec/tierstore"), 0o777)
    machine.remove_binary()


def test_remove_checks_the_directories_before_it_takes_a_copy_away() raises:
    """With a copy present, a directory above it that others can write refuses
    the removal and the copy stays. Catches: a remove through a directory a
    service could have changed."""
    var root = scratch_root("remove_refused")
    _ = make_release(root, _NEW, "bin")
    var machine = scratch_machine(root)
    machine.install_binary(_NEW)
    fchmodat(at_cwd(), String(root, "/usr/local"), 0o777)
    var raised = False
    try:
        machine.remove_binary()
    except done:
        raised = True
        assert_equal(
            done.detail_text(),
            String("host: /usr/local/libexec/tierstore/tierstore cannot be removed: ", root, "/usr/local can be written by others"),
        )
    assert_true(raised)
    assert_equal(_read(String(root, _COPY)), "bin")


def _open_refusal(path: String, owner: UInt32) -> String:
    """The words `open_binary` refuses `path` with for `owner`, or `opened`."""
    try:
        var fd = open_binary(path, owner)
        _ = fd^
    except e:
        return String(e)
    return "opened"


def _ids_of(root: String, name: String) -> String:
    """`<uid>:<gid>` of the account `name`, or the words that refuse it."""
    try:
        var ids = account_ids(root, name)
        return String(Int(ids.uid), ":", Int(ids.gid))
    except e:
        return String(e)


def _install_refusal(root: String, owner: UInt32, source: String, flags: OpenFlags) -> String:
    """The words `install_service_binary` refuses a copy of the file or
    directory `source` for `owner` with, or `installed`."""
    var fd = _open_source(source, flags)
    if not fd:
        return "the source cannot be opened"
    var outcome = String("installed")
    try:
        install_service_binary(root, owner, fd.value().raw())
    except e:
        outcome = String(e)
    # The source stays open until the copy has read it.
    _ = fd^
    return outcome^


def _open_source(source: String, flags: OpenFlags) -> Optional[OwnedFd]:
    """The file or directory `source` opened, or none."""
    try:
        return Optional(openat(at_cwd(), source, flags))
    except:
        return None


def test_a_release_with_a_bin_directory_and_no_binary_is_refused_naming_the_path() raises:
    """A release with its `bin` directory and nothing in it is refused with the
    path of the binary that is not there, before anything runs. Catches: a
    release with no binary taken for a package release, or run as if the binary
    were there."""
    var root = scratch_root("caps_no_binary")
    make_dir(String(root, _NEW, "/bin"))
    var machine = scratch_machine(root)
    var raised = False
    try:
        _ = machine.capabilities(_NEW)
    except done:
        raised = True
        assert_equal(done.detail_text(), String("host: ", root, _NEW, "/bin/tierstore: no such file or directory"))
    assert_true(raised)
    assert_equal(len(machine.runner.calls), 0)


def test_a_binary_opened_for_a_check_is_held_to_the_owner_and_must_be_there() raises:
    """`open_binary` opens a regular file of the owner, and refuses a path that
    is not there and a file of another owner, with the path in the words.
    Catches: a binary run from a file the release owner does not own, or an
    open that fails with no word of which file."""
    var root = scratch_root("open_binary")
    var binary = make_release(root, _NEW, "x")
    var uid = geteuid()
    assert_equal(_open_refusal(binary, uid), "opened")
    assert_true(_open_refusal(String(binary, ".gone"), uid).startswith(String(binary, ".gone: ")))
    assert_equal(
        _open_refusal(binary, uid + UInt32(1)),
        String(binary, " is owned by user ", Int(uid), ", not ", Int(uid + UInt32(1))),
    )


def test_an_account_is_read_from_the_passwd_file_and_a_line_with_a_bad_number_is_passed_over() raises:
    """The ids of an account come from the third and fourth fields of its line
    in `etc/passwd` under the root; a line whose uid is empty, has a letter,
    has more than ten digits or is past 32 bits is passed over for the line
    after it, a missing file and a passwd that is a directory are errors that
    name the file. Catches: a uid of `4294967296` wrapped to 0, which would run
    the service as root."""
    var none = scratch_root("account_none")
    assert_true(_ids_of(none, "svc").startswith(String(none, "/etc/passwd: ")))
    var directory = scratch_root("account_directory")
    make_dir(String(directory, "/etc/passwd"))
    assert_equal(_ids_of(directory, "svc"), String(directory, "/etc/passwd: a read failed"))
    var root = scratch_root("account_numbers")
    put_file(
        String(root, "/etc/passwd"),
        "svc:x::5:\nsvc:x:12a:5:\nsvc:x:5:7b:\nsvc:x:99999999999:5:\nsvc:x:4294967296:5:\nshort:x\nsvc:x:7:8:\n",
    )
    assert_equal(_ids_of(root, "svc"), "7:8")
    assert_equal(_ids_of(root, "other"), String(root, "/etc/passwd has no account other"))


def test_a_release_link_with_an_absolute_target_or_no_directory_names_that_target() raises:
    """A link at the release path whose target is absolute names that target; a
    release given as a bare name, whose link has a relative target, names the
    target alone. Catches: an absolute target joined to the link's directory,
    which would install the binary of a release that does not exist."""
    var root = scratch_root("version_dir")
    make_dir(String(root, "/pkg"))
    symlinkat("/pkg/0.4.0", at_cwd(), String(root, "/pkg/current"))
    assert_equal(version_dir(root, "/pkg/current"), "/pkg/0.4.0")
    symlinkat("0.5.0", at_cwd(), String(root, "/current"))
    assert_equal(version_dir(root, "current"), "0.5.0")


def test_a_copy_is_refused_below_a_file_or_a_directory_of_another_owner() raises:
    """A file where a directory above the copy should be is `is not a
    directory`; a directory of another owner is refused naming both users, and
    nothing is copied. Catches: a copy made into a directory that a service
    account owns."""
    var file_root = scratch_root("install_file_above")
    _ = make_release(file_root, _NEW, "bin")
    put_file(String(file_root, "/usr"), "x")
    var machine = scratch_machine(file_root)
    var refused = False
    try:
        machine.install_binary(_NEW)
    except done:
        refused = True
        assert_true(done.detail_text().endswith(String(file_root, "/usr is not a directory")))
    assert_true(refused)
    var root = scratch_root("install_other_owner")
    var binary = make_release(root, _NEW, "bin")
    var uid = geteuid()
    assert_equal(
        _install_refusal(root, uid + UInt32(1), binary, OpenFlags.READ_ONLY),
        String(root, "/usr is owned by user ", Int(uid), ", not ", Int(uid + UInt32(1))),
    )
    assert_false(Bool(lstat(String(root, _COPY))))


def test_a_copy_whose_source_cannot_be_read_leaves_no_temporary_file_and_no_copy() raises:
    """When the read of the binary fails (the source is a directory) the install
    is refused with the path of the copy, the temporary file made for it is
    removed, and no copy is put. Catches: a half copy left where the unit runs
    it, or a temporary file left behind."""
    var root = scratch_root("install_read_fails")
    _ = make_release(root, _NEW, "bin")
    var dir = String(root, _NEW)
    assert_equal(
        _install_refusal(root, geteuid(), dir, OpenFlags.READ_ONLY | OpenFlags.DIRECTORY),
        String(root, _COPY, ": a read of the binary failed"),
    )
    assert_false(Bool(lstat(String(root, _COPY))))
    assert_false(Bool(lstat(String(root, "/usr/local/libexec/tierstore/.tierstore.new"))))


def test_remove_refuses_a_copy_that_cannot_be_unlinked_and_names_it() raises:
    """A directory at the copy's path cannot be unlinked: the removal is refused
    with the copy's path. Catches: a failed removal passed over, which would
    leave the old binary where the unit starts it."""
    var root = scratch_root("remove_directory")
    _ = make_release(root, _NEW, "bin")
    var machine = scratch_machine(root)
    machine.install_binary(_NEW)
    machine.remove_binary()
    make_dir(String(root, _COPY))
    var raised = False
    try:
        machine.remove_binary()
    except done:
        raised = True
        assert_true(done.detail_text().startswith(String("host: ", _COPY, " cannot be removed: ", root, _COPY, ": ")))
    assert_true(raised)


def main() raises:
    test_capabilities_are_the_lines_the_binary_prints_one_each()
    test_exit_two_means_a_release_with_no_capabilities_and_other_exits_fail()
    test_the_package_binary_is_used_when_the_archives_is_not_there()
    test_a_binary_that_is_a_link_or_group_writable_or_not_the_owners_is_not_run()
    test_check_config_has_three_outcomes()
    test_a_root_hook_checks_the_file_as_the_service_account()
    test_a_check_that_never_ends_fails_with_the_command_and_the_limit()
    test_install_copies_the_archive_binary_and_a_second_install_replaces_it()
    test_a_release_of_the_package_is_left_to_its_package_manager()
    test_install_refuses_a_binary_that_is_a_link_and_says_where_it_was_to_go()
    test_the_directories_of_the_copy_are_held_to_their_rules()
    test_remove_takes_the_copy_and_a_leftover_and_is_idempotent()
    test_remove_checks_the_directories_before_it_takes_a_copy_away()
    test_a_release_with_a_bin_directory_and_no_binary_is_refused_naming_the_path()
    test_a_binary_opened_for_a_check_is_held_to_the_owner_and_must_be_there()
    test_an_account_is_read_from_the_passwd_file_and_a_line_with_a_bad_number_is_passed_over()
    test_a_release_link_with_an_absolute_target_or_no_directory_names_that_target()
    test_a_copy_is_refused_below_a_file_or_a_directory_of_another_owner()
    test_a_copy_whose_source_cannot_be_read_leaves_no_temporary_file_and_no_copy()
    test_remove_refuses_a_copy_that_cannot_be_unlinked_and_names_it()
