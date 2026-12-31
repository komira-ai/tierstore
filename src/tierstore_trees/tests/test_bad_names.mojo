# =============================================================================
# test_bad_names.mojo: an entry a tree cannot hold is refused, naming its
# path, and no tree is made (crates/tierstore/src/folder_tree_tests.rs, the
# refusals of section 3.1 of docs/design/trees-for-users.md).
#
# komira's `list_dir` refuses a whole folder that holds a name that is not
# UTF-8, without saying which name, so that refusal names the folder; the
# Rust release names the entry. Every other refusal names the entry, in the
# Rust release's words.
#
# komira's `list_dir` and `readlink` give that refusal no kind and no type of
# its own, only words; the walk tells it from any other failure by `not
# UTF-8` in them. Their words are pinned whole here, so that a change of them
# fails a test rather than turning the refusal into `cannot read`.
# =============================================================================

from std.os import chdir, makedirs
from std.pathlib import Path, cwd
from std.testing import assert_equal, assert_true

from libc.at_calls import at_cwd, fchmodat, symlinkat
from libc.dir_walk import list_dir
from libc.path_calls import readlink
from libc.unix_socket import unix_listen
from tierstore_config.host import effective_uid

from tierstore_trees.folder_tree import Taker, bounded, join_path, read_file, special_kind, tree_from_folder, tree_within
from tierstore_trees.testing import scratch, write_file

comptime FOLDER = ".tierstore/"


def _refusal(root: String) -> String:
    """What `tree_from_folder` of `root` raises, or `made a tree`."""
    try:
        _ = tree_from_folder(root, FOLDER)
    except e:
        return String(e)
    return String("made a tree")


def _bytes_of(text: String) -> List[UInt8]:
    var out = List[UInt8]()
    for b in text.as_bytes():
        out.append(b)
    return out^


def _bound_said(what: String, length: Int, max: Int) -> String:
    """What `bounded` raises for a `what` of `length` bytes over `max`."""
    try:
        bounded("folder/entry", what, length, max)
    except e:
        return String(e)
    return String("held")


def test_a_name_that_is_not_utf8_is_refused_naming_its_folder() raises:
    """A file named `bad` and the byte 0xFF: the folder that holds it is
    named, and nothing else of the folder decides the answer."""
    var root = scratch("not_utf8_name")
    makedirs(String(root, "/inner"), exist_ok=True)
    write_file(String(root, "/fine"), _bytes_of("fine"), 0o644)
    var name = _bytes_of(String(root, "/inner/bad"))
    name.append(UInt8(0xFF))
    Path(String(unsafe_from_utf8=Span(name))).write_bytes(Span(_bytes_of("x")))
    assert_equal(_refusal(root), String(root, "/inner: the name of an entry is not UTF-8"))


def test_a_link_target_that_is_not_utf8_is_refused_naming_the_link() raises:
    """A link whose target is the byte 0xFE is named, with the words of the
    Rust release."""
    var root = scratch("not_utf8_target")
    var target = List[UInt8]()
    target.append(UInt8(0xFE))
    symlinkat(String(unsafe_from_utf8=Span(target)), at_cwd(), String(root, "/link"))
    assert_equal(_refusal(root), String(root, "/link: the link target is not UTF-8"))


def test_komiras_words_for_a_name_or_a_target_not_utf8_name_it_not_utf8() raises:
    """komira's own refusals, whole: `list_dir` of a folder that holds a name
    ending in the byte 0xFF, and `readlink` of a link whose target is the
    byte 0xFE. Both hold `not UTF-8`, the words the walk looks for; a folder
    that is not there is refused in words that do not."""
    var root = scratch("komira_words")
    makedirs(String(root, "/inner"), exist_ok=True)
    var name = _bytes_of(String(root, "/inner/bad"))
    name.append(UInt8(0xFF))
    Path(String(unsafe_from_utf8=Span(name))).write_bytes(Span(_bytes_of("x")))
    var target = List[UInt8]()
    target.append(UInt8(0xFE))
    symlinkat(String(unsafe_from_utf8=Span(target)), at_cwd(), String(root, "/link"))
    var listed = String("listed")
    try:
        _ = list_dir(String(root, "/inner"))
    except e:
        listed = String(e)
    assert_equal(listed, String("list_dir('", root, "/inner'): an entry's name is not UTF-8"))
    var read = String("read")
    try:
        _ = readlink(String(root, "/link"))
    except e:
        read = String(e)
    assert_equal(read, String("readlink('", root, "/link'): the target is not UTF-8"))
    var missing = String("listed")
    try:
        _ = list_dir(String(root, "/none"))
    except e:
        missing = String(e)
    assert_true(missing.startswith(String("list_dir('", root, "/none'): ")), missing)
    assert_true(missing.find("not UTF-8").or_else(-1) < 0, missing)


def test_a_name_a_path_or_a_target_over_its_bound_is_refused() raises:
    """A name of 256 bytes is over 255, a path or a link target of 4097 bytes
    is over 4096; each bound itself is held. No file system holds a name over
    255 bytes, so the check is called as the walk calls it."""
    bounded("folder/entry", "name", 255, 255)
    bounded("folder/entry", "path", 4096, 4096)
    bounded("folder/entry", "link target", 4096, 4096)
    var said = List[String]()
    said.append(_bound_said("name", 256, 255))
    said.append(_bound_said("path", 4097, 4096))
    said.append(_bound_said("link target", 4097, 4096))
    assert_equal(said[0], "folder/entry: the name is 256 bytes, over 255")
    assert_equal(said[1], "folder/entry: the path is 4097 bytes, over 4096")
    assert_equal(said[2], "folder/entry: the link target is 4097 bytes, over 4096")


