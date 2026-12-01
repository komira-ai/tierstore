# Presigned URLs

A program that hands out presigned URLs, one to read an object and one to write under a prefix, and uses them with a plain HTTP client that holds no key.

## What it is for

Letting a client that must not hold a key read one object, or write one new object under a prefix, for a few minutes: a browser, a build job, a customer's uploader. You sign a URL with a key you hold and give it away; the node checks the signature in the URL. A GET URL is signed by the full key. A PUT URL is signed by a presigning key, a key that does nothing else, and whose file fixes a prefix, a longest lifetime and a largest body. This page, its file, its program and its output are run as written by the cookbook test of the repository (`crates/tierstore-blackbox/tests/cookbook`), against this release's binary.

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

The node file:

```toml file=crates/tierstore-blackbox/examples/presigned_urls.toml
```

The program, `examples/presigned_urls.rs` of the `tierstore-blackbox` crate:

```rust file=crates/tierstore-blackbox/examples/presigned_urls.rs
```

## Commands

Save the node file as `/srv/tierstore-example/presigned_urls.toml`, then, from a checkout of the repository:

```sh
mkdir -p /srv/tierstore-example/hot /srv/tierstore-example/cold
# The full key: its id, then its secret, readable by you alone.
printf '%s\n' cookbook cookbook-secret-0123456789 > /srv/tierstore-example/access.key
chmod 600 /srv/tierstore-example/access.key
# The presigning key: a JSON file with its ceiling, the prefix and the limits of every URL it signs.
cat > /srv/tierstore-example/uploads.key <<'EOF'
{"access_key_id": "uploader", "secret_access_key": "uploader-secret-0123456789",
 "ceiling": {"prefix": "uploads/", "max_expires_secs": 600, "max_object_bytes": 1048576}}
EOF
chmod 600 /srv/tierstore-example/uploads.key
tierstore --config /srv/tierstore-example/presigned_urls.toml &
cargo run -p tierstore-blackbox --example presigned_urls -- http://127.0.0.1:9400 /srv/tierstore-example/access.key /srv/tierstore-example/uploads.key
```

## What to expect

The program prints:

```text file=crates/tierstore-blackbox/examples/presigned_urls.out
```

- The first line is a GET of an object by a client that sends no key and no signature header: the URL carries the signature, and the node answers 200 with the body. The program never prints a URL, which holds a date and a signature.
- A presigned PUT under `uploads/`, signed by the presigning key, stores the object (200). The full key reads it back.
- The same URL used a second time is 412 `PreconditionFailed`: a presigned PUT creates an object and never replaces one, so the first complete upload wins.
- A URL for a key outside the prefix of the key's ceiling is 403 `AccessDenied`. The SDK signs it without complaint; the node refuses it.
- A URL whose start time and lifetime are past is 403 `AccessDenied`, `Request has expired.` The program signs it with a start time in October 2026 so that the answer does not depend on waiting.

## Limits

- A presigning key signs PUT URLs only, and a URL is good for one create-only PUT of one object: no replace, no multipart upload, no other method. See [keys](keys.md).
- A URL lasts at most the smaller of the ceiling's `max_expires_secs` and `server.presign_max_expires`, its body is at most `max_object_bytes`, and no more than `server.max_request_bytes`.
- A URL is a bearer credential: whoever holds it can use it until it expires. The node's plain HTTP here is for loopback; use TLS where the URL travels.
- The signature does not cover the body, so whoever reads an uploaded object must check its content.
- A GET URL is signed by a key that may read the object, and reads that object and nothing else; a presigning key signs no GET URL.
