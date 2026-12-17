# Trees for users: put a folder, mount it by its id

Status: **proposal, nothing built.** It builds on what main has: the version 2 tree list and its L2 list (the formats of [docs/stored-formats.md](../stored-formats.md)), the library `tierstore-list`, the S3 front, and the mount service that jobscheduler's agent calls today (`Prepare`, `Mount`, `Release`, `Sweep`). It changes no stored format; it adds two kinds of key in the private folder, `roots/` and `locks/` (section 5), which no earlier release reads. It assumes two changes that are open as this is written: komira-ai/tierstore#694, after which the mount service serves a tree only from its manifest (the L2 list), and komira-ai/tierstore#728, which names the mount service `tierstore.mount.v1`. Section 7 says which steps wait for them.

tierstore mounts object storage as a file system, with caching layers. It is not a build tool. Today only the build service writes trees and only jobscheduler's agent mounts them. This design lets a person do both: turn a folder into a tree with one command, and mount that tree anywhere by its id.

## 1. What a person does

### 1.1 The config

A person picks the bucket once, in the node's file, as today. They do not pick a location for each tree; tierstore picks the keys. One new setting names the folder that holds tierstore's own objects in each store. A store that leaves it out gets `.tierstore/`:

```toml
[server]
bucket = "models"
# private_folder = ".tierstore/"      # the default; the farm sets "cas/"
```

This document writes the setting as `private_folder`. The change that adds it picks its final name and table; nothing below depends on either. Everything inside the folder has a fixed name (section 2).

Every store in use today keeps tierstore's objects under `cas/`, the farm's and others alike. A new default must not move them under a node that was only upgraded. So the change that adds the setting refuses to start a node file that does not name the folder while the store holds an object under `cas/l/` or `cas/l2/` (one listing of at most one key, at the start), and names the setting in the refusal. The operator writes `private_folder = "cas/"` once. A new store gets `.tierstore/` with nothing to write.

**What the node needs.** `tree put` needs a node with an S3 interface. `tierstore mount` needs the node to serve trees: a cache node (a file with a cache and `[cold_store]` and no `[hot_store]`), with an `fs` and a `mount-provider` interface, over an `s3` cold store. A storage node with a hot store can take a put but cannot mount. The package's example file (`packaging/config.toml`, placed as `/etc/tierstore/config.toml`) was a storage node; this design makes it a cache node with those interfaces (section 7, step 10, built), so `tierstore mount` works with the default `--config`. The unit placed by hand, `packaging/tierstore.service`, whose hardening allows no cache directory and no FUSE mount, keeps a storage node's example, `packaging/storage-node.toml`.

### 1.2 Put a folder

```console
$ tierstore tree put ./llama-8b
4c1f0a2e9b6d3c7e8f10a2b4c6d8e0f1a3b5c7d9e1f3a5b7c9d1e3f5a7b9c1d3
files 9, folders 1, bytes 16069720064, packs 1, whole objects 5, uploaded 16070215168 bytes in 8 objects, kept until deleted
```

The first line, on standard output, is the tree's id and nothing else, so `id=$(tierstore tree put ./llama-8b)` works. The second line, on standard error, counts what the tree holds and what this run sent: `bytes` is the size of the files; `uploaded` counts every byte and every object this run wrote, packs, whole files, the list and the manifest together (here one pack, five whole files, the list and the manifest). The manifest holds 32 bytes for every MiB of the files, so here it is about half a megabyte.

The same folder put again prints the same id and sends nothing:

```console
$ tierstore tree put ./llama-8b
4c1f0a2e9b6d3c7e8f10a2b4c6d8e0f1a3b5c7d9e1f3a5b7c9d1e3f5a7b9c1d3
files 9, folders 1, bytes 16069720064, packs 1, whole objects 5, uploaded 0 bytes in 0 objects, kept until deleted
```

Change one file and put again: the id changes, and only the objects that hold the changed bytes are sent.

A tree is kept until it is deleted (`tierstore tree delete <id>`). A put may give it a time to live instead:

```console
$ tierstore tree put --ttl 7d ./rollouts/run-42
9a0b…77e1
files 20480, folders 64, bytes 2147483648, packs 256, whole objects 0, uploaded 2149580800 bytes in 258 objects, kept until 2026-12-10T14:02:11Z
```

A tree with a time to live stays in use until it expires. Another put of the same folder, and a mount while it lasts, keep it longer (section 5). Once it has expired, `tierstore tree gc` deletes the objects that no tree in use needs. The second line of a put without `--ttl` ends `kept until deleted`.

### 1.3 Mount a tree

```console
$ sudo tierstore mount 4c1f0a2e…c1d3 /mnt/llama
mounted 4c1f0a2e…c1d3 at /mnt/llama (read-only); stop with Ctrl-C or `tierstore unmount /mnt/llama`
```

The id is always the full 64 hex digits; the dots above only shorten the example. The command stays in the foreground while the mount is in use. Ctrl-C (or SIGTERM) unmounts the tree and tells tierstore it is no longer needed. `tierstore unmount <path>` does the same from another shell, or after the command was killed.

A tree that is not in the store:

```console
$ sudo tierstore mount 0000…0000 /mnt/x
tierstore mount: no tree 0000…0000 in this store
$ echo $?
1
```

### 1.4 What ends up in each store

With the default folder, after the two puts above:

