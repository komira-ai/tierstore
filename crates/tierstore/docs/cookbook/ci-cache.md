# A CI cache with a scoped key

Two CI jobs share a build cache through tierstore with a key that may read and write under `ci-cache/` and do nothing else.

## What it is for

A CI system that restores a dependency cache before a build and saves it after. The cache key comes from the content of the lock file, so a job that builds the same dependencies finds what an earlier job stored. The jobs hold a scoped key, not the node's full key: it reads and creates objects under `ci-cache/`, cannot write anywhere else and cannot delete, so a broken or hostile job cannot damage the rest of the bucket. Keys are described in [Keys and roles](../keys.md#scoped-keys). The build runs this page as written: its doc_examples target `cookbook_ci_cache` (`crates/tierstore/BUCK`) starts the `tierstore` of the same commit on the node file below, runs the program against it and compares what it prints with the expected output, byte for byte.

```diagram
alt: Two CI jobs send get and put requests to tierstore, signed with a scoped key. tierstore keeps the cache objects in the hot directory and copies them to the cold directory in the background.
node jobs 0 1 "CI jobs" "scoped key"
node tierstore 1 1 "tierstore" "S3 front" main
node hot 2 0.5 "hot dir" "ci-cache/" hot
node cold 2 1.5 "cold dir" "every object" remote
edge jobs tierstore "requests" both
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
proxy_id         = "cookbook"
bucket           = "cookbook"
access_key_file  = "/srv/tierstore-example/access.key"
scoped_key_files = ["/srv/tierstore-example/ci.key"]

[hot_store]
kind   = "dir"
path   = "/srv/tierstore-example/hot"
budget = "64MiB"

[cold_store]
kind = "dir"
path = "/srv/tierstore-example/cold"
```

The program is [main.rs](../../examples/cookbook/ci-cache/main.rs), a Rust program over the AWS SDK. It signs its requests with the key of [ci.key](../../examples/cookbook/ci-cache/ci.key), one of the node's `server.scoped_key_files`; the node's full key, `server.access_key_file`, is [access.key](../../examples/cookbook/ci-cache/access.key), which the jobs never hold.

## Commands

From a checkout of the repository, with `tierstore` on the PATH and a Cargo project `ci-cache` whose `src/main.rs` is the program (its first lines name the dependencies):

```sh ignore (starts a node that serves until it is stopped, and builds the program with cargo)
mkdir -p /srv/tierstore-example/hot /srv/tierstore-example/cold
install -m 600 crates/tierstore/examples/cookbook/ci-cache/access.key /srv/tierstore-example/access.key
install -m 600 crates/tierstore/examples/cookbook/ci-cache/ci.key /srv/tierstore-example/ci.key
tierstore --config /srv/tierstore-example/tierstore.toml &
cd ci-cache && cargo run -- http://127.0.0.1:9400 /srv/tierstore-example/ci.key
```

## What to expect

The program prints the lines of [expected.txt](../../examples/cookbook/ci-cache/expected.txt).

- The key is `ci-cache/deps-` and the SHA-256 of the lock file: the same lock file gives the same key in every job. The program prints the start of it.
- The first job gets the key before anything is stored: 404 `NoSuchKey`, a cache miss. It builds and stores the result with `If-None-Match: *`, a create-only put.
- The second job gets the same key and finds the 61 bytes the first one stored.
- The second job also puts the key. A key cannot be written twice, so the put is 412 `PreconditionFailed`; for a cache it means the work is already done.
- A put under `releases/` is 403 `AccessDenied`: the key has no write prefix there.
- A delete of the cache is 403 `AccessDenied`: the key's `delete_prefixes` is empty.

## Limits

- The cache is never replaced: a key that exists stays as it was, so a cache that must change needs a new key, for instance from a new lock file. Nothing in this example removes old caches; that takes a key with a delete prefix, or a GC key ([Keys and roles](../keys.md#gc-keys)).
- A scoped key reads only under its read prefixes: a write prefix alone would not let the jobs read the cache back, so the file lists `ci-cache/` in both.
- The key file is JSON of exactly five fields, every prefix ends in `/`, and the secret is at least 16 bytes.
- The node serves one bucket, the one `server.bucket` names. It answers a read of a bucket's settings (an ACL, tagging) as S3 answers for a bucket where none is set, and refuses a write of one, an object ACL or tags with 501 `NotImplemented`: a CI client that writes them does not work with it.
