# =============================================================================
# test_put_commit.mojo: the commit of a staged file and the sweep of the put
# directory (the Rust release's
# crates/tierstore/src/server/treefs/put/store_commit_tests.rs,
# sweep_tests.rs, compact_tests.rs and store_limits_tests.rs).
# =============================================================================

from std.collections import Optional
from std.os import makedirs
from std.testing import assert_equal, assert_false, assert_true

from tstr_codec import TreeDigest

from tierstore_fs.put_error import (
    EBADF,
    EBADMSG,
    EBUSY,
    EEXIST,
    EFBIG,
    EIO,
    ENAMETOOLONG,
    ENOENT,
    PutError,
)
from tierstore_fs.put_replay import Entry
from tierstore_fs.put_stage import stage_name
from tierstore_fs.put_store import DirUse, Gauge, SweepReport
from tierstore_fs.put_testing import (
    START_MS,
    PutRig,
    bytes_of,
    finish_refusal,
    put_dir,
    read_text,
    rename_refusal,
    sha_hex,
    staged,
    unlink_refusal,
    write_refusal,
    write_text,
    written,
)
from tierstore_fs.put_upload import PutOutcome

comptime DIR = "cas/b/1/n"


def _errno(refusal: Optional[PutError]) raises -> Int32:
    assert_true(Bool(refusal), "the request was not refused")
    return refusal.value().errno()


def test_a_commit_hands_over_the_object_and_shows_the_committed_name() raises:
    """A rename to a final name gives the commit of the key, digest and size
    of the bytes written in order (not read again), its upload reads the
    staged file, and a finish shows the committed name with the commit time,
    removes the staged file and journals the commit; the directory keeps
    one name and no staged bytes. Catches: a commit that loses the name, or
    keeps the staged bytes after the upstream has them."""
    var rig = PutRig("put-commit-hands-over")
    var store = rig.open()
    _ = staged(store, DIR, "pack.part", "hello")
    var commit = store.rename(put_dir(DIR), "pack.part", "pack").value().copy()
    assert_equal(commit.key, "cas/b/1/n/pack")
    assert_equal(commit.sha256.hex(), sha_hex("hello"))
    assert_equal(commit.size, 5)
    assert_equal(read_text(store.path_of(commit)), "hello")
    assert_equal(store.running(), 1)
    store.finish(commit, PutOutcome.CREATED, START_MS + 9)
    assert_equal(store.running(), 0)
    var id = store.find(put_dir(DIR), "pack").value()
    assert_equal(store.entry(id).value(), Entry(DIR, "pack", START_MS + 9, 5, TreeDigest.from_hex(sha_hex("hello"))))
    assert_false(Bool(store.find(put_dir(DIR), "pack.part")))
    assert_equal(len(rig.stage_files()), 1)
    assert_equal(store.dir_use(put_dir(DIR)), DirUse(1, 0))
    assert_true(
        rig.journal().endswith(
            String('{"op":"commit","id":0,"name":"pack","sha256":"', sha_hex("hello"), '","size":5,"ms":1800000000009}\n')
        )
    )


def test_a_commit_waits_for_the_last_handle() raises:
    """A commit while a handle of the file is open is `EBUSY` naming the
    handle; after the last release it begins. Catches: a commit of bytes a
    job is still writing."""
    var rig = PutRig("put-commit-handle")
    var store = rig.open()
    var handle = written(store, DIR, "a.part", "abc")
    var refused = rename_refusal(store, DIR, "a.part", "a")
    assert_equal(_errno(refused), EBUSY)
    assert_equal(String(refused.value()), "busy: a handle of the file is open")
    _ = store.release(handle)
    assert_false(Bool(rename_refusal(store, DIR, "a.part", "a")))


def test_the_digest_of_the_name_must_be_the_digest_of_the_bytes() raises:
    """A file renamed to `<name>.sha256-<hex>.part` commits only if its bytes
    hash to that digest: else `EBADMSG` naming both, and the file stays
    staged with no commit running. Catches: a job's declared digest not
    checked, so a torn file is stored under it."""
    var rig = PutRig("put-commit-digest")
    var store = rig.open()
    _ = staged(store, DIR, "a.part", "hello")
    var named = String("a.sha256-", sha_hex("other"), ".part")
    _ = store.rename(put_dir(DIR), "a.part", named)
    var refused = rename_refusal(store, DIR, named, "a")
    assert_equal(_errno(refused), EBADMSG)
    assert_equal(
        String(refused.value()),
        String("the bytes hash to ", sha_hex("hello"), ", not to the ", sha_hex("other"), " the name expects"),
    )
    assert_equal(store.running(), 0)
    _ = staged(store, DIR, "b.part", "hello")
    var good = String("b.sha256-", sha_hex("hello"), ".part")
    _ = store.rename(put_dir(DIR), "b.part", good)
    assert_false(Bool(rename_refusal(store, DIR, good, "b")))


