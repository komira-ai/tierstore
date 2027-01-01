# =============================================================================
# test_testing.mojo: the helpers the tests of this package share (testing.mojo)
# where a test can reach what they say of a failure.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_fs import mount_options

from tierstore_node.testing import FakeMounting, scratch, scratch_under


def test_a_scratch_folder_needs_the_test_runners_private_folder() raises:
    """A scratch folder is made under the private folder it is given, and
    asking for one with none (a test run outside the runner) raises, naming
    the variable. Catches: a test that writes under the working directory
    or a shared path when the runner's folder is missing."""
    var made = scratch_under(scratch("testing-helpers"), "inner")
    assert_true(made.endswith("/testing-helpers/inner"), made)
    var said = String()
    try:
        _ = scratch_under(String(""), "inner")
    except e:
        said = String(e)
    assert_equal(said, "TEST_TMPDIR is unset; run under the test runner")


def test_a_mount_that_never_answers_init_is_not_answered() raises:
    """When the mount's end of the connection is closed before it wrote an
    answer to INIT, the kernel side reads nothing and `init_answered` is
    False. Catches: a test helper that reports an answer for a mount that
    gave none."""
    var mounting = FakeMounting(scratch("testing-no-answer"))
    var mounted = mounting.mounted(String(scratch("testing-no-answer"), "/mnt"), mount_options(False))
    _ = mounted^
    assert_false(mounting.init_answered())
    mounting.unmounting()


def main() raises:
    test_a_scratch_folder_needs_the_test_runners_private_folder()
    test_a_mount_that_never_answers_init_is_not_answered()
