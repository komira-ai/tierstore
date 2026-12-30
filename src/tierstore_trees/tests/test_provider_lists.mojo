# =============================================================================
# test_provider_lists.mojo: what the preparation of a source makes of the L2
# sidecar and the list it reads: a sidecar of another tree, of an unknown
# version, of no known form, or a version 1 list where the sidecar should be,
# is refused with its reason, and the tree is not placed. It ports the cases
# of the Rust release's crates/tierstore/src/server/provider/
# prepare_v2_tests.rs and prepare_list_tests.rs that read no file.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_trees.folder_tree import tree_from_folder
from tierstore_trees.provider_testing import Rig, path_of, source
from tierstore_trees.testing import scratch, write_file


def _mount(mut rig: Rig, run: String) -> String:
    var prepared = rig.prepare_said(source(run, 0), rig.key.copy())
    if prepared != "ok":
        return prepared
    return rig.mount_said(source(run, 0))


def _refused(mut rig: Rig) -> String:
    """The start of the refusal of the rig's sidecar."""
    return String("9 the L2 sidecar ", rig.sidecar, " is refused: ")


def test_a_sidecar_of_another_tree_is_refused() raises:
    """The sidecar of another folder's tree at the rig's sidecar key is
    refused naming both trees, and nothing is placed. Catches a tree placed
    from another tree's list."""
    var rig = Rig("lists-other-tree")
    var folder = String(scratch("lists-other-tree-folder"), "/folder")
    write_file(String(folder, "/only"), List[UInt8](), 0o644)
    var other = tree_from_folder(folder, "cas/")
    rig.provider.reader().plant(rig.sidecar, other.manifest.copy())
    assert_equal(
        _mount(rig, "js.1"),
        String(_refused(rig), "tree list L2: the list is of tree ", other.id.hex(), ", not ", rig.tree.id.hex()),
    )
    assert_equal(len(rig.paths()), 0)


def test_a_sidecar_of_no_known_form_is_refused() raises:
    """Bytes that are not an L2 list at the sidecar key are refused as `bad
    magic`; a sidecar cut to its first 100 bytes is refused as truncated;
    neither is placed, and the list is not read for them. Catches a broken
    sidecar taken for a missing one, or a tree placed from it."""
    var rig = Rig("lists-corrupt")
    var garbage = List[UInt8]()
    for i in range(300):
        garbage.append(UInt8(i % 7))
    rig.provider.reader().plant(rig.sidecar, garbage^)
    assert_equal(_mount(rig, "js.1"), String(_refused(rig), "tree list L2: bad magic"))
    var cut = List[UInt8]()
    for i in range(100):
        cut.append(rig.tree.manifest[i])
    rig.provider.reader().plant(rig.sidecar, cut^)
    assert_true(_mount(rig, "js.2").startswith(String(_refused(rig), "tree list L2: header: ")))
    assert_equal(rig.gets(rig.key), 0)
    assert_equal(len(rig.paths()), 0)


def test_a_sidecar_of_an_unknown_version_or_a_list_in_its_place_is_unsupported() raises:
    """A sidecar of major version 2 is `tree list not supported:
    unknown_version`; a version 1 list at the sidecar key is `tree list not
    supported: v1_list`; neither is placed. Catches a later version read as
    this one, or a list of the wrong kind taken as a sidecar."""
    var rig = Rig("lists-unsupported")
    var later = rig.tree.manifest.copy()
    later[8] = 2
    rig.provider.reader().plant(rig.sidecar, later^)
    assert_equal(_mount(rig, "js.1"), "9 tree list not supported: unknown_version")
    var v1 = List[UInt8]()
    v1.extend(Span('{"format":"tierstore.tree-list","version":1}\n'.as_bytes()))
    rig.provider.reader().plant(rig.sidecar, v1^)
    assert_equal(_mount(rig, "js.2"), "9 tree list not supported: v1_list")
    assert_equal(len(rig.paths()), 0)


def test_a_refused_second_source_leaves_the_tree_the_first_holds() raises:
    """A source placed from its sidecar, then a second source of the same
    tree after the sidecar was replaced by one of no known form: the second
    is refused and the first still mounts. Catches a refusal of one source
    that takes the tree another source holds."""
    var rig = Rig("lists-second")
    assert_equal(_mount(rig, "js.1"), path_of("js.1", 0))
    var garbage = List[UInt8]()
    garbage.append(0)
    rig.provider.reader().plant(rig.sidecar, garbage^)
    assert_equal(_mount(rig, "js.2"), String(_refused(rig), "tree list L2: bad magic"))
    assert_equal(rig.provider.mount(source("js.1", 0)), path_of("js.1", 0))
    assert_equal(len(rig.paths()), 1)


def main() raises:
    test_a_sidecar_of_another_tree_is_refused()
    test_a_sidecar_of_no_known_form_is_refused()
    test_a_sidecar_of_an_unknown_version_or_a_list_in_its_place_is_unsupported()
    test_a_refused_second_source_leaves_the_tree_the_first_holds()
