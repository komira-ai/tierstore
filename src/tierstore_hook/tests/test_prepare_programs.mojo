# =============================================================================
# test_prepare_programs.mojo: what a first install waits for: the programs the
# units of the package will run, `mkfs.xfs` for a cache image still to be made
# and `nft` for a host with the guard's ruleset (the Rust release's
# crates/tierstore/src/server/update_hook/systemd_tests/first_install_tests.rs).
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.args import Step
from tierstore_hook.params import Params
from tierstore_hook.ports import (
    GUARD_FILE,
    Instance,
    NFT_PROGRAM,
    VOLUME_UNIT_IN_RELEASE,
)
from tierstore_hook.report import Reason
from tierstore_hook.testing import (
    NEW,
    OLD,
    WITH_SOCKET,
    FakeSystemd,
    assert_deferred,
    assert_ok,
    detail,
    params,
    params_with,
)

comptime IMAGE = "/var/lib/tierstore-cache.img"
"""The image of `_with_image()`."""

comptime RETRY: UInt64 = 60
"""How long hostkeeper is told to wait before it asks again."""

comptime _SIZE_LINES = "image = \"/var/lib/tierstore-cache.img\"\nsize = \"210GiB\"\n"


def _with_image() -> String:
    """A configuration whose `[local_cache.volume]` names an image."""
    return String(
        "[server]\nhandoff_socket = \"/var/lib/tierstore/handoff.sock\"\n\n",
        "[local_cache]\npath = \"/var/lib/tierstore-cache/cas\"\n\n",
        "[local_cache.volume]\nmount = \"/var/lib/tierstore-cache\"\n",
        _SIZE_LINES,
    )


def _volume_unit() -> String:
    """The cache volume's unit in the release of `NEW`, a release of the
    Debian or RPM package."""
    return NEW + "/" + VOLUME_UNIT_IN_RELEASE


def _host(text: String) raises -> FakeSystemd:
    """A host with nothing installed, whose configuration is `text`, and whose
    staged release (`NEW`) has the cache volume's unit."""
    var fake = FakeSystemd.empty()
    fake.set_config(text)
    fake.add_file(_volume_unit())
    return fake^


def _joined(lines: List[String]) -> String:
    var text = String()
    for line in lines:
        text += line + "\n"
    return text


def _has_line(lines: List[String], line: String) -> Bool:
    for seen in lines:
        if seen == line:
            return True
    return False


def _picture(mut fake: FakeSystemd) raises -> String:
    """What the world holds that a step could change: the units, the markers,
    the calls that start, stop or lay down, the binary acts, and whether a
    record was saved."""
    var text = String()
    for instance in Instance.all():
        text += instance.letter() + "=" + fake.peek(instance).debug_name()
        text += ";"
    text += "markers:"
    for instance in fake.markers():
        text += instance.letter()
    text += "|" + _joined(fake.actions()) + "|" + _joined(fake.binary_acts())
    text += "|saved=" + String(_has_line(fake.log(), "state.save"))
    return text^


def _lookups_of_a_first_install() -> String:
    var lines = List[String]()
    lines.append("exists " + _volume_unit())
    lines.append("exists " + String(GUARD_FILE))
    return _joined(lines)


def test_a_first_install_without_mkfs_xfs_for_an_image_to_make_defers_and_changes_nothing() raises:
    """A first install whose configuration names a cache image that is not
    there yet, on a host without `mkfs.xfs`, defers with `host_not_ready`,
    naming the program and the image, and changes nothing: no record, no
    unit, no marker, no binary, and no release asked anything; the same
    `prepare` passes once `mkfs.xfs` is there.
    Catches: a first install that fails (and so stops the roll of a whole
    host group) or goes on to a unit that cannot format its image."""
    var fake = _host(_with_image())
    var before = _picture(fake)
    var done = fake.run(Step.PREPARE, params(NEW, None))
    assert_deferred(done, Reason.HOST_NOT_READY, RETRY)
    assert_equal(
        detail(done),
        String(
            "a first install waits for mkfs.xfs, which formats the cache",
            " image ",
            IMAGE,
            " that [local_cache.volume] names: it goes on once it is",
            " installed",
        ),
    )
    assert_equal(_picture(fake), before)
    for line in fake.log():
        assert_false(line.startswith("host.capabilities"), line)
        assert_false(line == "state.save", line)

    fake.add_program("mkfs.xfs")
    assert_ok(fake.run(Step.PREPARE, params(NEW, None)))
    assert_true(fake.record().updating)


def _no_image_to_make(text: String) raises:
    var fake = _host(text)
    assert_ok(fake.run(Step.PREPARE, params(NEW, None)))
    assert_equal(_joined(fake.lookups()), _lookups_of_a_first_install(), text)


