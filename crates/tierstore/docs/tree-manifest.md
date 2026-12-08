# Tree manifest format

A tree manifest lists the children of one directory of a tree. A whole tree is a root manifest plus one manifest for each directory below it, each named by the SHA-256 of its bytes. This page is the reference for version 1, as the library reads it (`tierstore::parse_manifest` and `tierstore::flatten`), and for the tree list, the flat form a client writes for the mount provider (below).

The keys on this page (`cas/l/<hex>` and `cas/l2/<hex>`) are those of the default folder `cas/`. tierstore stores its trees by content hash in the folder `[content_addressed] prefix` names ([configuration](configuration.md#content_addressed)), and a node whose folder is another reads a tree at `<prefix>l/<hex>` and its index of cells at `<prefix>l2/<hex>`; `tierstore::tree_list_key` and `tierstore_list::sidecar_key` give the keys of the default folder, `tierstore::ContentAddressed` those of any folder.

## The manifest

A manifest is a JSON object:

```json run
{"v":1,"children":[
  {"name":"bin","kind":"dir","sha256":"<64 hex of the child manifest>","size":812},
  {"name":"cc","kind":"file","exec":true,"sha256":"<64 hex>","size":1048576,
   "source":{"key":"data/packs/n7/b2/0000000000000041","offset":524288}},
  {"name":"empty.h","kind":"file","sha256":"e3b0c442...","size":0},
  {"name":"lib","kind":"symlink","target":"bin"}
]}
```

- `v` is the number 1. Any other value is refused: `unsupported manifest version`.
- `children` is sorted by `name`, bytewise on the UTF-8 bytes, strictly: a name that sorts before the one ahead of it is refused as `entries not sorted by name`, a repeated name as `duplicate entry name`.
- A `name` is not empty, not `.` or `..`, and has no `/` and no NUL. Otherwise: `unsupported entry name`. A name beginning `.wh.` is a name like any other: the whiteouts of an OCI layer (`.wh.<name>`, `.wh..wh..opq`) are plain files that a build making a layer writes, and a later action reads them as its inputs. The job's overlay above a tree keeps its own whiteouts as character devices and extended attributes, never as names.
- Every `sha256` is 64 lowercase hex digits. Otherwise: `malformed digest`.
- A reader ignores fields it does not know, at every level.

| `kind` | Fields | Meaning |
|---|---|---|
| `dir` | `sha256`, `size` | `sha256` is the digest of the child's manifest. `size` is that manifest's length in bytes as the writer recorded it; a reader does not check it. |
| `file` | `sha256`, `size`, optional `exec` (boolean, false when absent), optional `source` | `sha256` and `size` are the digest and length of the contents. With no `source` the contents are the object `cas/l/<sha256>`. A file of size 0 has no `source`; one that has is refused. |
| `symlink` | `target` | What the link says. |

A `source` is `{"key": <object key>, "offset": <number>}`: the contents are the `size` bytes at `offset` in that object. An offset plus the size that does not fit in 64 bits is refused.

A `kind` that is not in the table is refused: `unsupported entry kind`. That, and the refusal of an unknown `v`, are deliberate: a reader that left out an entry it did not know would serve a wrong tree. A new kind is therefore written only after every reader knows it. Every other change to the format is additive.

The digest of a manifest is the SHA-256 of its bytes as stored. Two encodings of one tree are two trees; no canonical form is needed. A reader given bytes and the digest they were asked for refuses a mismatch: `manifest digest mismatch`.

## Limits

Each is a constant of the library and is refused by name.

| Limit | Value | Refusal |
|---|---|---|
| Size of one manifest | 64 MiB (`MAX_MANIFEST_BYTES`), judged before the bytes are hashed | `manifest too large` |
| Entries below the root, across all directories | 2^24 - 1 = 16,777,215 (`MAX_ENTRIES`) | `tree too large` |
| Depth of an entry: the names on its path from the root | 4096 (`MAX_DEPTH`) | `tree too deep` |

The root is not counted, so with it a tree has at most 2^24 entries, the most a 24-bit index names. An empty directory at depth 4096 is within the limit; nothing in a tree may be at 4097.

## Flattening

`flatten(root_digest, fetch)` returns every entry of the tree as a list, the root first. `fetch` is the caller's function from a digest to the bytes of that manifest. Each distinct manifest is fetched once, however many places in the tree it is listed at. A tree over a limit is refused before any entry is made, so a refused tree costs memory for its distinct manifests only.

The **index** of an entry is its position in the list: the root is 0, and the others follow depth first in manifest order (a directory is followed at once by what is in it). Each entry has its parent's index, its name (empty for the root), and its kind with the attributes above. The indices are a function of the manifests alone: the same manifests give the same indices, and a directory listed in two places has two sets of indices, one below each.

## Stored form

The golden test `tests/stored_formats/tree_manifest.rs` pins the bytes of a version 1 example (`fixtures/tree_manifest_v1.json`) and its digest. Changing that fixture changes what version 1 is.

## The tree list

A tree list is every entry of one tree in one object: the form a client (the build frontend) writes before it submits a job whose layer names `{provider: "tierstore", ref: <key>}`, and that the mount provider reads to make the job's node-local tree ([operations](operations.md#the-mount-provider)). The library reads it with `tierstore::parse_tree_list` and writes it with `tierstore::TreeList::encode`. [Version 2](tree-manifest.md#the-tree-list-version-2) holds the same entries in a binary form that is a third of the size and is read in one pass. The mount provider reads the tree's L2 sidecar (`cas/l2/<id>`, below), and reads either version of the list at the ref only when the store has no sidecar of the tree: it then places the tree from that list as the release before the sidecar did, a version 1 list built into records (so a version 1 list, of which no sidecar is made, is still mounted), and counts it (`tierstore_l2_sidecar_fallback_total`, [metrics](metrics.md)).

The object is JSON Lines: each line one JSON object, ended by `\n`, with no other whitespace. The first line is the header, then one line for each entry:

```text
{"format":"tierstore.tree-list","version":1}
{"path":"bin/cc","kind":"file","mode":493,"size":1048576,"key":"out/a1/0","offset":524288,"sha256":"<64 hex>"}
{"path":"include/empty.h","kind":"file","mode":420,"size":0}
{"path":"lib","kind":"symlink","target":"bin"}
{"path":"tmp","kind":"dir","mode":1023}
```

- The header's `format` is `tierstore.tree-list` and its `version` is 1. Any other format is refused `unknown format`, any other version `unsupported version`.
- The entries are sorted by `path`, bytewise, with no path twice: a path that sorts before the one of the line before is refused `not sorted`, a repeated one `duplicate path`.
- A `path` is `/`-separated names from the root of the tree: at most 4096 bytes, each name at most 255 bytes, not empty, not `.` or `..`, and with no NUL. Otherwise: `bad path`. Every directory a path implies need not be listed; one is listed only when it is empty or its mode is not 0755.
- A `mode` is a number, the permission bits with setuid, setgid and sticky: 0 to 4095 (07777). Anything above is refused `bad mode`.
- A reader ignores members it does not know, in the header and in every entry. A `kind` that is not in the table is refused `unknown kind`: a reader that left out an entry would make a wrong tree, so a new kind or version is written only after every reader knows it.

| `kind` | Members | Meaning |
|---|---|---|
| `file` | `mode`, `size`, and `key`, `offset` and `sha256` exactly when `size` is above 0 (`sha256` may also be given for a file of size 0) | the `size` bytes at `offset` of the object `key` (a pack, or a whole object `cas/l/<sha256>` at offset 0). A file of size 0 has neither `key` nor `offset`; any other mix is refused `a file of size 0 has no key or offset, and a larger one has both`, and an offset plus size past 2^64 `range overflow`. `sha256` is 64 lowercase hex digits (else `malformed digest`) |
| `dir` | `mode` | an empty directory, or one with a mode of its own |
| `symlink` | `target` | what the link says, 1 to 4096 bytes with no NUL (else `bad target`), never followed |

A refusal of a line names it, from 1 for the header: `tree list line 3: not sorted: "a" follows "b"`. An object that does not end with a newline is refused at its last line, `no newline at the end`.

The object is named `cas/l/<SHA-256 of its bytes>` (`tierstore::tree_list_key`) and written create-only, so a client that writes the same tree again finds it there. A reader given the bytes and the key refuses bytes that hash to another digest (`tree list digest mismatch`), and refuses an object over 256 MiB (`tree list too large`) before it hashes it. `TreeList::encode` writes each entry's members in the order of the example, leaves out what is not set, and sorts the entries, so the same entries give the same bytes and the same key.

A file of size above 0 without `sha256` is refused at its line (`file without sha256`): a node-local tree's digest covers each file's contents, and each range is checked against its digest as it is filled ([the design](https://github.com/komira-ai/tierstore/blob/main/docs/design/node-local-trees.md), decision D5). A list made in code rather than read is held to the same rule by `TreeList::into_entries`.

The golden test `tests/stored_formats/tree_list.rs` pins the bytes of an example (`fixtures/tree_list_v1.jsonl`) and its digest, and reads the same list as a later writer may write it, with members this reader does not know (`fixtures/tree_list_v1_newer.jsonl`). A tree list and a version 1 manifest are both under `cas/l/`, and neither reader takes the other: a manifest has no header line, and a tree list no `v`.

## Making an input tree from a TSTR tree

A reader reads the tree of a commit only in part: the paths it needs and the outputs it takes from elsewhere. Its input tree is a version 2 list (below) of exactly those entries, made from the tree's records (the `TSTR` records of [the design](https://github.com/komira-ai/tierstore/blob/main/docs/design/node-local-trees.md), stored one directory each as `trees/<digest>`) by the library function `tierstore::input_tree`. The client that starts the reader calls it (once for each unit of work): it gives the store the records are in, the digest of the tree's root, the paths the reader reads, and the blobs that are not in the tree (`tierstore::ExtraBlob`: a path, the SHA-256, the size, the mode and where the bytes are, for a file produced elsewhere). The function writes nothing. It returns the bytes of the list, their SHA-256 and the key `cas/l/<SHA-256>`; the client writes the bytes there create-only, as it writes any tree list, and the key is the reader's ref. No call of a node makes the tree.

- **What it holds.** Each path asked for, which names a file, a symbolic link or a directory of the tree; everything below a path that names a directory; the directories above each path, with the modes their records give; and the extra blobs, a directory that only they imply being 0755. Nothing else: a sibling of a path is not in it.
- **What it reads.** From the root to each path, the record of each directory on the way, and the records below a path that names a directory; each record at most once a call, however many paths share it. The other directories are names in their parents' records and are never read: the whole tree is not.
- **Where the bytes are.** A file of the tree is the whole object `cas/l/<sha256>` (a record holds no source); an extra blob is read from its source, or from `cas/l/<sha256>` when it gives none.
- **The same inputs make the same bytes.** The order of the paths and of the blobs, a path asked twice and a path below another one asked change nothing, so the input tree of a reader has one key.
- **What it refuses.** A path not in the tree (the empty path among them) or one that goes on below a file or a link, by the path; an extra blob at a path of the tree, below one of its files or links, or at one of its directories, by both paths, as far as the records read show the tree (an extra blob below a directory no path goes through is not checked against what that directory holds, since its record is not read, and that directory is 0755 in the input tree); two extra blobs at one path or one below the other; an extra blob with a path a list cannot hold, or a source a file cannot have (one on a file of size 0, a key that is empty or over 1024 bytes, a range past 2^64); a record the store does not have or that does not hash to its digest. No paths and no blobs make the list of an empty tree, and read nothing.

## The tree list, version 2

Version 2 (the `TSTREE` format) holds the same entries as version 1 in a binary object of fixed records that a reader checks in one walk over the object's own bytes (it copies only the pack keys), and that holds the reads to issue, pack range by pack range. The object is still named `cas/l/<SHA-256 of its bytes>`, written create-only, and is still the ref of `{provider: "tierstore", ref: <key>}`. A version 2 list begins with the magic below, a version 1 list with `{`. The mount provider reads the tree's L2 sidecar first, and the list at the ref only when the store has no sidecar: the sidecar is `cas/l2/<id>` (`tierstore_list::TreeListL2::open_sidecar`, the format of `crates/tierstore-list/docs/tree-list-l2.md`), whose entries, digests, keys, names and ranges are this list's byte for byte (its projection), checks that the projection hashes to `<id>`, and serves the projection as the tree; a tree with no sidecar is served from this list itself, once its bytes hash to `<id>`. The library reads it with `tierstore::TreeListV2::open`, `TreeListV2::check` and `Checked::build` (or `TreeListV2::build` for both), or keeps it as the tree with `tierstore::TreeImage::open`, and writes it with `tierstore::TreeList::encode_v2`.

Every number is little-endian. The object is a 64-byte header, then six sections in this order, each at an offset that is a multiple of 8, none overlapping the one before:

| Offset | Size | Header field |
|---:|---:|---|
| 0 | 8 | magic: `TSTREE` and two zero bytes (`54 53 54 52 45 45 00 00`) |
| 8 | 2 | major version: 1. A reader refuses any other |
| 10 | 2 | minor version: 0. A reader reads any minor version of its major one |
| 12 | 4 | required flags: 0. A reader refuses a flag it does not know |
| 16 | 8 × 6 | for each section, its offset (4 bytes) and its count (4 bytes) |

| Section | Count | Size | What it holds |
|---|---|---|---|
| entries | `n`, at least 1 (the size of the object bounds it) | `n` × 32 | one record per entry, the root first |
| sha256 | `n` | `n` × 32 | the SHA-256 of entry `i`'s bytes; zero for a directory or a link |
| key offsets | `k` | (`k` + 1) × 4 | where key `i` begins in the keys, then where the last ends |
| keys | bytes | the count | the keys of the objects that hold the files' bytes, back to back: each 1 to 1024 bytes of UTF-8, beginning at 0, the last ending at the end |
| names | bytes | the count | the names of the entries, and the targets of the links, back to back |
| ranges | `r` | `r` × 24 | the ranges of the packs the tree reads |

An **entry record** is 32 bytes:

| Offset | Size | Field |
|---:|---:|---|
| 0 | 4 | parent: the number of the directory the entry is in (0 for the root itself) |
| 4 | 4 | name offset: where the name begins in the names |
| 8 | 4 | a file's key (the number of the object its bytes are in); a directory's first child |
| 12 | 2 | kind and mode: the kind in the top four bits (0 file, 1 directory, 2 symbolic link), the permission bits with setuid, setgid and sticky in the low twelve |
| 14 | 1 | name length, 0 to 255 |
| 15 | 1 | flags: 0, ignored |
| 16 | 8 | a file's offset in its object; a directory's number of children; a link target's offset in the names |
| 24 | 8 | a file's size; a link target's length; 0 for a directory |

A **range record** is 24 bytes: the key number (4 bytes), 4 zero bytes, the offset (8 bytes) and the length (8 bytes) of a range of one pack.

The entries are in **breadth-first order**: entry 0 is the root, a directory with parent 0 and no name; then the root's children; then the children of the root's first child that is a directory, and so on, so that every directory's children are next to one another, sorted by name, bytewise, and come right after the children of the directories before it. A directory says where its children begin and how many there are, so the tree is the file: an entry's number is its inode, a directory's listing is a slice of the records, and a lookup is a binary search of that slice. Every directory the paths imply is an entry of its own, mode 0755 unless the tree gives it another. A file of size 0 has no key (the field is ignored) and has the SHA-256 of no bytes. The records `Checked::build` makes of a version 2 list are those of the version 1 list of the same entries, digest for digest; a node serves a version 2 list as the tree itself, named by the list's own digest (below).

The **ranges** are what the writer says the tree reads: the files' bytes, sorted by key and offset, with the bytes of two files of one pack that are at most 64 KiB apart merged into one range. They are checked only to name a key and to fit in 64 bits. The mount provider reads by them: the spans the walk hands out that lie in one range are one read of the pack, from the first span's start to the last one's end, cut at 8 MiB, and each span is checked against its own file's digest as its bytes pass and kept if it holds; the bytes between the spans are read and not kept. A span in no range is read alone, so the ranges are a hint, never needed for a correct tree.

**Reading.** `TreeListV2::open` checks the size of the object (at most 256 MiB, else `tree list too large`), the magic (`not a version 2 tree list: bad magic`), the major version (`unsupported tree list version`), the required flags, that each section is aligned, after the one before and within the object, that the entry count is at least 1 and the digest count the same (`tree list header: ...`), every key (`tree list key 2: empty`) and every range (`tree list range 0: ...`). It borrows the sections and copies only the keys. `TreeListV2::check` then walks the directories in order, each one's children in order, and for each child checks that it is where the breadth-first order puts it, that its parent is the directory, its kind, its name (in the names, a name a tree may have, after its sibling's), the length of its path (at most 4096 bytes), a file's key and that its offset plus size fits in 64 bits, that a file of size 0 has the digest of no bytes, and a link's target (1 to 4096 bytes of UTF-8 in the names, no NUL); a fault is refused with the number of the entry, from 0: `tree list entry 7: parent 3 is not the directory that holds it`. Entries no directory holds are refused (`tree list entries from 90 on are in no directory`). A tree over a node's limits is refused as the tree store refuses it (`the tree is refused: ...`): more entries than `trees.max_entries`, a path deeper than `trees.max_depth`, a directory with more children than `trees.max_dir_entries`. As soon as a file of size above 0 is checked, the walk hands its caller the file's span, if no file before it had its digest; the span handed out for a digest is that of its first file in the order of the entries, which is the span a tree of records keeps for the digest (`TreeImage::open` hands out every file's span instead: below). After the walk the list is a tree as it is (an entry's number names it, a directory's children are a slice of the entries, a name is found among them by a binary search); `Checked::build` makes the tree store's records of it, hashing the directories, children before parents.

The reader never reads outside the object: every offset and count is checked before it is used. What it makes is bounded too: since names are shared, a small object could name paths of many more bytes than it holds, so the walk refuses a list whose paths together are over 256 MiB (`tree list paths over 268435456 bytes together`), more than its version 1 list could hold. Spans handed out before a fault in a later entry are not taken back, but the mount provider reads none of them until the tree is placed, so a refused list costs no read; and each read checks its bytes against its own digest, never giving a wrong byte.

**The digest of the object.** The mount provider checks the sidecar whole, and that its projection hashes to the digest the key names, before it walks the list (else the sidecar is refused and nothing is read or placed). A list read for want of a sidecar is hashed before it is walked, the same way (else `tree list digest mismatch`, and nothing is read or placed). Once the tree is placed, it groups the spans the walk found by the ranges and queues the reads; each span is checked against its own file's digest.

**Served as it is.** A node makes no records of a version 2 list: the list is the tree (`tierstore::TreeImage`). The mount provider opens the sidecar's projection with `TreeImage::open`, the walk of `TreeListV2::check` with every file's span handed out (a file is read at its own span; a span that several files have is one read), and places the object itself, written as it is to the tree's directory (`trees/<digest>/image`, beside the walk, on a third thread), named by the SHA-256 of the object: the digest of its key, not a digest of records. No directory record is made or hashed, and nothing is made per entry: no name, no path. A lookup reads the entries in place: an entry's number is its index (the root is 0), a directory's children are the entries its record says, a name is found among them by a binary search, and what an entry is (kind, mode, size, digest, the span of its bytes, a link's target) is its record and its digest. The S3 front's answers under a placement are read the same way, and the mount (`tierstore fs`) reads the image file from the cache directory and numbers each entry by its index, Linux and macOS alike. The mount also serves a list named by its own digest at `trees/<digest>`, the object `cas/l/<digest>` read from the cache as it is, with no placement: a root whose first bytes are the magic is read as this list, not as a manifest (see [operations](operations.md#the-virtual-build-file-system)). A version 1 and a version 2 list of the same entries are therefore two trees of two names, alike at every path.

**Changing the format.** A later writer may set a minor version, use the flags of an entry, or put bytes after the sections, all of which this reader ignores. A change a reader of this version must not ignore sets a required flag or a new major version, and is written only after every reader reads it.

**Writing it the same way.** For the same entries to make the same bytes, and so the same key, `TreeList::encode_v2` writes: the header; the sections in the order above, each at the next multiple of 8, zero between them; the entries breadth first, siblings sorted by name; each name in the names once, at its first entry in that order, and each link's target after its link's name; the keys sorted; the ranges sorted by key and offset, merged within 64 KiB; zero in every ignored field. A writer in another language that follows this writes the same bytes; the golden test below is the check.

**What it costs.** On a tree of 49,352 entries (47,468 files in 65 packs: a komira checkout and the 112 packages of its toolchain; 56,093 entries once every directory is one), measured with the crate's `tree_list_bench` example (`examples/tree_list_bench.rs` says how to run it), built for release, the medians of 25 runs from the bytes in memory, on two machines: a build node of the farm without SHA extensions (Xeon E5-4669 v4, idle) and a workstation with them (under load):

| | v1, node | v2, node | v1, workstation | v2, workstation |
|---|---:|---:|---:|---:|
| bytes | 12,373,234 | 4,199,616 | 12,373,234 | 4,199,616 |
| SHA-256 of the list | 67 ms | 23 ms | 4.8 ms | 1.5 ms |
| to the first range of the ranges table | | 0.008 ms | | 0.003 ms |
| to the first span the walk hands out | 225 ms (parse, then the tree built) | 0.07 ms | 70 ms | 0.06 ms |
| the walk: every entry checked, every span handed out | | 6.7 ms | | 2.2 ms |
| the walk and the tree store's records | 225 ms | 38 to 47 ms | 70 ms | 12.5 ms |

The mount provider queues its reads once the walk is done, so they begin after the walk; the hash runs beside it. The records took most of the time to the whole tree: each directory's record is hashed for the tree's digests (the same bytes as the list, about 23 ms on the node without SHA extensions), and each name and each file's path becomes a string of its own (about 100,000 of them). The node no longer makes them (served as it is, above).

**What making the tree costs.** The same tree, measured with the crate's `tree_ready_bench` example (`examples/tree_ready_bench.rs` says how to run it) in the tree store of a real cache on the node's local disk, built for release, the medians of 25 runs from the bytes in memory, on the same two machines. Before is the tree of records (`TreeListV2::build`, then `TreeStore::create`); after is the list kept as the tree (`TreeImage::open`, then `TreeStore::create_image`, the image written beside the walk). The tree is ready when the create returns; the provider waits for the hash first.

| | before, node | after, node | before, workstation | after, workstation |
|---|---:|---:|---:|---:|
| the walk (and the records, before) | 35.9 ms | 3.3 ms | 8.4 ms | 1.4 ms |
| the create | 28.0 ms | 1.9 ms | 12.4 ms | 0.7 ms |
| the tree made: walk and write beside, then the create | 62.6 ms | 3.6 ms | 20.6 ms | 1.4 ms |
| ready as the provider makes it: the same with the SHA-256 of the list beside | 62.8 ms | 32.4 ms | 20.1 ms | 1.7 ms |

On the node the SHA-256 of the list (25 ms alone, slower beside the walk and the write) is what the tree waits for; the tree itself is made in 3.6 ms. The mount reads the image again when a job first looks the tree up, and walks it with no span (3.2 ms on the node, 1.4 ms on the workstation).

The golden test `tests/stored_formats/tree_list_v2.rs` pins the bytes of an example (`fixtures/tree_list_v2.bin`, the entries of `fixtures/tree_list_v1.jsonl`) and its digest, checks that it makes the same tree as the version 1 list, and reads the same list as a later writer may write it, with a minor version, entry flags and bytes after the sections (`fixtures/tree_list_v2_newer.bin`).

## A tree of folder records, read lazily

A tree of TSTR folder records (one record per directory, stored as `trees/<digest>`; `docs/stored-formats.md`, "Tree record") can be read without the rest of the tree: `tierstore::LazyTree` is the reader a mount of such a tree calls. It has no mount of its own, and reads no file's bytes: a file is answered with its digest, size and mode, which the mount reads by.

- **What it reads.** `root()` fetches nothing. A lookup of a name in a directory, a listing of a directory and the stat of a directory fetch that directory's record the first time one of them needs it, and nothing else: not the record of a directory the lookup finds, not a sibling's. A lookup of `a/b/c` reads the records of the root, `a` and `a/b`. The stat of a file or a link is answered from what its directory's record said, with no fetch. The records come from a `tierstore::FolderSource`, which gives the bytes stored for a digest; every `ContentStore` is one, through the object `trees/<digest>`. The bytes must hash to the digest and be a record, as `read_folder_record` checks, and a record with more children than `trees.max_dir_entries` is refused with the build's text (`directory too large at "trees/<digest>"`).
- **The cache.** At most `LazyLimits::records` records (1024 by default) are kept, held or being fetched; at the cap the one used longest ago is dropped, and fetched again when it is needed again. Calls that need one record before it is had wait for one fetch of it. A fetch that fails, or gives bytes that are not the record, fails the calls that waited for it and is not kept: the next call fetches again. The tree keeps no map of its entries: a node is a value its caller holds, which says what the entry is and the digest it is read from.
- **The numbers.** An entry's number is a function of its path in the tree, so a successor that reads the same tree after a hand-over gives every path the number its predecessor gave, whatever order either looked the paths up in. The root is 0; the child at place `i` (from 0) of the sorted children of the directory numbered `n` is the first 8 bytes, as a little-endian integer, of the SHA-256 of the bytes `b"tierstore lazy tree node\0"` (the name and a zero byte), `n` and `i` (each 8 bytes, little-endian). A directory's own digest is not in it, so a directory reached at two paths (one record two directories share) gives its entries a number at each. Two paths of one tree have one number with a chance under n² / 2^65 for a tree of n entries (about 2^-17 at the 2^24 entries a tree may have); the reader does not detect it, as it keeps no map of numbers, and never takes one entry for the other, as a node is read by its digest, not its number.

The node's file system mounts such a tree at `trees/<digest>` when the upstream has no `cas/l/<digest>` and has the record `trees/<digest>`, fetching the records through the node's cache and filling a file's bytes from `cas/l/<sha256>` on its first open; a file whose bytes are only inside a pack cannot be read there (see [the virtual build file system](operations.md#the-virtual-build-file-system)). The mount is read-only. Writes go to a layer above the mount; designed in a later task.
