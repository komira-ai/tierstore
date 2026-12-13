# A fast disk in front of an S3 bucket

A node whose hot tier is a local directory and whose cold tier is an S3 bucket: new objects land on the disk and are copied to the bucket in the background.

## What it is for

A machine with a fast local disk and an S3-compatible bucket that is cheap, big and slow, and programs that speak S3 to one endpoint. Writes are answered from the disk; tierstore copies each object to the bucket in the background, and reads of objects only the bucket holds come from it. The build runs this page as written: its doc_examples target `cookbook_disk_in_front_of_a_bucket` (`crates/tierstore/BUCK`) starts the `tierstore` of the same commit on the node file below, with the loopback S3 service of the repository's tests in place of the store at `127.0.0.1:9000`, runs the program against it and compares what it prints with the expected output, byte for byte.

```diagram
alt: The program sends S3 requests to tierstore. A write goes to the hot directory on the local disk and tierstore copies it to the cold S3 bucket in the background. A read the disk lacks is read from the bucket.
node program 0 1 "program" "AWS SDK"
node tierstore 1 1 "tierstore" "S3 front" main
node hot 2 0.5 "hot dir" "local disk" hot
node cold 2 1.5 "S3 bucket" "cold tier" remote
edge program tierstore "requests" both
edge tierstore hot "write"
edge tierstore cold "read miss"
edge hot cold "copy" dashed
```

## The file

The node file, saved as `/srv/tierstore-example/tierstore.toml`. The hot tier is a directory with a budget; the cold tier is a bucket of an S3-compatible store, reached with the key in `cold_store.credentials_file`:

```toml
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9400"] }

[server]
proxy_id        = "cookbook"
bucket          = "cookbook"
access_key_file = "/srv/tierstore-example/access.key"

[hot_store]
kind   = "dir"
path   = "/srv/tierstore-example/hot"
budget = "64MiB"

[cold_store]
kind             = "s3"
endpoint         = "http://127.0.0.1:9000"
bucket           = "cold"
credentials_file = "/srv/tierstore-example/cold.key"
```

The program is [main.rs](../../examples/cookbook/disk-in-front-of-a-bucket/main.rs), a Rust program over the AWS SDK. It talks to the node with the key of [access.key](../../examples/cookbook/disk-in-front-of-a-bucket/access.key), the node's `server.access_key_file`, and to the bucket directly with a second client, to see the copy arrive, with the key of [cold.key](../../examples/cookbook/disk-in-front-of-a-bucket/cold.key), the node's `cold_store.credentials_file`.

## Commands

From a checkout of the repository, with `tierstore` on the PATH and a Cargo project `disk-in-front-of-a-bucket` whose `src/main.rs` is the program (its first lines name the dependencies). You also need an S3-compatible store at `http://127.0.0.1:9000` (for example MinIO) with a bucket `cold` made and a key that may read, write and list it: put its id and secret in `/srv/tierstore-example/cold.key` in place of the example pair the commands install.

```sh ignore (starts a node that serves until it is stopped, and builds the program with cargo)
mkdir -p /srv/tierstore-example/hot
install -m 600 crates/tierstore/examples/cookbook/disk-in-front-of-a-bucket/access.key /srv/tierstore-example/access.key
install -m 600 crates/tierstore/examples/cookbook/disk-in-front-of-a-bucket/cold.key /srv/tierstore-example/cold.key
tierstore --config /srv/tierstore-example/tierstore.toml &
cd disk-in-front-of-a-bucket && cargo run -- http://127.0.0.1:9400 /srv/tierstore-example/access.key http://127.0.0.1:9000 /srv/tierstore-example/cold.key
```

## What to expect

The program prints the lines of [expected.txt](../../examples/cookbook/disk-in-front-of-a-bucket/expected.txt).

- The put is acknowledged once the object is on the hot disk, and the get right after it is read from there.
- The program then asks the bucket directly, every 100 ms, until the object is there: the copy is made in the background, so the bucket does not have it at the moment the put is answered. The bucket holds the object under the key it was put with, with the same bytes.
- An object written straight into the bucket under a key tierstore has not seen is read through the node: the hot disk misses and the node reads the bucket. The bucket is the cold tier, so objects put there by other means are served too.

## Limits

- S3 Express One Zone directory buckets are not supported as a tier: tierstore does not make the `CreateSession` calls their session authentication needs, and nothing in its code names them.
- An S3 bucket can also be the hot tier (`hot_store.kind = "s3"`, with a marks bucket, see [configuration](../configuration.md#hot_store-and-cold_store)). This page does not run that form.
- The copy to the bucket is in the background and is not waited for: until it is made, the bucket does not hold a new object, and the hot disk is its only copy.
- A key cannot be written twice: a second put of a key that exists is refused with 412 ([Create-only puts](create-only-puts.md)).
- The node serves one bucket, the one `server.bucket` names; the bucket of `cold_store.bucket` is the node's own store and is not an S3 bucket a client of the node can name.
