# Configuring tierstore

This page is for an operator who is setting tierstore up: which few keys to set, a complete file for each shape in use, how to size the budgets, how to bring a new store into use, and what to cache. [Configuration](configuration.md) is the reference: it lists every key and its default, and every key left out of a file below has that default. Every block of this page loads through the same loader as the process, and every key and flag it names exists (a test of the crate holds the page to the code).

The process is started with the file and nothing else for the data path:

```sh ignore (starts the installed server, which runs until it is stopped)
/usr/libexec/tierstore/tierstore --config /etc/tierstore/config.toml
```

Write the file, then enable the service; a file the process refuses is named on stderr (`journalctl -u tierstore`) with the key.

## The keys to set

Most of the table of keys is tuning that has a default for a reason. A new file sets these, and only these:

| Key | What to put | Shape |
|---|---|---|
| `interface.type` and `params.addresses` | `"s3"` and the address or addresses to listen on: a private address on a storage node, `127.0.0.1` on a cache node | all |
| `server.proxy_id` | a name of this process; give each process over the same tiers its own, and keep it across restarts. On a host that runs hostkeeper, `server.proxy_id_from_facts` (`{ path = "/var/lib/hostkeeper/facts.json", prefix = "tierstore-" }`) makes it of the prefix and the host id in hostkeeper's facts file instead; give one of the two | all |
| `server.bucket` | the one bucket clients see | all |
| `server.access_key_file` | the full key file | all |
| `hot_store.kind` and, for `s3`, `hot_store.bucket`, `hot_store.endpoint` or `hot_store.endpoints`, `hot_store.credentials_file` (or, in an AWS account, `hot_store.credential_source`) | the hot tier; for `dir`, `hot_store.path` | storage node, three tiers |
| `hot_store.budget` | the bytes the hot tier is meant to hold, below what the disk or bucket can hold (see "Sizing") | storage node, three tiers |
| `cold_store.kind` and the keys it needs, as for the hot tier | the cold tier. On a cache node that chains to storage nodes this is the upstream | all |
| `local_cache.path` and `local_cache.budget` | the cache directory and its size | cache node, three tiers |
| `[[policy]]` with `cache = true` | the prefixes to cache (see "What to cache") | cache node, three tiers |

