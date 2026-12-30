# =============================================================================
# test_put_journal.mojo: the journal of the put directory, held to the Rust
# release's fixtures (the Rust release's
# crates/tierstore/src/server/treefs/put/journal_tests.rs).
#
# The fixtures are komira-ai/tierstore's
# crates/tierstore/tests/stored_formats/fixtures/fs_put_journal.jsonl
# (SHA-256 dbe54dbc658bf716989d46c0a4ca054cc35d94a798f851b48da64fe60d2a1ed4)
# and fs_put_journal_newer.jsonl
# (SHA-256 a0ee2e7377f2ce327be83ab6b9d9225d4edf0f3c407c5d7b61387f78b1593a41),
# read at their path in the repository: both releases are held to the same
# bytes.
# =============================================================================

from std.os import makedirs
from std.testing import assert_equal, assert_false, assert_raises, assert_true

from crypto import hex_lower_array_32, sha256
from tstr_codec import TreeDigest

from tierstore_fs.put_journal import Journal, Record, decode, encode
from tierstore_fs.put_replay import Entry, apply, live_records
from tierstore_fs.put_testing import bytes_of, read_text, scratch, sha_hex, text_of, write_text

comptime FIXTURES = "crates/tierstore/tests/stored_formats/fixtures/"
comptime HELLO = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"


def _fixture(name: String) raises -> List[UInt8]:
    var bytes: List[UInt8]
    with open(String(FIXTURES, name), "r") as file:
        bytes = file.read_bytes()
    assert_true(len(bytes) > 0, String("the fixture is empty: ", name))
    return bytes^


def _records() -> List[Record]:
    var records = List[Record]()
    records.append(Record.create(0, "cas/b/1/n", "L0.part", 1800000000000))
    records.append(Record.create(1, "cas/b/1/n", "pack.part", 1800000000001))
    records.append(Record.rename(1, String("pack.sha256-", HELLO, ".part")))
    records.append(Record.commit(1, "pack", HELLO, 5, 1800000000002))
    records.append(Record.remove(0))
    return records^


def test_the_fixtures_are_the_bytes_named() raises:
    """Each fixture has the SHA-256 this file names for it. Catches: a
    fixture changed in place, which would hold both releases to new bytes
    unseen."""
    var journal = _fixture("fs_put_journal.jsonl")
    var newer = _fixture("fs_put_journal_newer.jsonl")
    assert_equal(hex_lower_array_32(sha256(Span(journal))), "dbe54dbc658bf716989d46c0a4ca054cc35d94a798f851b48da64fe60d2a1ed4")
    assert_equal(hex_lower_array_32(sha256(Span(newer))), "a0ee2e7377f2ce327be83ab6b9d9225d4edf0f3c407c5d7b61387f78b1593a41")


def test_the_fixture_reads_to_its_records() raises:
    """fs_put_journal.jsonl reads to its five records, in order, none
    skipped. Catches: a member read from the wrong key, or an operation read
    as another."""
    var decoded = decode(Span(_fixture("fs_put_journal.jsonl")))
    assert_equal(decoded.skipped, 0)
    var expected = _records()
    assert_equal(len(decoded.records), len(expected))
    for i in range(len(expected)):
        assert_equal(decoded.records[i], expected[i])


def test_the_records_are_written_as_the_fixture() raises:
    """The five records encode to the fixture's bytes exactly: members in the
    Rust release's order, no spaces, one line each. Catches: a member order
    or a spacing the Rust release would read but a byte compare would not,
    and the newline left off."""
    var out = List[UInt8]()
    for record in _records():
        out.extend(encode(record))
    assert_equal(text_of(out), text_of(_fixture("fs_put_journal.jsonl")))


def test_a_string_is_escaped_as_the_rust_release_escapes_it() raises:
    """A name with a quote, a backslash and a non-ASCII letter is written as
    serde_json writes it, and reads back to itself. Catches: an escape the
    Rust release would write otherwise, or one that does not read back."""
    var record = Record.create(9, "out/q", 'a"b\\cé.part', 7)
    var line = text_of(encode(record))
    assert_equal(line, String('{"op":"create","id":9,"dir":"out/q","name":"a\\"b\\\\cé.part","ms":7}\n'))
    var back = decode(Span(encode(record)))
    assert_equal(back.records[0], record)
    assert_equal(String(record), String('{"op":"create","id":9,"dir":"out/q","name":"a\\"b\\\\cé.part","ms":7}'))


