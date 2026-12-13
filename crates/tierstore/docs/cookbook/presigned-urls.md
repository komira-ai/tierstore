# Presigned URLs

A program that hands out presigned URLs, one to read an object and one to write under a prefix, and uses them with a plain HTTP client that holds no key.

## What it is for

Letting a client that must not hold a key read one object, or write one new object under a prefix, for a few minutes: a browser, a build job, a customer's uploader. You sign a URL with a key you hold and give it away; the node checks the signature in the URL. A GET URL is signed by the full key. A PUT URL is signed by a presigning key, a key that does nothing else, and whose file fixes a prefix, a longest lifetime and a largest body. The build runs this page as written: its doc_examples target `cookbook_presigned_urls` (`crates/tierstore/BUCK`) starts the `tierstore` of the same commit on the node file below, runs the program against it and compares what it prints with the expected output, byte for byte.

```diagram
alt: The program signs two URLs with the SDK and sends them with a plain HTTP client that holds no key. tierstore checks each URL against its key and keeps the objects in the hot directory.
node program 0 0.5 "program" "signs URLs"
node client 0 1.5 "plain HTTP" "no key"
node tierstore 1 1 "tierstore" "S3 front" main
node hot 2 1 "hot dir" "new objects" hot
edge program tierstore "signed GET"
edge client tierstore "URL only"
edge tierstore hot "read/write"
```

## The file

The node file, saved as `/srv/tierstore-example/tierstore.toml`:

```toml
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9400"] }

[server]
proxy_id          = "cookbook"
bucket            = "cookbook"
access_key_file   = "/srv/tierstore-example/access.key"
presign_key_files = ["/srv/tierstore-example/uploads.key"]

[hot_store]
kind   = "dir"
path   = "/srv/tierstore-example/hot"
budget = "64MiB"

[cold_store]
kind = "dir"
path = "/srv/tierstore-example/cold"
```

The program is [main.rs](../../examples/cookbook/presigned-urls/main.rs), a Rust program over the AWS SDK. It signs with two keys: the full key of [access.key](../../examples/cookbook/presigned-urls/access.key), the node's `server.access_key_file`, and the presigning key of [uploads.key](../../examples/cookbook/presigned-urls/uploads.key), the node's one `server.presign_key_files`, a JSON file with its ceiling: the prefix and the limits of every URL it signs. It sends the URLs with hyper's plain HTTP client, which holds no key.

## Commands

From a checkout of the repository, with `tierstore` on the PATH and a Cargo project `presigned-urls` whose `src/main.rs` is the program (its first lines name the dependencies).

```sh ignore (starts a node that serves until it is stopped, and builds the program with cargo)
mkdir -p /srv/tierstore-example/hot /srv/tierstore-example/cold
install -m 600 crates/tierstore/examples/cookbook/presigned-urls/access.key /srv/tierstore-example/access.key
install -m 600 crates/tierstore/examples/cookbook/presigned-urls/uploads.key /srv/tierstore-example/uploads.key
tierstore --config /srv/tierstore-example/tierstore.toml &
cd presigned-urls && cargo run -- http://127.0.0.1:9400 /srv/tierstore-example/access.key /srv/tierstore-example/uploads.key
```

## What to expect

The program prints the lines of [expected.txt](../../examples/cookbook/presigned-urls/expected.txt).

- The first line is a GET of an object by a client that sends no key and no signature header: the URL carries the signature, and the node answers 200 with the body. The program never prints a URL, which holds a date and a signature.
- A presigned PUT under `uploads/`, signed by the presigning key, stores the object (200). The full key reads it back.
- The same URL used a second time is 412 `PreconditionFailed`: a presigned PUT creates an object and never replaces one, so the first complete upload wins.
- A URL for a key outside the prefix of the key's ceiling is 403 `AccessDenied`. The SDK signs it without complaint; the node refuses it.
- A URL whose start time and lifetime are past is 403 `AccessDenied`, `Request has expired.` The program signs it with a start time in October 2026 so that the answer does not depend on waiting.

## Limits

- A presigning key signs PUT URLs only, and a URL is good for one create-only PUT of one object: no replace, no multipart upload, no other method. See [keys](../keys.md).
- A URL lasts at most the smaller of the ceiling's `max_expires_secs` and `server.presign_max_expires`, its body is at most `max_object_bytes`, and no more than `server.max_request_bytes`.
- A URL is a bearer credential: whoever holds it can use it until it expires. The node's plain HTTP here is for loopback; use TLS where the URL travels.
- The signature does not cover the body, so whoever reads an uploaded object must check its content.
- A GET URL is signed by a key that may read the object, and reads that object and nothing else; a presigning key signs no GET URL.
