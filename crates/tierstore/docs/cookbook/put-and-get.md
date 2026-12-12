# Put, get, list and delete with the AWS SDK

A program that writes three objects through tierstore, reads one back, lists them by prefix and deletes one: the first requests any S3 client makes.

## What it is for

Checking that a client reaches tierstore and speaks to it as to any S3 store: path-style addressing, region `us-east-1`, the key of the node's key file. The node keeps the objects in a hot directory and copies them to a cold one in the background, as in [Two directories as one S3 bucket](../examples/directory-as-bucket.md). The build runs this page as written: its doc_examples target `cookbook_put_and_get` (`crates/tierstore/BUCK`) starts the `tierstore` of the same commit on the node file below, runs the program against it and compares what it prints with the expected output, byte for byte.

```diagram
alt: The program sends put, get, list and delete requests to tierstore over the S3 API. tierstore keeps each object in the hot directory and copies it to the cold directory in the background.
node program 0 1 "program" "AWS SDK"
node tierstore 1 1 "tierstore" "S3 front" main
node hot 2 0.5 "hot dir" "new objects" hot
node cold 2 1.5 "cold dir" "every object" remote
edge program tierstore "requests" both
edge tierstore hot "read/write"
edge hot cold "copy" dashed
```

## The file

The node file, saved as `/srv/tierstore-example/tierstore.toml`:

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
kind = "dir"
path = "/srv/tierstore-example/cold"
```

The program is [main.rs](../../examples/cookbook/put-and-get/main.rs), a Rust program over the AWS SDK. It signs its requests with the key of [access.key](../../examples/cookbook/put-and-get/access.key), which is also the node's `server.access_key_file`.

## Commands

From a checkout of the repository, with `tierstore` on the PATH and a Cargo project `put-and-get` whose `src/main.rs` is the program (its first lines name the dependencies):

```sh ignore (starts a node that serves until it is stopped, and builds the program with cargo)
mkdir -p /srv/tierstore-example/hot /srv/tierstore-example/cold
install -m 600 crates/tierstore/examples/cookbook/put-and-get/access.key /srv/tierstore-example/access.key
tierstore --config /srv/tierstore-example/tierstore.toml &
cd put-and-get && cargo run -- http://127.0.0.1:9400 /srv/tierstore-example/access.key
```

## What to expect

The program prints the lines of [expected.txt](../../examples/cookbook/put-and-get/expected.txt).

- A listing with the delimiter `/` gives the keys at the top level and each prefix once; a listing with a prefix gives the keys under it.
- A get of a deleted key is 404 `NoSuchKey`.

## Limits

- A key cannot be written twice: a second put of a key that exists is refused with 412, with or without `If-None-Match` ([Create-only puts](create-only-puts.md)). Write a new key instead.
- The node serves one bucket, the one `server.bucket` names.
