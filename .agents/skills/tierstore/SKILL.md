---
name: tierstore
description: Run and use tierstore, an S3-compatible object store with a small fast hot tier in front of a large cold tier, or a build node's disk cache in front of one upstream store. Use it to install the `tierstore` binary, write and check its configuration file, start a node, put and get objects through its S3 front, read its metrics, explain the errors it answers with, or drive its mount provider from an MCP client.
---

# tierstore

tierstore is one binary, `tierstore`, started with `--config <file>`. Clients speak S3 to one bucket. A storage node writes
new objects to the hot tier, copies them to the cold tier in the background and evicts them from the hot tier when it fills.
A build node keeps a disk cache in front of one upstream store and reads through it.

## When to use it

- You need an S3 endpoint on one machine whose data lives on two tiers (an SSD directory or bucket in front of a disk directory or bucket).
- You need a read cache of an S3 store on a build machine, for content-addressed keys (keys that are their digest and never change).

Not for: several buckets (a node serves one), or a key that is rewritten under a cached prefix (a cache serves the copy it keeps;
see "What to cache" in [configure.md](../../../crates/tierstore/docs/configure.md)).

## Install

Take the tarball of your platform (`linux-x86_64`, `linux-arm64` or `macos-arm64`) and `SHA256SUMS` from the
[releases page](https://github.com/komira-ai/tierstore/releases), check it, and unpack the binary:

```sh
gh release download --repo komira-ai/tierstore \
  --pattern 'tierstore-*-linux-x86_64.tar.gz' --pattern SHA256SUMS
sha256sum -c --ignore-missing SHA256SUMS
tar -xzf tierstore-*-linux-x86_64.tar.gz tierstore
./tierstore --version
```

Packages, signature checks and service units are in [the install guide](../../../crates/tierstore/docs/install.md).

## Configure

A key file holds the access key id on the first line and the secret on the second. It must be mode 0600 and owned by the user
that runs tierstore:

```sh
printf 'AKIDEXAMPLE\nexample-secret-change-me\n' > access.key
chmod 0600 access.key
```

A storage node: a hot directory with a budget, a cold directory. Port 0 makes the system pick a free port.

```toml
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:0"] }

[server]
proxy_id        = "tierstore-1"
bucket          = "tierstore"
access_key_file = "/abs/path/access.key"

[hot_store]
kind   = "dir"
path   = "/abs/path/hot"
budget = "1GiB"

[cold_store]
kind = "dir"
path = "/abs/path/cold"
```

A build node: a local cache (an absolute path and a budget) in front of an upstream S3 store, which is `[cold_store]`.
It keeps only the keys under a `[[policy]]` prefix with `cache = true`, and a file with no such policy is refused.

```toml
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:0"] }

[server]
proxy_id        = "tierstore-cache-1"
bucket          = "tierstore"
access_key_file = "/abs/path/access.key"

[local_cache]
path   = "/abs/path/cache"
budget = "64MiB"

[cold_store]
kind             = "s3"
bucket           = "tierstore"
endpoint         = "http://127.0.0.1:9000"
credentials_file = "/abs/path/upstream.key"

[[policy]]
prefix = "cas/"
cache  = true
```

The upstream can be a storage node: its address is in `endpoint`, its key file is the `credentials_file`. Every key and its default
is in [the configuration reference](../../../crates/tierstore/docs/configuration.md); the shapes are in
[configure.md](../../../crates/tierstore/docs/configure.md).

Check a file before starting it. `--check-config` binds nothing. It prints nothing and exits 0 when a start would accept the file,
and prints the refusal and exits 2 when it would not:

```sh
./tierstore --config tierstore.toml --check-config
```

## Start and wait until it is ready

```sh
./tierstore --config tierstore.toml > tierstore.log 2>&1 &
```

Once it has bound its addresses it prints its start line on stdout:
`tierstore <version> listen=<address> commit=<commit>` (a build node adds `mode=<mode>` after the address). With port 0 the
address in that line is the port the system gave. Then `GET /readyz` (unsigned) answers 200 `ready` (a build node:
`ready read-write` or `ready read-only`):

```sh
curl -s http://127.0.0.1:<port>/readyz
```

Stop it with SIGTERM or Ctrl-C: it drains and exits 0.

## Put and get through the S3 front

The front serves one bucket, path-style: `http://<address>/<bucket>/<key>`. Every request but the probe paths is signed with
AWS Signature Version 4, region `us-east-1` (`server.region`) and service `s3`. curl 7.75 or later signs with `--aws-sigv4`;
send the payload hash header too, `UNSIGNED-PAYLOAD` being one of the values the front accepts:

```sh
S3='--aws-sigv4 aws:amz:us-east-1:s3 --user AKIDEXAMPLE:example-secret-change-me -H x-amz-content-sha256:UNSIGNED-PAYLOAD'
echo hello > hello.txt
curl -s $S3 -T hello.txt http://127.0.0.1:<port>/tierstore/cas/hello.txt     # PUT: 200
curl -s $S3 -o out.txt   http://127.0.0.1:<port>/tierstore/cas/hello.txt     # GET: 200, the same bytes
```

SDKs and the aws CLI: see [clients.md](../../../crates/tierstore/docs/clients.md) for the settings each needs.

## Read the metrics

`GET /metricz` on the S3 listener, unsigned, answers Prometheus text. A series that is absent has not happened yet; it is not
zero. Useful series, as [metrics.md](../../../crates/tierstore/docs/metrics.md) describes them (it has them all):

| series | what it counts |
| --- | --- |
| `tierstore_hits_total{tier="hot",op="get"}` | GETs the hot tier answered (`tier` is `hot` or `cold`, `op` is `get` or `head`) |
| `tierstore_misses_total{tier,op}` | reads a tier answered "not found"; a hot miss goes on to the cold tier |
| `tierstore_read_errors_total{tier,op}` | reads a tier failed (down, refused, timed out) |
| `tierstore_s3_put_failures_total{reason}` | puts the front refused or could not finish |
| `tierstore_cache_misses_total` | build node: reads the local cache did not have, read from the upstream |
| `tierstore_cache_hits_total` | build node: reads answered from the local cache |
| `tierstore_build_info{version,commit}` | always 1; the version and commit that runs |

```sh
curl -s http://127.0.0.1:<port>/metricz | grep -F 'tierstore_hits_total{tier="hot",op="get"}'
```

## Common errors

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
[troubleshooting.md](../../../crates/tierstore/docs/troubleshooting.md).

## Drive the mount provider from an MCP client

A build node with an `[[interface]]` of `type = "mount-provider"` serves the mount provider (`tierstore.mount.v1`) on the Unix socket of its
`socket` param. `tierstore mcp stdio --socket <that socket>` is an MCP server on its stdin and stdout for that provider. Its tools are
generated from the provider's `.proto`, one for each RPC, named by the RPC's full name. By default it offers only the read-only
`tierstore.mount.v1.MountProvider.Mount`. With `--allow-writes` it also offers `Prepare`, `Release` and `Sweep`, which change
what the provider holds. An MCP client's server entry:

```json
{"command": "tierstore", "args": ["mcp", "stdio", "--socket", "/var/lib/tierstore/provider.sock"]}
```

## Check this skill

`verify.sh` runs the steps above against a tierstore binary. It starts a storage node and a build node on loopback ports the system
picks. It puts and gets with curl, reads `/metricz`, checks the refusals listed above and asks `tierstore mcp stdio` for its tools.
It prints `ok <step>` for each step and exits 1 at the first wrong answer:

```sh
sh .agents/skills/tierstore/verify.sh --tierstore ./tierstore --scratch ./skill-check
```

`--scratch` names a directory that does not exist yet; the script writes everything there and deletes nothing. `--curl <path>` picks
the curl. In this repository, `buck2 build //crates/tierstore-blackbox:skill` runs it on the build farm against the `tierstore` the tree builds.