def test_a_file_written_out_of_order_is_hashed_at_commit() raises:
    """A file written back to front is hashed whole at its commit, to the
    digest of its bytes. Catches: a digest of the writes in the order they
    came, not of the file."""
    var rig = PutRig("put-commit-out-of-order")
    var store = rig.open()
    var handle = store.create(put_dir(DIR), "a.part", START_MS)
    _ = store.write(handle, 3, Span(bytes_of("lo")))
    _ = store.write(handle, 0, Span(bytes_of("hel")))
    _ = store.release(handle)
    var commit = store.rename(put_dir(DIR), "a.part", "a").value().copy()
    assert_equal(commit.sha256.hex(), sha_hex("hello"))
    assert_equal(commit.size, 5)
    store.end(commit)


def test_a_failed_upload_leaves_the_file_staged_for_the_same_rename() raises:
    """Each outcome that does not store the object is its refusal (other
    bytes `EEXIST`, checksum `EBADMSG`, too large `EFBIG`, upstream `EIO`),
    and leaves the file staged, its bytes, its name and one journal line,
    with no commit running, so the same rename can be made again; an
    ended commit does the same. Catches: a failed upload that loses the
    job's bytes, or holds the file busy for good."""
    var rig = PutRig("put-commit-failed")
    var store = rig.open()
    _ = staged(store, DIR, "pack.part", "hello")
    var outcomes = List[PutOutcome]()
    outcomes.append(PutOutcome.EXISTS_DIFFERENT)
    outcomes.append(PutOutcome.CHECKSUM)
    outcomes.append(PutOutcome.TOO_LARGE)
    outcomes.append(PutOutcome.UPSTREAM)
    var errnos = List[Int32]()
    errnos.append(EEXIST)
    errnos.append(EBADMSG)
    errnos.append(EFBIG)
    errnos.append(EIO)
    for i in range(len(outcomes)):
        var commit = store.rename(put_dir(DIR), "pack.part", "pack").value().copy()
        assert_equal(_errno(finish_refusal(store, commit, outcomes[i])), errnos[i])
        assert_equal(store.running(), 0)
        assert_false(Bool(store.find(put_dir(DIR), "pack")))
        assert_false(Bool(store.entry(0).value().committed))
    var ended = store.rename(put_dir(DIR), "pack.part", "pack").value().copy()
    store.end(ended)
    assert_equal(store.dir_use(put_dir(DIR)), DirUse(1, 5))
    assert_equal(read_text(String(rig.stage, "/", stage_name(0))), "hello")
    assert_equal(rig.journal().count("\n"), 1)


def test_a_running_commit_holds_its_file_and_its_key() raises:
    """While a commit of `a.part` to `a` runs: committing it again, renaming
    it, unlinking it and writing it are `EBUSY` naming the file; committing
    `b.part` to `a` is `EBUSY` naming the key; committing `b.part` to `b`
    is fine; the sweep does not take it at its TTL. Catches: two uploads of
    one key, or a file changed or removed under its upload."""
    var rig = PutRig("put-commit-running")
    var store = rig.open()
    _ = staged(store, DIR, "a.part", "a")
    _ = staged(store, DIR, "b.part", "b")
    var commit = store.rename(put_dir(DIR), "a.part", "a").value().copy()
    var refused = rename_refusal(store, DIR, "a.part", "a")
    assert_equal(String(refused.value()), "busy: a commit of the file is running")
    assert_equal(_errno(rename_refusal(store, DIR, "a.part", "x.part")), EBUSY)
    assert_equal(_errno(unlink_refusal(store, DIR, "a.part")), EBUSY)
    var handle = store.adopt(commit.id)
    assert_equal(_errno(write_refusal(store, handle, 0, "x")), EBUSY)
    _ = store.release(handle)
    var key = rename_refusal(store, DIR, "b.part", "a")
    assert_equal(String(key.value()), "busy: a commit of the key is running")
    assert_false(Bool(rename_refusal(store, DIR, "b.part", "b")))
    assert_equal(store.sweep(START_MS + rig.settings.stage_ttl_ms).parts, 1)
    assert_true(Bool(store.find(put_dir(DIR), "a.part")))
    store.finish(commit, PutOutcome.CREATED, START_MS + rig.settings.stage_ttl_ms)
    assert_true(Bool(store.find(put_dir(DIR), "a")))


