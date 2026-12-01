# Create-only puts

A program that writes a key with `If-None-Match: *`, sees the second put of it refused with 412, and uses that refusal to write a key once.

## What it is for

Several writers, or one writer that may run twice, put the same key and only the first must win: a build that publishes its output, a job that records a result. A put with `If-None-Match: *` creates the key only if it does not exist, and tierstore answers 412 `PreconditionFailed` for a key that does, without writing anything; the program treats that answer as "someone already wrote it". On this node every put is create-only, since a hot tier of directories keeps each object as it was first written. This page, its file, its program and its output are run as written by the cookbook test of the repository (`crates/tierstore-blackbox/tests/cookbook`), against this release's binary.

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

The node file:

```toml file=crates/tierstore-blackbox/examples/create_only_puts.toml
```

The program, `examples/create_only_puts.rs` of the `tierstore-blackbox` crate:

```rust file=crates/tierstore-blackbox/examples/create_only_puts.rs
```

## Commands

Save the node file as `/srv/tierstore-example/create_only_puts.toml`, then, from a checkout of the repository:

```sh
mkdir -p /srv/tierstore-example/hot /srv/tierstore-example/cold
# The key the node serves and the program signs with: its id, then its secret, readable by you alone.
printf '%s\n' cookbook cookbook-secret-0123456789 > /srv/tierstore-example/access.key
chmod 600 /srv/tierstore-example/access.key
tierstore --config /srv/tierstore-example/create_only_puts.toml &
cargo run -p tierstore-blackbox --example create_only_puts -- http://127.0.0.1:9400 /srv/tierstore-example/access.key
```

## What to expect

The program prints:

```text file=crates/tierstore-blackbox/examples/create_only_puts.out
```

- The first put with `If-None-Match: *` creates the key. The second is 412 `PreconditionFailed` and writes nothing: a get still returns the first body.
- A put with no condition is create-only here too: it creates `config/v2.json`, and for `config/v1.json`, which exists, it is 412 and the body is unchanged. Only a store on the marker format replaces a key on a plain put ([limits](limits.md)).
- `If-None-Match` with a tag, and `If-Match` together with `If-None-Match`, are 501 `NotImplemented`: the front serves only `If-None-Match: *` beside no `If-Match`.
- The last two lines are the pattern: the program puts with `If-None-Match: *` and takes a 412 as "already there", so the first try writes the key and the second finds it. Any other failure is returned as an error.

## Limits

- A key cannot be overwritten on this node, with or without a condition. To change an object, write a new key.
- `If-Match` alone replaces an object only where the store can compare and replace in one step; over two tiers it is 501, so this page does not rely on it.
- The 412 says the key exists, not who wrote it or what it holds: read the key to see its body.
- The node serves one bucket, the one `server.bucket` names.
