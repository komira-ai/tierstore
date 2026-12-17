# Trees: put a folder, mount it by its id

A tree is a folder put into the store as objects and named by one id. `tierstore tree put <dir>` turns a folder into a tree and prints its id; `tierstore mount <id> <path>` shows that tree at a path, read-only, on a machine whose node reads the same store. You pick the bucket once, in the node's file. You never pick a key: tierstore names every object of a tree.

The build of these pages runs the `tierstore tree` commands below as they are written, against a node started on the package's example file with a store on loopback in place of yours, and checks that each prints what is shown here. The folders it puts are those of [`examples/trees`](../examples/trees/model/config.json). The `tierstore mount` commands need root and run in a test of tierstore on a Linux host.

## The node file

The bucket is `server.bucket`, as for every client of the node. A tree's objects go in one folder of that bucket, which `content_addressed.prefix` names; a new file names `.tierstore/`:

```toml ignore (a fragment of a file; only its keys are checked)
[server]
bucket = "tierstore"

[content_addressed]
prefix = ".tierstore/"
hash   = "sha256"
```

A file without `[content_addressed]` keeps the folder `cas/`, that of the nodes installed before the table, and a start says so ([configuration](configuration.md#content_addressed)). Every name inside the folder is fixed. The folder is not hidden: a listing of the bucket shows it, and an S3 client may read it. Give a client that must not write there a key whose write prefixes leave the folder out ([keys](keys.md)).

What each command needs of the node:

- `tierstore tree put` sends through the node's own S3 front, the first address of its `s3` interface, into `server.bucket`, signed with the node's own key (`server.access_key_file`) or the key file of `--key-file`. The node must take writes: a storage node, or a cache node whose cache writes through to its store (`local_cache.write_through`).
- `tierstore mount` asks the node's mount service and shows a directory of the node's file system: it needs a cache node (`[local_cache]` and `[cold_store]`, no `[hot_store]`) over an S3 store, with an `fs` and a `mount-provider` interface. A storage node takes a put but cannot mount.

The package's example file, `/etc/tierstore/config.toml` ([what the packages place](install.md#what-the-packages-place)), is such a cache node, with all three interfaces and the folder `.tierstore/`. Every command on this page reads that file when it is given no `--config`, so with it you run them as they are written here.

## Put a folder

```text
$ tierstore tree put ./model
fdb3f472ea0f5663e6f79b02ad0dbd7cee41edcf7a0ff8fab8b50ec3ff890722
files 2, folders 1, bytes 84, packs 1, whole objects 0, uploaded 1212 bytes in 3 objects, kept until deleted
```

The first line, on standard output, is the tree's id and nothing else, so `id=$(tierstore tree put ./model)` keeps it. The id is the SHA-256 of the tree's list. The second line, on standard error, says what the tree holds and what this run sent: `files` and `folders` count what is below the folder, `bytes` is the size of the files, and `uploaded` counts every object this run wrote and its bytes: the packs, the whole files, the tree's list and its manifest.

The same folder put again gives the same id and sends nothing:

```text
$ tierstore tree put ./model
fdb3f472ea0f5663e6f79b02ad0dbd7cee41edcf7a0ff8fab8b50ec3ff890722
files 2, folders 1, bytes 84, packs 1, whole objects 0, uploaded 0 bytes in 0 objects, kept until deleted
```

The same folder gives the same id on any machine and at any path, as long as it is put into a folder of the same name (`.tierstore/` here). Change a file and the id changes; a put sends only the objects that hold changed bytes.

What a tree records:

- a folder, an empty one included, and each file with its size and SHA-256. A file has mode 0755 if its owner may run it, else 0644, so that a umask does not change the id; owners, groups and times are not recorded. A mount shows every entry as owned by `fs.owner`.
- a symbolic link as a link with its target as written. It is never followed.
- a file of 4 MiB or more as an object of its own, so that the same large file in two trees is stored once. Smaller files are packed together, in the order of their paths, about 8 MiB a pack and never more than 32 MiB, so that a tree of many small files is a few large objects. A copy of a file in the same tree is stored once.

A socket, a FIFO or a device, a name or link target that is not UTF-8, a name over 255 bytes, a path or link target over 4096 bytes, and a file the command cannot read are refused before anything is sent, naming the path. Nothing is skipped: the tree is the whole folder or nothing. A file that changes between the read that hashes it and the read that sends it fails the put; put the folder again.

A put that stops part way (Ctrl-C, a network error) leaves objects in the store but no manifest, and no node mounts a tree without its manifest. Run the same command again: it sends only what is missing.

A node holds a tree it mounts to its `[trees]` limits (`trees.max_entries`, `trees.max_depth`, `trees.max_dir_entries` and `trees.max_bytes`, 32 GiB of files by default). A put does not know which node will mount the tree, so it does not refuse a larger one; it warns, naming the limit, when the tree passes one of their defaults.

The exit status is 0 when the tree is in the store, 2 for a command line it cannot read, and 1 for every other failure, with one line on standard error naming the path or the key and the cause.

## Mount a tree

On Linux the path must be an empty directory, and the command needs root:

```text
$ sudo tierstore mount fdb3f472ea0f5663e6f79b02ad0dbd7cee41edcf7a0ff8fab8b50ec3ff890722 /mnt/model
tierstore mount: mounted fdb3f472ea0f5663e6f79b02ad0dbd7cee41edcf7a0ff8fab8b50ec3ff890722 at /mnt/model (read-only); stop with Ctrl-C or `tierstore unmount /mnt/model`
```

The id is always the full 64 hex digits. The tree is read-only: every write is refused. The command stays in the foreground while the mount is in use, and renews the node's hold on the tree every third of `trees.ttl_max`. Ctrl-C or SIGTERM removes the mount and tells the node the tree is no longer needed. From another shell, or after the command was killed:

```text
$ sudo tierstore unmount /mnt/model
tierstore unmount: unmounted /mnt/model
```

A tree that is not in the store:

```text
$ sudo tierstore mount 1111111111111111111111111111111111111111111111111111111111111111 /mnt/model
tierstore mount: no tree 1111111111111111111111111111111111111111111111111111111111111111 in this store
```

That exits 1 and leaves `/mnt/model` as it was. So do a tree whose time to live has passed (`tree <id> has expired`, below), any other refusal of the node (`tree <id> is refused: <reason>`), a path that is not an empty directory, and a path where another tree is mounted (`<path> has tree <id> mounted; unmount it first`). [Operations](operations.md) says how the node serves a mount.

A Mac has no bind mount. There the path must be a path where nothing is, and the command makes it a symbolic link to the tree's directory in the node's mount and says `mounted <id> at <path> (read-only, a link to <directory>)`; `tierstore unmount` removes the link. It needs no root, only the right to write in the path's folder and to use the node's mount service.

## Keep a tree for a while

A tree is kept until it is deleted. A put may give it a time to live instead, a number and `s`, `m`, `h` or `d`:

```text
$ tierstore tree put --ttl 7d ./rollouts/run-42
b1bf31e246d1c8e1081963c7bcc70602aa5a71941c593a9ddb67a2a8ef1d6104
files 1, folders 0, bytes 83, packs 1, whole objects 0, uploaded 923 bytes in 3 objects, kept until 2026-12-24T10:30:30Z
```

The time is in UTC. A put writes it in an empty object, a root, `.tierstore/roots/<id>/<time>` (a put without `--ttl` writes the root `never`), and a tree is kept until the latest of its roots. So another put of the same folder keeps the tree longer when it asks for a later time, and never shortens it. While a node has the tree mounted, the node writes roots too, and keeps it until its hold on the tree ends. Once its time has passed, a node refuses to mount the tree (`tree <id> has expired`); once its time is more than an hour past, a collection deletes it.

## Delete a tree

`tierstore tree delete` makes a tree expired at once:

```text
$ tierstore tree delete fdb3f472ea0f5663e6f79b02ad0dbd7cee41edcf7a0ff8fab8b50ec3ff890722
tree fdb3f472ea0f5663e6f79b02ad0dbd7cee41edcf7a0ff8fab8b50ec3ff890722 has expired; the next tree gc --apply deletes it
```

A put of the same folder after the delete keeps the tree again: the later wish wins.

Nothing is deleted until a collection runs. `tierstore tree gc` is the collection; the node never deletes trees by itself. Without `--apply` it prints each key it would delete, and writes and deletes nothing:

```text
$ tierstore tree gc
.tierstore/l/9dfa729e5c1d434be6e63c3a6139056414d6375f3d89eddc5629520ea9d1fd32
.tierstore/l/fdb3f472ea0f5663e6f79b02ad0dbd7cee41edcf7a0ff8fab8b50ec3ff890722
.tierstore/l2/fdb3f472ea0f5663e6f79b02ad0dbd7cee41edcf7a0ff8fab8b50ec3ff890722
.tierstore/roots/fdb3f472ea0f5663e6f79b02ad0dbd7cee41edcf7a0ff8fab8b50ec3ff890722/00000000000000000000
trees 2, in use 1, expired 1; would delete 4 keys; nothing was deleted, --apply deletes them
```

With `--apply` it deletes them and prints each key it deleted:

```text
$ tierstore tree gc --apply
.tierstore/l/9dfa729e5c1d434be6e63c3a6139056414d6375f3d89eddc5629520ea9d1fd32
.tierstore/l/fdb3f472ea0f5663e6f79b02ad0dbd7cee41edcf7a0ff8fab8b50ec3ff890722
.tierstore/l2/fdb3f472ea0f5663e6f79b02ad0dbd7cee41edcf7a0ff8fab8b50ec3ff890722
.tierstore/roots/fdb3f472ea0f5663e6f79b02ad0dbd7cee41edcf7a0ff8fab8b50ec3ff890722/00000000000000000000
trees 2, in use 1, expired 1; deleted 4 keys
```

The keys are those of the deleted tree: its pack (an object named by the SHA-256 of its bytes, under `l/`), its list (`l/<id>`), its manifest (`l2/<id>`) and its root, the one `tree delete` wrote. A collection deletes the packs and whole files that expired trees name and no tree in use names, then each expired tree's list, its manifest and last its roots. A tree with no root at all (a tree written by another program, with a manifest) is kept, as is one with the root `never`. A put and `tierstore tree gc --apply` never run at the same time: each waits for the other (`waiting for a put`, `waiting for a collection` on standard error); a collection without `--apply` waits for nothing. A collection that stops part way is safe to run again.

Objects that no tree names are never deleted: what a put left that was never run again, and the objects of other programs. Do not run `tierstore tree gc` on a store where another program writes trees with a list and no manifest: the collection does not see such a tree, and could delete a file it shares with an expired one.

The key of a collection, and of a delete, must be allowed to list, read, write and delete in the folder; the node's own key is.
