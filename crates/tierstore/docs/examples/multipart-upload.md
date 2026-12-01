# Multipart upload

A program that uploads one object in two parts, reads it back, and aborts a second upload: the way an S3 client writes a large object.

## What it is for

Writing objects too large for one request. The client opens an upload, sends the parts, lists what the node holds, and completes; or it gives the upload up and nothing is left. The node makes the upload in the hot directory when that has room and copies the finished object to the cold one in the background, as in [Two directories as one S3 bucket](examples/directory-as-bucket.md). This page, its file, its program and its output are run as written by the cookbook test of the repository (`crates/tierstore-blackbox/tests/cookbook`), against this release's binary.

```diagram
alt: The program opens a multipart upload, sends two parts and completes it, over the S3 API. tierstore keeps the parts and the finished object in the hot directory and copies the object to the cold directory in the background.
node program 0 1 "program" "AWS SDK"
node tierstore 1 1 "tierstore" "S3 front" main
node hot 2 0.5 "hot dir" "parts, object" hot
node cold 2 1.5 "cold dir" "finished object" remote
edge program tierstore "parts" both
edge tierstore hot "read/write"
edge hot cold "copy" dashed
```

## The file

The node file:

```toml file=crates/tierstore-blackbox/examples/multipart_upload.toml
```

The program, `examples/multipart_upload.rs` of the `tierstore-blackbox` crate:

```rust file=crates/tierstore-blackbox/examples/multipart_upload.rs
```

## Commands

Save the node file as `/srv/tierstore-example/multipart_upload.toml`, then, from a checkout of the repository:

```sh
mkdir -p /srv/tierstore-example/hot /srv/tierstore-example/cold
# The key the node serves and the program signs with: its id, then its secret, readable by you alone.
printf '%s\n' cookbook cookbook-secret-0123456789 > /srv/tierstore-example/access.key
chmod 600 /srv/tierstore-example/access.key
tierstore --config /srv/tierstore-example/multipart_upload.toml &
cargo run -p tierstore-blackbox --example multipart_upload -- http://127.0.0.1:9400 /srv/tierstore-example/access.key
```

## What to expect

The program prints:

```text file=crates/tierstore-blackbox/examples/multipart_upload.out
```

- The first part is exactly 5 MiB, the least S3 takes for a part that is not the last; the second part may be smaller.
- A listing of the parts gives each part number with its size, and the upload stays open until it is completed or aborted.
- After the completion the object is one key of 6242880 bytes, the sum of its parts, and its `ETag` is the one the completion answered. The tag is the tier's own, not S3's `-2` form (the MD5 of the parts' MD5s with the part count), so a client must not parse it; the program prints whether the two agree, not the tag.
- A get gives back the bytes that were sent, joined in the order of the part numbers.
- The second upload is listed by ListMultipartUploads while it is open. After the abort none is open, and its key was never made: a head of it is 404.

## Limits

- A part other than the last must be at least 5 MiB, and an object has at most 10,000 parts; a completion that breaks either is refused as S3 refuses it.
- A part is bounded by `server.max_request_bytes` (256 MiB by default), and the node holds a completion document of at most 8 MiB ([Limits](limits.md)).
- An upload nobody completes or aborts stays, and its parts hold hot-tier space the budget does not count, until `hot_store.abandoned_upload_after` makes the node abort it (off by default).
- The checksum a client sends on the completion is not checked, since the checksums of the parts are not kept.
- The node serves one bucket, the one `server.bucket` names.
