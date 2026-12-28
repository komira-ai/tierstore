# tierstore_trees

`tierstore tree put <dir>` of the Mojo tierstore (docs/design/mojo-tierstore.md,
step T1 of section 6; docs/design/trees-for-users.md, section 3). It walks a
folder, sends its packs and whole files, its list and its manifest to the
folder of the store that `[content_addressed]` names (`.tierstore/` in the
docs, `cas/` when the node file names none) through the node's S3 front, and
prints the tree id. The ids, keys and bytes are the Rust release's.

- `tree_from_folder(root, prefix)` makes the `FolderTree` of the folder
  `root`: its version 2 list, its id (the SHA-256 of the list), its manifest
  and its objects, and the counts of its files, folders and bytes. An entry
  a tree cannot hold (a FIFO, a socket, a device, a name or link target that
  is not UTF-8, a name, path or target over its bound) or that cannot be
  read is refused naming its path. Nothing is sent and no file is held
  whole.
- `Put` sends a tree to a `TreeStore` under the put lock: each object that
  the store does not hold with its length, then the list and the manifest,
  then the root that says how long the tree is kept. A tree whose manifest is
  there and that has not expired sends nothing but its root.
- `S3TreeStore` is the node's S3 front through komira's `objectstore_s3`;
  `MemoryStore` is a store in memory with a log and scripted answers, for
  tests.
- `tree_main(argv)` is the whole command on this system: its arguments, the
  node file (read by src/tierstore_config), the key, the put, the id on
  stdout and the report on stderr. `tree_main_with` is the same on the
  connections, host, clock, dice and output a test gives.

The id of a folder does not depend on where the folder is: two files, one
of them in a folder, give the same tree at any path, and their tree list is
the object its id names:

<!-- mojo-hidden
from std.os import makedirs
from std.pathlib import Path
from std.testing import assert_equal, assert_true
from tierstore_trees.testing import scratch
-->
```mojo
from tstr_codec import TreeDigest
from tierstore_trees import tree_from_folder

var tmp = scratch("readme")
var names = List[String]()
names.append("one")
names.append("another/place")
for name in names:
    var root = String(tmp, "/readme/", name)
    makedirs(String(root, "/tokenizer"), exist_ok=True)
    Path(String(root, "/config.json")).write_text('{"layers": 2}\n')
    Path(String(root, "/tokenizer/vocab.txt")).write_text("the\nof\n")
var one = tree_from_folder(String(tmp, "/readme/one"), ".tierstore/")
var other = tree_from_folder(String(tmp, "/readme/another/place"), ".tierstore/")
assert_true(one.id == other.id)
assert_true(one.id == TreeDigest.of(Span(one.list)))
assert_equal(one.files, 2)
assert_equal(one.folders, 1)
assert_equal(len(one.objects), 1)
```

A put to a store in memory sends the pack, the list and the manifest, then
the root `never`; a second put of the same tree sends nothing:

<!-- mojo-hidden
from std.os import makedirs
from std.pathlib import Path
from std.testing import assert_equal, assert_true
from tierstore_trees.testing import scratch
-->
```mojo
from tierstore_trees import (
    CountingDice, LinesSpeaker, LockKind, MemoryStore, Put, VirtualTicks, tree_from_folder,
)

var root = scratch("readme_put")
Path(String(root, "/data.txt")).write_text("bytes of a file\n")
var tree = tree_from_folder(root, "cas/")
var put = Put(MemoryStore(), VirtualTicks(0), CountingDice(1), LinesSpeaker(), "cas/", LockKind.PUT)
var first = put.put(root, tree, None)
assert_equal(first.objects, UInt64(3))
assert_true(put.store.holds(String("cas/roots/", tree.id.hex(), "/never")))
var second = put.put(root, tree, None)
assert_equal(second.objects, UInt64(0))
assert_equal(second.bytes, UInt64(0))
```

The command refuses a time to live it cannot read in the Rust release's words:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_trees import parse_ttl

assert_equal(parse_ttl("7d"), UInt64(604_800))
var said = String()
try:
    _ = parse_ttl("7w")
except e:
    said = String(e)
assert_equal(said, '"7w" is not a time to live; use a number above 0 and s, m, h or d, as in 7d')
```
