# =============================================================================
# test_put_restart.mojo: a put survives a restart: a store opened again over
# its stage directory (the Rust release's
# crates/tierstore/src/server/treefs/put/replay_tests.rs).
# =============================================================================

from std.os import makedirs
from std.testing import assert_equal, assert_false, assert_raises, assert_true

from libc.at_calls import at_cwd, symlinkat
from libc.path_calls import lstat
from tstr_codec import TreeDigest

from tierstore_fs.put_error import EBADF, EDQUOT
from tierstore_fs.put_replay import Entry, Replayed
from tierstore_fs.put_stage import stage_name
from tierstore_fs.put_store import Gauge, Orphan
from tierstore_fs.put_testing import (
    START_MS,
    FlakyStage,
    PutRig,
    PutTestStore,
    bytes_of,
    create_refusal,
    open_refusal,
    put_dir,
    read_text,
    sha_hex,
    staged,
    write_text,
    written,
)
from tierstore_fs.put_upload import PutOutcome

comptime DIR = "cas/b/1/n"


def test_a_restart_stages_the_files_of_the_process_before() raises:
    """A file written and still open, and a file renamed to the name of its
    digest, are both staged again by a start over the same stage: their
    sizes are the files', a handle of the process before is not open, the
    renamed file is committed by the rename to its final name (its hash read
    from the file once) and the next number is past both. Catches: a put
    lost when the process restarts, a handle of the old process writing to
    a reopened file, or a commit refused for the hash a restart forgot."""
    var rig = PutRig("put-restart-stages")
    var handle: UInt64
    var named = String("b.sha256-", sha_hex("bytes"), ".part")
    if True:
        var store = rig.open()
        handle = written(store, DIR, "a.part", "hello")
        _ = staged(store, DIR, "b.part", "bytes")
        assert_false(Bool(store.rename(put_dir(DIR), "b.part", named)))
    var store = rig.open()
    assert_equal(store.replayed(), Replayed(2, 0, 0, 0, 0))
    var a = store.entry(store.find(put_dir(DIR), "a.part").value()).value().copy()
    assert_equal(a, Entry(DIR, "a.part", START_MS, 5))
    var b = store.find(put_dir(DIR), named)
    assert_true(Bool(b))
    assert_false(Bool(store.entry(b.value()).value().committed))
    var errno = Int32(0)
    try:
        _ = store.write(handle, 5, Span(bytes_of("!")))
    except e:
        errno = e.errno()
    assert_equal(errno, EBADF)
    var commit = store.rename(put_dir(DIR), named, "b").value().copy()
    assert_equal(commit.sha256.hex(), sha_hex("bytes"))
    assert_equal(commit.size, 5)
    assert_equal(read_text(store.path_of(commit)), "bytes")
    store.finish(commit, PutOutcome.ALREADY_STORED, START_MS + 1)
    var shown = store.entry(store.find(put_dir(DIR), "b").value()).value().copy()
    assert_equal(shown, Entry(DIR, "b", START_MS + 1, 5, TreeDigest.from_hex(sha_hex("bytes"))))
    _ = store.create(put_dir(DIR), "c.part", START_MS + 2)
    assert_equal(store.find(put_dir(DIR), "c.part").value(), 2)


def test_a_restart_shows_the_committed_names_again() raises:
    """A committed name is shown again after a start, with its digest, size
    and commit time; the staged file of a commit whose removal failed is a
    file with no entry. Catches: a committed name gone at a restart before
    its TTL, which a job's next lookup would read as a failed put."""
    var rig = PutRig("put-restart-committed")
    if True:
        var store = rig.open()
        _ = staged(store, DIR, "pack.part", "hello")
        var commit = store.rename(put_dir(DIR), "pack.part", "pack").value().copy()
        store.finish(commit, PutOutcome.CREATED, START_MS + 5)
    # The commit's file left behind, as a removal that failed leaves it.
    write_text(String(rig.stage, "/", stage_name(0)), "hello")
    var store = rig.open()
    assert_equal(store.replayed(), Replayed(0, 1, 0, 1, 0))
    var shown = store.entry(store.find(put_dir(DIR), "pack").value()).value().copy()
    assert_equal(shown, Entry(DIR, "pack", START_MS + 5, 5, TreeDigest.from_hex(sha_hex("hello"))))
    assert_equal(len(store.orphans()), 1)
    assert_true(store.orphans()[0] == Orphan(0, START_MS))
    assert_equal(store.committed_gauge().held, 1)


