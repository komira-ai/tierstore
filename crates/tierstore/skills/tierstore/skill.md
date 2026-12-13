# tierstore

## What it does

tierstore is an S3-compatible object store with a small fast hot tier in front of a large cold tier, or a cache node's disk cache in
front of one upstream store. It is one binary, `tierstore`, started with `--config <file>`. Clients speak S3 to one bucket. A storage
node writes new objects to the hot tier, copies them to the cold tier in the background and evicts them from the hot tier when it
fills. A cache node keeps a disk cache in front of one upstream store and reads through it.

Use it when:

- you need an S3 endpoint on one machine whose data lives on two tiers (an SSD directory or bucket in front of a disk directory or
  bucket);
- you need a read cache of an S3 store on a machine that reads it, for content-addressed keys (keys that are their digest and never change).

Not for: several buckets (a node serves one), or a key that is rewritten under a cached prefix (a cache serves the copy it keeps; see
"What to cache" in [configure.md](../../docs/configure.md)).

## Key ideas

### Install

Take the tarball of your platform (`linux-x86_64`, `linux-arm64` or `macos-arm64`) and `SHA256SUMS` from the
[releases page](https://github.com/komira-ai/tierstore/releases), check it, and unpack the binary:

```sh ignore (downloads a release from GitHub)
gh release download --repo komira-ai/tierstore \
  --pattern 'tierstore-*-linux-x86_64.tar.gz' --pattern SHA256SUMS
sha256sum -c --ignore-missing SHA256SUMS
tar -xzf tierstore-*-linux-x86_64.tar.gz tierstore
./tierstore --version
```

Packages, signature checks and service units are in [the install guide](../../docs/install.md).

### The key file

A key file holds the access key id on the first line and the secret on the second. It must be mode 0600 and owned by the user that
runs tierstore, so write it with no access for its group or others:

```sh
umask 077
printf 'AKIDEXAMPLE\nexample-secret-change-me\n' > access.key
```

### Check a file, then start it

Check a file before starting it. `--check-config` binds nothing. It exits 0 when a start would accept the file, printing nothing or
a warning for each key this release does not know (which a start ignores), and prints the refusal and exits 2 when it would not:

```sh ignore (needs the tierstore binary and a configuration file)
./tierstore --config tierstore.toml --check-config
```

```sh ignore (starts a server that runs until it is stopped)
./tierstore --config tierstore.toml > tierstore.log 2>&1 &
```

Once it has bound its addresses it prints its start line on stdout: `tierstore <version> listen=<address> commit=<commit>` (a build
node adds `mode=<mode>` after the address). With port 0 in the file the system picks a free port, and the address in that line is the
port it gave. Then `GET /readyz` (unsigned) answers 200 `ready` (a cache node: `ready read-write` or `ready read-only`):

```sh ignore (needs a running node)
curl -s http://127.0.0.1:<port>/readyz
```

Stop it with SIGTERM or Ctrl-C: it drains and exits 0.

### Put and get through the S3 front

The front serves one bucket, path-style: `http://<address>/<bucket>/<key>`. Every request but the probe paths is signed with AWS
Signature Version 4, region `us-east-1` (`server.region`) and service `s3`. curl 7.75 or later signs with `--aws-sigv4`; send the
payload hash header too, `UNSIGNED-PAYLOAD` being one of the values the front accepts:

```sh ignore (needs a running node)
S3='--aws-sigv4 aws:amz:us-east-1:s3 --user AKIDEXAMPLE:example-secret-change-me -H x-amz-content-sha256:UNSIGNED-PAYLOAD'
echo hello > hello.txt
curl -s $S3 -T hello.txt http://127.0.0.1:<port>/tierstore/data/hello.txt    # PUT: 200
curl -s $S3 -o out.txt   http://127.0.0.1:<port>/tierstore/data/hello.txt    # GET: 200, the same bytes
```

SDKs and the aws CLI: see [clients.md](../../docs/clients.md) for the settings each needs.

### Read the metrics

`GET /metricz` on the S3 listener, unsigned, answers Prometheus text. A series that is absent has not happened yet; it is not zero.
Useful series, as [metrics.md](../../docs/metrics.md) describes them (it has them all):

| series | what it counts |
| --- | --- |
| `tierstore_hits_total{tier="hot",op="get"}` | GETs the hot tier answered (`tier` is `hot` or `cold`, `op` is `get` or `head`) |
| `tierstore_misses_total{tier,op}` | reads a tier answered "not found"; a hot miss goes on to the cold tier |
| `tierstore_read_errors_total{tier,op}` | reads a tier failed (down, refused, timed out) |
| `tierstore_s3_put_failures_total{reason}` | puts the front refused or could not finish |
| `tierstore_cache_misses_total` | cache node: reads the local cache did not have, read from the upstream |
| `tierstore_cache_hits_total` | cache node: reads answered from the local cache |
| `tierstore_build_info{version,commit}` | always 1; the version and commit that runs |

```sh ignore (needs a running node)
curl -s http://127.0.0.1:<port>/metricz | grep -F 'tierstore_hits_total{tier="hot",op="get"}'
```

### Common errors

What the S3 front answers (the `<Code>` of the XML body):

| status | code | cause |
| --- | --- | --- |
| 403 | `AccessDenied` | the request is not signed ("Access Denied: requests must be signed with AWS Signature Version 4.") |
| 403 | `InvalidAccessKeyId` | the key id is not the server's, or the region is not `server.region` |
| 403 | `SignatureDoesNotMatch` | the secret is wrong, or the request changed after it was signed |
| 404 | `NoSuchKey` | no object has that key |
| 404 | `NoSuchBucket` | the bucket is not `server.bucket` |

What `--check-config` (and a start) refuses, with exit status 2 and this message:

| message contains | fix |
| --- | --- |
| `hot_store.budget: it is needed` | a storage node's `[hot_store]` needs `budget`, as in `budget = "800GiB"` |
| `the file needs [cold_store]` | every shape has a `[cold_store]` |
| `server.access_key_file <path>: others can read it; make it mode 0600` | `chmod 0600` the key file |

Exit statuses: 0 clean, 2 a flag or a file it refuses; the others, and every message at start, are in
[troubleshooting.md](../../docs/troubleshooting.md).

## A valid file for a storage node

[tierstore.toml](../../config-examples/storage-node/tierstore.toml) is a whole file for a storage node: an S3 interface, a hot
directory with a budget, and a cold directory, each path relative to the directory tierstore runs in. [check.sh](../../config-examples/storage-node/check.sh)
writes the key file the file names and runs `tierstore --config tierstore.toml --check-config` on it. Run it with `sh check.sh` in a
directory that holds both files and a `tierstore` on PATH: what it prints, and then its exit status, are
[expected.txt](../../config-examples/storage-node/expected.txt). The build of these docs runs that script with the `tierstore` of the same
commit and fails when its output is not that file, so it is a file the release takes. Replace the paths and the key with yours, and
check the file again before you start it.

[Two directories as one S3 bucket](../../docs/examples/directory-as-bucket.md) says what such a node does and how to start it.

## Choose a shape

- One machine, two directories as one bucket (a storage node):
  [directory-as-bucket.md](../../docs/examples/directory-as-bucket.md).
- A cache node's cache in front of a remote S3-compatible store; it keeps only the keys under a `[[policy]]` prefix with
  `cache = true`, and a file with no such policy is refused:
  [cache-in-front-of-s3.md](../../docs/examples/cache-in-front-of-s3.md). The upstream can be a storage node: its
  address is the `endpoint`, its key file the `credentials_file`.
- A cache in front of a hot and a cold store: [cache-hot-cold.md](../../docs/examples/cache-hot-cold.md).
- How to pick between them, and the smallest working file: [index.md](../../docs/index.md) and
  [configure.md](../../docs/configure.md).
- Every key and its default: [the configuration reference](../../docs/configuration.md).
