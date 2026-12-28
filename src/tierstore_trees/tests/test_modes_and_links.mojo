# =============================================================================
# test_modes_and_links.mojo: the modes and the links of a folder survive into
# the list a put stores (crates/tierstore/src/folder_tree_tests.rs,
# `modes_are_0755_for_a_file_its_owner_may_run_else_0644_and_0755_for_a_folder`
# and `a_link_is_recorded_with_its_target_and_not_followed`).
#
# Each case writes the list the tree must have by hand, with tstree_codec's
# encoder, and compares it byte for byte with the list `tree_from_folder`
# makes and with the list a put stores at `<folder>l/<id>`. The files are
# empty, so no packing decides a byte of these lists.
# =============================================================================

from std.os import makedirs
from std.testing import assert_equal, assert_true

from libc.at_calls import at_cwd, fchmodat, symlinkat
from tstr_codec import BlobSource, TreeDigest
from tstree_codec import ListEntry, TreeList, encode_v2

from tierstore_trees.folder_tree import tree_from_folder
from tierstore_trees.memory_store import MemoryStore
from tierstore_trees.seams import CountingDice, LinesSpeaker, VirtualTicks
from tierstore_trees.testing import scratch, write_file
from tierstore_trees.tree_lock import LockKind
from tierstore_trees.tree_put import Put
from tierstore_trees.tree_verb import finish_put

comptime FOLDER = ".tierstore/"


def _empty(path: String, mode: UInt16) raises -> ListEntry:
    """The entry of an empty file at `path` of `mode`: size 0, no object, the
    SHA-256 of no bytes."""
    var none = List[UInt8]()
    return ListEntry.file(path, mode, 0, None, Optional[TreeDigest](TreeDigest.of(Span(none))))


def _stored_list(root: String) raises -> List[UInt8]:
    """The list a put of `root` stores at `<folder>l/<id>`."""
    var tree = tree_from_folder(root, FOLDER)
    var put = Put(MemoryStore(), VirtualTicks(0), CountingDice(1), LinesSpeaker(), FOLDER, LockKind.PUT)
    assert_equal(finish_put(put, root, tree, None), 0)
    return put.store.bytes_of(String(FOLDER, "l/", tree.id.hex()))


def test_modes_are_0755_for_a_file_its_owner_may_run_else_0644() raises:
    """Files of modes 0700 and 0500 are 0755, of 0600 and 0640 are 0644, a
    folder of mode 0700 is 0755 and a file in it 0644: only whether the owner
    may run a file is kept."""
    var root = scratch("modes")
    write_file(String(root, "/run-0700"), List[UInt8](), 0o700)
    write_file(String(root, "/run-0500"), List[UInt8](), 0o500)
    write_file(String(root, "/data-0600"), List[UInt8](), 0o600)
    write_file(String(root, "/data-0640"), List[UInt8](), 0o640)
    makedirs(String(root, "/private"), exist_ok=True)
    write_file(String(root, "/private/inside"), List[UInt8](), 0o644)
    fchmodat(at_cwd(), String(root, "/private"), 0o700)
    var entries = List[ListEntry]()
    entries.append(ListEntry.dir("private", 0o755))
    entries.append(_empty("data-0600", 0o644))
    entries.append(_empty("data-0640", 0o644))
    entries.append(_empty("private/inside", 0o644))
    entries.append(_empty("run-0500", 0o755))
    entries.append(_empty("run-0700", 0o755))
    var expected = encode_v2(TreeList(entries^))
    var tree = tree_from_folder(root, FOLDER)
    assert_true(tree.list == expected)
    assert_equal(len(tree.objects), 0)
    assert_true(_stored_list(root) == expected)


def test_a_link_is_recorded_with_its_target_and_not_followed() raises:
    """Links to a file, to nothing, to a folder, to an absolute path and out
    of the folder are each recorded with their target as written, and nothing
    below the link to a folder is walked."""
    var root = scratch("links")
    write_file(String(root, "/data"), List[UInt8](), 0o644)
    makedirs(String(root, "/sub"), exist_ok=True)
    write_file(String(root, "/sub/inside"), List[UInt8](), 0o644)
    symlinkat("data", at_cwd(), String(root, "/to-file"))
    symlinkat("nowhere/gone", at_cwd(), String(root, "/to-missing"))
    symlinkat("sub", at_cwd(), String(root, "/to-dir"))
    symlinkat("/absolute/elsewhere", at_cwd(), String(root, "/to-absolute"))
    symlinkat("../outside", at_cwd(), String(root, "/to-outside"))
    var entries = List[ListEntry]()
    entries.append(ListEntry.dir("sub", 0o755))
    entries.append(_empty("data", 0o644))
    entries.append(_empty("sub/inside", 0o644))
    entries.append(ListEntry.symlink("to-absolute", "/absolute/elsewhere"))
    entries.append(ListEntry.symlink("to-dir", "sub"))
    entries.append(ListEntry.symlink("to-file", "data"))
    entries.append(ListEntry.symlink("to-missing", "nowhere/gone"))
    entries.append(ListEntry.symlink("to-outside", "../outside"))
    var expected = encode_v2(TreeList(entries^))
    var tree = tree_from_folder(root, FOLDER)
    assert_true(tree.list == expected)
    assert_equal(tree.files, 2)
    assert_equal(tree.folders, 1)
    assert_true(_stored_list(root) == expected)


def test_a_file_its_owner_may_run_keeps_0755_with_its_bytes_in_a_pack() raises:
    """A file with bytes keeps its mode as an empty one does: the list names
    its pack and offset beside the mode."""
    var root = scratch("modes_with_bytes")
    var bytes = List[UInt8]()
    for b in String("#!/bin/sh\n").as_bytes():
        bytes.append(b)
    write_file(String(root, "/tool"), bytes, 0o755)
    var tree = tree_from_folder(root, FOLDER)
    assert_equal(len(tree.objects), 1)
    var entries = List[ListEntry]()
    var sha = TreeDigest.of(Span(bytes))
    entries.append(
        ListEntry.file(
            "tool",
            0o755,
            UInt64(len(bytes)),
            Optional[BlobSource](BlobSource(tree.objects[0].key, 0)),
            Optional[TreeDigest](sha),
        )
    )
    assert_true(tree.list == encode_v2(TreeList(entries^)))


def main() raises:
    test_modes_are_0755_for_a_file_its_owner_may_run_else_0644()
    test_a_link_is_recorded_with_its_target_and_not_followed()
    test_a_file_its_owner_may_run_keeps_0755_with_its_bytes_in_a_pack()
    print("test_modes_and_links: PASS")