def test_a_staged_entry_whose_file_is_gone_is_dropped() raises:
    """A staged entry whose file is gone at a start is dropped and counted,
    and its name is free. Catches: a name shown whose bytes are gone, whose
    commit could never succeed."""
    var rig = PutRig("put-restart-gone")
    if True:
        var store = rig.open()
        _ = staged(store, DIR, "a.part", "hello")
    var removed = FlakyStage(rig.stage)
    _ = removed.remove(0)
    var store = rig.open()
    assert_equal(store.replayed(), Replayed(0, 0, 1, 0, 0))
    assert_false(Bool(store.find(put_dir(DIR), "a.part")))
    assert_equal(rig.journal(), "")


def test_a_file_with_no_entry_is_removed_ten_minutes_after_the_start() raises:
    """A staged file with no entry is left by the sweep until ten minutes
    after the start found it and removed at ten minutes; other files of the
    stage are never touched. Catches: a file removed at once (a successor's
    file, written as it starts, lost) or never (the stage fills)."""
    var rig = PutRig("put-restart-orphan")
    makedirs(rig.stage, exist_ok=True)
    write_text(String(rig.stage, "/", stage_name(7)), "left")
    write_text(String(rig.stage, "/notes.txt"), "kept")
    var store = rig.open()
    assert_equal(store.replayed(), Replayed(0, 0, 0, 1, 0))
    assert_equal(store.sweep(START_MS + 599_999).orphans, 0)
    assert_true(Bool(lstat(String(rig.stage, "/", stage_name(7)))))
    assert_equal(store.sweep(START_MS + 600_000).orphans, 1)
    assert_false(Bool(lstat(String(rig.stage, "/", stage_name(7)))))
    assert_equal(len(store.orphans()), 0)
    var names = rig.stage_files()
    assert_equal(len(names), 2)
    assert_equal(names[0], "journal")
    assert_equal(names[1], "notes.txt")


def test_numbers_are_never_used_twice() raises:
    """The next number after a start is past every number the journal
    recorded, removed ones too, and every staged file found. Catches: a new
    file given the number of one removed, whose old journal lines would then
    name it."""
    var rig = PutRig("put-restart-numbers")
    if True:
        var store = rig.open()
        _ = staged(store, DIR, "a.part", "1")
        _ = staged(store, DIR, "b.part", "2")
        store.unlink(put_dir(DIR), "b.part")
    var store = rig.open()
    _ = store.create(put_dir(DIR), "c.part", START_MS)
    assert_equal(store.find(put_dir(DIR), "c.part").value(), 2)
    write_text(String(rig.stage, "/", stage_name(9)), "x")
    var again = rig.open()
    _ = again.create(put_dir(DIR), "d.part", START_MS)
    assert_equal(again.find(put_dir(DIR), "d.part").value(), 10)


def test_a_start_skips_the_lines_that_cannot_be_and_applies_the_rest() raises:
    """A journal with a line that does not read and a record that cannot be
    applied is applied around them, both counted; a `journal.new` left by a
    rewrite that stopped is removed; the journal is written afresh with the
    live names. Catches: a start refused, or names lost, for one bad line."""
    var rig = PutRig("put-restart-skips")
    makedirs(rig.stage, exist_ok=True)
    write_text(String(rig.stage, "/", stage_name(3)), "abc")
    write_text(
        String(rig.stage, "/journal"),
        String(
            '{"op":"create","id":3,"dir":"cas/b/1/n","name":"a.part","ms":1800000000000}\n',
            "not json\n",
            '{"op":"remove","id":5}\n',
        ),
    )
    write_text(String(rig.stage, "/journal.new"), "half")
    var store = rig.open()
    assert_equal(store.replayed(), Replayed(1, 0, 0, 0, 2))
    assert_equal(store.entry(3).value(), Entry(DIR, "a.part", START_MS, 3))
    assert_equal(rig.journal(), '{"op":"create","id":3,"dir":"cas/b/1/n","name":"a.part","ms":1800000000000}\n')
    assert_false(Bool(lstat(String(rig.stage, "/journal.new"))))
    assert_equal(store.journal_lines(), 1)


def test_a_staged_file_that_is_a_symlink_is_not_followed() raises:
    """A staged file that is a link is refused at the start, naming its
    path, and its target is untouched. Catches: a start that follows a link
    planted in the stage and then writes or commits another file."""
    var rig = PutRig("put-restart-link")
    if True:
        var store = rig.open()
        _ = staged(store, DIR, "a.part", "hello")
    var path = String(rig.stage, "/", stage_name(0))
    var gone = FlakyStage(rig.stage)
    _ = gone.remove(0)
    write_text(String(rig.root, "/target"), "secret")
    symlinkat(String(rig.root, "/target"), at_cwd(), path)
    assert_equal(
        open_refusal(rig.settings.copy(), FlakyStage(rig.stage), rig.cache),
        String("the stage directory ", path, ": not a regular file: a link is not followed"),
    )
    assert_equal(read_text(String(rig.root, "/target")), "secret")


