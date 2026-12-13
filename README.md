# tierstore

tierstore mounts object storage as a filesystem, with caching layers in front of it: a cache on the machine's own disk,
a small fast hot tier and a large cold tier. Programs reach the same objects in two ways: as one S3 bucket, with any S3
client, or, on a machine that keeps the cache (Linux or macOS), through a filesystem mount that shows trees of those
objects as files and fetches each file the first time it is opened (a tree is described by
[manifests](crates/tierstore/docs/tree-manifest.md); the mount is the `fs` interface of the
[configuration](crates/tierstore/docs/configuration.md#the-fs-interface)). It is for any workload that reads the same
large objects again and again: datasets, container images, build caches.

Behind the bucket are the two tiers: the hot tier is an SSD directory or an S3 bucket, the cold tier spinning disks or an
S3 bucket. New objects are written to the hot tier, copied to the cold tier in the background and evicted from the hot
tier when it fills. A machine that reads from far away can keep a disk cache in front of one upstream store, and an OCI
registry front serves container blobs from the same objects. It is one binary, `tierstore`, for Linux (x86_64, arm64)
and macOS (Apple silicon), licensed Apache 2.0.

## Quick start

This runs one process on one machine with two directories as the tiers. It takes about five minutes.

### 1. Download and verify

Take the tarball of your platform from the [releases page](https://github.com/komira-ai/tierstore/releases), with
`SHA256SUMS` from the same release. The platforms are `linux-x86_64`, `linux-arm64` and `macos-arm64`.

```sh ignore (downloads a release from GitHub over the network)
mkdir tierstore-try && cd tierstore-try
gh release download --repo komira-ai/tierstore \
  --pattern 'tierstore-*-linux-x86_64.tar.gz' --pattern SHA256SUMS
sha256sum -c --ignore-missing SHA256SUMS
tar -xzf tierstore-*-linux-x86_64.tar.gz tierstore
./tierstore --version
```

On macOS take the `macos-arm64` file and check it with `grep -- '-macos-arm64\.tar\.gz$' SHA256SUMS | shasum -a 256 -c`.
The checksum proves the download is intact. To prove that this repository built and signed it, run the `gh attestation verify`
or `cosign` check in [the install guide](crates/tierstore/docs/install.md#verify).

### 2. Write a key file and a config file

A key file holds an access key id and a secret, one on each line, and must not be readable by group or others.

```sh group=quick
printf 'AKIDEXAMPLE\nexample-secret-change-me\n' > access.key
chmod 0600 access.key
mkdir hot cold
```

Write `tierstore.toml` in the same directory (`[[interface]]` says what the process serves: here the S3 API on loopback port 9000):

```toml file=tierstore.toml group=quick
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9000"] }

[server]
proxy_id        = "tierstore-1"
bucket          = "tierstore"
access_key_file = "access.key"

[hot_store]
kind   = "dir"
path   = "hot"
budget = "1GiB"

[cold_store]
kind = "dir"
path = "cold"
```

### 3. Start it

```sh group=quick ignore (starts the server, which runs until it is stopped)
./tierstore --config tierstore.toml
```

The process does not test its tiers: it opens the proxy and binds the address, then prints `tierstore <version> listen=127.0.0.1:9000`.
`curl http://127.0.0.1:9000/readyz` answers `ready`. Stop it with Ctrl-C; it drains and exits.

### 4. Put and get an object

The front serves one bucket, path-style (or virtual-hosted-style for `server.domains`), over plain HTTP. The `aws` CLI works on its default settings, including the
CRC-64/NVMe checksum it sends and the `aws-chunked` body it streams a large file in:

```sh ignore (needs the aws CLI and a running tierstore)
export AWS_ACCESS_KEY_ID=AKIDEXAMPLE
export AWS_SECRET_ACCESS_KEY=example-secret-change-me
export AWS_DEFAULT_REGION=us-east-1
aws configure set default.s3.addressing_style path

echo hello > hello.txt
aws --endpoint-url http://127.0.0.1:9000 s3api put-object --bucket tierstore --key hello.txt --body hello.txt
aws --endpoint-url http://127.0.0.1:9000 s3api get-object --bucket tierstore --key hello.txt out.txt
cat out.txt
```

Whether putting `hello.txt` again is refused depends on the store's format phase: on a store on the older entry format a put is create-only and
the second is refused with 412; on a store on the marker format (`active-marks`) a plain put replaces the key, and `If-None-Match: *` makes a put
create-only. The aws CLI is not part of tierstore's own tests, which
drive the front with an SDK on its default settings and with bodies framed by hand.

## The configurations

Every configuration is one process started with `--config <file>`. The file has the tables of the role it plays; every key
and its default is in the [configuration reference](crates/tierstore/docs/configuration.md).

### Storage node

A hot tier on SSD in front of a cold tier on spinning disks, with a read-only key for daemons that only read.

```toml
[[interface]]
type   = "s3"
params = { addresses = ["192.0.2.10:9000"] }

[server]
proxy_id            = "tierstore-1"
bucket              = "tierstore"
access_key_file     = "/etc/tierstore/access.key"
read_only_key_files = ["/etc/tierstore/daemons.key"]

[hot_store]
kind   = "dir"
path   = "/srv/tierstore/hot"
budget = "800GiB"

[cold_store]
kind = "dir"
path = "/srv/tierstore/cold"
```

Either tier may instead be `kind = "s3"` with a `bucket`, an `endpoint` and a `credentials_file`, or, in an AWS account, a
`credential_source` that takes an IAM role's credentials the way the AWS SDKs do (environment, shared profile, web identity, ECS or
EKS container credentials, or the EC2 instance profile over IMDSv2), renewed before they expire. An `[[interface]]` of type
`oci` adds the OCI registry front (read-only unless it asks for keys).

### Cache node

A read cache on local disk in front of one upstream, with no hot tier. The upstream is `[cold_store]`, read with a
read-only key, and `[[policy]]` says which key prefixes are kept.

```toml
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9400"] }

[server]
proxy_id        = "tierstore-cache-1"
bucket          = "tierstore"
access_key_file = "/etc/tierstore-cache/access.key"

[local_cache]
path   = "/var/lib/tierstore-cache"
budget = "40GiB"

[cold_store]
kind             = "s3"
bucket           = "tierstore"
endpoint         = "http://s3-cold.example:9000"
credentials_file = "/etc/tierstore-cache/upstream-read.key"

[[policy]]
prefix = "data/"
cache  = true
```

### All-in-one

One process on a machine that both takes writes and keeps a disk cache. Where the cache and a hot tier would share
drives, its file has `[local_cache]` with `write_through = true` and `[cold_store]`, and no `[hot_store]`: every write goes
to the cold store and the cache keeps what is read; see
[A node that owns the data with a cache and the cold tier](crates/tierstore/docs/configure.md#a-node-that-owns-the-data-with-a-cache-and-the-cold-tier).
Where the machine has drives for a hot tier of their own, the file can have all three tables; see
[A file for a storage node with a cache](crates/tierstore/docs/configuration.md#a-file-for-a-storage-node-with-a-cache).

## Documentation

- [What tierstore is](crates/tierstore/docs/overview.md), [install](crates/tierstore/docs/install.md) (the account, the
  directories, the systemd unit, updates), [keys and roles](crates/tierstore/docs/keys.md).
- [Configuration reference](crates/tierstore/docs/configuration.md): every flag and every key of the file.
- [Operations](crates/tierstore/docs/operations.md), [troubleshooting](crates/tierstore/docs/troubleshooting.md),
  [limits](crates/tierstore/docs/limits.md), [metrics](crates/tierstore/docs/metrics.md).
- [CI and releases](docs/ci-and-release.md).
- Design documents are in [docs/design](docs/design). The read path of cache nodes (per-cell pack fetch, the `tsfuse`
  mount) and the storage tier behind it (a replicated NVMe hot tier and an erasure-coded hard-drive cold tier on storage
  nodes) are designed in [fetch-cache-serve.md](docs/design/fetch-cache-serve.md); it is proposed and not built.
- The same guide is the website, tierstore.dev: `crates/tierstore/docs.toml` names its pages, and
  `//crates/tierstore:docs` builds it.

## Contributing

How to build, test and send a change is in [CONTRIBUTING.md](CONTRIBUTING.md); the full rules every change is reviewed
against are in [AGENTS.md](AGENTS.md). Please follow the [Code of Conduct](CODE_OF_CONDUCT.md).

## Security

Report a vulnerability privately, as [SECURITY.md](SECURITY.md) describes. Do not open a public issue for it.
