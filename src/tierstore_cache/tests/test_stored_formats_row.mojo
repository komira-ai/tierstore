# =============================================================================
# test_stored_formats_row.mojo: the `packs-v2` row in docs/stored-formats.md.
#
# docs/stored-formats.md lists every file tierstore keeps, and it is what an
# operator and a later release read to know what a cache directory holds. Its
# "Cache entry" row must say where this package puts an entry's files, with
# the names the code uses, and the input of the hash that names them. The
# document is staged at its path in the repository by BUCK's `test_data`.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache import (
    DATA_SUFFIX,
    JOURNAL_SUFFIX,
    PACKS_DIR,
    SNAPSHOT_SUFFIX,
    SNAPSHOT_TEMP_SUFFIX,
)

comptime DOC = "docs/stored-formats.md"


def _row() raises -> String:
    """The one line of the document's table that starts `| Cache entry`."""
    var text = String()
    with open(DOC, "r") as f:
        text = f.read()
    var found = List[String]()
    for line in text.split("\n"):
        if line.startswith("| Cache entry"):
            found.append(String(line))
    assert_equal(len(found), 1, "one `| Cache entry` row in docs/stored-formats.md")
    return found[0]


def _assert_has(row: String, part: String) raises:
    assert_true(part in row, String("the Cache entry row names ", part))


def test_the_row_names_the_files_of_an_entry() raises:
    """The row names the data file at the path the code makes, and the
    journal and the snapshot beside it, with the code's own suffixes."""
    var row = _row()
    _assert_has(row, String("`", PACKS_DIR, "/<aa>/<bb>/<hash>", DATA_SUFFIX, "`"))
    _assert_has(row, String("`<hash>", JOURNAL_SUFFIX, "`"))
    _assert_has(row, String("`<hash>", SNAPSHOT_SUFFIX, "`"))
    _assert_has(row, String("`<hash>", SNAPSHOT_TEMP_SUFFIX, "`"))


def test_the_row_gives_the_input_of_the_hash() raises:
    """The row says what the hash is of, in the order the code hashes it."""
    var row = _row()
    _assert_has(
        row,
        "`<hash>` is the lowercase hex SHA-256 of the 18 bytes `tierstore-entry/1` and a NUL, the key's length in bytes (u64, little-endian), the key's UTF-8 bytes, the root's kind (0 for the pack's `pack_root`, 1 for an object's generation) and the root's bytes (32 or 16), and `<aa>` and `<bb>` are its first two bytes",
    )


def test_the_row_says_a_short_pack_is_refused() raises:
    """The row says what the data file holds and that a `.pack` shorter than
    a cell is never read as the cell."""
    var row = _row()
    _assert_has(row, "a sparse file of the pack's size, cell `n` (1 MiB; the last one has what is left) at `n` MiB")
    _assert_has(row, "a `.pack` that ends before a cell does is refused, never read as the cell's bytes")


def main() raises:
    test_the_row_names_the_files_of_an_entry()
    test_the_row_gives_the_input_of_the_hash()
    test_the_row_says_a_short_pack_is_refused()
    print("test_stored_formats_row: PASS")
