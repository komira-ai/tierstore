# A read-through cache over an S3 bucket

A build node that reads objects from an upstream S3 store, keeps a copy of each on local disk, and serves the next read from the disk.

## What it is for

A build machine that fetches the same layers and artifacts again and again from a shared store. The store is written by others; the node only reads from it. The first read of an object under a cached prefix comes from the store and leaves a copy on the node's disk, off the reader's path; the next reads are served from the disk. Keys outside the cached prefixes are passed through to the store and kept nowhere. The node takes no writes. This page, its file, its program and its output are run as written by the cookbook test of the repository (`crates/tierstore-blackbox/tests/cookbook`), against this release's binary.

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

The node file. `local_cache.free_floor` is 1 where the default is 10: a fill is skipped when it would leave less than that share of the file system free, so the example also runs on a disk that is nearly full.

```toml file=crates/tierstore-blackbox/examples/read_through_cache.toml
```

The program, `examples/read_through_cache.rs` of the `tierstore-blackbox` crate:

```rust file=crates/tierstore-blackbox/examples/read_through_cache.rs
```

## Commands

Save the node file as `/srv/tierstore-example/read_through_cache.toml`, then, from a checkout of the repository. You need an S3-compatible store such as MinIO at `127.0.0.1:9000` with a bucket `artifacts` made, and a key of it, which the commands below write to `upstream.key` (its id, then its secret):

```sh
mkdir -p /srv/tierstore-example/cache
# The key the node serves and the program signs with: its id, then its secret, readable by you alone.
printf '%s\n' cookbook cookbook-secret-0123456789 > /srv/tierstore-example/access.key
chmod 600 /srv/tierstore-example/access.key
# The key of the upstream store: the node reads with it, and the program writes the upstream with it.
printf '%s\n' upstream upstream-secret-0123456789 > /srv/tierstore-example/upstream.key
chmod 600 /srv/tierstore-example/upstream.key
tierstore --config /srv/tierstore-example/read_through_cache.toml &
cargo run -p tierstore-blackbox --example read_through_cache -- http://127.0.0.1:9400 /srv/tierstore-example/access.key http://127.0.0.1:9000 /srv/tierstore-example/upstream.key
```

## What to expect

The program prints:

```text file=crates/tierstore-blackbox/examples/read_through_cache.out
```

- The two `upstream put` lines are the program writing the store directly, as the others who fill it would; the node is not involved.
- The first read of `cas/ab/layer-1` is a miss: the bytes come from the store. The node keeps the copy after the last byte has passed, so the program waits until `tierstore_cache_fills_total` is 1 before it reads again.
- The second read is a hit, served from the node's disk. The counters on `/metricz`, which needs no signature, are then one hit, one miss and one fill.
- `logs/build.txt` is under no `cache = true` prefix, so it is read from the store and kept nowhere: the counters do not move, since it is neither a hit nor a miss.
- A put through the node is 403 `AccessDenied`: a build node is a read cache and takes no writes.

## Limits

- The node only reads: a put or a delete through it is refused with 403 `AccessDenied`, and the upstream is written by other clients.
- Only keys under a `cache = true` prefix are kept; the others are read from the upstream every time.
- A kept object is not checked against the upstream again: put `cache = true` only on prefixes of content-addressed objects that are never rewritten, or a rewritten key is served stale until its copy is evicted ([configure](configure.md)).
- The cache is bounded by `local_cache.budget`; when it is full, the least recently used copies are removed, and a later read of them is a miss again.