def test_a_commit_replaces_a_committed_name() raises:
    """A commit to a name that is committed already replaces it: one name,
    the new digest, and the old one's removal journaled. Catches: two
    entries under one name, which a restart could show either of."""
    var rig = PutRig("put-commit-replaces")
    var store = rig.open()
    _ = staged(store, DIR, "a.part", "one")
    store.finish(store.rename(put_dir(DIR), "a.part", "a").value().copy(), PutOutcome.CREATED, START_MS)
    _ = staged(store, DIR, "b.part", "two")
    store.finish(store.rename(put_dir(DIR), "b.part", "a").value().copy(), PutOutcome.CREATED, START_MS + 1)
    var id = store.find(put_dir(DIR), "a").value()
    assert_equal(id, 1)
    assert_equal(store.entry(id).value().committed.value().hex(), sha_hex("two"))
    assert_false(Bool(store.entry(0)))
    assert_equal(store.committed_gauge().held, 1)
    assert_equal(store.dir_use(put_dir(DIR)), DirUse(1, 0))


def test_a_commit_is_refused_over_max_object_bytes_a_long_key_or_an_unreadable_file() raises:
    """A commit of more than `max_object_bytes` is `EFBIG`; one to a key
    past 1024 bytes `ENAMETOOLONG`; one whose staged file cannot be read
    `ENOENT` with the stage's words; one of no name `ENOENT`; none leaves a
    commit running. Catches: an object the upstream refuses after its whole
    upload, or a commit marked running for good by a failed read."""
    var rig = PutRig("put-commit-refused")
    var store = rig.open()
    var handle = store.create(put_dir(DIR), "big.part", START_MS)
    _ = store.write(handle, 1, Span(bytes_of("23")))
    _ = store.release(handle)
    store._settings.max_object_bytes = Optional(UInt64(2))
    assert_equal(_errno(rename_refusal(store, DIR, "big.part", "big")), EFBIG)
    var long = String()
    for _ in range(1020):
        long += "x"
    assert_equal(_errno(rename_refusal(store, DIR, "big.part", long)), ENAMETOOLONG)
    store._settings.max_object_bytes = None
    _ = store._files.remove(0)
    var refused = rename_refusal(store, DIR, "big.part", "big")
    assert_equal(_errno(refused), ENOENT)
    assert_true(String(refused.value()).endswith("the staged file is gone"))
    assert_equal(_errno(rename_refusal(store, DIR, "none.part", "none")), ENOENT)
    assert_equal(store.running(), 0)


def test_a_commit_at_the_bound_of_committed_names_lets_the_oldest_go() raises:
    """A commit with the committed names at their bound lets the oldest go
    (by commit time), enough for itself and a batch more down to 80%, and
    is never refused; the sweep trims them from above 90% to 80%. Catches:
    a commit refused for names only shown for convenience, or names that
    grow past their memory."""
    var rig = PutRig("put-commit-bound")
    rig.settings.committed_budget = 10
    var store = rig.open()
    for i in range(10):
        var name = String("f", i)
        _ = staged(store, DIR, String(name, ".part"), name)
        store.finish(
            store.rename(put_dir(DIR), String(name, ".part"), name).value().copy(), PutOutcome.CREATED, START_MS + UInt64(i)
        )
    assert_equal(store.committed_gauge(), Gauge(10, 10, 0))
    _ = staged(store, DIR, "g.part", "g")
    store.finish(store.rename(put_dir(DIR), "g.part", "g").value().copy(), PutOutcome.CREATED, START_MS + 20)
    # 10 held, 8 the low mark: the two oldest go, and g is shown.
    assert_equal(store.committed_gauge(), Gauge(9, 10, 2))
    assert_false(Bool(store.find(put_dir(DIR), "f0")))
    assert_false(Bool(store.find(put_dir(DIR), "f1")))
    assert_true(Bool(store.find(put_dir(DIR), "f2")))
    assert_true(Bool(store.find(put_dir(DIR), "g")))
    # 9 is not above 90% of 10: the sweep trims nothing.
    assert_equal(store.sweep(START_MS + 21), SweepReport(0, 0, 0, 0))
    _ = staged(store, DIR, "h.part", "h")
    store.finish(store.rename(put_dir(DIR), "h.part", "h").value().copy(), PutOutcome.CREATED, START_MS + 22)
    assert_equal(store.committed_gauge(), Gauge(10, 10, 2))
    # 10 is: the two oldest go, down to 80%.
    assert_equal(store.sweep(START_MS + 23), SweepReport(0, 0, 0, 2))
    assert_equal(store.committed_gauge(), Gauge(8, 10, 4))
    assert_false(Bool(store.find(put_dir(DIR), "f3")))
    assert_true(Bool(store.find(put_dir(DIR), "f4")))


