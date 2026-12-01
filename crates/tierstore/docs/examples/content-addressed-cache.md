# A build cache keyed by content digest

Keep build outputs under the SHA-256 of their bytes, and have tierstore check each blob as it is written.

## What it is for

A build cache keeps blobs in a content-addressed store, as the remote caches of Buck2 and Bazel do: the key of a blob is `cas/<hex SHA-256 of its bytes>`. Two builds that make the same bytes write the same key, a client that knows a digest can ask for exactly those bytes, and a blob never changes once written. tierstore serves such a store on two directories: new blobs land in the hot one and are copied to the cold one in the background, as in [Two directories as one S3 bucket](examples/directory-as-bucket.md). Sending the digest as the checksum of each put makes tierstore hash the body as it arrives and refuse bytes that are not the key's. This page, its file, its program and its output are run as written by the cookbook test of the repository (`crates/tierstore-blackbox/tests/cookbook`), against this release's binary.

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

The node file:

```toml file=crates/tierstore-blackbox/examples/content_addressed_cache.toml
```

The program, `examples/content_addressed_cache.rs` of the `tierstore-blackbox` crate:

```rust file=crates/tierstore-blackbox/examples/content_addressed_cache.rs
```

## Commands

Save the node file as `/srv/tierstore-example/content_addressed_cache.toml`, then, from a checkout of the repository:

```sh
mkdir -p /srv/tierstore-example/hot /srv/tierstore-example/cold
# The key the node serves and the program signs with: its id, then its secret, readable by you alone.
printf '%s\n' cookbook cookbook-secret-0123456789 > /srv/tierstore-example/access.key
chmod 600 /srv/tierstore-example/access.key
tierstore --config /srv/tierstore-example/content_addressed_cache.toml &
cargo run -p tierstore-blackbox --example content_addressed_cache -- http://127.0.0.1:9400 /srv/tierstore-example/access.key
```

## What to expect

The program prints:

```text file=crates/tierstore-blackbox/examples/content_addressed_cache.out
```

- Each line names a key by its first 12 digest digits. The first three puts store three blobs; the program sent each one's SHA-256 as `x-amz-checksum-sha256`, and tierstore hashed the body as it arrived and stored it only because the two agree.
- A second put of a blob that is stored is refused with 412, as a put of any key that exists is. For a content-addressed key that means the same bytes are already there, so a cache treats the 412 as success.
- A put whose body is not the digest it names is refused with 400 `BadDigest`, and the head after it is `NotFound`: nothing was stored under the key.
- A get returns the bytes, and the client hashes them again and compares with the digest in the key. That check is the client's: a get carries no checksum here.

## Limits

- tierstore serves the S3 API. It does not speak Bazel's HTTP cache protocol or the remote execution API (REAPI), so a build tool reaches it through an S3-speaking cache client, or a small adapter of your own.
- tierstore checks the checksum a put sends; it does not choose the key. A put to `cas/<digest>` with no checksum is stored whatever its bytes are, so the client must send the checksum of the digest it names.
- The 412 on a second put does not compare bytes: it only says the key is taken. If the key is the digest of the content, the bytes are the same.
- Nothing re-reads stored blobs to find bit rot; see [limits](limits.md).
- The node serves one bucket, the one `server.bucket` names.