def test_a_socket_is_refused_naming_its_path() raises:
    """A Unix socket in the folder is refused as a socket. The socket is bound
    by a short name from inside the folder, so its path fits a socket
    address."""
    var root = scratch("socket")
    var home = String(cwd())
    chdir(root)
    var listener = unix_listen("s")
    chdir(home)
    assert_equal(_refusal(root), String(root, "/s: a socket, which a tree cannot hold"))
    _ = listener^


def test_a_fifo_and_a_device_are_named_by_their_kind() raises:
    """The kind of an entry that is neither a folder, a file nor a link, by
    the type bits of its mode."""
    assert_equal(special_kind(0o010644), "a FIFO")
    assert_equal(special_kind(0o140755), "a socket")
    assert_equal(special_kind(0o020666), "a device")
    assert_equal(special_kind(0o060660), "a device")


def test_a_root_that_is_not_a_folder_is_refused_naming_it() raises:
    """A file given as the folder is not a folder; a path that is not there
    cannot be read."""
    var root = scratch("root_file")
    var file = String(root, "/file")
    write_file(file, _bytes_of("text"), 0o644)
    assert_equal(_refusal(file), String(file, ": not a folder"))
    var gone = String(root, "/gone")
    assert_true(_refusal(gone).startswith(String(gone, ": cannot read: ")))


def test_an_unreadable_file_or_folder_is_refused_naming_it() raises:
    """A file and a folder of mode 0000 cannot be read, unless the test runs
    as root, who reads them, and then the tree is made."""
    var root = scratch("unreadable_file")
    var file = String(root, "/locked")
    write_file(file, _bytes_of("secret"), 0o000)
    var dir_root = scratch("unreadable_dir")
    var dir = String(dir_root, "/locked")
    makedirs(dir, exist_ok=True)
    fchmodat(at_cwd(), dir, 0o000)
    var said_file = _refusal(root)
    var said_dir = _refusal(dir_root)
    fchmodat(at_cwd(), dir, 0o755)
    if effective_uid() == 0:
        assert_equal(said_file, "made a tree")
        assert_equal(said_dir, "made a tree")
        return
    assert_true(said_file.startswith(String(file, ": cannot read: ")), said_file)
    assert_true(said_dir.startswith(String(dir, ": cannot read: ")), said_dir)


def test_a_tree_whose_list_is_over_its_bound_is_refused() raises:
    """A tree whose list would be over the bound given is refused, saying its
    size and the bound."""
    var root = scratch("list_bound")
    write_file(String(root, "/a.txt"), _bytes_of("bytes\n"), 0o644)
    var said = String("made a tree")
    try:
        _ = tree_within(root, FOLDER, 10)
    except e:
        said = String(e)
    assert_true(said.startswith("the tree's list would be "), said)
    assert_true(said.endswith(" bytes, over 10"), said)


struct _Kept(Movable, Taker):
    var bytes: List[UInt8]

    def __init__(out self):
        self.bytes = List[UInt8]()

    def take(mut self, bytes: Span[UInt8, _]):
        self.bytes.extend(bytes)


def _read_said(disk: String, size: UInt64) -> String:
    """What `read_file` of `disk`, expected `size` bytes, gives: its bytes,
    or its error."""
    var buffer = List[UInt8](length=4, fill=0)
    var kept = _Kept()
    try:
        read_file(disk, size, buffer, kept)
    except e:
        return String(e)
    return String(unsafe_from_utf8=Span(kept.bytes))


def test_a_file_that_is_not_the_size_the_walk_read_has_changed() raises:
    """A file read in pieces gives its bytes when it is the size the walk
    read; a file shorter or longer than that has changed; a file that is not
    there cannot be read. A folder's path joins with or without its slash."""
    var root = scratch("read_sizes")
    var disk = join_path(String(root, "/"), "ten.txt")
    assert_equal(disk, join_path(root, "ten.txt"))
    write_file(disk, _bytes_of("0123456789"), 0o644)
    assert_equal(_read_said(disk, 10), "0123456789")
    assert_equal(_read_said(disk, 11), String(disk, ": changed while it was being read"))
    assert_equal(_read_said(disk, 6), String(disk, ": changed while it was being read"))
    assert_true(_read_said(String(root, "/none"), 1).startswith(String(root, "/none: cannot read: ")))


def main() raises:
    test_a_name_that_is_not_utf8_is_refused_naming_its_folder()
    test_a_link_target_that_is_not_utf8_is_refused_naming_the_link()
    test_komiras_words_for_a_name_or_a_target_not_utf8_name_it_not_utf8()
    test_a_name_a_path_or_a_target_over_its_bound_is_refused()
    test_a_socket_is_refused_naming_its_path()
    test_a_fifo_and_a_device_are_named_by_their_kind()
    test_a_root_that_is_not_a_folder_is_refused_naming_it()
    test_an_unreadable_file_or_folder_is_refused_naming_it()
    test_a_tree_whose_list_is_over_its_bound_is_refused()
    test_a_file_that_is_not_the_size_the_walk_read_has_changed()
    print("test_bad_names: PASS")
