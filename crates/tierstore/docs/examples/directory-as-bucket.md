# Two directories as one S3 bucket

Serve a hot directory on a fast disk and a cold directory on a big one as one S3 bucket. No other service is needed.

## What it is for

A machine with a fast disk and a big slow one, and programs that speak S3. No other service is needed: both tiers are directories on this machine.

```diagram
alt: Clients send S3 requests to tierstore. A write goes to the hot directory, and tierstore copies it to the cold directory in the background (dashed). A read the hot directory lacks is read from the cold directory.
node clients 0 1 "Clients" "any S3 client"
node tierstore 1 1 "tierstore" "one S3 endpoint" main
node hot 2 0.5 "hot dir" "fast disk" hot
node cold 2 1.5 "cold dir" "big disk"
edge clients tierstore "read/write" both
edge tierstore hot "write"
edge tierstore cold "read miss"
edge hot cold "copy" dashed
```

## The file

Both tiers are `kind = "dir"`, which is tierstore's own flat layout (names are percent-encoded and a 32-byte tag comes before each body). A `dir` tier cannot serve a tree of files that already exists: fill it through S3.

```toml group=node
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9000"] }

[server]
proxy_id        = "tierstore-1"
bucket          = "tierstore"
access_key_file = "/srv/tierstore/access.key"

[hot_store]
kind   = "dir"
path   = "/srv/fast/tierstore"
budget = "200GiB"

[cold_store]
kind = "dir"
path = "/srv/big/tierstore"

[content_addressed]
prefix = ".tierstore/"
hash   = "sha256"
```

The two paths are two different directories, one on each disk. Tiers today are directories or self-hosted S3-compatible stores (MinIO, RustFS); this example needs neither. `hot_store.budget` is the bytes the hot directory may hold; past `hot_store.high_water` (80 percent by default) tierstore removes objects until usage is down to `hot_store.low_water` (70 percent).

## Commands

```sh group=node ignore (needs root to make directories under /srv, and starts the server)
sudo install -d -o "$USER" /srv/fast/tierstore /srv/big/tierstore
printf 'AKIDEXAMPLE\nexample-secret-change-me\n' > /srv/tierstore/access.key
chmod 0600 /srv/tierstore/access.key
tierstore --config /srv/tierstore/tierstore.toml
```

The first start of a new hot tier writes its format object itself, so writes work at once. Use any S3 client, path-style, region `us-east-1`, with the key from `access.key`:

```sh ignore (needs the aws CLI and a running tierstore)
aws --endpoint-url http://127.0.0.1:9000 s3api put-object --bucket tierstore --key hello.txt --body hello.txt
aws --endpoint-url http://127.0.0.1:9000 s3api get-object --bucket tierstore --key hello.txt out.txt
```

Put a folder into the bucket as a tree ([trees](../trees.md)); the command prints the tree's id:

```sh ignore (needs a running tierstore and a folder to put)
tierstore tree put --config /srv/tierstore/tierstore.toml ./photos
```

This node has a hot tier, so it takes the put but cannot mount the tree: a cache node whose `[cold_store]` is this node's S3 front mounts it by that id, with `tierstore mount`.

## What to expect

- A put is acknowledged when the hot directory has the object. The copy to the cold directory follows in the background.
- A get is served from the hot directory; if only the cold directory has the object, it is read from there and a copy is put back in the hot directory.
- The hot tier evicts the objects that were written (or copied back) longest ago, and only those that the cold tier already holds. It is not an LRU: reading an object does not keep it.
- `/healthz`, `/readyz`, `/usagez` and `/metricz` answer on the same address.

## Limits

- A `dir` tier uses tierstore's own flat layout: names are percent-encoded and a 32-byte tag comes before each body. It cannot serve a tree of files that already exists, and the files in it are not meant to be read or edited by other programs. To serve existing files as a bucket, put them in through S3.
- The directories must be absolute paths, and two different ones.
- Both tiers are on this machine: losing the machine loses both. For a cold tier elsewhere, see [a cache in front of a hot and a cold store](cache-hot-cold.md).
- The hot tier is a bounded number of bytes; the cold tier is not bounded by tierstore.