def test_a_first_install_needs_mkfs_xfs_only_for_an_image_to_make() raises:
    """A first install does not wait for `mkfs.xfs` when the image is there
    already (it is attached as it is, never formatted again), nor when the
    volume is a mount of the host's own (no image), nor when the file has no
    volume, nor when its volume does not load (the release's check of the
    file says so, later in the step), nor when the staged release has no
    cache volume's unit to format it (hostkeeper's archive package); and it
    does not look for the program in those cases.
    Catches: a first install held up for a program that has nothing to
    format, or one that reads the file of an archive release."""
    var present = _host(_with_image())
    present.add_file(IMAGE)
    assert_ok(present.run(Step.PREPARE, params(NEW, None)))
    assert_false(_has_line(present.lookups(), "program mkfs.xfs"))

    var archive = FakeSystemd.empty()
    archive.set_config(_with_image())
    assert_ok(archive.run(Step.PREPARE, params(NEW, None)))
    assert_equal(_joined(archive.lookups()), _lookups_of_a_first_install())
    assert_equal(len(archive.config_paths()), 0)

    var own_mount = _with_image().replace(_SIZE_LINES, "")
    assert_true(own_mount != _with_image())
    var broken = _with_image().replace("size = \"210GiB\"\n", "")
    _no_image_to_make(own_mount)
    _no_image_to_make(WITH_SOCKET)
    _no_image_to_make(broken)
    _no_image_to_make("[server\n")


def test_a_first_install_needs_nft_only_on_a_host_with_the_guards_ruleset() raises:
    """A host with no `guard.nft` does not need `nft`; one with it and no
    `/usr/sbin/nft` defers a first install naming the program and the file,
    changing nothing, and passes once the program is there.
    Catches: a first install whose guard unit fails at boot for want of
    `nft`, and one that waits for a program a host without a guard never
    runs."""
    var plain = _host(WITH_SOCKET)
    assert_ok(plain.run(Step.PREPARE, params(NEW, None)))
    assert_false(_has_line(plain.lookups(), "exists " + String(NFT_PROGRAM)))

    var fake = _host(WITH_SOCKET)
    fake.add_file(GUARD_FILE)
    var before = _picture(fake)
    var done = fake.run(Step.PREPARE, params(NEW, None))
    assert_deferred(done, Reason.HOST_NOT_READY, RETRY)
    assert_equal(
        detail(done),
        String(
            "a first install waits for /usr/sbin/nft, which loads",
            " /etc/tierstore/guard.nft (tierstore-guard.service): it goes",
            " on once it is installed",
        ),
    )
    assert_equal(_picture(fake), before)
    fake.add_program("nft")
    assert_ok(fake.run(Step.PREPARE, params(NEW, None)))


def test_a_first_install_that_lacks_both_programs_names_both() raises:
    """A first install that lacks both programs names both in one deferral.
    Catches: a deferral that names only the first program missing, so that
    the host is asked to wait twice."""
    var fake = _host(_with_image())
    fake.add_file(GUARD_FILE)
    var done = fake.run(Step.PREPARE, params(NEW, None))
    assert_deferred(done, Reason.HOST_NOT_READY, RETRY)
    assert_equal(
        detail(done),
        String(
            "a first install waits for mkfs.xfs, which formats the cache",
            " image ",
            IMAGE,
            " that [local_cache.volume] names; and for /usr/sbin/nft, which",
            " loads /etc/tierstore/guard.nft (tierstore-guard.service): it",
            " goes on once they are installed",
        ),
    )


def test_an_update_looks_for_no_program() raises:
    """An update (a previous release in the params) never waits for a
    program: the host it runs on has run the package's units already, and
    nothing is looked for.
    Catches: an update held up for a program of the first install."""
    var fake = FakeSystemd.installed()
    fake.set_config(_with_image())
    fake.add_file(GUARD_FILE)
    assert_ok(fake.run(Step.PREPARE, params(NEW, OLD)))
    assert_equal(len(fake.lookups()), 0, _joined(fake.lookups()))


def _waits_for_no_program(config: Optional[String], p: Params) raises:
    var fake = FakeSystemd.empty()
    fake.add_file(_volume_unit())
    fake.set_config(config)
    var done = fake.run(Step.PREPARE, p)
    assert_false(detail(done).startswith("a first install waits"), detail(done))
    assert_false(_has_line(fake.lookups(), "program mkfs.xfs"))


def test_a_first_install_without_a_file_waits_for_no_program() raises:
    """A first install whose params name no configuration file, or name one
    that is not on the host, waits for no program: there is no image to make.
    The step goes on to what it says of such params (not `host_not_ready`),
    and `mkfs.xfs` is not looked for.
    Catches: a wait for a program for an image of a file that is not
    there."""
    _waits_for_no_program(
        Optional[String](_with_image()), params_with(NEW, None, "")
    )
    _waits_for_no_program(None, params(NEW, None))


def main() raises:
    test_a_first_install_without_mkfs_xfs_for_an_image_to_make_defers_and_changes_nothing()
    test_a_first_install_needs_mkfs_xfs_only_for_an_image_to_make()
    test_a_first_install_needs_nft_only_on_a_host_with_the_guards_ruleset()
    test_a_first_install_that_lacks_both_programs_names_both()
    test_an_update_looks_for_no_program()
    test_a_first_install_without_a_file_waits_for_no_program()
