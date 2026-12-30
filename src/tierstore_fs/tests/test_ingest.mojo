# =============================================================================
# test_ingest.mojo: the put ingest's names, its ledger and its scan (the Rust
# release's crates/tierstore/src/server/put_ingest/names_tests.rs,
# ledger_tests.rs and scan_tests.rs).
# =============================================================================

from std.os import makedirs
from std.testing import assert_equal, assert_false, assert_true

from libc.at_calls import at_cwd, fchmodat, symlinkat
from libc.dir_walk import list_dir
from tstr_codec import TreeDigest

from tierstore_fs.ingest import GRACE_MS, Layout, Ledger, Name, Verdict, marker_of, name_of, scan
from tierstore_fs.put_testing import scratch, sha_hex, write_text

comptime HEX = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"


def _layout() -> Layout:
    var prefixes = List[String]()
    prefixes.append("cas/b/")
    prefixes.append("out/x/")
    return Layout(prefixes^)


def _hello() raises -> TreeDigest:
    return TreeDigest.from_hex(HEX)


def test_a_name_is_a_part_a_declaration_or_a_committed_file() raises:
    """A name not ending in `.part` is committed; `<name>.sha256-<hex>.part`
    declares `<name>`'s digest, the last mark counting; upper-case or short
    hex, a declared name that is a `.part` name or not a name, and a plain
    `.part` name are parts; a marker names the declaration. Catches: a
    job's half-written file put as committed, or a declaration missed so a
    committed file is refused."""
    var hello = _hello()
    assert_equal(name_of("pack"), Name(Name.COMMITTED, String(), None))
    assert_equal(name_of("pack.part"), Name(Name.PART, String(), None))
    assert_equal(name_of(String("pack.sha256-", HEX, ".part")), Name(Name.DECLARES, "pack", hello))
    assert_equal(
        name_of(String("a.sha256-", sha_hex("x"), ".sha256-", HEX, ".part")),
        Name(Name.DECLARES, String("a.sha256-", sha_hex("x")), hello),
    )
    assert_equal(name_of(String("pack.sha256-", String(HEX).upper(), ".part")).kind, Name.PART)
    assert_equal(name_of(String("pack.sha256-", String(HEX)[byte=0:63], ".part")).kind, Name.PART)
    assert_equal(name_of(String("x.part.sha256-", HEX, ".part")).kind, Name.PART)
    assert_equal(name_of(String("a b.sha256-", HEX, ".part")).kind, Name.PART)
    assert_equal(name_of(String(".sha256-", HEX, ".part")).kind, Name.PART)
    assert_equal(marker_of("pack", hello), String("pack.sha256-", HEX, ".part"))
    assert_equal(String(name_of("pack")), "Committed")
    assert_equal(String(name_of("p.part")), "Part")
    assert_equal(String(name_of(marker_of("pack", hello))), String("Declares(pack, ", HEX, ")"))
    assert_true(name_of("a") != name_of("a.part"))


def test_the_layout_places_put_directories_under_the_prefixes_alone() raises:
    """A put directory is a path at or under a prefix; the root and the
    directories on the way to a prefix are watched but hold no put
    directory; a path beside the prefixes, deeper than 32, or with a bad
    name is placed nowhere; a file is a name directly in a put directory
    whose key fits 1024 bytes; a directory is a prefix's own when a prefix
    starts at or under it. Catches: a file outside the prefixes put, or a
    prefix directory removed as abandoned."""
    var layout = _layout()
    assert_false(Bool(layout.dir("")))
    assert_equal(layout.dir("cas/b").value().as_str(), "cas/b")
    assert_equal(layout.dir("cas/b/1/n").value().as_str(), "cas/b/1/n")
    assert_false(Bool(layout.dir("cas")))
    assert_false(Bool(layout.dir("cas/c")))
    assert_false(Bool(layout.dir("cas/b/a b")))
    assert_true(layout.watched(""))
    assert_true(layout.watched("cas"))
    assert_true(layout.watched("out"))
    assert_true(layout.watched("cas/b/1"))
    assert_false(layout.watched("cas/c"))
    assert_false(layout.watched("other"))
    assert_false(layout.watched("cas/b/a b"))
    var deep = String("cas/b")
    for _ in range(30):
        deep += "/d"
    assert_true(layout.watched(deep))
    assert_false(layout.watched(String(deep, "/d")))
    assert_equal(layout.file("cas/b/1/n/pack").value(), "cas/b/1/n/pack")
    assert_false(Bool(layout.file("pack")))
    assert_false(Bool(layout.file("cas/pack")))
    assert_false(Bool(layout.file("cas/b/1/n/a b")))
    var long = String()
    for _ in range(250):
        long += "x"
    var far = String("cas/b/", long, "/", long, "/", long, "/", long)
    assert_false(Bool(layout.file(String(far, "/", long))))
    assert_true(layout.holds_prefix("cas"))
    assert_true(layout.holds_prefix("cas/b"))
    assert_false(layout.holds_prefix("cas/b/1"))
    assert_true(layout.holds_prefix("out/x"))


