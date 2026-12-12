# Range reads

A program that puts a 26-byte object and reads parts of it with the `Range` header: a first and last byte, an open end, the last bytes, an end past the object, a start past the object, and a form tierstore does not read as a range.

## What it is for

Reading a piece of a large object, such as the footer of an archive or one block of a file, without fetching the rest. tierstore answers a single range with 206 and a `Content-Range` header, as S3 does, and refuses a range that starts past the end of the object. The build runs this page as written: its doc_examples target `cookbook_range_reads` (`crates/tierstore/BUCK`) starts the `tierstore` of the same commit on the node file below, runs the program against it and compares what it prints with the expected output, byte for byte.

```diagram
alt: The program puts an object and sends ranged get requests to tierstore over the S3 API. tierstore answers from the hot directory and copies the object to the cold directory in the background.
node program 0 1 "program" "AWS SDK"
node tierstore 1 1 "tierstore" "S3 front" main
node hot 2 0.5 "hot dir" "new objects" hot
node cold 2 1.5 "cold dir" "every object" remote
edge program tierstore "ranges" both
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

The program is [main.rs](../../examples/cookbook/range-reads/main.rs), a Rust program over the AWS SDK. It signs its requests with the key of [access.key](../../examples/cookbook/range-reads/access.key), which is also the node's `server.access_key_file`.

## Commands

From a checkout of the repository, with `tierstore` on the PATH and a Cargo project `range-reads` whose `src/main.rs` is the program (its first lines name the dependencies):

```sh ignore (starts a node that serves until it is stopped, and builds the program with cargo)
mkdir -p /srv/tierstore-example/hot /srv/tierstore-example/cold
install -m 600 crates/tierstore/examples/cookbook/range-reads/access.key /srv/tierstore-example/access.key
tierstore --config /srv/tierstore-example/tierstore.toml &
cd range-reads && cargo run -- http://127.0.0.1:9400 /srv/tierstore-example/access.key
```

## What to expect

The program prints the lines of [expected.txt](../../examples/cookbook/range-reads/expected.txt).

- A head of the object gives its size and `accept-ranges bytes`: the node reads byte ranges.
- `bytes=0-4` is the first five bytes, answered 206 with `Content-Range: bytes 0-4/26`; the part after the slash is the size of the whole object.
- `bytes=20-` runs to the end of the object, and `bytes=-3` is the last three bytes, counted from the end.
- `bytes=24-100` asks for more than there is: the end is cut to the last byte, `25`, and the reply holds the two bytes that exist.
- `bytes=26-` starts at the first byte past the end: the answer is 416 `InvalidRange`, and no body.
- `bytes=0-1,3-4` is two ranges. tierstore reads one range only, takes the header as no range at all, and answers 200 with the whole object and no `Content-Range`. A range with its first byte after its last, or a unit other than `bytes`, is read the same way.

## Limits

- One range per request. tierstore never answers with several parts (`multipart/byteranges`); a request for several gets the whole object.
- A range that cannot be read is not an error but the whole object, except one that starts at or past the end of the object, or any range of an empty object, which is 416.
- The node serves one bucket, the one `server.bucket` names.
