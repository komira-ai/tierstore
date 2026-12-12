# Multipart upload

A program that uploads one object in two parts, reads it back, and aborts a second upload: the way an S3 client writes a large object.

## What it is for

Writing objects too large for one request. The client opens an upload, sends the parts, lists what the node holds, and completes; or it gives the upload up and nothing is left. The node makes the upload in the hot directory when that has room and copies the finished object to the cold one in the background, as in [Two directories as one S3 bucket](../examples/directory-as-bucket.md). The build runs this page as written: its doc_examples target `cookbook_multipart_upload` (`crates/tierstore/BUCK`) starts the `tierstore` of the same commit on the node file below, runs the program against it and compares what it prints with the expected output, byte for byte.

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
budget = "256MiB"

[cold_store]
kind = "dir"
path = "/srv/tierstore-example/cold"
```

The program is [main.rs](../../examples/cookbook/multipart-upload/main.rs), a Rust program over the AWS SDK. It signs its requests with the key of [access.key](../../examples/cookbook/multipart-upload/access.key), which is also the node's `server.access_key_file`.

## Commands

From a checkout of the repository, with `tierstore` on the PATH and a Cargo project `multipart-upload` whose `src/main.rs` is the program (its first lines name the dependencies):

```sh ignore (starts a node that serves until it is stopped, and builds the program with cargo)
mkdir -p /srv/tierstore-example/hot /srv/tierstore-example/cold
install -m 600 crates/tierstore/examples/cookbook/multipart-upload/access.key /srv/tierstore-example/access.key
tierstore --config /srv/tierstore-example/tierstore.toml &
cd multipart-upload && cargo run -- http://127.0.0.1:9400 /srv/tierstore-example/access.key
```

## What to expect

The program prints the lines of [expected.txt](../../examples/cookbook/multipart-upload/expected.txt).

- The first part is exactly 5 MiB, the least S3 takes for a part that is not the last; the second part may be smaller.
- A listing of the parts gives each part number with its size, and the upload stays open until it is completed or aborted.
- After the completion the object is one key of 6242880 bytes, the sum of its parts, and its `ETag` is the one the completion answered. The tag is the tier's own, not S3's `-2` form (the MD5 of the parts' MD5s with the part count), so a client must not parse it; the program prints whether the two agree, not the tag.
- A get gives back the bytes that were sent, joined in the order of the part numbers.
- The second upload is listed by ListMultipartUploads while it is open. After the abort none is open, and its key was never made: a head of it is 404.

## Limits

- A part other than the last must be at least 5 MiB, and an object has at most 10,000 parts; a completion that breaks either is refused as S3 refuses it.
- A part is bounded by `server.max_request_bytes` (256 MiB by default), and the node holds a completion document of at most 8 MiB ([Limits](../limits.md)).
- An upload nobody completes or aborts stays, and its parts hold hot-tier space the budget does not count, until `hot_store.abandoned_upload_after` makes the node abort it (off by default).
- The checksum a client sends on the completion is not checked, since the checksums of the parts are not kept.
- The node serves one bucket, the one `server.bucket` names.