| Store | Key | What it is |
|---|---|---|
| durable (the cold store; on a cache node, the upstream) | `.tierstore/l/<sha256 of a file>` | a file of 4 MiB or more, whole |
| durable | `.tierstore/l/<sha256 of a pack>` | the bytes of several smaller files, end to end |
| durable | `.tierstore/l/<id>` | the tree's version 2 list (`TSTREE`); `<id>` is the SHA-256 of these bytes |
| durable | `.tierstore/l2/<id>` | the tree's manifest: its L2 list (`TSL2TREE`), the list plus the SHA-256 of every 1 MiB of every pack |
| durable | `.tierstore/roots/<id>/<expiry>` | an empty object saying the tree is in use until `<expiry>`, or `never` (section 5) |
| durable | `.tierstore/locks/…` | while a put or a collection runs: its lock (section 5.4) |
| hot (a storage node's; a node that mounts has none) | `.tierstore/marks/<key>` | the marks, once the parked hot and cold work moves them here (section 2.4); nothing in this design writes one |

A put writes nothing else: no name, no index, no log object. A mount writes a root only for a tree with a time to live, to keep it while it is mounted (section 5.2).

## 2. The private folder

### 2.1 The layout: fixed names inside one setting

The folder is a setting; the names inside it are fixed. Every tierstore writer and reader adds the folder in front of the same fixed names:

| Inside the folder | What | Named by |
|---|---|---|
| `l/<64 hex>` | an object named by the SHA-256 of its bytes: a whole file, a pack written by `tree put`, a tree's version 2 list | its content |
| `l2/<id>` | the manifest (L2 list) of the tree `<id>` | the tree it belongs to |
| `roots/<id>/<expiry>` | a root: the tree `<id>` is in use until `<expiry>` (section 5) | the tree and the time |
| `locks/<kind>-<expiry>-<random>` | the lock of a running put or collection (section 5.4) | its holder |
| `marks/<key>` | in the hot store only: the mark of `<key>` (section 2.4) | the key it marks |

Fixed names, not settings, because the farm then needs one setting and no more. Today's farm keys are exactly these names under `cas/`:

| Today on the farm | With `private_folder = "cas/"` | Moves? |
|---|---|---|
| `cas/l/<id>`, a tree list the build service writes | `<folder>l/<id>` | no |
| `cas/l/<sha256>`, a whole blob | `<folder>l/<sha256>` | no |
| `cas/l2/<id>`, a tree's manifest | `<folder>l2/<id>` | no |
| `cas/f/…`, `cas/d/…`, `cas/b/…`, the build service's packs | not tierstore's names: the build service names its packs inside the folder, and a list names each pack by its full key | no |
| marks in the bucket `<hot bucket>-marks` (`hot_store.marks_bucket`) | unchanged while `hot_store.marks_bucket` is set (section 2.4) | no |
| (none) | `cas/roots/`, `cas/locks/`: new names, written only by `tree put`, `tree delete`, `tree gc` and a mount of a tree with a time to live | nothing to move |

So nothing on the farm moves. The farm writes `private_folder = "cas/"` in its node files and is done.

Why `l/` and `l2/` and not friendlier names such as `trees/` and `packs/`:

- A tree's list and a whole file are the same kind of object: bytes named by their SHA-256. The farm keeps both in `cas/l/`. Two folders would need a second setting to map both back to `cas/l/`.
- A pack written by `tree put` is named by its SHA-256 too, so it also sits in `l/`. The S3 front already hashes every body put under `<folder>l/` against its name when a cache is in front of the store (`local_cache/keep.rs`), so a pack, a file and a list all get that check for free.
- The names are short, and a person rarely reads them.

### 2.2 What the id is, and what it covers

The id is the SHA-256 of the tree's version 2 list, the object at `<folder>l/<id>`. That is the same id the build service hands to jobscheduler today (`cas/l/<id>`), so a tree from `tree put` and a tree from the build service are the same kind of thing.

The list records every path, its kind, its mode, its size, its SHA-256, a link's target, and where each file's bytes are: the key of the object and the offset in it. So the id also covers:

- the folder setting, because each key starts with it. The same folder put into a store whose folder is `cas/` gets another id than in a store whose folder is `.tierstore/`.
- the packing rule of section 3.2, because it decides keys and offsets. The rule's numbers are fixed in the code, not settings, so that the same folder gets the same id on every machine. A later release that changes them gives new ids; a golden test pins them (section 7, step 2).

This is the same trade the build service's lists make today. The node-local trees design discussed an id that leaves out where the bytes are (its decision D3, the tree records); that format is not what the mount service reads, so this design does not use it.

### 2.3 The S3 front: objects in the folder are ordinary objects

**Rule: the S3 front does not hide, reserve or refuse anything under the private folder.** A key whose prefixes cover the folder lists, reads and writes it like any other key. A listing of the bucket's root shows `.tierstore/` as a common prefix, as `.git/` shows in a checkout.

Why:

- The build service writes trees through the S3 front today, into `cas/l/` and `cas/l2/`, and deletes a cut object before it writes it again. The farm's folder is `cas/`. A hidden or read-only folder would break it.
- The reserved prefixes (`_journal/`, `_tiering/`, `_entries/`) are a stored format: widening that list is a deliberate change of format (`journal.rs`), and every release would have to agree on it. This design needs none.
- Integrity does not come from hiding. It comes from the names: a body put under `<folder>l/` must hash to its name (checked by the front where a cache sits in front of the store, by the store for a single PUT that names its checksum, and by `tree put` itself for every body it sends, section 3.3), and a reader checks that a manifest's list hashes back to the id before it serves a byte.
- Visible objects can be backed up, copied to another bucket, or checked with ordinary S3 tools.

"Private" means tierstore picks every name in the folder, and people and their tools should not write there by hand. To keep a person's other tools out, give them a scoped key whose `write_prefixes` leave the folder out ([keys.md](../../crates/tierstore/docs/keys.md)). Nothing new is needed for that.

The private folder is not `_tiering/`. The reserved prefixes stay what they are: the proxy's own bookkeeping, hidden from clients. The private folder holds data that clients may read.

### 2.4 Where the marks will live

Hot and cold work is parked. This section only names the place.

Today a mark is an object named exactly by the key it marks, in a bucket of its own, `hot_store.marks_bucket` (default `<hot bucket>-marks`), so that every key S3 accepts can be marked. The format object `_tiering/format` records that bucket when marks are switched on.

End state: a hot store keeps its marks in its own private folder, at `<folder>marks/<key>`. Manifests and marks never share a store: manifests are permanent and sit with the bytes they describe in the durable store; marks are written with every write and must be in the fast store.

A store whose `hot_store.marks_bucket` is set, or whose format object names a marks bucket, keeps that bucket. That covers every store with marks today, the farm's included, so no mark moves. For a store that keeps its marks in the folder, two rules:

- **A key too long to be marked is refused.** A mark's name is `<folder>marks/<key>`, and S3 names are at most 1024 bytes, so such a store takes keys of at most 1024 bytes less the folder and `marks/` (1007 bytes with `.tierstore/`). A put of a longer key is refused with `KeyTooLongError`, whose message names that limit and why. A store that must take every key S3 takes keeps a marks bucket.
- **The front hides nothing.** The folder is visible, as section 2.3 says, and the marks in it are ordinary objects to the front: listed and read like any other. The proxy writes them with its own credentials; a client's key whose `write_prefixes` leave out the folder (2.3) cannot write one.

## 3. `tierstore tree put <dir>`

### 3.1 What a tree records from the folder

The command walks the folder without following links. For each entry:

| In the folder | In the tree |
|---|---|
| a folder | a directory, mode 0755; an empty folder is kept |
| a file | a file, mode 0755 if its owner may run it, else 0644; its size and SHA-256 |
| an empty file | a file of size 0, with no object (the format names no key for it) |
| a symbolic link | a link with its target exactly as it is, never followed; an absolute target or one that leaves the tree is kept as written |
| two hard links to one file | two files; their bytes are stored once (3.2) |

Modes are reduced to 0755 and 0644, as git does, so that the same checkout gets the same id on machines with different umasks. Owner, group, times, extended attributes and ACLs are not recorded: the formats have no place for them. A mount shows the owner the node's `fs.owner` setting names, as for every tree today.

Refused, before anything is sent, naming the path:

- a socket, a FIFO, or a device;
- a name or a link target that is not UTF-8 (the list's rule);
- a name over 255 bytes, a path over 4096 bytes, or a link target over 4096 bytes;
- a file or folder the command cannot read;
- a tree whose list or manifest would be over 256 MiB (the formats' limit; the mount service reads both under it).

Nothing is skipped silently: a tree is either the whole folder or an error.

The node that mounts a tree holds it to its own `[trees]` limits too: `max_entries`, `max_depth`, `max_dir_entries` and `max_bytes` (by default 32 GiB of file bytes). A put does not know which node will mount the tree, so it does not check them; it warns on standard error when the tree passes one of their defaults. A tree over a node's limits is refused at the mount (section 4.4).

### 3.2 Packing

Small files are put together into packs so that a tree of many small files is a few large objects. Large files stay whole so that the same large file in two trees, or in two versions of one tree, is one object.

- A file of **4 MiB or more** is an object of its own: `<folder>l/<sha256 of the file>`, offset 0.
- Smaller files are packed, in the order of their full paths (bytewise), so a folder's files sit together. A pack is the files' bytes end to end, nothing before, between or after them: no new format. A file whose bytes are already in a pack of this tree (a copy or a hard link) points at that copy and is not packed twice.
- A pack ends after a file `f` when the first 8 bytes of the SHA-256 of `f`'s path, read as a number, are below 2^64 × size(f) / 8 MiB. So a file of size `s` ends a pack with the chance `s` / 8 MiB, and packs hold about 8 MiB on average. Whether a file ends a pack depends on that file alone: its path and its size, never its bytes and never the files before it. A pack also ends before a file that would take it over 32 MiB; that cap is rarely reached.
- So changing the bytes of one small file changes one pack. Changing its size, or adding or removing a file, changes the pack it is in and at most merges it with the next one or splits it from it; the packs further on keep their keys.
- A pack's key is `<folder>l/<sha256 of the pack>`. Each pack's record in the manifest says that the files cover it with no gap (`pack_flags` bit 0).

The numbers (4 MiB, 8 MiB, 32 MiB) and the cut on the path's hash are constants, because they decide the id (2.2). The 32 MiB matches the size the build service's frontend cuts its packs at.

### 3.3 How a put runs

A put reads the folder twice.

1. **Read and hash.** Walk the folder. Hash every file with SHA-256 and, in the same pass, every pack and whole file in 1 MiB cells (`tierstore_list::CellHasher`). Build the list in memory (`TreeList`), encode it (`TreeList::encode_v2`), and take its SHA-256: that is the id. Build the manifest from the list and the cells (`tierstore_list::sidecar_from_v2`). Nothing is sent yet, and no file is held in memory whole.
2. **Is the tree there already?** Take the put's lock (section 5.4). HEAD `<folder>l2/<id>` and list `<folder>roots/<id>/`. If the manifest is there and the tree has not expired (it has a root in the future, a root `never`, or no root at all), skip to step 5: the manifest is written after every object it names, and no collection runs while the lock is held, so a manifest of a tree in use means a whole tree. A manifest of an expired tree proves nothing, because a collection may have deleted some of its objects already; that put goes on with step 3.
3. **Send what is missing.** For each pack and each whole file, at most 16 at a time: HEAD its key. Present with the right length: skip it. Absent: read the files again and PUT them create-only (`If-None-Match: *`), naming the SHA-256 (`objstore-s3`'s create-only put with its SHA-256; a large object goes up in parts). `tree put` hashes the body as it reads it, and ends the body with an error when the hash is not the name, so nothing is stored under a name its bytes do not have. That check is the command's own: the store checks the named SHA-256 of a single PUT, but for an upload in parts it checks only each part's.
4. **Write the list, then the manifest.** PUT `<folder>l/<id>`, then `<folder>l2/<id>`, both create-only.
5. **Write the root, then let go of the lock.** PUT `<folder>roots/<id>/<expiry>` create-only: `never` without `--ttl`, else the time now plus the TTL (section 5.1). Then delete the lock, or leave it to expire when the key may not delete.

So each read of a file in step 3 is checked against the hash of step 1. A file that changed between the two reads makes the put fail, naming the path: "changed while it was being put; put the folder again". No manifest is written for that tree.

Why two reads and not one: an object's key is the hash of its bytes, so the hash must be known before the PUT starts. One read would mean holding every pack in memory, or writing to a temporary key and copying it, which a store may not do without reading the bytes again. A second read of the folder is cheaper and is checked. The rule that outputs are read once (B16) is about a client's outputs on the node; a put reads a person's folder on their own machine.

### 3.4 Create-only writes, a second put, puts at the same time

Every key a put writes is named by content (`l/`) or by the id (`l2/`), so two writers of one key write the same bytes. Every write is create-only:

| What the PUT answers | What the put does |
|---|---|
| 200 | written |
| 412, the key exists | HEAD it. The right length: written by someone else, the same bytes. Another length: section 3.5 |
| 409, a conditional write of the key is in flight (S3's `ConditionalRequestConflict`) | wait and try again, as for a 503 |
| 503, 500, a timeout | try again with backoff, within a budget (60 s, as the build service's tree writer) |
| 403, or any other answer | fail, naming the key and the answer |

So:

- **The second put of the same folder** reads and hashes the folder, finds the manifest at step 2, and sends no file. It writes one root, which extends the tree's time to live when it has one, and prints `uploaded 0 bytes in 0 objects` (the root and the lock are empty objects, and are not counted).
- **Two puts of the same folder at the same time** compute the same id and the same keys. Each object is written by whichever put gets there first; the other sees 412 or 409 and moves on. Both print the same id. The bytes they sent add up to the tree's bytes, with a little more if both raced on one object.
- **A put of a folder that shares files with a tree already in the store** sends only the packs and whole files it does not find. Whole files are shared between trees often; packs only when the same files were packed the same way.

### 3.5 A put that stops halfway

A put can stop for any reason: Ctrl-C, a network error, a full disk on the node.

- **What is left in the bucket:** some packs and whole files under `<folder>l/`; perhaps the list; never the manifest of an unfinished tree, because it is written last. No reader serves the tree, because the mount service needs the manifest. That holds once komira-ai/tierstore#694 lands: main still places a tree that has no manifest from its list, so on main a list without its packs could be mounted and fail at the first read. Step 5 waits for it.
- **How a rerun finishes it:** run the same command again. It hashes the folder, finds no manifest, HEADs each object, sends only the ones that are missing, then writes the list and the manifest.
- **A cut object:** an object whose length is not the length the put expects at its key (a store that kept part of a body after a stalled upload). The put DELETEs it and writes it again, as the build service's tree writer does. A key without the right to delete under the folder gets 403, and the put fails, naming the key.
- **Objects left by a put that is never run again** stay in the bucket. The collector of section 5 deletes only what the manifest of an expired tree names, and an unfinished put wrote no manifest, so they stay until a put of the same folder uses them (section 9).

### 3.6 Where a put sends, and with which key

`tree put` sends to the S3 front of the local node, at the address of the node file's `s3` interface, into the node's bucket (`[server] bucket`). It reads the node file named by `--config`, by default the package's (`/etc/tierstore/config.toml` on Linux, `/usr/local/tierstore/etc/tierstore.toml` on macOS). Going through the front means one path for every writer: the build service already writes this way, and the front checks names and fills the node's cache as it writes.

It signs with the key file named by `--key-file`, by default the node's own key (`[server] access_key_file`), which only root and the service user can read. A person who should not have the node's own key gets a scoped key with `read_prefixes` and `write_prefixes` of the folder; a scoped key's writes are create-only already, which is all a put needs.

Exit codes: 0 when the tree is in the store; 2 for a command line it cannot read; 1 for every other failure, with one line on standard error naming the path or the key and the cause.

## 4. `tierstore mount <id> <path>`

### 4.1 Through the mount service, as the agent

`tierstore mount` talks to the running tierstore through its mount service: the gRPC service on the provider's Unix socket (the `mount-provider` interface of the node file) that jobscheduler's agent calls. It uses the same calls, so the node serves a person's tree and the tree of a client the agent runs with the same code, the same cache and the same checks. It reads the socket's path from the node file. Main serves it only as `jobscheduler.provider.v1`; komira-ai/tierstore#728 adds the name `tierstore.mount.v1` beside it, and the command uses the new name.

1. `Prepare` with the ref `<folder>l/<id>`, mode `READ_ONLY`, and the source below.
2. `Mount` with the same source, again while it answers `UNAVAILABLE` (the agent does the same), until it answers with the directory of the tree under the node's file system mount.
3. Make that directory appear at `<path>` (4.2).
4. While the command runs: `Mount` again every third of `trees.ttl_max` (read from the same node file), which renews the placement's lease (section 7, step 3). If that `Mount` does not answer with the directory (the lease ended anyway, after a suspend or a stall, and the tree is placed again), the command removes the mount at `<path>`, goes back to step 2, makes it again, and says so on standard error. A mount is never left pointing at a placement that is gone while the command says it is mounted.
5. On Ctrl-C, SIGTERM or `tierstore unmount <path>`: remove the mount at `<path>`, then `Release` the source.

**How a person's command is told apart from the agent.** Every call names a source: `agent`, `run`, `index`, `attempt`. The agent sends its host id as `agent` and `js.<id>` as `run`, and its `Sweep` releases only the sources of its own `agent`. The command sends:

- `agent`: `tierstore-mount`. An agent sends its host id here, and jobscheduler does not reserve this name, so a host must not be called `tierstore-mount`; the docs of the verb say so;
- `run`: `path.` and the first 32 hex digits of the SHA-256 of the absolute path of `<path>`;
- `index` 0, `attempt` 0.

So an agent's sweep never releases a person's mount, and a person's mount at one path never touches another path's. The source is a function of the path, so `tierstore unmount <path>` finds it again with no state on disk. No user, token or isolation is added: the mount service tells sources apart by name today, and this uses that. (Who may open the socket at all is 4.2.)

A second `tierstore mount` at a path that has a tree mounted is refused. With another id, the mount service refuses it anyway (`Prepare` of another ref for the same source is `FAILED_PRECONDITION`); the command says "<path> has tree <id> mounted; unmount it first".

### 4.2 Linux and macOS

**Linux.** The tree's directory is in the node's FUSE mount (`fs.mountpoint`, by default `/run/tierstore/fs`). The command bind-mounts it at `<path>`, read-only, `nosuid` and `nodev`. `<path>` must be an existing empty directory, as for `mount` (for a link, below, it must not exist). Unmount is `umount` of `<path>`.

Who may run it:

- Anyone who may open the mount service's socket. Today it is mode 0600, owned by the service user. This design adds a setting to the `mount-provider` interface, `params.client_group` (as the `fs` interface has), which makes the socket mode 0660 and of that group. A person in the group runs `tierstore mount` without root. jobscheduler's agent takes a socket its group may write, so the agent is not affected.
- A bind mount needs `CAP_SYS_ADMIN` in the mount namespace, which a person in the group does not have. So with `CAP_SYS_ADMIN` (root) the command bind-mounts; without it, it makes `<path>` a symbolic link to the tree's directory, as on macOS, and says so. A mount made inside a user namespace of the person's own would be seen only by that namespace's processes, so the command does not try one.

**macOS.** The tree's directory is in the node's loopback NFS mount (`fs.mountpoint`, for example `/private/var/tierstore/fs`). macOS has no bind mounts. The command makes `<path>` a symbolic link to the tree's directory, which is what jobscheduler's agent does on macOS for the clients it runs. `<path>` must not exist. Unmount removes the link. Running it needs the socket (root, the service user, or the socket's group) and the right to write in `<path>`'s parent.

On both, the tree is read-only: the FUSE and NFS mounts refuse every write.

### 4.3 How long a mount lasts

- **While the command runs.** The mount service gives a placement a lease of `trees.ttl_max` (default 24 hours) from `Prepare`. A placement is also held while the file system has it attached: a lookup attaches it, and it stays attached until no request has named it for `fs.tree_idle_secs` (default 15 minutes) or the process restarts. So a mount in steady use outlives its lease, but one left idle overnight does not, and today a later `Mount` does not renew the lease. A person's mount lasts as long as they like, so step 3 of section 7 makes `Mount` of a placed source renew its lease, and the command renews it every third of the lease.
- **When the command ends** by Ctrl-C or SIGTERM, it unmounts and releases. `Release` ends the placement at once; open files keep being served.
- **When the command is killed** (SIGKILL, a crash, a reboot): the bind mount or the link stays, and the lease runs out after `trees.ttl_max`. Once the lease has ended and the tree is idle, `<path>` shows nothing. `tierstore unmount <path>` removes the mount or link and releases the source; it succeeds even if the source was already gone.
- **When tierstore is updated on Linux**, the node hands its FUSE mount to the new process without unmounting it, and placements are kept, so a bind into it stays good. With komira-ai/tierstore#694, the new process must also register again the trees placed before the hand-over (a follow-up of that change, komira-ai/tierstore#719); until it does, a file of such a tree reads `EIO` in the new process, and step 5 waits for it.
- **When tierstore is updated on macOS**, the NFS mount is unmounted and mounted again, so for that time the link at `<path>` points at nothing. The command does nothing about it: the link is good again once the mount is back.

### 4.4 What the person sees when something is wrong

| Case | What the command says, exit 1 |
|---|---|
| not 64 lower-case hex digits | `not a tree id: <text>` (exit 2: a bad command line) |
| no manifest at `<folder>l2/<id>` (the mount service refuses it as `missing_sidecar`, with komira-ai/tierstore#694) | `no tree <id> in this store` |
| a tree with a time to live that is past its expiry (section 5.2) | `tree <id> has expired` |
| any other refusal of the tree: a manifest that does not hash back to the id, or a tree over the node's `[trees]` limits | `tree <id> is refused: <the mount service's reason>` |
| the mount service is not there (no socket, or the node has no `mount-provider` interface) | `no mount service at <socket>: <cause>` |
| the socket cannot be opened (not root, not the service user, not in the socket's group) | `cannot open <socket>: permission denied; ask to be added to the mount service's group` |
| the bind mount is refused although the command has `CAP_SYS_ADMIN` | `cannot mount at <path>: <errno>`; the source is released |
| `<path>` is not an empty directory (for a bind mount) or exists (for a link) | `<path> …` naming which |

Each refusal is `FAILED_PRECONDITION` from `Mount`, after `Prepare` was taken. The command tells the two rows apart by the reason `missing_sidecar`, prints its own line, releases the source and leaves nothing at `<path>`.

A tree that the build service wrote can be mounted the same way, by the id in its ref.

## 5. Time to live, and who deletes

A tree put with no TTL is kept until it is deleted. A tree put with `--ttl <duration>` (for example `30m`, `12h`, `7d`) is in use until it expires, and then its objects may be deleted. Packs and whole files are shared by content between trees, so an S3 lifecycle rule on each object cannot do this: an object is deleted only when no tree in use names it. This section says what "in use" means, where it is stored, and who deletes.

### 5.1 Where the expiry is stored: roots

A tree's expiry is stored in **roots**: empty objects at `<folder>roots/<id>/<expiry>`, written create-only. `<expiry>` is a time in milliseconds since 1970 (UTC), in 20 digits, or the word `never`. The tree's expiry is the largest of its roots, with `never` larger than any time. Since `never` sorts after every digit, it is also the last name in a listing of the tree's roots.

- A put without `--ttl` writes the root `never`.
- A put with `--ttl d` writes the root `now + d`.
- A second put of the same folder writes another root. It never reads or changes one that is there.

**Two puts with different TTLs combine with no lost update**, because nothing is ever overwritten. Each put adds its own root, and the expiry is the largest root, so the later expiry wins whatever the order of the writes. Two puts that name the very same millisecond write the same key, and the second one's 412 means it is written. Create-only writes are all a scoped key may make, so a person with a scoped key can put trees with a time to live.

The collector (5.3) deletes the roots that a larger one makes useless, so a tree that is put every hour does not pile up roots.

### 5.2 What keeps a tree in use

A tree is **in use** when any of these holds:

- it has a root in the future, or a root `never`;
- it has a manifest and no root at all. That is every tree the build service writes, and every tree written before this design: they are kept, as today;
- it is mounted. While the mount service holds a placement of a tree that has roots, and none of them is `never`, the node writes the root `<lease end>` at `Prepare`, before it answers, and at each renewal of the lease (section 4.1, step 4). This root is written with the node's own key, by the node, not by the person's command, so a person in the socket's group needs no key. A tree with no root or with `never` gets no root from a mount: it is kept anyway, and a mount must not give it a time to live.

A node writes a mount root only while the tree's expiry is not yet past on its own clock, however short the time to live: a tree put with `--ttl 30m` and mounted at once gets the root `<lease end>` at once, and keeps it while the mount renews. A tree already past its expiry is refused at `Prepare` (`tree <id> has expired`): a node never brings an expired tree back, because a collection may already have read the roots and be deleting it. A failed write of the root at `Prepare` fails the `Prepare`, so a tree with a time to live is never mounted without a root that covers the lease. A failed write at a renewal is tried again and logged; the root of the previous renewal still covers two thirds of a lease.

A tree has **expired** when every root it has is more than one hour in the past. The S3 front takes a signed request from a clock up to 15 minutes off its own, so two writers' clocks are at most 30 minutes apart; the hour is longer than that. So a node that writes a root just before the tree's expiry on its clock still writes it before the tree is collectable on the collector's.

### 5.3 The collector: `tierstore tree gc`

Deletion is a command, `tierstore tree gc`, that an operator runs, by hand or from a timer. The node does not delete by itself. Like `tierstore gc legacy`, it is held: without `--apply` it prints what it would delete and deletes nothing. It reads the node file named by `--config`, and signs with a key that may list, read and delete in the folder (by default the node's own key).

One collection:

1. **Take the collection's lock** (5.4). Wait while a put holds its lock.
2. **Read the roots.** List `<folder>roots/`. Per tree, take the largest root.
3. **Read the trees.** List `<folder>l2/`: every manifest is a tree. Each tree is in use or expired by the rules of 5.2.
4. **Find what to delete.** Read the manifest of every tree. The objects to delete are the keys named by the manifests of expired trees (their packs and whole files), less every key named by the manifest of a tree in use.
5. **Delete, in this order:** those objects; then, for each expired tree, its list `<folder>l/<id>`, its manifest `<folder>l2/<id>`, and last its roots. Also delete the roots that a larger root of the same tree makes useless, and the locks that have expired.
6. **Let go of the lock.**

**A collection fails closed.** A listing of `roots/`, `l2/` or `locks/` that fails or is not read to its end (every page of it), or a manifest it cannot read whole or whose list does not hash to its id, ends the collection before its first delete, naming the prefix or the id and the cause, with exit 1. Skipping an unreadable manifest of a tree in use would drop its objects from what is kept.

The order makes a collection that stops halfway safe to run again. A tree whose objects are gone but whose manifest and roots are left is still expired, and the next collection finishes it. A tree whose manifest is gone but whose roots are left has only its roots deleted.

A collection reads every manifest in the store at each run. That is the cost of having no index of what names what; a store of a few thousand trees reads a few gigabytes. An index is not designed here (section 9).

### 5.4 Locks: a collection never runs beside a put

The danger is a put that finds an object present, skips it, and writes a manifest naming it, while a collection that read the trees a moment earlier deletes that object. Locks keep a put and the delete step of a collection apart.

- A lock is an empty object `<folder>locks/<kind>-<expiry>-<random>`: `<kind>` is `put` or `gc`, `<expiry>` the time (as in roots) 30 minutes ahead on the holder's clock, and `<random>` 16 hex digits. The holder writes a new lock every 5 minutes while it runs, deletes its older ones when its key may, and deletes the last one when it ends. A holder whose key may not delete (a scoped key without `delete_prefixes`) leaves its locks to lapse.
- **When a lock counts.** A reader counts a lock until 30 minutes after its expiry, on the reader's clock: two clocks may be 30 minutes apart (5.2), so a lock just written counts for at least 30 minutes of real time to every reader. A lock whose expiry is more than an hour ahead of the reader's clock counts for nothing: no holder writes one, and counting it would let one key stop every collection for ever. The collector deletes the locks that count for nothing.
- **A put** writes its lock before step 2 of section 3.3, then lists the `gc` locks. While one counts, it deletes its own lock (or lets it lapse), waits a random 30 to 90 seconds, and starts again, saying "waiting for a collection" on standard error.
- **A collection** writes its lock before it reads anything, then lists the `put` locks. While one counts, it deletes its own lock, waits a random 2 to 5 minutes, and starts again. It waits longer than a put, so a put and a collection that keep meeting end with the put going first, and the collection runs once puts stop.
- Each writes its own lock first and then lists the other kind. S3 lists what was written before the listing began, so of a put and a collection that start together, at least one sees the other's lock and waits. Locks are create-only, so a scoped key can hold one.
- **A holder that was stopped** (a suspended laptop, a stalled network) may find that its lock has lapsed: its last good write of a lock is more than 15 minutes old, by a clock that runs through a suspend (the wall clock, not a monotonic one that stops), so a collection may have run meanwhile. A put that finds this before it writes its list, manifest or root takes the lock again and goes back to step 3: it checks every object again and sends what is missing. A collection that finds it stops deleting and starts again from step 1. So a put writes its manifest only under a lock that has counted all the time since it last checked its objects.

The node's mount roots (5.2) take no lock: a node writes one only for a tree not yet past its expiry, which no collection deletes for another hour at least.

### 5.5 Deleting a tree

`tierstore tree delete <id>` first writes the root `00000000000000000000` (the time 0), then deletes every other root of the tree, so the tree is expired and the next collection deletes it. The order matters: a tree with no roots counts as kept (5.2), so a delete never passes through that state. A delete stopped after its first write leaves the tree in use under its other roots; it says so, and run again it finishes. A put of the same folder after the delete writes a new root and keeps the tree: the later wish wins. The key must be allowed to delete under the folder.

### 5.6 What is not collected

- **Objects that no manifest names:** what a put left when it stopped and was never run again, and the build service's own objects that its trees do not name. The collector deletes only what an expired tree's manifest names. This is deliberate: in the farm's folder, `cas/`, many objects are named only by the build service's pack index, which tierstore does not read.
- **Trees with a list and no manifest.** The build service writes a tree's list before its manifest, and may leave the manifest for later. Until it writes it, the collector does not see the tree, and could delete a whole file that tree shares with an expired tree. So `tree gc` must not run on a store where another writer leaves trees without a manifest: on the farm's store, not until the build service writes the manifest before the list (section 9). On a store where only `tree put` writes trees, every tree has its manifest before its root.

## 6. Optional names (not planned)

A person may want a name for a tree, like a git branch:

```console
$ tierstore tree put ./repo --name repos/main
$ sudo tierstore mount repos/main /mnt/repo
```

**Not planned: trees are named by their ids only.** This section is kept as the record of what names would cost:

- A name is the first object in the folder that changes. Everything else in the folder is named by its content and written once. A name object (`<folder>names/<name>`, holding an id) is overwritten by each put, needs a compare-and-swap (`If-Match`, which the front has) and a rule for two puts that race.
- A node's cache must not keep a name, or a mount on another node sees an old id. That means a policy for `<folder>names/` with no caching, in every node file, or a read path that skips the cache for it.
- A mount by name resolves the name once, at the mount. A later put does not change a mounted tree. That must be said, or people will expect it.
- Rules for names (characters, length, `/`), and commands to list and delete them.
- Names would be roots of their own (section 5): a tree named would be in use, and deleting a name would make trees collectable.

## 7. Order of work

Each step is one pull request. The tests named in each are written first and fail before the change.

**Step 1: the private folder setting.** (The change that adds the setting; listed for its order.) The keys `cas/l/` and `cas/l2/`, fixed in the code today (among others `local_cache/layout.rs`, `local_cache/keep.rs`, `treefs/core/blob.rs`, the mount service's ref check and its check objects, `input_tree.rs`, `server/ops/pins.rs`, `tierstore_list::sidecar_key`), become `<folder>l/` and `<folder>l2/`. Default `.tierstore/`; the farm's node files say `cas/`. The pin index entry's stored format says its blob is `cas/l/<digits>`; that change keeps it so for a store whose folder is `cas/`, and either says what it is under another folder or leaves pins to the folder `cas/` (komira-ai/tierstore#724 removes the pin index, which would settle it). Tests that fail first:

- a node with the default folder hashes a body put at `.tierstore/l/<sha256>` against its name and refuses a body that is not it;
- the mount service takes the ref `.tierstore/l/<id>` on such a node and refuses `cas/l/<id>` there, naming the folder;
- every live config of the farm (`tests/live_configs/`) with `cas/` reads and serves as it does on main;
- a node file without the setting, over a store holding an object under `cas/l/`, is refused at the start, naming the setting; over an empty store it starts with `.tierstore/`.

**Step 2: a tree from a folder, in the library.** A function that walks a folder and returns the list, the id, the manifest and the plan of objects (sections 3.1 and 3.2), with no network. Tests that fail first:

- the same folder twice gives the same id, byte for byte; the folder copied to another path gives the same id;
- a file of mode 0700 is 0755 in the tree and one of 0600 is 0644; a folder is 0755;
- an empty file has no key; an empty folder is an entry;
- a link is recorded with its target and not followed, a link to a missing file included;
- a FIFO, a socket, a name that is not UTF-8, a 256-byte name and an unreadable file are each refused, naming the path, and nothing is returned;
- a file of 4 MiB is an object of its own, and one of 4 MiB less one byte is packed;
- two files with the same bytes are packed once; their entries name the same key and offset;
- in a tree of 1 MiB files and one of 1 KiB files: changing the bytes of one file at the same size changes the key of its pack and of no other; changing its size, adding a file or removing one changes at most its pack and the one after it;
- a pack never passes 32 MiB, and a file whose path hash is below its threshold ends its pack;
- the list reads back with `TreeListV2::open` and `build`, the manifest with `TreeListL2::open`, and the manifest's projection hashes to the id;
- a golden tree of a fixed folder (a few files of each kind, made in the test) has a fixed id, so a change to the packing rule is seen.

**Step 3: `Mount` renews a placement's lease.** In the mount service. Tests that fail first, with an injected clock:

- a placement mounted again before its lease ends, and idle (not attached) in between, is still placed past `trees.ttl_max` from its `Prepare`;
- a placement nobody mounts again ends at `trees.ttl_max`, as today;
- a `Sweep` by an agent leaves the sources of the agent `tierstore-mount` alone (this holds on main; the test pins it).

**Step 4: `tierstore tree put`.** The verb, its output and exit codes, against an in-process S3 front over a local store. Tests that fail first:

- the first put prints the id on standard output and uploads every byte; the second prints the same id and `uploaded 0 bytes in 0 objects`;
- a store that fails every PUT after the third leaves no manifest, and a rerun on a working store sends only the objects that are missing and then the list and the manifest;
- a file changed between the two reads fails the put, naming the path, and no manifest is written: a small file in a pack, and a file large enough to go up in parts;
- a tree over the default `[trees]` limits is put, with a warning naming the limit;
- two puts of the same folder against an in-memory store that holds both after their HEADs miss and then lets them go: each key gets one 200 and one 412 (or a 409 and a retry), and both print the same id;
- with an injected clock, a store that answers 503 every time fails the put once the 60 s budget is spent, naming the key; the waits are the clock's, not sleeps;
- an object of the wrong length at a key is deleted and written again; with a key that may not delete there, the put fails naming the key;
- a scoped key without write on the folder fails with 403 naming the key;
- after a put, a listing of the bucket by a key that may read the folder shows `.tierstore/l/` and `.tierstore/l2/` objects (the rule of 2.3);
- a put without `--ttl` writes the root `never` and prints `kept until deleted`; with `--ttl 7d` it writes the root `now + 7d` (an injected clock) and prints that time; a second put of the same folder writes a second root and no other object. (A put of this step takes no lock; step 9 adds it.)

This step adds the row of `roots/<id>/<expiry>` to docs/stored-formats.md: its name, the empty body, `never`, and that the largest root wins. No earlier release reads the folder's `roots/`, so it needs no reader of the previous release.

**Step 5: `tierstore mount` and `tierstore unmount` on Linux.** The verbs, over the mount service and a bind mount. The mount call itself sits behind a small mounter so the unit tests use a fake one; the real bind mount runs in an integration target on the farm. Tests that fail first:

- the source is `tierstore-mount` / `path.<hash of the path>`; the same path gives the same source;
- a mount at a path holding another tree is refused with the message of 4.1;
- an unknown id fails with `no tree <id> in this store` and exit 1, the source is released, and nothing is left at `<path>`; another refusal prints `tree <id> is refused: <reason>`;
- a renewal that is not answered with the directory removes the mount, places it again and binds it again;
- a bind mount that fails releases the source;
- SIGTERM unmounts and releases; `unmount` of a path whose source is already released succeeds;
- in the integration target: a put folder mounted at a temporary directory reads back byte for byte, a write is refused, and after `unmount` the directory is empty.

**Step 6: `tierstore mount` on macOS.** The same verbs, with a link instead of a bind mount. The link code is ordinary file code and its tests run on Linux too; the macOS jobs of `beta.yml` run them on a Mac. Tests that fail first: the link points at the directory the mount service answered; an existing `<path>` is refused; `unmount` removes the link and releases.

**Step 7: a person who is not root mounts.** The `mount-provider` interface takes `params.client_group`: the socket is then mode 0660 and of that group. On Linux, `tierstore mount` without `CAP_SYS_ADMIN` makes a link, as on macOS. Tests that fail first:

- with `client_group` set, the socket is mode 0660 and of that group; without it, 0600 as today;
- a `client_group` that names no group is refused at the start, naming the key;
- jobscheduler's agent's check of the socket (owner, not writable by others, group may write) takes the 0660 socket: a test with the agent's rule as written in its repository;
- without `CAP_SYS_ADMIN` (the fake mounter refuses the bind), the command makes a link, says so, and `unmount` removes it.

**Step 8: a mount keeps a tree with a time to live.** In the mount service: at `Prepare` and at each renewal of a placement, the node writes the root `<lease end>` of a tree whose roots are all times. Tests that fail first, with an injected clock and an in-memory store:

- a tree with the root `now + 30m`, prepared and renewed for 3 hours, gets a root at `Prepare` and at each renewal, and a collection at `now + 3h` keeps every object of it;
- a tree with the root `never`, and a tree with no root, get none;
- a tree past its expiry is refused at `Prepare` with `tree <id> has expired`, and gets no root;
- a failed root write at `Prepare` fails the `Prepare`; a failed write at a renewal is tried again, and the mount still answers.

**Step 9: `tierstore tree gc`, `tierstore tree delete`, and the locks of a put.** The collector of section 5, and the lock in `tree put`. It adds the row of `locks/<kind>-<expiry>-<random>` to docs/stored-formats.md. Tests that fail first, with an injected clock and an in-memory store, each against the store's objects after the run:

- without `--apply`, a collection lists what it would delete and deletes nothing;
- an expired tree's packs, whole files, list, manifest and roots are deleted; a pack it shares with a tree in use is kept;
- a tree with a root in the future, with `never`, with no root, or expired for less than one hour, keeps every object;
- two roots of a tree, `now + 1h` then `now + 2d`, in either order of writing: the tree is in use until `now + 2d`; the smaller root is deleted;
- a collection stopped after each of its deletes, then run again, ends with the same objects as one run that was not stopped;
- a live `put` lock makes a collection wait and delete nothing; a live `gc` lock makes a put wait; a lock past its expiry is ignored and deleted;
- a put and a collection that write their locks at the same time, in every order of the four steps (write, list, write, list): at least one of them waits; with the random waits of a fake source made equal, one of them finishes within a few retries;
- with the put's and the collection's injected clocks 30 minutes apart, in both directions, a live lock still makes the other wait;
- a `put` lock and a `gc` lock with an expiry a year ahead make nobody wait, and the collection deletes them;
- a put whose key may not delete leaves its locks, which count until 30 minutes after their expiry and then not;
- a put running 12 minutes on the injected clock writes locks at 0, 5 and 10 minutes, and deletes the older ones when its key may;
- a manifest that answers 500, is cut short, or names a list that does not hash to its id, and a listing that fails on its second page: the collection deletes nothing, exits 1 and names the id or prefix; a store of more roots and manifests than one listing page is read whole;
- a put whose lock lapsed before it wrote its manifest checks every object again and sends one a collection deleted, and the tree reads back whole;
- an object an unfinished put left, named by no manifest, is kept;
- `tree delete` of a tree with the root `never` makes it expired, and the next collection deletes it; a delete stopped after each of its writes never leaves the tree with no root, and run again it finishes; a put's root written before or after the delete's ends with the later wish;
- a put of an expired tree whose manifest is still there checks every object again instead of trusting its manifest.

**Step 10: the packaged example file is a cache node.** `packaging/config.toml` becomes a cache node's file, with `s3`, `fs` and `mount-provider` interfaces, so `tierstore mount` works with the default `--config`. Tests that fail first: the example file loads (the existing check of the packaged file), and it has a `mount-provider` interface whose socket path is the one `tierstore mount` reads by default.

**Step 11: the user docs.** A page in `crates/tierstore/docs` with sections 1.1 to 1.3 (`trees.md`, built), and the example pages use `tree put` and `mount`. Its test runs the page's `tree put` commands as written against a local node and checks what they print; the mount commands run in step 5's integration target.

Steps 2 and 3 can land in either order. Step 4 needs steps 1 and 2. Step 5 needs steps 1, 3 and 4, and komira-ai/tierstore#694 and komira-ai/tierstore#728 merged, and the re-registration of placed trees after a hand-over (komira-ai/tierstore#719). Steps 6 and 7 need step 5. Step 8 needs steps 3 and 4. Step 9 needs steps 4 and 8, so a collection never runs where a mount does not yet keep a tree with a time to live. Step 10 needs step 5. Step 11 needs steps 4, 5, 9 and 10, because its page shows `tree put`, `--ttl`, `tree delete`, `tree gc` and `mount` with the default `--config`.

## 8. Decisions taken here

Ruled on in review: names are not planned (ids only); a tree may have a time to live, and its objects are deleted when no tree in use names them; a person in the mount service's group mounts without root; `tierstore mount` stays in the foreground, with no form that returns at once; modes are 0755 and 0644 only; `tree put` sends to the local node only; the packaged example file is a cache node; marks too long for the folder are refused, and the front hides nothing.

The other choices this design makes:

- **Fixed names `l/`, `l2/`, `marks/` inside the folder**, the farm's names, so one setting keeps the farm where it is.
- **Packs named by their SHA-256, in `l/`**, so a second put finds them with no index and two puts write the same keys.
- **Files of 4 MiB or more stay whole; smaller ones go into packs of about 8 MiB, at most 32 MiB, ended by each file's own path hash and size**, so a changed file changes its pack and at most the next one, and a large file is shared between trees.
- **Modes reduced to 0755 and 0644**, as git does, so the id does not depend on a machine's umask.
- **Two reads of the folder, the second hashed by `tree put` as it is sent**, instead of holding packs in memory.
- **The list, then the manifest, then the root, written last**, so a manifest in the store means a whole tree while the tree is in use.
- **`tree put` sends through the local node's S3 front**, the path the build service already uses.
- **`tierstore mount` stays in the foreground and renews its placement every third of the lease**; it does not leave a mount that nothing looks after.
- **A node file with no folder setting over a store with `cas/l/` objects is refused at the start**, so an upgrade never moves a store off `cas/` silently.
- **`tree put` hashes every body it sends**, because a store does not check an upload in parts as a whole.
- **A person's source is `agent = tierstore-mount`, `run = path.<hash>`**, so it is told apart from the agent with the names the service already has.
- **macOS uses a link, as the agent does there**, because macOS has no bind mount; so does Linux for a person without `CAP_SYS_ADMIN`.
- **The expiry is stored as create-only roots, one per put or mount, and is the largest of them**, so two puts never lose each other's expiry and a scoped key can write one.
- **Deletion is a held command an operator runs, `tierstore tree gc`, not the node**, and it deletes only what an expired tree's manifest names.
- **A put and a collection exclude each other with lock objects**, written first and then checked, so a collection never deletes an object a running put has found.
- **A tree with no root is kept**, so every tree written today, and every tree the build service writes, is never collected.
- **The S3 front shows the folder**, for the reasons of 2.3.

## 9. Open questions

- Objects that no manifest names (a put never finished): may a collection delete them, and after how long?
- `tree gc` on the farm's store: once the build service writes each manifest before its list, may it run there?
- A collection reads every manifest at each run: is an index of what names what wanted, and when?