def test_a_commit_at_a_bound_of_none_is_kept_over_it() raises:
    """With a bound of no committed names a commit is still recorded, kept
    over the bound. Catches: a commit refused, or lost, when no name can
    go."""
    var rig = PutRig("put-commit-none")
    rig.settings.committed_budget = 0
    var store = rig.open()
    _ = staged(store, DIR, "a.part", "a")
    store.finish(store.rename(put_dir(DIR), "a.part", "a").value().copy(), PutOutcome.ALREADY_STORED, START_MS)
    assert_true(Bool(store.find(put_dir(DIR), "a")))
    assert_equal(store.committed_gauge(), Gauge(1, 0, 0))


def test_a_staged_file_is_swept_at_the_stage_ttl_and_a_committed_name_at_its_ttl() raises:
    """A staged file is left one millisecond before the stage TTL from its
    create and swept at it: its name, its file and its handles go; a
    committed name is shown until the committed TTL from its commit.
    Catches: a file a slow job still writes swept early, or the stage
    never emptied."""
    var rig = PutRig("put-commit-sweep")
    var store = rig.open()
    var handle = written(store, DIR, "a.part", "abc")
    _ = staged(store, DIR, "c.part", "c")
    store.finish(store.rename(put_dir(DIR), "c.part", "c").value().copy(), PutOutcome.CREATED, START_MS + 100)
    var stage_ttl = rig.settings.stage_ttl_ms
    var committed_ttl = rig.settings.committed_ttl_ms
    assert_equal(store.sweep(START_MS + committed_ttl + 99), SweepReport(0, 0, 0, 0))
    assert_equal(store.sweep(START_MS + committed_ttl + 100), SweepReport(0, 1, 0, 0))
    assert_false(Bool(store.find(put_dir(DIR), "c")))
    assert_equal(store.sweep(START_MS + stage_ttl - 1), SweepReport(0, 0, 0, 0))
    assert_equal(store.sweep(START_MS + stage_ttl), SweepReport(1, 0, 0, 0))
    assert_false(Bool(store.find(put_dir(DIR), "a.part")))
    assert_equal(_errno(write_refusal(store, handle, 0, "x")), EBADF)
    var names = rig.stage_files()
    assert_equal(len(names), 1)
    assert_equal(names[0], "journal")
    # A clock behind a file's time sweeps nothing.
    _ = staged(store, DIR, "d.part", "d")
    assert_equal(store.sweep(START_MS - 1), SweepReport(0, 0, 0, 0))


def test_a_sweep_rewrites_a_journal_of_mostly_dead_lines() raises:
    """A journal of more than two lines for each live name and 64 more is
    rewritten by the sweep to the live names alone, and appends go after
    it; a journal under that is left. Catches: a journal that grows with
    every put the node ever took."""
    var rig = PutRig("put-commit-compact")
    var store = rig.open()
    for i in range(30):
        _ = staged(store, DIR, "x.part", String(i))
        store.unlink(put_dir(DIR), "x.part")
    _ = staged(store, DIR, "keep.part", "k")
    # 61 lines for one live name: not more than 2 + 64.
    assert_equal(store.journal_lines(), 61)
    _ = store.sweep(START_MS)
    assert_equal(store.journal_lines(), 61)
    for i in range(10):
        _ = staged(store, DIR, "y.part", String(i))
        store.unlink(put_dir(DIR), "y.part")
    _ = store.sweep(START_MS)
    assert_equal(store.journal_lines(), 1)
    assert_equal(rig.journal(), '{"op":"create","id":30,"dir":"cas/b/1/n","name":"keep.part","ms":1800000000000}\n')
    _ = staged(store, DIR, "z.part", "z")
    assert_equal(rig.journal().count("\n"), 2)
    assert_equal(store.journal_lines(), 2)