def test_the_stage_directory_is_made_for_this_process_alone() raises:
    """A missing stage directory, and the directories above it, are made,
    the stage with mode 0700. Catches: a stage other users could read the
    jobs' bytes from."""
    var rig = PutRig("put-restart-made")
    var deep = String(rig.root, "/a/b/stage")
    _ = rig.open_with(FlakyStage(deep), START_MS)
    var made = lstat(deep)
    assert_true(Bool(made))
    assert_equal(made.value().mode & 0o777, 0o700)


def test_an_open_is_refused_for_a_bad_prefix_or_a_stage_it_cannot_use() raises:
    """A prefix that is not a key prefix ending in `/`, a cache directory
    that is missing, and a stage under a file each refuse the open with a
    message naming what is wrong. Catches: a store opened over a stage it
    cannot use, which would fail each put later instead."""
    var rig = PutRig("put-restart-refused")
    var settings = rig.settings.copy()
    settings.prefixes.append("cas/c")
    assert_equal(
        open_refusal(settings^, FlakyStage(rig.stage), rig.cache),
        'fs.put.prefixes: "cas/c" is not a key prefix ending in `/`',
    )
    var missing = String(rig.root, "/no-cache")
    assert_equal(
        open_refusal(rig.settings.copy(), FlakyStage(rig.stage), missing),
        String("the stage directory ", missing, ": ", missing, ": no such directory"),
    )
    write_text(String(rig.root, "/file"), "x")
    var under = String(rig.root, "/file/stage")
    var refused = open_refusal(rig.settings.copy(), FlakyStage(under), rig.cache)
    assert_true(refused.startswith(String("the stage directory ", under, ": ")), refused)


def test_a_start_over_the_staged_budget_keeps_every_file() raises:
    """A start that finds more staged files than its budget opens each again
    (and says so), and refuses a create until they are fewer. Catches: a
    job's file dropped at a restart because the budget shrank."""
    var rig = PutRig("put-restart-over-budget")
    var first = rig.open()
    _ = staged(first, DIR, "a.part", "1")
    _ = staged(first, DIR, "b.part", "2")
    rig.settings.staged_budget = 1
    var store = rig.open()
    assert_equal(store.replayed(), Replayed(2, 0, 0, 0, 0))
    assert_equal(store.staged_gauge(), Gauge(2, 1, 0))
    var refused = create_refusal(store, DIR, "c.part")
    assert_equal(refused.value().errno(), EDQUOT)


def test_a_start_is_refused_for_a_journal_it_cannot_read() raises:
    """A journal that is not a regular file refuses the start, naming the
    stage. Catches: an unreadable journal taken as an empty one, which
    drops every staged file it named."""
    var rig = PutRig("put-restart-journal-dir")
    makedirs(String(rig.stage, "/journal"), exist_ok=True)
    var refused = open_refusal(rig.settings.copy(), FlakyStage(rig.stage), rig.cache)
    assert_equal(
        refused, String("the stage directory ", rig.stage, ": ", rig.stage, "/journal: the put journal is not a regular file")
    )
    with assert_raises():
        _ = rig.open_with(FlakyStage(rig.stage), START_MS)
    var other = PutRig("put-restart-opens")
    assert_equal(open_refusal(other.settings.copy(), FlakyStage(other.stage), other.cache), "")

def main() raises:
    test_a_restart_stages_the_files_of_the_process_before()
    test_a_restart_shows_the_committed_names_again()
    test_a_staged_entry_whose_file_is_gone_is_dropped()
    test_a_file_with_no_entry_is_removed_ten_minutes_after_the_start()
    test_numbers_are_never_used_twice()
    test_a_start_skips_the_lines_that_cannot_be_and_applies_the_rest()
    test_a_staged_file_that_is_a_symlink_is_not_followed()
    test_the_stage_directory_is_made_for_this_process_alone()
    test_an_open_is_refused_for_a_bad_prefix_or_a_stage_it_cannot_use()
    test_a_start_over_the_staged_budget_keeps_every_file()
    test_a_start_is_refused_for_a_journal_it_cannot_read()
