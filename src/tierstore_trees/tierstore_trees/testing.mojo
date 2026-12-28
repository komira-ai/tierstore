# =============================================================================
# testing.mojo: the folders the tests of this package make
# (crates/tierstore/src/folder_tree_tests.rs, its helpers `bytes`, `put` and
# `mixed`).
#
# `make_mixed` makes the folder of the Rust release's golden test, step for
# step, so its tree has the id that test pins; `fixture_bytes` is that test's
# generator of bytes, a xorshift from a seed.
#
# `scratch` reads TEST_TMPDIR, the folder the test runner sets for each test
# (as src/tierstore_config's tests do): a mode marker of the runner, not
# configuration; nothing outside the tests and the README examples calls it.
# =============================================================================

from std.os import getenv, makedirs
from std.os.path import dirname
from std.pathlib import Path

from libc.at_calls import at_cwd, fchmodat, symlinkat

comptime MIB = 1 << 20


def scratch(name: String) raises -> String:
    """A folder for one test under $TEST_TMPDIR, which the test runner makes
    private to this run."""
    var tmp = getenv("TEST_TMPDIR", "")
    if tmp.byte_length() == 0:
        raise Error("TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(dir, exist_ok=True)
    return dir^


def write_file(path: String, bytes: List[UInt8], mode: Int) raises:
    """Writes `bytes` at `path`, its folders made, and gives it `mode`."""
    makedirs(dirname(path), exist_ok=True)
    Path(path).write_bytes(Span(bytes))
    fchmodat(at_cwd(), path, mode)


def fixture_bytes(seed: UInt64, length: Int) -> List[UInt8]:
    """`length` bytes from `seed`, as the Rust tests make them."""
    var state = (seed * 0x9E37_79B9_7F4A_7C15) | 1
    var out = List[UInt8](capacity=length)
    for _ in range(length):
        state ^= state << 13
        state ^= state >> 7
        state ^= state << 17
        out.append(UInt8((state >> 24) & 0xFF))
    return out^


def _mixed_step(root: String, step: Int) raises:
    if step == 0:
        write_file(String(root, "/bin/run"), fixture_bytes(1, 100), 0o700)
    elif step == 1:
        write_file(String(root, "/doc/readme"), fixture_bytes(2, 200), 0o644)
    elif step == 2:
        write_file(String(root, "/doc/empty"), List[UInt8](), 0o644)
    elif step == 3:
        makedirs(String(root, "/hollow/inner"), exist_ok=True)
    elif step == 4:
        symlinkat("doc/readme", at_cwd(), String(root, "/link"))
    elif step == 5:
        write_file(String(root, "/big"), fixture_bytes(3, 4 * MIB + 3), 0o644)
    elif step == 6:
        write_file(String(root, "/copy"), fixture_bytes(2, 200), 0o644)
    else:
        for n in range(12):
            var name = String(n) if n >= 10 else String("0", n)
            write_file(String(root, "/pack/a", name), fixture_bytes(UInt64(10 + n), 1_500_000), 0o644)


def make_mixed(root: String, reverse: Bool) raises:
    """The golden folder of the Rust tests in `root`: a file its owner may
    run, a file, an empty file, empty folders, a link, a whole file, a copy,
    and twelve files of 1.5 MB; made in the other order for `reverse`."""
    for i in range(8):
        _mixed_step(root, 7 - i if reverse else i)
