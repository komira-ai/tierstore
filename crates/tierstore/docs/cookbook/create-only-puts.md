# Create-only puts

A program that writes a key with `If-None-Match: *`, sees the second put of it refused with 412, and uses that refusal to write a key once.

## What it is for

Several writers, or one writer that may run twice, put the same key and only the first must win: a build that publishes its output, a job that records a result. A put with `If-None-Match: *` creates the key only if it does not exist, and tierstore answers 412 `PreconditionFailed` for a key that does, without writing anything; the program treats that answer as "someone already wrote it". On this node every put is create-only, since a hot tier of directories keeps each object as it was first written. The build runs this page as written: its doc_examples target `cookbook_create_only_puts` (`crates/tierstore/BUCK`) starts the `tierstore` of the same commit on the node file below, runs the program against it and compares what it prints with the expected output, byte for byte.

```diagram
alt: The program sends create-only puts to tierstore. tierstore creates the key in the hot directory the first time and answers 412 afterwards. The hot directory is copied to the cold directory in the background.
node program 0 1 "program" "AWS SDK"
node tierstore 1 1 "tierstore" "S3 front" main
node hot 2 0.5 "hot dir" "first write" hot
node cold 2 1.5 "cold dir" "every object" remote
edge program tierstore "put, 412" both
edge tierstore hot "create"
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

The program is [main.rs](../../examples/cookbook/create-only-puts/main.rs), a Rust program over the AWS SDK. It signs its requests with the key of [access.key](../../examples/cookbook/create-only-puts/access.key), which is also the node's `server.access_key_file`.

## Commands

From a checkout of the repository, with `tierstore` on the PATH and a Cargo project `create-only-puts` whose `src/main.rs` is the program (its first lines name the dependencies):

```sh ignore (starts a node that serves until it is stopped, and builds the program with cargo)
mkdir -p /srv/tierstore-example/hot /srv/tierstore-example/cold
install -m 600 crates/tierstore/examples/cookbook/create-only-puts/access.key /srv/tierstore-example/access.key
tierstore --config /srv/tierstore-example/tierstore.toml &
cd create-only-puts && cargo run -- http://127.0.0.1:9400 /srv/tierstore-example/access.key
```

## What to expect

The program prints the lines of [expected.txt](../../examples/cookbook/create-only-puts/expected.txt).

- The first put with `If-None-Match: *` creates the key. The second is 412 `PreconditionFailed` and writes nothing: a get still returns the first body.
- A put with no condition is create-only here too: it creates `config/v2.json`, and for `config/v1.json`, which exists, it is 412 and the body is unchanged. Over two tiers, only a store on the marker format replaces a key on a plain put ([limits](../limits.md)).
- `If-None-Match` with a tag, and `If-Match` together with `If-None-Match`, are 501 `NotImplemented`: the front serves only `If-None-Match: *` beside no `If-Match`.
- The last two lines are the pattern: the program puts with `If-None-Match: *` and takes a 412 as "already there", so the first try writes the key and the second finds it. Any other failure is returned as an error.

## Limits

- A key cannot be overwritten on this node, with or without a condition. To change an object, write a new key.
- `If-Match` alone replaces an object only where the store can compare and replace in one step; over two tiers it is 501, so this page does not rely on it.
- The 412 says the key exists, not who wrote it or what it holds: read the key to see its body.
- The node serves one bucket, the one `server.bucket` names.