Everything else (the timeouts, the retries, the reconciler's intervals) is left at its default until a measurement says otherwise. A tuning value that you change is a line in the file with a reason beside it.

## A storage node with S3 tiers

A hot tier on SSD and a cold tier on spinning disks, each an S3 bucket of its own store (MinIO, for instance), and no cache. The hot store is the fast one and the cold store the large one; tierstore writes new objects to the hot bucket, copies them to the cold bucket, and evicts them from the hot bucket as it fills.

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
kind             = "s3"
bucket           = "tierstore-hot"
endpoint         = "http://s3-hot.example:9000"
credentials_file = "/etc/tierstore/hot.credentials"
budget           = "800GiB"
high_water       = 80
low_water        = 70
critical         = 95

[cold_store]
kind             = "s3"
bucket           = "tierstore-cold"
endpoint         = "http://s3-cold.example:9000"
credentials_file = "/etc/tierstore/cold.credentials"

[content_addressed]
prefix = ".tierstore/"
hash   = "sha256"
```

The three water marks are written out at their defaults so that they are in front of you; see "Sizing". The hot bucket needs a second bucket beside it, the marks bucket (see "The marks bucket and the activation").

A second storage node over the same tiers is the same file with its own `server.proxy_id` and its own address. Both tiers are shared, not copied: see the next section.

## A node that owns the data with a cache and the cold tier

One process on a machine that takes writes and keeps a disk cache, with no hot tier: `[local_cache]` with `write_through = true` and `[cold_store]`, and no `[hot_store]`. A write goes to the cold store before it is acknowledged, and a put under a `cache = true` prefix is kept on the node as well; a hit is answered from the local disk, and a miss reads the cold store.

Use it rather than the three tiers in one process when the hot tier would be on the drives the cache is on. There each object would be written to those drives twice (once for the cache, once for the hot tier, and read back for the copy to the cold tier), and the cache's reads would wait behind those writes. A hot tier helps a node only on drives of its own.

```toml
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9300"] }

[server]
proxy_id        = "node-17"
bucket          = "tierstore"
access_key_file = "/etc/tierstore/access.key"

[local_cache]
path          = "/var/lib/tierstore-cache"
budget        = "150GiB"
free_floor    = 10
write_through = true

[cold_store]
kind             = "s3"
bucket           = "tierstore-cold"
endpoint         = "http://s3-cold.example:9000"
credentials_file = "/etc/tierstore/cold.credentials"

[[policy]]
prefix = "data/"
cache  = true

[content_addressed]
prefix = ".tierstore/"
hash   = "sha256"

[[policy]]
prefix = ".tierstore/"
cache  = true
```

- `cold_store.credentials_file` holds a key that may write. Without `local_cache.write_through = true` the node refuses every call but GET and HEAD with 403.
- The node has no registration, lease or reconciler: it owes the hot tier nothing, and a restart or a hand-off leaves no work behind.
- A key one node writes is readable through another as soon as the put is acknowledged, since it is in the cold store by then. A copy another node already keeps is not dropped by that write: a delete, or a put of other bytes of the same size, is seen there only once the copy leaves its cache.
- A node that ran with a hot tier is moved to this shape by removing `[hot_store]` from its file and restarting it by the hand-off; see [Turning the hot tier off](operations.md#turning-the-hot-tier-off) first.

## A cache node with all three tiers in one process

One process on a machine that owns the data and keeps a disk cache in front of its own proxy: `[local_cache]`, `[hot_store]` and `[cold_store]` in one file. The jobs on the machine read from the loopback address, hits come from the local disk, and a miss reads through the proxy.

Here the hot and the cold tier are S3 buckets of one store that is reached through three storage endpoints. `endpoints` in place of `endpoint` makes each request go to the next address in turn, and a request whose connection to its address cannot be made goes to the next one, up to `server.s3_endpoint_attempts` addresses (3 by default, one try for each of the three here).

```toml
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9300"] }

[server]
proxy_id                = "cache-node-17"
bucket                  = "tierstore"
access_key_file         = "/etc/tierstore/access.key"
s3_endpoint_attempts    = 3

[hot_store]
kind             = "s3"
bucket           = "tierstore-hot"
endpoints        = ["http://storage-1.example:9000", "http://storage-2.example:9000", "http://storage-3.example:9000"]
credentials_file = "/etc/tierstore/hot.credentials"
budget           = "20TiB"

[cold_store]
kind             = "s3"
bucket           = "tierstore-cold"
endpoints        = ["http://storage-1.example:9000", "http://storage-2.example:9000", "http://storage-3.example:9000"]
credentials_file = "/etc/tierstore/cold.credentials"

[local_cache]
path       = "/var/lib/tierstore-cache"
budget     = "200GiB"
high_water = 90
low_water  = 75
critical   = 95
free_floor = 10

[[policy]]
prefix = "data/"
cache  = true

[content_addressed]
prefix = ".tierstore/"
hash   = "sha256"

[[policy]]
prefix = ".tierstore/"
cache  = true
```

What to hold to in this shape:

- **One shared hot bucket.** Every cache node of the site names the same hot bucket (and the same marks bucket) on the storage endpoints, each with its own `server.proxy_id`. Do not give each node a MinIO of its own: the hot tier is where a new object lands before the reconciler copies it, and where the nodes find each other's registrations and the lease, so a hot store that only one node reads is a copy that no other node sees, and that is lost with the node if it dies before the copy to the cold tier. The `hot_store.budget` is a figure of the bucket, so every node's file gives the same one.
- **The endpoints are one store.** The addresses of `endpoints` must be addresses of the same store (the three nodes of one MinIO cluster, say), so that any of them serves any request, the parts of a multipart upload and its completion included. Do not list the addresses of two stores.
- **Failover is for connections that could not be made.** A request that never reached an endpoint (refused, no route, name not resolved, connect timeout) is sent to the next one. A request that may have reached a store is not sent again by this key: the caller's retry goes to the next address.
- **The cache is a node's own.** `local_cache.path` is on the disk the jobs' scratch is on, not inside either tier's directory.
- **The hot tier has drives of its own.** Where the hot tier would share drives with the cache, use [the cache and the cold tier alone](configure.md#a-node-that-owns-the-data-with-a-cache-and-the-cold-tier).
- **Writes pass through.** In this shape `local_cache.write_through` is true whether it is left out or given. A put under a cached prefix is also kept on the node.

## A cache node chained to storage nodes

A cache node that owns no data: a read cache on local disk in front of tierstores that are storage nodes. The file has `[local_cache]` and `[cold_store]` and no `[hot_store]`; the cold store is the upstream, here the S3 fronts of two storage nodes that share their tiers, read with a read-only key.

```toml
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9400"] }

[server]
proxy_id        = "cache-17"
bucket          = "tierstore"
access_key_file = "/etc/tierstore-cache/access.key"

[local_cache]
path                 = "/var/lib/tierstore-cache"
budget               = "200GiB"
free_floor           = 10
max_concurrent_fills = 4

[cold_store]
kind             = "s3"
bucket           = "tierstore"
endpoints        = ["http://storage-1.example:9000", "http://storage-2.example:9000"]
credentials_file = "/etc/tierstore-cache/upstream-read.key"

[[policy]]
prefix = "data/"
cache  = true

[content_addressed]
prefix = ".tierstore/"
hash   = "sha256"

[[policy]]
prefix = ".tierstore/"
cache  = true
```

- `cold_store.bucket` is the `server.bucket` of the storage nodes, and `cold_store.credentials_file` holds a key of theirs: a read-only key (`server.read_only_key_files` there) is enough, since the node refuses every call but GET and HEAD with 403 unless `local_cache.write_through` is `true`. With `write_through = true` the node sends writes to the upstream, which must then be read with a key that may write.
- The two addresses must be storage nodes over the same tiers, so that either serves any object. The cache fills from whichever answers.
- The upstream is not asked anything at start. A wrong address or key is found by the first miss, not by the start.
- Give the jobs scoped keys (`server.scoped_key_files`, see [Keys and roles](keys.md)) rather than the full key: anyone who may read through the front may read what the upstream's key can read.

## A front over the cold tier alone

One process that serves the S3 front over a cold store and keeps nothing on its machine: `[cold_store]` with no `[hot_store]` and no `[local_cache]`. A write is in the cold store when it is acknowledged, a read goes to the cold store, and the process has no registration, lease or reconciler. It suits a front on a machine that must not hold data, in front of a cold store that other nodes write too.

```toml
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9300"] }

[server]
proxy_id        = "front-1"
bucket          = "tierstore"
access_key_file = "/etc/tierstore/access.key"

[cold_store]
kind             = "s3"
bucket           = "tierstore-cold"
endpoints        = ["http://storage-1.example:9000", "http://storage-2.example:9000"]
credentials_file = "/etc/tierstore/cold.credentials"

[content_addressed]
prefix = ".tierstore/"
hash   = "sha256"
```

- `cold_store.credentials_file` holds a key that may write, since the front's writes go straight to the store.
- A `[[policy]]` with `cache = true`, a `[trees]` table and the keys only `[hot_store]` has are refused: there is no cache, tree store or hot tier to use them.
- A storage node over the same cold tier becomes this shape by removing `[hot_store]` from its file and restarting it by the hand-off; see [Turning the hot tier off](operations.md#turning-the-hot-tier-off).

## A tier in an AWS account

In an AWS account a tier signs with the credentials of an IAM role rather than a key in a file: `credential_source = "auto"` finds them as the AWS SDKs do, from the environment, a profile of the shared AWS files, a web identity token (EKS), the ECS or EKS Pod Identity endpoint, or the EC2 instance profile (IMDSv2), and renews them before they expire. [AWS credentials](configuration.md#aws-credentials) says what each source reads and in which order `auto` tries them; name one source in place of `auto` to use that one alone. A front over a cold bucket of AWS S3, on an EC2 instance whose role may read and write the bucket:

```toml
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9300"] }

[server]
proxy_id        = "front-1"
bucket          = "tierstore"
access_key_file = "/etc/tierstore/access.key"

[cold_store]
kind               = "s3"
bucket             = "tierstore-cold"
endpoint           = "https://s3-cold.example"
region             = "eu-west-1"
credential_source  = "auto"
conditional_delete = true

[content_addressed]
prefix = ".tierstore/"
hash   = "sha256"
```

- For AWS S3 the endpoint is `s3.<region>.amazonaws.com` of the bucket's region, over `https://` (here `https://s3-cold.example` stands for it).
- `region` is the bucket's: AWS S3 refuses a request signed for another, and with `web-identity` it also picks the STS endpoint when the environment names no region.
- Loading the file fetches no credentials; the first request to the tier does, and a source that is set up wrongly fails that request (a client's is answered 503) with the source and the reason.
- `credentials_file` is refused beside a `credential_source` that names a source, and `credential_profile` (the profile of the shared AWS files) is only for `profile` and `auto`.

## Sizing budgets and water marks

Every tier with a size has a budget and three water marks, percents of it. The budget is a number tierstore keeps to, not a capacity it discovers.

**The hot tier.** Set `hot_store.budget` to what the SSD or the bucket can hold with room to spare, since the store needs space beyond the objects (multipart parts in flight, the marks and entries, filesystem overhead). Above `hot_store.high_water` the reconciler evicts, oldest first, objects that the cold tier already holds, down to `hot_store.low_water`. Above `hot_store.critical` a read of a cold object is not copied back. At the budget a new object is written straight to the cold tier. For a budget of 800 GiB with the defaults:

| Mark | Share | Bytes | What happens |
|---|---|---|---|
| `hot_store.low_water` | 70% | 560 GiB | eviction stops here |
| `hot_store.high_water` | 80% | 640 GiB | eviction begins |
| `hot_store.critical` | 95% | 760 GiB | no copy-back of cold reads |
| `hot_store.budget` | 100% | 800 GiB | new objects go to the cold tier |

The gap between `high_water` and `low_water` (10% here, 80 GiB) is what one eviction frees: make it more than a burst of writes between two passes, or the tier reaches the budget before the eviction has finished. The start refuses `low_water` at or above `high_water`, and `high_water` above `critical`. Eviction only frees what the cold tier has already taken, which `hot_store.copy_parallel` bounds, so size the cold tier for the whole data set and watch it: if copies stall, nothing is evictable and the hot tier climbs to the budget.

**The cache.** Set `local_cache.budget` to the working set of the node (the content-addressed objects that its jobs read again and again, such as the inputs of consecutive builds), not to the whole disk. The budget may not be above the size of the file system less `local_cache.free_floor` (10% by default), and below that floor a pass evicts even under the budget. Above `local_cache.high_water` (90%) a pass evicts the least recently used objects down to `local_cache.low_water` (75%), and above `local_cache.critical` (95%) a fill is skipped. An object larger than the budget is never kept. The fills hold memory: at most `local_cache.max_concurrent_fills` chunks of `local_cache.fill_chunk` (8 MiB) at a time, 32 MiB with the defaults. If the count of misses served from the upstream and kept nowhere climbs, raise `local_cache.max_concurrent_fills`.

## The marks bucket and the first start

An `s3` hot tier has a second bucket, the marks bucket, named `<hot bucket>-marks` unless `hot_store.marks_bucket` says another name. Create it on the hot store before the first start, and give the hot credentials list, read, write and delete on it as on the hot bucket: a read that misses the hot tier reads the marker, and a bucket that does not exist makes a read of a key only the cold tier has answer 503. Every process over the hot bucket names the same marks bucket. A `dir` hot tier has none.

A hot tier that has no format object is new, and the first start makes it: after its first beat the node writes the format with a create-only put and takes writes at once. An `s3` hot tier gets `active-marks` naming the marks bucket above, so that bucket must exist, empty, before the first start; if it does not, writes fail with the errors of a missing bucket and nothing is probed. A `dir` hot tier gets `active` at epoch 2. When several nodes start at once, one object is written and the others follow it. A format object that exists is never changed by a start. Moving a store that holds data from one format to another (`format-epoch`, a planned pause of writes) is in [Operations](operations.md#rolling-out-the-markers-and-going-back).

## What to cache

A cache node or a node with a cache keeps a key only if the longest `[[policy]]` prefix that holds it says `cache = true`, and at least one policy must say so.

Put `cache = true` only on prefixes of content-addressed data: objects whose key is their digest, which are never rewritten. A kept object is never checked against the upstream again, so a key that is overwritten would be served stale for as long as the cache holds it. (`local_cache.revalidate_after`, or a policy's own `revalidate_after`, adds a check of the tag for hits older than a time, `0s` for every hit; an object named by its hash is never checked. It is not in a release yet, see [limits](limits.md).) Leave the mutable prefixes (a ref, an index, a latest pointer) out; a prefix with no `cache = true` is read through to the upstream every time.

```toml ignore (a fragment of a file; only its keys are checked)
[[policy]]
prefix = "data/"
cache  = true

[[policy]]
prefix = "blobs/"
cache  = true
```

Two non-empty prefixes may not nest, a prefix may not be listed twice, and none may lie under `_journal/`, `_tiering/` or `_entries/`. The prefixes above are examples: use the ones your clients write their content-addressed objects under.

## The key files

A key file is the access key id and the secret, in JSON or as two lines, owned by the account that runs tierstore with mode 0600 or 0400; a start with a key file that its group or others can access is refused. Which file does what:

| Key of the file | Who uses it |
|---|---|
| `server.access_key_file` | the full key: the clients that write |
| `server.read_only_key_files` | the daemons and jobs that only read |
| `hot_store.credentials_file` and `cold_store.credentials_file` | tierstore's own requests to its stores, not a client's key (or none: in an AWS account a tier may take a role's credentials instead, `credential_source`) |

On a cache node chained to storage nodes, `cold_store.credentials_file` holds a key that the storage nodes know. [Keys and roles](keys.md) says what each role may do, and covers the presigning, GC and scoped keys, rotation, and the file's forms.

## Check a file before a start

`tierstore --config <file> --check-config` reads the file as a start does, with the key files it names, and starts nothing: it prints nothing and exits 0 for a file a start would take, and prints the refusal and exits 2 for one it would refuse. A key this release does not know is no refusal: it prints the warning a start prints for it and exits 0 ([Keys this release does not know](configuration.md#keys-this-release-does-not-know)). [The flags of a run](configuration.md#the-flags-of-a-run) lists what it checks and what only a start finds.

Here it checks a storage node's file in an empty directory. The file names its key file and its tiers by relative paths, read from the directory tierstore runs in, and the key file is written first, with no access for its group or others:

```toml file=tierstore.toml group=check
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

```sh group=check
umask 077
printf 'AKIDEXAMPLE\nexample-secret-change-me\n' > access.key
tierstore --config tierstore.toml --check-config
```

```output
```

A file the loader takes can still be one a start refuses. A bucket named like a probe path (`healthz`, `readyz`, `usagez` or `metricz`) is one: `--check-config` refuses it with the start's message and status 2.

```toml file=probe.toml group=check
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9000"] }

[server]
proxy_id        = "tierstore-1"
bucket          = "metricz"
access_key_file = "access.key"

[hot_store]
kind   = "dir"
path   = "hot"
budget = "1GiB"

[cold_store]
kind = "dir"
path = "cold"
```

```sh group=check exit=2
tierstore --config probe.toml --check-config
```

```output stderr
tierstore: server.bucket "metricz" is the name of a probe path
```

Whole files to start from, each beside a `check.sh` that writes the key files it names and runs `tierstore --config tierstore.toml --check-config` on it, and an `expected.txt` file, written by hand, that holds what the script prints and then its exit status. The build of these pages runs each script with the `tierstore` of the same commit and fails when what it prints is not that file: [a storage node over two directories](../config-examples/storage-node/tierstore.toml), [a cache node in front of two storage nodes](../config-examples/cache-node/tierstore.toml), [a cache in front of a hot and a cold store](../config-examples/cache-hot-cold/tierstore.toml), and [a file with a key of a later release](../config-examples/key-of-a-later-release/tierstore.toml), which loads with one warning.
