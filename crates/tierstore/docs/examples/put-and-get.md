# Put, get, list and delete with the AWS SDK

A program that writes three objects through tierstore, reads one back, lists them by prefix and deletes one: the first requests any S3 client makes.

## What it is for

Checking that a client reaches tierstore and speaks to it as to any S3 store: path-style addressing, region `us-east-1`, the key of the node's key file. The node keeps the objects in a hot directory and copies them to a cold one in the background, as in [Two directories as one S3 bucket](examples/directory-as-bucket.md). This page, its file, its program and its output are run as written by the cookbook test of the repository (`crates/tierstore-blackbox/tests/cookbook`), with the `tierstore` binary of the same commit.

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

The node file:

```toml file=crates/tierstore-blackbox/examples/put_and_get.toml
```

The program, `examples/put_and_get.rs` of the `tierstore-blackbox` crate:

```rust file=crates/tierstore-blackbox/examples/put_and_get.rs
```

## Commands

Save the node file as `/srv/tierstore-example/put_and_get.toml`, then, from a checkout of the repository:

```sh
mkdir -p /srv/tierstore-example/hot /srv/tierstore-example/cold
# The key the node serves and the program signs with: its id, then its secret, readable by you alone.
printf '%s\n' cookbook cookbook-secret-0123456789 > /srv/tierstore-example/access.key
chmod 600 /srv/tierstore-example/access.key
tierstore --config /srv/tierstore-example/put_and_get.toml &
cargo run -p tierstore-blackbox --example put_and_get -- http://127.0.0.1:9400 /srv/tierstore-example/access.key
```

## What to expect

The program prints:

```text file=crates/tierstore-blackbox/examples/put_and_get.out
```

- A listing with the delimiter `/` gives the keys at the top level and each prefix once; a listing with a prefix gives the keys under it.
- A get of a deleted key is 404 `NoSuchKey`.

## Limits

- A key cannot be written twice: a second put of a key that exists is refused with 412, with or without `If-None-Match` ([Create-only puts](examples/create-only-puts.md)). Write a new key instead.
- The node serves one bucket, the one `server.bucket` names.