def test_a_newer_journal_is_read_and_its_unknown_lines_skipped() raises:
    """fs_put_journal_newer.jsonl, with members this release does not know,
    an operation it does not know and a torn last line, reads to its three
    records with two lines skipped, and applies to the committed L1. Catches:
    a journal of a later release refused whole, or an unknown member taken
    as a broken line."""
    var decoded = decode(Span(_fixture("fs_put_journal_newer.jsonl")))
    assert_equal(decoded.skipped, 2)
    assert_equal(len(decoded.records), 3)
    assert_equal(decoded.records[0], Record.create(4, "cas/b/2/n", "L1.part", 1800000000000))
    assert_equal(decoded.records[1], Record.rename(4, String("L1.sha256-", HELLO, ".part")))
    assert_equal(decoded.records[2], Record.commit(4, "L1", HELLO, 5, 1800000000003))
    var applied = apply(decoded.records)
    assert_equal(applied.skipped, 0)
    assert_equal(len(applied.entries), 1)
    var expected = Entry("cas/b/2/n", "L1", 1800000000003, 5, TreeDigest.from_hex(HELLO))
    assert_equal(applied.entries[4], expected)


def test_the_fixture_applied_leaves_the_committed_name() raises:
    """fs_put_journal.jsonl applied leaves pack committed with its digest,
    size and commit time, and the removed L0 gone; its live records are a
    create and a commit. Catches: a remove that leaves the name, or a commit
    that keeps the create's time."""
    var applied = apply(decode(Span(_fixture("fs_put_journal.jsonl"))).records)
    assert_equal(applied.skipped, 0)
    assert_equal(len(applied.entries), 1)
    var expected = Entry("cas/b/1/n", "pack", 1800000000002, 5, TreeDigest.from_hex(HELLO))
    assert_equal(applied.entries[1], expected)
    var live = live_records(applied.entries)
    assert_equal(len(live), 2)
    assert_equal(live[0], Record.create(1, "cas/b/1/n", "pack", 1800000000002))
    assert_equal(live[1], Record.commit(1, "pack", HELLO, 5, 1800000000002))
    # The live records apply to the same names.
    var again = apply(live)
    assert_equal(again.skipped, 0)
    assert_equal(again.entries[1], expected)


def test_a_line_that_does_not_read_is_skipped_and_an_empty_one_is_not_counted() raises:
    """Lines that are not an object, miss a member, carry one twice, carry
    one of another type (a string, a fraction or a negative number for a
    number; a number for a string) or name no `op` are each skipped and
    counted; empty lines are neither; the lines around them read. Catches: a
    broken line that stops the start, or one read with a member made up."""
    var text = String(
        '{"op":"remove","id":1}\n',
        "\n",
        "[1,2]\n",
        '{"op":"remove"}\n',
        '{"op":"remove","id":1,"id":2}\n',
        '{"op":"remove","id":"1"}\n',
        '{"op":"remove","id":1.5}\n',
        '{"op":"remove","id":-1}\n',
        '{"op":"rename","id":1,"name":7}\n',
        '{"id":1}\n',
        '{"op":"create","id":1,"dir":"d","name":"n.part"}\n',
        '{"op":"commit","id":1,"name":"n","sha256":"x","size":5}\n',
        "\n",
        '{"op":"remove","id":2}\n',
    )
    var decoded = decode(Span(bytes_of(text)))
    assert_equal(decoded.skipped, 10)
    assert_equal(len(decoded.records), 2)
    assert_equal(decoded.records[0], Record.remove(1))
    assert_equal(decoded.records[1], Record.remove(2))
    assert_equal(len(decode(Span(List[UInt8]())).records), 0)


def test_what_cannot_be_applied_is_skipped_and_counted() raises:
    """A create of a bad directory or name, a number used or a name held; a
    rename of no entry, of a committed one, to a final name, to a bad name
    or to a name held; a commit of a bad digest, to a `.part` name or of a
    committed entry; a remove of no entry: each is skipped and counted, and
    a staged entry left with a final name is dropped and counted. A commit
    replaces the name it takes, and the same name in another directory is
    another name. Catches: a journal line that could make two entries hold
    one name, or a staged file shown under a final name."""
    var records = List[Record]()
    records.append(Record.create(1, "cas/b/1/n", "a.part", 10))
    records.append(Record.create(2, "cas//n", "b.part", 10))
    records.append(Record.create(2, "cas/b/1/n", "b c.part", 10))
    records.append(Record.create(1, "cas/b/1/n", "c.part", 10))
    records.append(Record.create(2, "cas/b/1/n", "a.part", 10))
    records.append(Record.create(2, "cas/b/2/n", "a.part", 10))
    records.append(Record.rename(9, "x.part"))
    records.append(Record.rename(1, "final"))
    records.append(Record.rename(1, "bad name.part"))
    records.append(Record.rename(1, "a.part"))
    records.append(Record.commit(1, "a", "not hex", 5, 11))
    records.append(Record.commit(1, "a.part", HELLO, 5, 11))
    records.append(Record.commit(1, "bad name", HELLO, 5, 11))
    records.append(Record.commit(1, "a", HELLO, 5, 11))
    records.append(Record.commit(1, "b", HELLO, 5, 12))
    records.append(Record.rename(1, "y.part"))
    records.append(Record.create(3, "cas/b/1/n", "z.part", 13))
    records.append(Record.commit(3, "a", HELLO, 6, 14))
    records.append(Record.remove(8))
    records.append(Record.create(4, "cas/b/1/n", "final", 15))
    var applied = apply(records)
    # Skipped: the four bad creates, the four bad renames, the three bad
    # commits, the commit and the rename of a committed entry, the remove,
    # and the staged entry 4 with a final name.
    assert_equal(applied.skipped, 15)
    assert_equal(len(applied.entries), 2)
    assert_equal(applied.entries[2], Entry("cas/b/2/n", "a.part", 10, 0))
    assert_equal(applied.entries[3], Entry("cas/b/1/n", "a", 14, 6, TreeDigest.from_hex(HELLO)))


