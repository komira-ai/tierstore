# =============================================================================
# test_fs_v1_list.mojo: a tree a run asked for by a version 1 tree list
# appears in the mount (docs/design/mojo-tierstore.md, step T12: "a version 1
# manifest attaches").
#
# The mount provider (step T11) reads a version 1 list, builds the records of
# its tree and places it at the source's path; the core finds it there. The
# Rust release no longer reads a version 1 manifest in the core itself (a
# digest under `trees/` that is no placement is read only as a tree of folder
# records, through the read path of a later step), so neither does this port:
# the list's digest under `trees/` is not found.
#
# The list is crates/tierstore/tests/stored_formats/fixtures/tree_list_v1.jsonl
# of this repository (SHA-256
# 023648314980adbd93d7c8645877befef1fe92c36b0cd3cc61d84ec2e31f1c40), staged by
# BUCK's `test_data`.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache.tree_state import read_file
from tstr_codec import TreeDigest

from tierstore_trees.fs_core import TREE_TTL_S
from tierstore_trees.fs_ino import TREES, ino_of
from tierstore_trees.fs_testing import (
    FIXTURES,
    Listing,
    attr_text,
    empty_core,
    lookup_said,
    readlink_said,
    walk,
)
from tierstore_trees.memory_store import MemoryStore
from tierstore_trees.provider_names import SourceId
from tierstore_trees.provider_prepare import STAGE_PLACED, prepare_source

comptime T = TREE_TTL_S
comptime LIST_KEY = "lists/v1"


def test_a_tree_of_a_version_1_list_appears_at_its_source_path() raises:
    """The fixture list, prepared by the mount provider for a source, is
    found at the source's path: its root lists `bin include lib share tmp`,
    `bin/cc` is a file 0755 of 1048576 bytes, `tmp` keeps its mode 01777,
    `include/empty.h` is empty, `share/doc.txt` has 12 bytes and `lib` says
    `bin`; the list's digest under `trees/` is not found. Catches: a tree of
    a version 1 list the mount cannot show, or modes of the list lost on the
    way through its records."""
    var core = empty_core("fs-v1")
    var bytes = read_file(String(FIXTURES, "tree_list_v1.jsonl"))
    var digest = TreeDigest.of(Span(bytes))
    var reader = MemoryStore()
    reader.plant(LIST_KEY, bytes^)
    var id = SourceId("agent", "run", 0, 0)
    var now = core.ticks().now
    var outcome = prepare_source(reader, core.trees(), id, LIST_KEY, digest, "cas/", 1 << 20, now)
    assert_equal(outcome.stage, STAGE_PLACED, outcome.why)
    var root = walk(core, id.path())
    assert_equal(root.ttl_s, 0)
    var listing = Listing()
    core.readdir(root.attr.ino, 2, listing)
    var names = String()
    for i in range(len(listing.items)):
        names += String(listing.items[i].name, " ")
    assert_equal(names, "bin include lib share tmp ")
    var base = id.path()
    assert_equal(String(walk(core, String(base, "/bin/cc"))), attr_text(ino_of(1, 2), "file", 0o755, 1048576, 1, T))
    var tmp = walk(core, String(base, "/tmp"))
    assert_equal(tmp.attr.perm, 0o1777)
    assert_equal(walk(core, String(base, "/include/empty.h")).attr.size, 0)
    assert_equal(walk(core, String(base, "/share/doc.txt")).attr.size, 12)
    assert_equal(readlink_said(core, walk(core, String(base, "/lib")).attr.ino), "bin")
    assert_equal(lookup_said(core, TREES, digest.hex()), "ENOENT")


def main() raises:
    test_a_tree_of_a_version_1_list_appears_at_its_source_path()
