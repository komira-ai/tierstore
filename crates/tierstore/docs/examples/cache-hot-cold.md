# A cache in front of a hot and a cold store

Run a disk cache, a hot directory and a cold S3-compatible store in one process.

## What it is for

A storage node that is also read heavily by the machine it runs on. Writes pass through the cache to the hot tier and are copied to the cold store in the background; reads are answered from the cache, then the hot tier, then the cold store.

```diagram
alt: Clients read and write through tierstore, which has three tiers in one process. The local cache answers reads. A write passes through the cache to the hot directory, and the hot directory is copied to the cold remote store in the background (dashed). A read that misses the cache and the hot directory is read from the cold store.
node clients 0 1 "Clients" "any S3 client"
node tierstore 1 1 "tierstore" "one process" main
node cache 2 0 "local cache" "disk, LRU" hot
node hot 2 1 "hot dir" "fast disk" hot
node cold 2 2 "cold store" "MinIO, RustFS" remote
edge clients tierstore "read/write" both
edge tierstore cache "read/write" both
edge cache hot "miss/write" both
edge hot cold "copy" dashed
```

## The file

```toml group=node
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9300"] }

[server]
proxy_id        = "tierstore-1"
bucket          = "tierstore"
access_key_file = "/etc/tierstore/access.key"

[hot_store]
kind   = "dir"
path   = "/srv/tierstore/hot"
budget = "500GiB"

[cold_store]
kind             = "s3"
bucket           = "tierstore-cold"
endpoint         = "http://minio.example:9000"
credentials_file = "/etc/tierstore/cold.key"

[local_cache]
path   = "/var/lib/tierstore-cache"
budget = "40GiB"

[[policy]]
prefix = "data/"
cache  = true

[content_addressed]
prefix = ".tierstore/"
hash   = "sha256"

[[policy]]
prefix = ".tierstore/"
cache  = true
```

The cold store is an S3-compatible store (MinIO, RustFS, or Amazon S3 at `s3.<region>.amazonaws.com` over `https://`) reached over `http://` or `https://`; an `https://` store's certificate is verified against the system's CA certificates.

With `[hot_store]`, `[cold_store]` and `[local_cache]` in one file the node owns the data and takes writes. `local_cache.write_through` is true whether it is left out or given, and `false` is refused: a write passes through the cache so that its entries stay right.

## Commands

```sh group=node ignore (starts the server, which runs until it is stopped)
tierstore --config /etc/tierstore/config.toml
```

The first start of a new hot tier writes its format object itself, so writes work at once.

```sh ignore (needs the aws CLI and a running tierstore)
aws --endpoint-url http://127.0.0.1:9300 s3api put-object --bucket tierstore --key data/example --body example
aws --endpoint-url http://127.0.0.1:9300 s3api get-object --bucket tierstore --key data/example out
```

Put a folder into the bucket as a tree ([trees](../trees.md)); the command prints the tree's id, and its objects go under `.tierstore/`, which the cache keeps:

```sh ignore (needs a running tierstore and a folder to put)
tierstore tree put --config /etc/tierstore/config.toml ./dataset
```

This node has a hot tier, so it takes the put but cannot mount the tree: a cache node with an `fs` and a `mount-provider` interface over the same store mounts it by that id, with `tierstore mount`.

## What to expect

- A put is acknowledged when the hot tier has the object; the copy to the cold store follows in the background.
- A get under `data/` is answered from the cache when it holds the object, and fills the cache from the proxy on a miss. The cache is a true LRU under its byte budget.
- The hot tier evicts the objects written (or copied back) longest ago, and only those that the cold store already holds. It is not an LRU.
- The node also listens on `127.0.0.1` at the port of each `s3` address, so processes on it reach the cache at `http://127.0.0.1:9300`.

## Limits

- The cold store must be an S3-compatible store reached over `http://` or `https://` (a MinIO, RustFS or Amazon S3 bucket, say) or a directory. An `https://` store's certificate must be trusted by the system's CA certificates.
- The cache path may not be the directory of a `dir` tier, nor inside one.
- A hot tier that is a directory uses tierstore's own flat layout and cannot serve an existing tree of files.
- The tiers are not tested at the start; the requirements of [operations](../operations.md#what-tierstore-requires-of-a-store) are documented, not checked.