def test_a_rewrite_replaces_the_journal_and_appends_go_after_it() raises:
    """A rewrite writes its records as the whole journal, leaves no
    `journal.new`, counts its lines, and an append goes after them; reading
    a stage with no journal gives no bytes. Catches: a rewrite that appends
    to the old journal, or an append that overwrites the rewrite."""
    var dir = scratch("put-journal-rewrite")
    assert_equal(len(Journal.read(dir)), 0)
    write_text(String(dir, "/journal"), "old line\n")
    var records = _records()
    var journal = Journal.rewrite(dir, records)
    assert_equal(journal.lines(), 5)
    journal.append(Record.remove(1))
    assert_equal(journal.lines(), 6)
    var expected = text_of(_fixture("fs_put_journal.jsonl"))
    expected += '{"op":"remove","id":1}\n'
    assert_equal(text_of(Journal.read(dir)), expected)
    assert_false(Bool(_exists(String(dir, "/journal.new"))))


def test_a_rewrite_begun_replaces_the_journal_only_at_its_finish() raises:
    """A rewrite begun leaves `journal` as it was until its finish, which
    appends the records given then and renames the new file over it.
    Catches: a journal replaced before the records made meanwhile are in
    it, which a crash would lose."""
    var dir = scratch("put-journal-begun")
    write_text(String(dir, "/journal"), "old line\n")
    var journal = Journal.begin_rewrite(dir, _records())
    assert_equal(read_text(String(dir, "/journal")), "old line\n")
    var meanwhile = List[Record]()
    meanwhile.append(Record.remove(1))
    journal.finish_rewrite(meanwhile)
    assert_equal(journal.lines(), 6)
    var expected = text_of(_fixture("fs_put_journal.jsonl"))
    expected += '{"op":"remove","id":1}\n'
    assert_equal(read_text(String(dir, "/journal")), expected)


def test_a_journal_that_cannot_be_read_or_written_is_an_error() raises:
    """A journal that is a directory cannot be read; a rewrite into a missing
    directory cannot begin; a finish whose rename fails raises and leaves
    the journal. Catches: an unreadable journal taken as an empty one, which
    would drop every staged file at a start."""
    var dir = scratch("put-journal-broken")
    makedirs(String(dir, "/journal"), exist_ok=True)
    with assert_raises():
        _ = Journal.read(dir)
    with assert_raises():
        _ = Journal.rewrite(String(dir, "/missing"), _records())
    var other = scratch("put-journal-rename")
    var journal = Journal.begin_rewrite(other, _records())
    makedirs(String(other, "/journal/inside"), exist_ok=True)
    with assert_raises():
        journal.finish_rewrite(List[Record]())


def _exists(path: String) -> Bool:
    try:
        with open(path, "r") as _file:
            return True
    except:
        return False


def main() raises:
    test_the_fixtures_are_the_bytes_named()
    test_the_fixture_reads_to_its_records()
    test_the_records_are_written_as_the_fixture()
    test_a_string_is_escaped_as_the_rust_release_escapes_it()
    test_a_newer_journal_is_read_and_its_unknown_lines_skipped()
    test_the_fixture_applied_leaves_the_committed_name()
    test_a_line_that_does_not_read_is_skipped_and_an_empty_one_is_not_counted()
    test_what_cannot_be_applied_is_skipped_and_counted()
    test_a_rewrite_replaces_the_journal_and_appends_go_after_it()
    test_a_rewrite_begun_replaces_the_journal_only_at_its_finish()
    test_a_journal_that_cannot_be_read_or_written_is_an_error()