def test_the_ledger_stores_a_declared_file_once_and_waits_for_the_others() raises:
    """A declared committed file is to be stored with its digest, and is
    running until done; done keeps its declaration (try again) or forgets
    it; the last declaration wins; a declaration of a waiting file says it
    waited. Catches: one file put twice at once, or a failed put never
    tried again."""
    var ledger = Ledger()
    var hello = _hello()
    var other = TreeDigest.from_hex(sha_hex("other"))
    assert_false(ledger.declare("cas/b/1/n/a", other))
    assert_false(ledger.declare("cas/b/1/n/a", hello))
    assert_equal(ledger.verdict("cas/b/1/n/a", 0), Verdict(Verdict.STORE, hello))
    assert_equal(ledger.verdict("cas/b/1/n/a", 0), Verdict(Verdict.RUNNING, None))
    assert_true(ledger.busy("cas/b/1/n"))
    assert_false(ledger.busy("cas/b/1"))
    ledger.done("cas/b/1/n/a", False)
    assert_equal(ledger.verdict("cas/b/1/n/a", 0), Verdict(Verdict.STORE, hello))
    ledger.done("cas/b/1/n/a", True)
    assert_equal(ledger.verdict("cas/b/1/n/a", 0), Verdict(Verdict.WAIT, None))
    assert_true(ledger.declare("cas/b/1/n/a", hello))
    assert_equal(ledger.verdict("cas/b/1/n/a", 1), Verdict(Verdict.STORE, hello))
    ledger.drop_running()
    assert_false(ledger.busy("cas/b/1/n"))
    assert_equal(String(Verdict(Verdict.STORE, hello)), String("Store(", HEX, ")"))
    assert_equal(String(Verdict(Verdict.RUNNING, None)), "Running")
    assert_equal(String(Verdict(Verdict.WAIT, None)), "Wait")
    assert_equal(String(Verdict(Verdict.REFUSE, None)), "Refuse")


def test_an_undeclared_file_is_refused_at_the_grace_and_a_clock_going_back_never_refuses() raises:
    """A committed file with no declaration waits from when it was first
    found until one ms before the grace and is refused at it, once (found
    again, it waits anew); a clock behind its finding never refuses it.
    Catches: a file refused before a job could declare it, or never."""
    var ledger = Ledger()
    assert_equal(ledger.verdict("cas/b/1/n/a", 1000), Verdict(Verdict.WAIT, None))
    assert_equal(ledger.verdict("cas/b/1/n/a", 1000 + GRACE_MS - 1), Verdict(Verdict.WAIT, None))
    assert_equal(ledger.verdict("cas/b/1/n/a", 1000 + GRACE_MS), Verdict(Verdict.REFUSE, None))
    assert_equal(ledger.verdict("cas/b/1/n/a", 1000 + GRACE_MS), Verdict(Verdict.WAIT, None))
    assert_equal(ledger.verdict("cas/b/1/n/b", 5000), Verdict(Verdict.WAIT, None))
    assert_equal(ledger.verdict("cas/b/1/n/b", 10), Verdict(Verdict.WAIT, None))


def test_the_ledger_keeps_only_the_live_directories_but_the_running_puts() raises:
    """Keeping only the live directories forgets the declarations and the
    waiting files of the others, but not those of a put running. Catches: a
    ledger that grows with every job directory ever seen, or a running put
    forgotten."""
    var ledger = Ledger()
    var hello = _hello()
    _ = ledger.declare("cas/b/1/n/a", hello)
    _ = ledger.declare("cas/b/2/n/a", hello)
    _ = ledger.declare("cas/b/3/n/a", hello)
    _ = ledger.verdict("cas/b/3/n/a", 0)
    _ = ledger.verdict("cas/b/2/n/w", 0)
    _ = ledger.verdict("cas/b/1/n/w", 0)
    var live = List[String]()
    live.append("cas/b/1/n")
    ledger.keep_only(live)
    var sizes = ledger.sizes()
    assert_equal(sizes[0], 2)
    assert_equal(sizes[1], 1)
    assert_equal(sizes[2], 1)


