# A read-through cache over an S3 bucket

A build node that reads objects from an upstream S3 store, keeps a copy of each on local disk, and serves the next read from the disk.

## What it is for

A build machine that fetches the same layers and artifacts again and again from a shared store. The store is written by others; the node only reads from it. The first read of an object under a cached prefix comes from the store and leaves a copy on the node's disk, off the reader's path; the next reads are served from the disk. Keys outside the cached prefixes are passed through to the store and kept nowhere. The node takes no writes. The build runs this page as written: its doc_examples target `cookbook_read_through_cache` (`crates/tierstore/BUCK`) starts the `tierstore` of the same commit on the node file below, with the loopback S3 service of the repository's tests in place of the store at `127.0.0.1:9000`, runs the program against it and compares what it prints with the expected output, byte for byte.

```diagram
alt: The program reads through tierstore. For a key under cas/, tierstore serves a copy from its disk cache, and on a miss reads the object from the upstream store and keeps a copy.
node program 0 1 "program" "AWS SDK"
node tierstore 1 1 "tierstore" "build node" main
node cache 2 0.5 "disk cache" "cas/ copies" hot
node upstream 2 1.5 "S3 store" "the upstream" remote
edge program tierstore "reads" both
edge tierstore cache "hit"
edge tierstore upstream "miss"
```

## The file

The node file, saved as `/srv/tierstore-example/tierstore.toml`. `local_cache.free_floor` is 1 where the default is 10: a fill is skipped when it would leave less than that share of the file system free, so the example also runs on a disk that is nearly full.

```toml
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9400"] }

[server]
proxy_id        = "cookbook-cache"
bucket          = "cookbook"
access_key_file = "/srv/tierstore-example/access.key"

[local_cache]
path       = "/srv/tierstore-example/cache"
budget     = "64MiB"
# Keep 1% of the disk free, not the default 10%: a fill is skipped when it would leave less.
free_floor = 1

[cold_store]
kind             = "s3"
bucket           = "artifacts"
endpoint         = "http://127.0.0.1:9000"
credentials_file = "/srv/tierstore-example/upstream.key"

[[policy]]
prefix = "cas/"
cache  = true
```

The program is [main.rs](../../examples/cookbook/read-through-cache/main.rs), a Rust program over the AWS SDK. It reads through the node with the key of [access.key](../../examples/cookbook/read-through-cache/access.key), the node's `server.access_key_file`, and writes the upstream directly with the key of [upstream.key](../../examples/cookbook/read-through-cache/upstream.key), the node's `cold_store.credentials_file`. It reads the node's `/metricz` unsigned, over hyper.

## Commands

From a checkout of the repository, with `tierstore` on the PATH and a Cargo project `read-through-cache` whose `src/main.rs` is the program (its first lines name the dependencies). You also need an S3-compatible store at `http://127.0.0.1:9000` (for example MinIO) with a bucket `artifacts` made and a key of it: put its id and secret in `/srv/tierstore-example/upstream.key` in place of the example pair the commands install.

```sh ignore (starts a node that serves until it is stopped, and builds the program with cargo)
mkdir -p /srv/tierstore-example/cache
install -m 600 crates/tierstore/examples/cookbook/read-through-cache/access.key /srv/tierstore-example/access.key
install -m 600 crates/tierstore/examples/cookbook/read-through-cache/upstream.key /srv/tierstore-example/upstream.key
tierstore --config /srv/tierstore-example/tierstore.toml &
cd read-through-cache && cargo run -- http://127.0.0.1:9400 /srv/tierstore-example/access.key http://127.0.0.1:9000 /srv/tierstore-example/upstream.key
```

## What to expect

The program prints the lines of [expected.txt](../../examples/cookbook/read-through-cache/expected.txt).

- The two `upstream put` lines are the program writing the store directly, as the others who fill it would; the node is not involved.
- The first read of `cas/ab/layer-1` is a miss: the bytes come from the store. The node keeps the copy after the last byte has passed, so the program waits until `tierstore_cache_fills_total` is 1 before it reads again.
- The second read is a hit, served from the node's disk. The counters on `/metricz`, which needs no signature, are then one hit, one miss and one fill.
- `logs/build.txt` is under no `cache = true` prefix, so it is read from the store and kept nowhere: the counters do not move, since it is neither a hit nor a miss.
- A put through the node is 403 `AccessDenied`: a build node is a read cache and takes no writes.

## Limits

- The node only reads: a put or a delete through it is refused with 403 `AccessDenied`, and the upstream is written by other clients.
- Only keys under a `cache = true` prefix are kept; the others are read from the upstream every time.
- A kept object is not checked against the upstream again: put `cache = true` only on prefixes of content-addressed objects that are never rewritten, or a rewritten key is served stale until its copy is evicted ([configure](../configure.md)).
- The cache is bounded by `local_cache.budget`; when it is full, the least recently used copies are removed, and a later read of them is a miss again.
