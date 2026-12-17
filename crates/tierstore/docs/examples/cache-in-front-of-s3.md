# A cache in front of a remote S3-compatible store

Keep a disk cache on a machine in front of a MinIO or RustFS bucket that is far away or slow.

## What it is for

Machines that read the same files again and again from a shared store: the nodes of a compute or render cluster, the workers of a data pipeline, the machines of a build farm. The store keeps the data; the cache holds what was used lately under a byte budget and evicts the least recently used objects first. This node takes no writes: it is a read cache.

```diagram
alt: Clients read from tierstore on the machine. A read the local cache holds is answered from its disk. On a miss tierstore reads the remote S3-compatible store and the cache keeps a copy. When the cache fills it evicts the least recently used objects.
node clients 0 1 "Clients" "programs"
node tierstore 1 1 "tierstore" "cache node" main
node cache 2 0.5 "local cache" "disk, LRU" hot
node store 2 1.5 "S3 store" "MinIO, RustFS" remote
edge clients tierstore "read"
edge tierstore cache "read"
edge tierstore store "read miss"
edge store cache "keep copy"
```

## The file

```toml group=node
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9400"] }

[server]
proxy_id        = "tierstore-cache-1"
bucket          = "tierstore"
access_key_file = "/etc/tierstore-cache/access.key"

[local_cache]
path   = "/var/lib/tierstore-cache"
budget = "40GiB"

[cold_store]
kind             = "s3"
bucket           = "tierstore"
endpoint         = "http://minio.example:9000"
credentials_file = "/etc/tierstore-cache/upstream-read.key"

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

`[local_cache]` is the directory and the byte budget of the cache. `[cold_store]` is the remote store, reached over `http://` or `https://`; give it a key that can only read (on Amazon S3, in place of the key file, `credential_source = "auto"` takes the credentials of an IAM role that can only read: see [AWS credentials](../configuration.md#aws-credentials)). The store is an S3-compatible store (MinIO, RustFS, or Amazon S3 at `s3.<region>.amazonaws.com` over `https://`, which takes the bucket in the host name; any other store takes it in the path); an `https://` store's certificate is verified against the system's CA certificates. `[[policy]]` names which keys are cached: here those under `data/`, and at least one policy must say `cache = true`.

## Commands

There is no hot tier, so there is nothing to activate.

```sh group=node ignore (starts the server, which runs until it is stopped)
tierstore --config /etc/tierstore-cache/tierstore.toml
```

Read through the cache on loopback:

```sh ignore (needs the aws CLI and a running tierstore)
aws --endpoint-url http://127.0.0.1:9400 s3api get-object --bucket tierstore --key data/example out
aws --endpoint-url http://127.0.0.1:9400 s3api head-object --bucket tierstore --key data/example
```

A tree that a node with writes put into the bucket ([trees](../trees.md)) is read through this cache like any other key: its objects are under `.tierstore/`, which the cache keeps. This node takes no writes, so a `tierstore tree put` through it is refused. With an `fs` and a `mount-provider` interface added, as the package's example file has, it mounts such a tree by its id (a tree put with a time to live needs a cache that takes writes, `local_cache.write_through`, as the node writes the time it keeps the tree):

```sh ignore (needs root, a running tierstore with fs and mount-provider interfaces, and a tree)
sudo tierstore mount --config /etc/tierstore-cache/tierstore.toml <id> /mnt/data
```

## What to expect

- The first get of a key under `data/` goes to the remote store and fills the cache; the next one is answered from the disk.
- When the cache passes `local_cache.high_water` (90 percent of the budget by default) a pass evicts the least recently used objects down to `local_cache.low_water` (75 percent). Reading an object keeps it.
- A key outside every policy that says `cache = true` is not kept in the cache.
- A write is refused with 403: the node is a read cache.

## Limits

- The remote store must be an S3-compatible store reached over `http://` or `https://`: a MinIO, RustFS or Amazon S3 bucket, say. An `https://` store's certificate must be trusted by the system's CA certificates.
- The store must give the strong read-after-write that [operations](../operations.md#what-tierstore-requires-of-a-store) lists; tierstore does not test it.