def test_a_scan_lists_each_put_directory_with_its_committed_files_and_declarations() raises:
    """A scan of the root lists each put directory at any depth, in byte
    order, with its committed files and its declarations sorted by name
    (parts and bad names left out, links neither walked nor listed), and
    walks only the watched directories; an empty root lists none. Catches:
    a file outside a put directory put, a link followed out of the root,
    or a declaration missed."""
    var root = scratch("ingest-scan")
    assert_equal(len(scan(root, _layout()).paths()), 0)
    makedirs(String(root, "/cas/b/1/n/sub"), exist_ok=True)
    makedirs(String(root, "/other/cas/b"), exist_ok=True)
    write_text(String(root, "/cas/b/1/n/pack"), "hello")
    write_text(String(root, "/cas/b/1/n/b.part"), "half")
    write_text(String(root, "/cas/b/1/n/a b"), "bad")
    write_text(String(root, "/cas/b/1/n/", marker_of("zeta", _hello())), "")
    write_text(String(root, "/cas/b/1/n/", marker_of("alpha.b", _hello())), "")
    write_text(String(root, "/cas/b/1/n/", marker_of("alpha", _hello())), "")
    write_text(String(root, "/cas/b/1/n/sub/deep"), "d")
    write_text(String(root, "/cas/top"), "not in a put directory")
    write_text(String(root, "/other/cas/b/x"), "beside")
    write_text(String(root, "/elsewhere"), "linked")
    symlinkat(String(root, "/elsewhere"), at_cwd(), String(root, "/cas/b/1/n/link"))
    symlinkat(String(root, "/other"), at_cwd(), String(root, "/cas/b/1/n/linked-dir"))
    var found = scan(root, _layout())
    var paths = found.paths()
    assert_equal(len(paths), 4)
    assert_equal(paths[0], "cas/b")
    assert_equal(paths[1], "cas/b/1")
    assert_equal(paths[2], "cas/b/1/n")
    assert_equal(paths[3], "cas/b/1/n/sub")
    var listed = found.dirs["cas/b/1/n"].copy()
    assert_equal(len(listed.committed), 1)
    assert_equal(listed.committed[0], "pack")
    assert_equal(len(listed.declared), 3)
    assert_equal(listed.declared[0][0], "alpha")
    assert_equal(listed.declared[1][0], "alpha.b")
    assert_equal(listed.declared[2][0], "zeta")
    assert_true(listed.declared[0][1] == _hello())
    assert_true(listed.changed_ms > 0)
    assert_equal(found.dirs["cas/b/1/n/sub"].committed[0], "deep")
    assert_equal(len(found.dirs["cas/b"].committed), 0)


def test_a_directory_that_cannot_be_read_is_left_out() raises:
    """A put directory that cannot be listed is left out, with what is
    under it, and the others are listed. Catches: one unreadable directory
    that stops the scan of every job's files."""
    var root = scratch("ingest-scan-unreadable")
    makedirs(String(root, "/cas/b/1"), exist_ok=True)
    makedirs(String(root, "/cas/b/2"), exist_ok=True)
    write_text(String(root, "/cas/b/2/pack"), "p")
    fchmodat(at_cwd(), String(root, "/cas/b/1"), 0)
    # A process that may read every directory lists it, as an empty one.
    var readable = True
    try:
        _ = list_dir(String(root, "/cas/b/1"))
    except:
        readable = False
    var found = scan(root, _layout())
    fchmodat(at_cwd(), String(root, "/cas/b/1"), 0o755)
    var paths = found.paths()
    assert_equal(len(paths), 3 if readable else 2)
    assert_equal(String("cas/b/1") in found.dirs, readable)
    assert_equal(found.dirs["cas/b/2"].committed[0], "pack")
    assert_false(Bool(scan(String(root, "/missing"), _layout()).paths()))


def test_verdicts_differ_by_their_digest() raises:
    """Two store verdicts of different digests differ. Catches: a verdict
    compared by its kind alone, which would put a file with another
    digest."""
    assert_true(Verdict(Verdict.STORE, _hello()) != Verdict(Verdict.STORE, TreeDigest.from_hex(sha_hex("x"))))
    assert_true(Verdict(Verdict.STORE, _hello()) != Verdict(Verdict.WAIT, None))

def main() raises:
    test_a_name_is_a_part_a_declaration_or_a_committed_file()
    test_the_layout_places_put_directories_under_the_prefixes_alone()
    test_the_ledger_stores_a_declared_file_once_and_waits_for_the_others()
    test_an_undeclared_file_is_refused_at_the_grace_and_a_clock_going_back_never_refuses()
    test_the_ledger_keeps_only_the_live_directories_but_the_running_puts()
    test_a_scan_lists_each_put_directory_with_its_committed_files_and_declarations()
    test_a_directory_that_cannot_be_read_is_left_out()
    test_verdicts_differ_by_their_digest()
