# A fast disk in front of an S3 bucket

A node whose hot tier is a local directory and whose cold tier is an S3 bucket: new objects land on the disk and are copied to the bucket in the background.

## What it is for

A machine with a fast local disk and an S3-compatible bucket that is cheap, big and slow, and programs that speak S3 to one endpoint. Writes are answered from the disk; tierstore copies each object to the bucket in the background, and reads of objects only the bucket holds come from it. This page, its file, its program and its output are run as written by the cookbook test of the repository (`crates/tierstore-blackbox/tests/cookbook`), with the `tierstore` binary of the same commit.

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

The node file. The hot tier is a directory with a budget; the cold tier is a bucket of an S3-compatible store, reached with the key in `cold_store.credentials_file`:

```toml file=crates/tierstore-blackbox/examples/disk_in_front_of_a_bucket.toml
```

The program, `examples/disk_in_front_of_a_bucket.rs` of the `tierstore-blackbox` crate. It talks to the node, and to the bucket directly with a second client, to see the copy arrive:

```rust file=crates/tierstore-blackbox/examples/disk_in_front_of_a_bucket.rs
```

## Commands

Save the node file as `/srv/tierstore-example/disk_in_front_of_a_bucket.toml`. You need an S3-compatible store at `http://127.0.0.1:9000` (for example MinIO) with a bucket `cold` made and a key that may read, write and list it; the commands below write that key's id and secret to `cold.key`, so use your store's own pair in place of the example one. Then, from a checkout of the repository:

```sh
mkdir -p /srv/tierstore-example/hot
# The key the node serves and the program signs with: its id, then its secret, readable by you alone.
printf '%s\n' cookbook cookbook-secret-0123456789 > /srv/tierstore-example/access.key
chmod 600 /srv/tierstore-example/access.key
# The key of the bucket's store: the node signs its requests to the bucket with it, and so does the program.
printf '%s\n' coldkey coldkey-secret-0123456789 > /srv/tierstore-example/cold.key
chmod 600 /srv/tierstore-example/cold.key
tierstore --config /srv/tierstore-example/disk_in_front_of_a_bucket.toml &
cargo run -p tierstore-blackbox --example disk_in_front_of_a_bucket -- http://127.0.0.1:9400 /srv/tierstore-example/access.key http://127.0.0.1:9000 /srv/tierstore-example/cold.key
```

## What to expect

The program prints:

```text file=crates/tierstore-blackbox/examples/disk_in_front_of_a_bucket.out
```

- The put is acknowledged once the object is on the hot disk, and the get right after it is read from there.
- The program then asks the bucket directly, every 100 ms, until the object is there: the copy is made in the background, so the bucket does not have it at the moment the put is answered. The bucket holds the object under the key it was put with, with the same bytes.
- An object written straight into the bucket under a key tierstore has not seen is read through the node: the hot disk misses and the node reads the bucket. The bucket is the cold tier, so objects put there by other means are served too.

## Limits

- S3 Express One Zone directory buckets are not supported as a tier: tierstore does not make the `CreateSession` calls their session authentication needs, and nothing in its code names them.
- An S3 bucket can also be the hot tier (`hot_store.kind = "s3"`, with a marks bucket, see [configuration](configuration.md#hot_store-and-cold_store)). This page does not run that form.
- The copy to the bucket is in the background and is not waited for: until it is made, the bucket does not hold a new object, and the hot disk is its only copy.
- A key cannot be written twice: a second put of a key that exists is refused with 412 ([Create-only puts](examples/create-only-puts.md)).
- The node serves one bucket, the one `server.bucket` names; the bucket of `cold_store.bucket` is the node's own store and is not an S3 bucket a client of the node can name.