def test_a_failed_rewrite_keeps_the_journal() raises:
    """A rewrite that cannot write `journal.new` leaves the journal as it was
    and appends still go to it. Catches: a failed compaction that loses the
    journal, and with it every staged file at the next start."""
    var rig = PutRig("put-commit-compact-fails")
    var store = rig.open()
    for _ in range(40):
        _ = staged(store, DIR, "x.part", "x")
        store.unlink(put_dir(DIR), "x.part")
    makedirs(String(rig.stage, "/journal.new"), exist_ok=True)
    var before = rig.journal()
    _ = store.sweep(START_MS)
    assert_equal(rig.journal(), before)
    assert_equal(store.journal_lines(), 80)
    _ = staged(store, DIR, "y.part", "y")
    assert_equal(rig.journal().count("\n"), 81)


def test_a_finish_that_stores_is_no_refusal() raises:
    """A finish with the object stored is recorded, with no refusal. Catches:
    a stored object answered as an error to the job's rename."""
    var rig = PutRig("put-commit-no-refusal")
    var store = rig.open()
    _ = staged(store, DIR, "a.part", "a")
    var commit = store.rename(put_dir(DIR), "a.part", "a").value().copy()
    assert_false(Bool(finish_refusal(store, commit, PutOutcome.ALREADY_STORED)))
    assert_true(Bool(store.find(put_dir(DIR), "a")))


def test_committed_names_that_went_leave_the_order_of_the_oldest() raises:
    """Committed names swept at their TTL leave the order the bound lets go
    by: after 70 names went, a commit at the bound lets go of the oldest
    name still shown, not one that went. Catches: a bound that counts names
    already gone, or lets go of a name younger than one shown."""
    var rig = PutRig("put-commit-order")
    rig.settings.committed_budget = 72
    var store = rig.open()
    for i in range(70):
        var name = String("old", i)
        _ = staged(store, DIR, String(name, ".part"), name)
        store.finish(store.rename(put_dir(DIR), String(name, ".part"), name).value().copy(), PutOutcome.CREATED, START_MS)
    var later = START_MS + rig.settings.committed_ttl_ms
    for i in range(72):
        var name = String("new", i)
        _ = staged(store, DIR, String(name, ".part"), name)
        store.finish(
            store.rename(put_dir(DIR), String(name, ".part"), name).value().copy(), PutOutcome.CREATED, later + UInt64(i)
        )
        if i == 0:
            assert_equal(store.sweep(later).committed, 70)
    assert_equal(store.committed_gauge().held, 72)
    _ = staged(store, DIR, "last.part", "last")
    store.finish(store.rename(put_dir(DIR), "last.part", "last").value().copy(), PutOutcome.CREATED, later + 100)
    # 72 held, 57 the low mark: 15 go, the oldest first.
    assert_equal(store.committed_gauge(), Gauge(58, 72, 15))
    assert_false(Bool(store.find(put_dir(DIR), "new14")))
    assert_true(Bool(store.find(put_dir(DIR), "new15")))


def main() raises:
    test_a_commit_hands_over_the_object_and_shows_the_committed_name()
    test_a_commit_waits_for_the_last_handle()
    test_the_digest_of_the_name_must_be_the_digest_of_the_bytes()
    test_a_file_written_out_of_order_is_hashed_at_commit()
    test_a_failed_upload_leaves_the_file_staged_for_the_same_rename()
    test_a_running_commit_holds_its_file_and_its_key()
    test_a_commit_replaces_a_committed_name()
    test_a_commit_is_refused_over_max_object_bytes_a_long_key_or_an_unreadable_file()
    test_a_commit_at_the_bound_of_committed_names_lets_the_oldest_go()
    test_a_commit_at_a_bound_of_none_is_kept_over_it()
    test_a_staged_file_is_swept_at_the_stage_ttl_and_a_committed_name_at_its_ttl()
    test_a_sweep_rewrites_a_journal_of_mostly_dead_lines()
    test_a_failed_rewrite_keeps_the_journal()
    test_a_finish_that_stores_is_no_refusal()
    test_committed_names_that_went_leave_the_order_of_the_oldest()
