# Trees for users: put a folder, mount it by its id

Status: **proposal, nothing built.** It builds on what main has: the version 2 tree list and its L2 list (the formats of [docs/stored-formats.md](../stored-formats.md)), the library `tierstore-list`, the S3 front, and the mount service that jobscheduler's agent calls today (`Prepare`, `Mount`, `Release`, `Sweep`). It adds no stored format. It assumes two changes that are open as this is written: komira-ai/tierstore#694, after which the mount service serves a tree only from its manifest (the L2 list), and komira-ai/tierstore#728, which names the mount service `tierstore.mount.v1`. Section 7 says which steps wait for them.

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

**What the node needs.** `tree put` needs a node with an S3 interface. `tierstore mount` needs the node to serve trees: a build node (a file with `[local_cache]` and `[cold_store]` and no `[hot_store]`), with an `fs` and a `mount-provider` interface, over an `s3` cold store. A storage node with a hot store can take a put but cannot mount. The package's example file (`packaging/config.toml`) is a storage node, so a person who wants to mount writes a build node's file (configuration.md, "A file for a build node") and names it with `--config`.

### 1.2 Put a folder

```console
$ tierstore tree put ./llama-8b
4c1f0a2e9b6d3c7e8f10a2b4c6d8e0f1a3b5c7d9e1f3a5b7c9d1e3f5a7b9c1d3
files 9, folders 1, bytes 16069720064, packs 1, whole objects 5, uploaded 16070215168 bytes in 8 objects
```

The first line, on standard output, is the tree's id and nothing else, so `id=$(tierstore tree put ./llama-8b)` works. The second line, on standard error, counts what the tree holds and what this run sent: `bytes` is the size of the files; `uploaded` counts every byte and every object this run wrote, packs, whole files, the list and the manifest together (here one pack, five whole files, the list and the manifest). The manifest holds 32 bytes for every MiB of the files, so here it is about half a megabyte.

The same folder put again prints the same id and sends nothing:

```console
$ tierstore tree put ./llama-8b
4c1f0a2e9b6d3c7e8f10a2b4c6d8e0f1a3b5c7d9e1f3a5b7c9d1e3f5a7b9c1d3
files 9, folders 1, bytes 16069720064, packs 1, whole objects 5, uploaded 0 bytes in 0 objects
```

