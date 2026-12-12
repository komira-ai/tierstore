# A build cache keyed by content digest

Keep build outputs under the SHA-256 of their bytes, and have tierstore check each blob as it is written.

## What it is for

A build cache keeps blobs in a content-addressed store, as the remote caches of Buck2 and Bazel do: the key of a blob is `cas/<hex SHA-256 of its bytes>`. Two builds that make the same bytes write the same key, a client that knows a digest can ask for exactly those bytes, and a blob never changes once written. tierstore serves such a store on two directories: new blobs land in the hot one and are copied to the cold one in the background, as in [Two directories as one S3 bucket](../examples/directory-as-bucket.md). Sending the digest as the checksum of each put makes tierstore hash the body as it arrives and refuse bytes that are not the key's. The build runs this page as written: its doc_examples target `cookbook_content_addressed_cache` (`crates/tierstore/BUCK`) starts the `tierstore` of the same commit on the node file below, runs the program against it and compares what it prints with the expected output, byte for byte.

```diagram
alt: A cache client computes the SHA-256 of each blob and puts it at cas/ followed by the digest, with the digest as the request's checksum. tierstore checks the bytes as they arrive and stores them in the hot directory, then copies them to the cold directory in the background.
node client 0 1 "client" "keys by SHA-256"
node tierstore 1 1 "tierstore" "checks digest" main
node hot 2 0.5 "hot dir" "cas/<digest>" hot
node cold 2 1.5 "cold dir" "every blob" remote
edge client tierstore "put, get" both
edge tierstore hot "store"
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

The program is [main.rs](../../examples/cookbook/content-addressed-cache/main.rs), a Rust program over the AWS SDK. It signs its requests with the key of [access.key](../../examples/cookbook/content-addressed-cache/access.key), which is also the node's `server.access_key_file`.

## Commands

From a checkout of the repository, with `tierstore` on the PATH and a Cargo project `content-addressed-cache` whose `src/main.rs` is the program (its first lines name the dependencies).

```sh ignore (starts a node that serves until it is stopped, and builds the program with cargo)
mkdir -p /srv/tierstore-example/hot /srv/tierstore-example/cold
install -m 600 crates/tierstore/examples/cookbook/content-addressed-cache/access.key /srv/tierstore-example/access.key
tierstore --config /srv/tierstore-example/tierstore.toml &
cd content-addressed-cache && cargo run -- http://127.0.0.1:9400 /srv/tierstore-example/access.key
```

## What to expect

The program prints the lines of [expected.txt](../../examples/cookbook/content-addressed-cache/expected.txt).

- Each line names a key by its first 12 digest digits. The first three puts store three blobs; the program sent each one's SHA-256 as `x-amz-checksum-sha256`, and tierstore hashed the body as it arrived and stored it only because the two agree.
- A second put of a blob that is stored is refused with 412, as a put of any key that exists is. For a content-addressed key that means the same bytes are already there, so a cache treats the 412 as success.
- A put whose body is not the digest it names is refused with 400 `BadDigest`, and the head after it is `NotFound`: nothing was stored under the key.
- A get returns the bytes, and the client hashes them again and compares with the digest in the key. That check is the client's: a get carries no checksum here.

## Limits

- tierstore serves the S3 API. It does not speak Bazel's HTTP cache protocol or the remote execution API (REAPI), so a build tool reaches it through an S3-speaking cache client, or a small adapter of your own.
- tierstore checks the checksum a put sends; it does not choose the key. A put to `cas/<digest>` with no checksum is stored whatever its bytes are, so the client must send the checksum of the digest it names.
- The 412 on a second put does not compare bytes: it only says the key is taken. If the key is the digest of the content, the bytes are the same.
- Nothing re-reads stored blobs to find bit rot; see [limits](../limits.md).
- The node serves one bucket, the one `server.bucket` names.