Change one file and put again: the id changes, and only the objects that hold the changed bytes are sent.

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
| durable (the cold store; on a build node, the upstream) | `.tierstore/l/<sha256 of a file>` | a file of 4 MiB or more, whole |
| durable | `.tierstore/l/<sha256 of a pack>` | the bytes of several smaller files, end to end |
| durable | `.tierstore/l/<id>` | the tree's version 2 list (`TSTREE`); `<id>` is the SHA-256 of these bytes |
| durable | `.tierstore/l2/<id>` | the tree's manifest: its L2 list (`TSL2TREE`), the list plus the SHA-256 of every 1 MiB of every pack |
| hot (a storage node's; a node that mounts has none) | `.tierstore/marks/<key>` | the marks, once the parked hot and cold work moves them here (section 2.4); nothing in this design writes one |

A put writes nothing else: no name, no index, no log object. Mounting writes nothing to any store.

## 2. The private folder

### 2.1 The layout: fixed names inside one setting

The folder is a setting; the names inside it are fixed. Every tierstore writer and reader adds the folder in front of the same fixed names:

| Inside the folder | What | Named by |
|---|---|---|
| `l/<64 hex>` | an object named by the SHA-256 of its bytes: a whole file, a pack written by `tree put`, a tree's version 2 list | its content |
| `l2/<id>` | the manifest (L2 list) of the tree `<id>` | the tree it belongs to |
| `marks/<key>` | in the hot store only: the mark of `<key>` (section 2.4) | the key it marks |

Fixed names, not settings, because the farm then needs one setting and no more. Today's farm keys are exactly these names under `cas/`:

| Today on the farm | With `private_folder = "cas/"` | Moves? |
|---|---|---|
| `cas/l/<id>`, a tree list the build service writes | `<folder>l/<id>` | no |
| `cas/l/<sha256>`, a whole blob | `<folder>l/<sha256>` | no |
| `cas/l2/<id>`, a tree's manifest | `<folder>l2/<id>` | no |
| `cas/f/…`, `cas/d/…`, `cas/b/…`, the build service's packs | not tierstore's names: the build service names its packs inside the folder, and a list names each pack by its full key | no |
| marks in the bucket `<hot bucket>-marks` (`hot_store.marks_bucket`) | unchanged while `hot_store.marks_bucket` is set (section 2.4) | no |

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

A store whose `hot_store.marks_bucket` is set, or whose format object names a marks bucket, keeps that bucket. That covers every store with marks today, the farm's included, so no mark moves. When the parked work resumes, it must settle two things before marks move into the folder (both are open questions, section 9):

- A key near the S3 limit of 1024 bytes does not fit under `<folder>marks/`. A separate bucket has no such limit.
- The front must not list `<folder>marks/` as data. That makes `marks/` the one name in the folder the front hides, which is a change of format of its own.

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
2. **Is the tree there already?** HEAD `<folder>l2/<id>`. If it is there, print the id and stop: the manifest is written last (step 4), so a manifest in the store means every object it names was written before it.
3. **Send what is missing.** For each pack and each whole file, at most 16 at a time: HEAD its key. Present with the right length: skip it. Absent: read the files again and PUT them create-only (`If-None-Match: *`), naming the SHA-256 (`objstore-s3`'s create-only put with its SHA-256; a large object goes up in parts). `tree put` hashes the body as it reads it, and ends the body with an error when the hash is not the name, so nothing is stored under a name its bytes do not have. That check is the command's own: the store checks the named SHA-256 of a single PUT, but for an upload in parts it checks only each part's.
4. **Write the list, then the manifest.** PUT `<folder>l/<id>`, then `<folder>l2/<id>`, both create-only.

So each read of a file in step 3 is checked against the hash of step 1. A file that changed between the two reads makes the put fail, naming the path: "changed while it was being put; put the folder again". No manifest is written for that tree.

Why two reads and not one: an object's key is the hash of its bytes, so the hash must be known before the PUT starts. One read would mean holding every pack in memory, or writing to a temporary key and copying it, which a store may not do without reading the bytes again. A second read of the folder is cheaper and is checked. The rule that outputs are read once (B16) is about a job's outputs on the node; a put reads a person's folder on their own machine.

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

- **The second put of the same folder** reads and hashes the folder, finds the manifest at step 2, and sends nothing. It prints `uploaded 0 bytes in 0 objects`.
- **Two puts of the same folder at the same time** compute the same id and the same keys. Each object is written by whichever put gets there first; the other sees 412 or 409 and moves on. Both print the same id. The bytes they sent add up to the tree's bytes, with a little more if both raced on one object.
- **A put of a folder that shares files with a tree already in the store** sends only the packs and whole files it does not find. Whole files are shared between trees often; packs only when the same files were packed the same way.

### 3.5 A put that stops halfway

A put can stop for any reason: Ctrl-C, a network error, a full disk on the node.

- **What is left in the bucket:** some packs and whole files under `<folder>l/`; perhaps the list; never the manifest of an unfinished tree, because it is written last. No reader serves the tree, because the mount service needs the manifest. That holds once komira-ai/tierstore#694 lands: main still places a tree that has no manifest from its list, so on main a list without its packs could be mounted and fail at the first read. Step 5 waits for it.
- **How a rerun finishes it:** run the same command again. It hashes the folder, finds no manifest, HEADs each object, sends only the ones that are missing, then writes the list and the manifest.
- **A cut object:** an object whose length is not the length the put expects at its key (a store that kept part of a body after a stalled upload). The put DELETEs it and writes it again, as the build service's tree writer does. A key without the right to delete under the folder gets 403, and the put fails, naming the key.
- **Objects left by a put that is never run again** stay in the bucket. Nobody deletes them yet (section 5).

### 3.6 Where a put sends, and with which key

`tree put` sends to the S3 front of the local node, at the address of the node file's `s3` interface, into the node's bucket (`[server] bucket`). It reads the node file named by `--config`, by default the package's (`/etc/tierstore/config.toml` on Linux, `/usr/local/tierstore/etc/tierstore.toml` on macOS). Going through the front means one path for every writer: the build service already writes this way, and the front checks names and fills the node's cache as it writes.

It signs with the key file named by `--key-file`, by default the node's own key (`[server] access_key_file`), which only root and the service user can read. A person who should not have the node's own key gets a scoped key with `read_prefixes` and `write_prefixes` of the folder; a scoped key's writes are create-only already, which is all a put needs.

Exit codes: 0 when the tree is in the store; 2 for a command line it cannot read; 1 for every other failure, with one line on standard error naming the path or the key and the cause.

## 4. `tierstore mount <id> <path>`

### 4.1 Through the mount service, as the agent

`tierstore mount` talks to the running tierstore through its mount service: the gRPC service on the provider's Unix socket (the `mount-provider` interface of the node file) that jobscheduler's agent calls. It uses the same calls, so the node serves a person's tree and a job's tree with the same code, the same cache and the same checks. It reads the socket's path from the node file. Main serves it only as `jobscheduler.provider.v1`; komira-ai/tierstore#728 adds the name `tierstore.mount.v1` beside it, and the command uses the new name.

1. `Prepare` with the ref `<folder>l/<id>`, mode `READ_ONLY`, and the source below.
2. `Mount` with the same source, again while it answers `UNAVAILABLE` (the agent does the same), until it answers with the directory of the tree under the node's file system mount.
3. Make that directory appear at `<path>` (4.2).
4. While the command runs: `Mount` again every third of `trees.ttl_max` (read from the same node file), which renews the placement's lease (section 7, step 3). If that `Mount` does not answer with the directory (the lease ended anyway, after a suspend or a stall, and the tree is placed again), the command removes the mount at `<path>`, goes back to step 2, makes it again, and says so on standard error. A mount is never left pointing at a placement that is gone while the command says it is mounted.
5. On Ctrl-C, SIGTERM or `tierstore unmount <path>`: remove the mount at `<path>`, then `Release` the source.

**How a person's command is told apart from the agent.** Every call names a source: `agent`, `run`, `index`, `attempt`. The agent sends its host id as `agent` and `js.<job id>` as `run`, and its `Sweep` releases only the sources of its own `agent`. The command sends:

- `agent`: `tierstore-mount`. An agent sends its host id here, and jobscheduler does not reserve this name, so a host must not be called `tierstore-mount`; the docs of the verb say so;
- `run`: `path.` and the first 32 hex digits of the SHA-256 of the absolute path of `<path>`;
- `index` 0, `attempt` 0.

So an agent's sweep never releases a person's mount, and a person's mount at one path never touches another path's. The source is a function of the path, so `tierstore unmount <path>` finds it again with no state on disk. No user, group, token or isolation is added: the mount service tells sources apart by name today, and this uses that.

A second `tierstore mount` at a path that has a tree mounted is refused. With another id, the mount service refuses it anyway (`Prepare` of another ref for the same source is `FAILED_PRECONDITION`); the command says "<path> has tree <id> mounted; unmount it first".

### 4.2 Linux and macOS

**Linux.** The tree's directory is in the node's FUSE mount (`fs.mountpoint`, by default `/run/tierstore/fs`). The command bind-mounts it at `<path>`, read-only, `nosuid` and `nodev`. `<path>` must be an existing empty directory, as for `mount`. Unmount is `umount` of `<path>`.

Who may run it:

- The bind mount needs `CAP_SYS_ADMIN` in the mount namespace: root, or a person inside a user and mount namespace of their own (`unshare --user --map-root-user --mount`), where the mount is seen only by processes in that namespace.
- The mount service's socket is mode 0600, owned by the service user. So in practice the command runs as root (`sudo`), or as the service user. Opening the socket to more people is an access change this design does not make (section 9).

**macOS.** The tree's directory is in the node's loopback NFS mount (`fs.mountpoint`, for example `/private/var/tierstore/fs`). macOS has no bind mounts. The command makes `<path>` a symbolic link to the tree's directory, which is what jobscheduler's agent does for a job on macOS. `<path>` must not exist. Unmount removes the link. Running it needs the socket (root or the service user) and the right to write in `<path>`'s parent.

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
| any other refusal of the tree: a manifest that does not hash back to the id, or a tree over the node's `[trees]` limits | `tree <id> is refused: <the mount service's reason>` |
| the mount service is not there (no socket, or the node has no `mount-provider` interface) | `no mount service at <socket>: <cause>` |
| the socket cannot be opened (not root, not the service user) | `cannot open <socket>: permission denied; run as root` |
| the bind mount is refused (no `CAP_SYS_ADMIN`) | `cannot mount at <path>: <errno>`; the source is released |
| `<path>` is not an empty directory (Linux) or exists (macOS) | `<path> …` naming which |

Each refusal is `FAILED_PRECONDITION` from `Mount`, after `Prepare` was taken. The command tells the two rows apart by the reason `missing_sidecar`, prints its own line, releases the source and leaves nothing at `<path>`.

A tree that the build service wrote can be mounted the same way, by the id in its ref.

## 5. Garbage

**Nobody deletes a tree's objects yet.** A pack or a whole file may belong to many trees, and nothing records which trees are still wanted. Deleting a tree by hand is unsafe: its packs and files may be in other trees, and a put running at the same time may have found an object present (and skipped it) a moment before it was deleted, leaving a manifest that names a missing object.

What exists: the build service's sweep deletes its own unfinished packs under `cas/b/`, and the GC key role deletes under a prefix it is given. Neither touches `l/` or `l2/`.

A collector would need roots (which trees are wanted), a mark of what they reach, and a grace time longer than any put. Names (section 6) would be the natural roots. This design does not build one; it is an open question (section 9).

## 6. Optional names (not decided)

A person may want a name for a tree, like a git branch:

```console
$ tierstore tree put ./repo --name repos/main
$ sudo tierstore mount repos/main /mnt/repo
```

**Not decided by the owner; not in the order of work.** The cost, so it can be decided:

- A name is the first object in the folder that changes. Everything else in the folder is named by its content and written once. A name object (`<folder>names/<name>`, holding an id) is overwritten by each put, needs a compare-and-swap (`If-Match`, which the front has) and a rule for two puts that race.
- A node's cache must not keep a name, or a mount on another node sees an old id. That means a policy for `<folder>names/` with no caching, in every node file, or a read path that skips the cache for it.
- A mount by name resolves the name once, at the mount. A later put does not change a mounted tree. That must be said, or people will expect it.
- Rules for names (characters, length, `/`), and commands to list and delete them.
- Names become the roots of garbage collection (section 5), and a deleted name makes trees collectable.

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
- two puts of the same folder at once both print the same id, and each key is written once;
- an object of the wrong length at a key is deleted and written again; with a key that may not delete there, the put fails naming the key;
- a scoped key without write on the folder fails with 403 naming the key;
- after a put, a listing of the bucket by a key that may read the folder shows `.tierstore/l/` and `.tierstore/l2/` objects (the rule of 2.3).

**Step 5: `tierstore mount` and `tierstore unmount` on Linux.** The verbs, over the mount service and a bind mount. The mount call itself sits behind a small mounter so the unit tests use a fake one; the real bind mount runs in an integration target on the farm. Tests that fail first:

- the source is `tierstore-mount` / `path.<hash of the path>`; the same path gives the same source;
- a mount at a path holding another tree is refused with the message of 4.1;
- an unknown id fails with `no tree <id> in this store` and exit 1, the source is released, and nothing is left at `<path>`; another refusal prints `tree <id> is refused: <reason>`;
- a renewal that is not answered with the directory removes the mount, places it again and binds it again;
- a bind mount that fails releases the source;
- SIGTERM unmounts and releases; `unmount` of a path whose source is already released succeeds;
- in the integration target: a put folder mounted at a temporary directory reads back byte for byte, a write is refused, and after `unmount` the directory is empty.

**Step 6: `tierstore mount` on macOS.** The same verbs, with a link instead of a bind mount. The link code is ordinary file code and its tests run on Linux too; the macOS jobs of `beta.yml` run them on a Mac. Tests that fail first: the link points at the directory the mount service answered; an existing `<path>` is refused; `unmount` removes the link and releases.

**Step 7: the user docs.** A page in `crates/tierstore/docs` with sections 1.1 to 1.3, and the example pages use `tree put` and `mount`. Its test runs the page's `tree put` commands as written against a local node and checks what they print; the mount commands need root and run in step 5's integration target.

Steps 2 and 3 can land in either order. Step 4 needs steps 1 and 2. Step 5 needs steps 1, 3 and 4, and komira-ai/tierstore#694 and komira-ai/tierstore#728 merged, and the re-registration of placed trees after a hand-over (komira-ai/tierstore#719). Step 6 needs step 5.

## 8. Decisions taken here

These are choices this design makes that the owner has not ruled on.

- **Fixed names `l/`, `l2/`, `marks/` inside the folder**, the farm's names, so one setting keeps the farm where it is.
- **Packs named by their SHA-256, in `l/`**, so a second put finds them with no index and two puts write the same keys.
- **Files of 4 MiB or more stay whole; smaller ones go into packs of about 8 MiB, at most 32 MiB, ended by each file's own path hash and size**, so a changed file changes its pack and at most the next one, and a large file is shared between trees.
- **Modes reduced to 0755 and 0644**, as git does, so the id does not depend on a machine's umask.
- **Two reads of the folder, the second checked by the store**, instead of holding packs in memory.
- **The list, then the manifest, written last**, so a manifest in the store means a whole tree.
- **`tree put` sends through the local node's S3 front**, the path the build service already uses.
- **`tierstore mount` stays in the foreground and renews its placement every third of the lease**; it does not leave a mount that nothing looks after.
- **A node file with no folder setting over a store with `cas/l/` objects is refused at the start**, so an upgrade never moves a store off `cas/` silently.
- **`tree put` hashes every body it sends**, because a store does not check an upload in parts as a whole.
- **A person's source is `agent = tierstore-mount`, `run = path.<hash>`**, so it is told apart from the agent with the names the service already has.
- **macOS uses a link, as the agent does there**, because macOS has no bind mount.
- **The S3 front shows the folder**, for the reasons of 2.3.

## 9. Open questions

- Names for trees (section 6): wanted, and if so, with what rules?
- Garbage (section 5): who deletes the objects of trees no one needs, and what are the roots?
- Marks in `<folder>marks/`: what happens to a key too long to fit under the folder?
- Marks in `<folder>marks/`: may the front hide that one name in the folder from listings?
- Should a person who is not root be able to mount, by a group on the mount service's socket?
- Should `tierstore mount` also have a form that returns at once and leaves the mount to the node?
- Should `tree put` keep full modes (setuid, group and other bits) when asked, at the cost of ids that depend on the umask?
- Should `tree put` be able to send to a node other than the local one?
- Should the packaged example node file be a build node, so that `tierstore mount` works with the default `--config`?
