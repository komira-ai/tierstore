# Configuration

tierstore is configured by one TOML file, given with `--config <path>`. A key that is left out has the default this page gives, and a file holds no secret, only the paths of key files. A file has one of four shapes, told apart by its tables; every shape has `[cold_store]` and at least one `[[interface]]` of type `s3`, and a file without `[cold_store]` is refused:

- **A storage node**: `[hot_store]` and `[cold_store]`. New objects go to the hot tier and are copied to the cold tier. See [Two directories as one S3 bucket](examples/directory-as-bucket.md).
- **A cache node**: `[local_cache]` and `[cold_store]`, a read cache on local disk in front of one upstream. See [A cache in front of a remote S3-compatible store](examples/cache-in-front-of-s3.md).
- **A storage node with a cache**: all three tables in one process. See [A cache in front of a hot and a cold store](examples/cache-hot-cold.md).
- **A front over the cold tier**: `[cold_store]` alone, the S3 front over the cold store with nothing kept on the node. See [A front over the cold tier alone](configure.md#a-front-over-the-cold-tier-alone).

Tiers today are directories or S3-compatible stores (MinIO, RustFS, Ceph, AWS S3) reached over `http://` or `https://`. An `https://` store's certificate is verified against the system's CA certificates (a tier has no key for a CA file of its own, so a private CA must be in the system's store). An AWS S3 endpoint (`s3.<region>.amazonaws.com` over `https://`, with the bucket's region as `region`) takes the bucket in the host name, virtual-hosted style; any other store takes it in the path. Flags of earlier builds no longer set any of this; see [Moving from flags](configuration.md#moving-from-flags).

## A file for a storage node

A hot tier on SSD in front of a cold tier on spinning disks, both directories:

```toml
[[interface]]
type   = "s3"
params = { addresses = ["192.0.2.10:9000"] }

[server]
proxy_id          = "tierstore-1"
bucket            = "tierstore"
access_key_file   = "/etc/tierstore/access.key"
read_only_key_files = ["/etc/tierstore/daemons.key"]

[hot_store]
kind   = "dir"
path   = "/srv/tierstore/hot"
budget = "800GiB"

[cold_store]
kind = "dir"
path = "/srv/tierstore/cold"

[content_addressed]
prefix = ".tierstore/"
hash   = "sha256"
```

The same with S3 buckets for the tiers, and every other key left at its default spelled out:

```toml group=storage-node
[[interface]]
type   = "s3"
params = { addresses = ["192.0.2.10:9000"] }

[server]
proxy_id            = "tierstore-1"
bucket              = "tierstore"
region              = "us-east-1"
max_request_bytes   = 268435456
access_key_file     = "/etc/tierstore/access.key"
read_only_key_files = ["/etc/tierstore/daemons.key"]
presign_key_files   = ["/etc/tierstore/presign.key"]
gc_key_files        = ["/etc/tierstore/gc.key"]

[hot_store]
kind               = "s3"
bucket             = "tierstore-hot"
endpoint           = "http://s3-hot.example:9000"
region             = "us-east-1"
credentials_file   = "/etc/tierstore/hot.credentials"
budget             = "1TiB"
high_water         = 80
low_water          = 70
critical           = 95
copy_parallel      = 16
lease_ttl          = "30s"
held_ttl           = "1h"
usage_stale_after  = "2m"

[cold_store]
kind             = "s3"
bucket           = "tierstore-cold"
endpoint         = "http://s3-cold.example:9000"
credentials_file = "/etc/tierstore/cold.credentials"

[content_addressed]
prefix = ".tierstore/"
hash   = "sha256"
```

`presign_key_files` and `gc_key_files` hold scoped keys: one signs presigned PUT URLs, the other lists and deletes under one prefix for garbage collection (see [keys](keys.md)). Leave both out if you do not use them. Start it with the file and nothing else:

```sh group=storage-node ignore (starts the installed server, which runs until it is stopped)
/usr/libexec/tierstore/tierstore --config /etc/tierstore/config.toml
```

## A file for a cache node

A read cache in front of one upstream, with no hot tier. The file has `[local_cache]` and `[cold_store]` and no `[hot_store]`; the cold store is the upstream, read with a read-only key:

```toml
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9400"] }

[server]
proxy_id        = "tierstore-cache-1"
bucket          = "tierstore"
access_key_file = "/etc/tierstore-cache/access.key"

[local_cache]
path       = "/var/lib/tierstore-cache"
layout     = "digest-v1"
budget     = "40GiB"
high_water = 90
low_water  = 75
critical   = 95
free_floor = 10
max_concurrent_fills = 4

[cold_store]
kind             = "s3"
bucket           = "tierstore"
endpoint         = "http://s3-cold.example:9000"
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

How the cache behaves is in [operations](operations.md#a-cache-node). The file is started as a storage node's is, with `--config` and the flags of the run.

## A file for a storage node with a cache

One process that owns the data and keeps a disk cache in front of its own proxy: the file has `[hot_store]`, `[cold_store]` and `[local_cache]`. The S3 front and the OCI front read from the cache; the cache reads from, and writes to, the proxy, which is a storage node's (both tiers, the entries, the reconciler). The tiers are not tested at the start, as a storage node's are not either:

```toml
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9300"] }

[server]
proxy_id        = "tierstore-1"
bucket          = "tierstore"
access_key_file = "/etc/tierstore/access.key"

[hot_store]
kind   = "dir"
path   = "/srv/tierstore/hot"
budget = "500GiB"

[cold_store]
kind             = "s3"
bucket           = "tierstore-cold"
endpoint         = "http://s3-cold.example:9000"
credentials_file = "/etc/tierstore/cold.key"

[local_cache]
path   = "/var/lib/tierstore-cache"
budget = "40GiB"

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

The keys of each table are those of the storage node and of the cache node. What differs: `local_cache.write_through` is true whether it is left out or given (the node owns the data and takes writes, which pass through the cache so that its entries stay right), and `false` is refused; the cache path (absolute, as the directory of a `dir` tier must be) may not be the directory of a `dir` tier, inside it or around it, nor around the lock file, the key files of an `oci` interface or `server.handoff_socket`; `server.backend_check_wait`, `cold_store.skip_checks` and the reconciler's keys of `[hot_store]` keep their meaning (a cache node refuses them). What the cache keeps, how a hand-over behaves and what to expect are in [operations](operations.md#a-storage-node-with-a-local-cache) and [limits](limits.md#a-storage-node-with-a-local-cache). The start line says `mode=storage-cache`.

## Types

- A duration is a string of a whole number and `ms`, `s`, `m` or `h`: `250ms`, `15m`.
- A size is an integer of bytes, or a string of a whole number and `B`, `KiB`, `MiB`, `GiB` or `TiB`: `"500GiB"`.
- A path is a string. A list of paths is an array.
- An address is a string, `"192.0.2.10:9000"` or `"[2001:db8::1]:9000"`. The `addresses` param of an interface takes one address or an array of them. Only an address named twice is refused by the check of the file. A wildcard and a specific address on one port (`0.0.0.0:9000` and `192.0.2.10:9000`) are refused by the system at bind on Linux (the start fails, naming the address); on macOS and the BSDs `SO_REUSEADDR` can let such sockets share the port, so do not rely on the refusal there.
- A number above 9223372036854775807 cannot go in a file.

## `[[interface]]`

An interface is a front over the same proxy: one entry for each place the process listens and what it serves there. The entry is `type` and `params`:

```toml ignore (a fragment of a file; only its keys are checked)
[[interface]]
type   = "s3"
params = { port = 9300 }

[[interface]]
type   = "oci"
params = { addresses = ["127.0.0.1:5000"], tls_cert_file = "/etc/tierstore/oci.crt", tls_key_file = "/etc/tierstore/oci.key", prefix = "oci/" }

[[interface]]
type   = "mount-provider"
params = { socket = "/var/lib/tierstore/provider.sock", mountpoint = "/run/tierstore/fs" }

[[interface]]
type = "fs"
[interface.params]
client_group = "tierstore"
owner        = "1000:1000"
```

At least one entry has type `s3`. The entries of a type are served together: one server and one drain for all the `s3` entries (no limit on connections), the same for the `oci` entries (with their one `max_connections`), on every address of the entries of that type. An address two entries listen on, or one entry lists twice, is refused, naming the entries (a port of 0, which asks the system for a port, is never the same as another). Each entry says where it listens with one of `params.port` and `params.addresses`, and not both. A `mount-provider` entry listens on no address: it is served on its `params.socket` alone, takes no other param than `params.socket`, `params.mountpoint` and `params.fetch_timeout`, and a file has at most one. An `fs` entry listens on no address either: it takes the params of [fs](configuration.md#fs), and a file has at most one; see [the fs interface](configuration.md#the-fs-interface) below.

| Key | Type, default | What |
|---|---|---|
| `interface.type` | `"s3"`, `"oci"`, `"mount-provider"` or `"fs"`, required | what the entry serves. `"s3"` is the S3 API, `/healthz`, `/readyz`, `/usagez` and `/metricz`. `"oci"` is the OCI registry front (read-only unless `params.require_auth` is true). `"mount-provider"` is the mount provider (gRPC, `tierstore.mount.v1`) on a Unix socket, which makes a job's input tree local before the job starts ([operations](operations.md#the-mount-provider)); it is a cache node's alone too, since it makes its trees in the node's tree store. `"fs"` is the trees as a file system, the settings of the virtual build file system in the node's own file, described under [the fs interface](configuration.md#the-fs-interface) below; it is a cache node's alone too. Any other value is refused, and so is `"trees"`, the gRPC front of node-local trees of earlier releases, which was removed (a file of any shape that has such an entry is refused, with the message below the table) |
| `interface.params` | table, required in effect | the params of the entry, below. An `s3` or `oci` entry without `params.port` or `params.addresses` is refused |
| `params.port` | port, 1 to 65535 | listen on this port on the IPv4 wildcard, `0.0.0.0:<port>`. For loopback, another address or IPv6, give `params.addresses` |
| `params.addresses` | address or list of addresses | listen on exactly these. To listen on the wildcard of both families give `["0.0.0.0:<port>", "[::]:<port>"]`: an IPv6 address is bound for IPv6 only, so the two do not clash. A start that cannot bind every address is refused |
| `params.tls_cert_file` | path, `oci` only | the certificate chain (PEM), leaf first. It must carry an IP subjectAltName for each listen address. Both this and the key, or neither. An `s3` entry refuses it: the certificate of the S3 front is `server.tls_cert_file` |
| `params.tls_key_file` | path, `oci` only | the private key (PEM); a file any user can read is refused |
| `params.prefix` | string, `oci/`, `oci` only | the key prefix the registry reads, ending in `/`; not inside `_journal/`, `_tiering/` or `_entries/` |
| `params.max_connections` | count, 64 (at least 1), `oci` only | connections open at once |
| `params.connection_lifetime` | duration, `1h`, `oci` only | the longest a connection lives |
| `params.require_auth` | boolean, `false`, `oci` only | `true`: clients must log in with an access key of the server (HTTP Basic, the id as user name and the secret as password); `false`: the front is anonymous. Refused with plain HTTP off loopback, since the secret would travel in the clear |
| `params.stage_read` | bytes, 1048576 (1 MiB; at least 1), `oci` only | the most bytes of a stored chunk that the end of a push reads in one call, so that a chunk of any size is held a piece at a time. On main, not in v0.0.41: v0.0.41 and before refuse a file with this param (and a file with `[[interface]]` entries at all) |
| `params.max_manifest_bytes` | bytes, 4194304 (4 MiB; at least 1), `oci` only | the largest manifest or index the front stores, serves or pulls from the upstream: a pushed body over it is answered 413, a stored manifest over it is answered 404 `MANIFEST_UNKNOWN`, and an upstream manifest (or token) over it is refused as the upstream's failure. On main, not in v0.0.41: v0.0.41 and before refuse a file with this param |
| `params.read_chunk_bytes` | bytes, 4194304 (4 MiB; at least 1), `oci` only | the most bytes asked of the store in one call when a blob is served, so a blob of any size is held a chunk at a time; a smaller value makes more calls and holds less. On main, not in v0.0.41: v0.0.41 and before refuse a file with this param |
| `params.echo_bytes` | bytes, 256 (at least 1), `oci` only | the longest piece of a request (a name, digest, tag or `n`) that an error answer repeats in its detail, cut at a character. On main, not in v0.0.41: v0.0.41 and before refuse a file with this param |
| `params.upstream` | table, `oci` only | the registry a miss is pulled from, described under `params.upstream` below. Not a key of the `[oci]` table of the release before |
| `params.socket` | path, required, `mount-provider` only | the Unix socket the provider serves jobscheduler's `MountProvider` protocol on: an absolute path of a file, at most 103 bytes, not `server.handoff_socket`, and not inside `local_cache.path`. It is made mode 0600, owned by the user of the process, or mode 0660 and of the group `params.client_group` when the entry gives one, while the cache holds the lock of its directory, replacing a file left there |
| `params.mountpoint` | path, `/run/tierstore/fs`, `mount-provider` and `fs` only | of a `mount-provider` entry: the node's file system mount, absolute: a source's directory is answered as `<mountpoint>/mount-provider/<agent>/<run>/<index>`, or `<mountpoint>/mount-provider/<agent>/<run>/a<attempt>/<index>` for a source that names its attempt, the agent and the run in lowercase hex of their bytes and the attempt in decimal. A file with a `mount-provider` entry needs an `fs` entry, which serves the mount (a file without one is refused at load, `interface[N].type: a mount-provider needs an [[interface]] with type = "fs" in the same file: ...`, since no process but the one of the `fs` entry serves a mount: `tierstore fs` is no longer a process of its own), and the provider's `mountpoint` is that entry's `params.mountpoint`, which it takes when left out and must equal when given (see [the mount provider](operations.md#the-mount-provider)). Of an `fs` entry: `fs.mountpoint` |
| `params.fetch_timeout` | duration, `60s` (longer than zero), `mount-provider` and `fs` only | of a `mount-provider` entry: read, checked to be longer than zero, and bounding nothing (it bounded the read of one file of a tree, which a preparation no longer makes: a file is read by its first open, which the `fs` interface's `fs.fetch_timeout` bounds). The reads of a preparation (the tree's manifest, or for a tree with none its list, and its roots) have no bound of their own: the store's client bounds each of their steps by `server.s3_request_timeout`, and a release of the source ends them. Of an `fs` entry: `fs.fetch_timeout` (1ms to 1h) |
| `params.owner` | `"user:group"`, or a table `{ subids_of = "<user>", id = <n> }`, required, `fs` only | `"user:group"` is `fs.owner`. The table is the ids of id `id` of the user namespace a job runs in over the subordinate ids of the user `subids_of` (a name of this system, or a uid): the start of the user's first range of at least 65536 ids in `/etc/subuid`, plus `id`, as the user, and the same in `/etc/subgid` as the group. A line of those files names the user by name or by uid; the first such line with at least 65536 ids is the range, in the order of the file. Refused at load, naming the key: a user name the system does not have, a file that cannot be read, a user with no such range in one of the files, an `id` not inside the range, and an id past 4294967294. The table is read on every node from its own files, so one file serves every node of a group |
| `params.client_group` | a group, by name or number, `mount-provider` and `fs` only | of a `mount-provider` entry, optional: the group that may use the provider's socket, which is then mode 0660 and of that group, so that a person in the group runs `tierstore mount` without root (jobscheduler's agent takes such a socket: its check lets the socket's group write it); left out, the socket is mode 0600. The node's user must be a member of the group (or root), since only such a process may give a file that group: otherwise the socket is not bound, and the node says on stderr, every second as it tries again, `the mount provider's socket at <socket> cannot be bound: the socket cannot be given the group <gid> of params.client_group: Operation not permitted (os error 1); the node's user must be a member of that group`. A name is looked up through the system at load, and a name the system does not have is refused then, naming the key (`interface[N].params.client_group: "<name>" is neither a group id nor the name of a group of this system`). Of an `fs` entry: `fs.client_group` |
| `params.runtime_dir`, `params.control_socket`, `params.threads`, `params.handoff_wait`, `params.recover_wait`, `params.reattach_concurrency`, `params.tree_idle_secs`, `params.tree_list_ram_bytes` | as the key of `fs` of the same name, `fs` only | the key of [fs](configuration.md#fs) of the same name, with its default and range: `fs.runtime_dir`, `fs.control_socket`, `fs.threads`, `fs.handoff_wait`, `fs.recover_wait`, `fs.reattach_concurrency`, `fs.tree_idle_secs` and `fs.tree_list_ram_bytes` |
| `params.read_buffers` | count, `fs` only | the key `fs.read_buffers` of [fs](configuration.md#fs), with its default and range |
| `params.nfs`, `params.put` | table, `fs` only | the tables `fs.nfs` and `fs.put` of [fs](configuration.md#fs) (below), with the same keys; a key they do not have is refused as an unknown field, the hand-off keys an earlier release read in `nfs` (`handoff_socket`, `handoff_wait`, `handoff_ready_wait`) too |
| `params.fill_socket`, `params.cache_path`, `params.handoff_socket` | refused | keys the two-process layout read that an `fs` entry does not take, each refused by name, whatever its value: the file system is served by the process that holds the cache, its cache directory is `local_cache.path` of the same file, and the process hands over on `server.handoff_socket` |

An `[[interface]]` of type `trees` is refused at load, in a file of every shape and before its other keys are read, and so by `--check-config`. The message is on the key `interface.type` of the entry, and reads:

```message
the trees interface was removed: delete this [[interface]] entry (the tree store, the mount provider and the fs interface are unchanged)
```

Delete the entry and nothing else: the tree store (`[trees]`, below), the mount provider and the `fs` interface are as they were, and a file without the entry starts as before. A file written for the release before that has a `trees` entry does not start on this release until the entry is deleted.

An `s3` entry takes no param but `params.port` and `params.addresses`. The `oci` entries make one registry front, which has one certificate, one prefix and one set of limits, so they must agree on `params.tls_cert_file`, `params.tls_key_file`, `params.prefix`, `params.max_connections`, `params.connection_lifetime`, `params.require_auth`, `params.stage_read`, `params.max_manifest_bytes`, `params.read_chunk_bytes`, `params.echo_bytes` and `params.upstream`: an entry that differs from the first `oci` entry is refused, naming the param. With a certificate and key the registry is HTTPS; with neither it is plain HTTP, and off loopback the start prints one warning line for each such address. The front reads objects at `<prefix>blobs/sha256/<hex>` and serves GET and HEAD of `/v2/`, of manifests by digest and of blobs by digest. It is anonymous unless `params.require_auth` is true: anyone who can connect can read any digest under the prefix, so the network decides who may. With `params.require_auth` a request without a valid login is answered 401 with `WWW-Authenticate: Basic realm="tierstore"`; the full key, a read-only key and a scoped key with a read prefix over `<prefix>blobs/sha256/` may pull, and the full key and a scoped key with a write prefix over it may push (a key that may not push is answered 403). Without `params.require_auth` the front is read-only and every push is answered 405. A push is a blob upload, monolithic (`POST /v2/<name>/blobs/uploads/?digest=<digest>`) or chunked (`POST` to begin, `PATCH` for each chunk, `PUT ...?digest=<digest>` to end, `DELETE` to cancel), or `PUT /v2/<name>/manifests/<reference>`. A blob is checked against its digest in one pass as it is stored, with no limit on its size and no copy of it in memory, and nothing is stored if it does not match; a chunk that does not start where the upload is (its `Content-Range`, if it has one) is answered 416. The chunks of an upload are stored as objects under `<prefix>uploads/<id>/` until the upload ends or is cancelled, and are read back once when it ends, so a blob pushed in chunks is written twice; an upload that is neither ended nor cancelled keeps them, and nothing collects them. A manifest must name only blobs that are stored (400 `MANIFEST_BLOB_UNKNOWN` otherwise) and is stored by its digest; a tag in the place of the digest is then pointed at that manifest by writing the next version of the tag: a small object `<prefix>tags/<name>/<tag>/<inv>` (the `/` of a name written `~`) holding the digest, where `<inv>` is the 20 digits of `18446744073709551615` less the number of earlier versions, so that the newest version sorts first. No stored object is overwritten: the version is made with the store's create-only write, so of two pushes of one tag that overlap with different digests exactly one is taken and the other is answered 409 `TAG_CONFLICT` (its manifest is stored by digest all the same; the client pushes the tag again), and two pushes of one digest are both 201. A push of the digest the newest version already holds writes a version of its own all the same, since the newest may be another push's that is not yet acknowledged. Old versions are kept: nothing deletes them yet, so a tag that moves often has one 71-byte object per move, and the stores must list consistently with the writes before the listing (S3 and MinIO do). On a `dir:` tier a key whose file name would be over 255 bytes has a hashed file name (see `limits.md`), so a long name and tag work there too. A tag is pulled as `GET` or `HEAD` of `/v2/<name>/manifests/<tag>` (a listing of the tag's versions, a read of the newest, and then the manifest), and `GET /v2/<name>/tags/list` lists the tags of a name, paged with `n` and `last`; a name with no tag lists empty. Tags are not deleted. Basic was chosen over the token flow because the front then needs no token service, signing key or clock: `podman login` and `docker login` send the id and secret with each request, which is why TLS is needed off loopback. The certificate and key are read once; a new certificate takes a restart.

A file written for the release before still loads: its `listen` key of `[server]` (an address or a list) is read as an `s3` entry at those addresses, and its `[oci]` table (`listen`, which the table needs, and the same five params, with `listen` as the key of the addresses) as an `oci` entry. They are added after the entries the file lists, and every rule above holds for them, so an address that a legacy key and an entry both listen on is refused. A file that sets only these keys starts on the release before and on this one; a file with `[[interface]]` entries is refused by the release before, which does not know the table.

### The `fs` interface

The virtual build file system of a cache node, as the node's own file says it: the params of an `[[interface]]` entry of type `fs`, with the names, defaults and ranges of [fs](configuration.md#fs) below. Its tables `fs.nfs` and `fs.put` are the params `nfs` and `put`; TOML lets them be written as tables of the entry, `[interface.params]`, `[interface.params.nfs]` and `[interface.params.put]`. The params of an `fs` entry refuse a key they do not know, in `nfs` and `put` too, as every interface's params do. The cache directory is `local_cache.path` of the same file; the mount is handed over with the sockets on `server.handoff_socket`.

Each of these is refused at load, and so by `--check-config`, naming the key:

- an `fs` entry in a file that is not a cache node's (a storage node, with a cache or without, and a node over the cold tier), with the words a `mount-provider` entry is refused with, and a second `fs` entry;
- `params.fill_socket`, `params.cache_path` and `params.handoff_socket`, and the hand-off keys of `params.nfs` (as unknown fields);
- a `mount-provider` entry whose `params.mountpoint` is given and is not the `fs` entry's `params.mountpoint` (left out, it is the `fs` entry's);
- a relative `local_cache.path`, a `params.runtime_dir` inside `local_cache.path`, and a `params.control_socket` that is `server.handoff_socket` or the `mount-provider` entry's `params.socket`;
- an enabled `params.put` whose `stage_dir` is not on the file system of `local_cache.path` (each is looked at, or the nearest directory above it that is there, as the user `--check-config` runs as), as well as every refusal of the keys of [fs](configuration.md#fs), named under the entry (`interface[2].params.threads`).

Names in `params.client_group` and `params.owner` are looked up through the system at load, and an owner given as `{ subids_of, id }` is read from the node's `/etc/subuid` and `/etc/subgid` then. On Linux the node's start serves the mount from the entry, in its own process: it takes the mount from a running instance of the node's `tierstore` (the one hand-over), or serves the descriptor the service manager kept, or mounts afresh, before it binds or takes the sockets of its fronts, and leaves the mount after they drain (see [the fs interface in operations](operations.md#the-fs-interface-the-mount-in-the-nodes-own-process)). On a Mac the node's start serves the entry's NFS front, in its own process too: it binds `params.nfs.listen` and the control socket (or serves on those the image before it handed over, after SIGUSR2), and mounts the export at `params.mountpoint` as `params.nfs.mount_user` unless the `mount` listing shows it mounted there already, before it binds the sockets of its fronts, and unmounts after they drain (see [the fs interface on a Mac](operations.md#the-fs-interface-on-a-mac)). On a system that is neither, this release reads and checks the entry and serves nothing from it, and a start whose file has one says so in one line on stderr. A file without an `fs` entry loads as before. A cache node's file with the entry, which every node of a group can share once the owner is given by number, or, on Linux, as the job user's subordinate ids (`owner = { subids_of = "builder", id = 1000 }` for a job that runs as id 1000 of its user namespace):

```toml
[[interface]]
type   = "s3"
params = { port = 9300 }

[[interface]]
type   = "mount-provider"
params = { socket = "/var/lib/tierstore/provider.sock" }

[[interface]]
type = "fs"
[interface.params]
mountpoint   = "/run/tierstore/fs"
client_group = "1000"
owner        = "1000:1000"

[server]
proxy_id        = "c1"
bucket          = "tierstore"
access_key_file = "/etc/tierstore/access.key"

[local_cache]
path   = "/var/lib/tierstore-cache"
budget = "185GiB"

[cold_store]
kind             = "s3"
bucket           = "tierstore"
endpoint         = "http://s3-cold.example:9000"
credentials_file = "/etc/tierstore/cold.credentials"

[[policy]]
prefix = "data/"
cache  = true
```

### Loopback beside a cache

When the file has a `[local_cache]` table (a cache node, or a storage node with a cache), the server also binds 127.0.0.1 on the port of each `s3` address, once for each distinct port, so that processes on the node reach it at `http://127.0.0.1:<port>`; the start is refused, naming loopback and the port, if that cannot be bound. Nothing is added for a port that already has `127.0.0.1` or the IPv4 wildcard `0.0.0.0` on it (the wildcard covers loopback, and a second bind would be refused), and an IPv6 address adds IPv4 loopback only, never `::1`. Without `[local_cache]` exactly the listed addresses are bound.

## `[server]`

| Key | Type, default | What |
|---|---|---|
| `server.proxy_id` | string, required unless `server.proxy_id_from_facts` is given | names this process's journal and lease in the hot tier; keep it across restarts and give each process over the same tiers its own. Give exactly one of this and `server.proxy_id_from_facts` (both, or neither, is refused, exit 2) |
| `server.proxy_id_from_facts` | inline table `{ path = "<absolute path>", prefix = "<string>" }`, none | the proxy id as `prefix` and the host id that hostkeeper writes into its facts file (`/var/lib/hostkeeper/facts.json`, one JSON object such as `{"schema":1,"host_id":"web-04","host_group":"web","platform":"linux-x86_64","labels":{"rack":"r12"}}`); `prefix` may be empty, and both keys of the table are required. The file is read once at each start and once at each `--check-config`, so a change of the facts takes a restart to reach the id. Fields other than `schema` and `host_id` are ignored. A start (and `--check-config`) is refused with exit 2 when `path` is not absolute, the file cannot be read (the message names the path), is not a JSON object, has no `schema` that is the integer 1, has no `host_id` that is a non-empty string, or the id would have a `/`; the message names the key, the path and the host id and echoes nothing else of the file |
| `server.slot` | port, 1 to 65535, none | The private port this instance runs as: the port of its `s3` interface. It is added as the `slot` label of `tierstore_build_info` on `/metricz`; the update hook does not read it. It binds nothing, and it is the same on a storage node and a cache node. Without it the gauge has no `slot` label. `slot = 0` or a value that is not a port is refused (exit 2) |
| `server.bucket` | string, required | the one bucket clients see; not `healthz`, `readyz`, `usagez` or `metricz` |
| `server.region` | string, `us-east-1` | the region in the credential scope of a request's signature (not the tiers' regions) |
| `server.access_key_file` | path, required | the full key file |
| `server.tls_cert_file` | path, none | The certificate chain (PEM, leaf first) that makes the S3 front serve HTTPS; with neither this nor the key it serves plain HTTP, the default. Every socket of the front is HTTPS, a cache node's added loopback socket included. The leaf must name the front: it needs a DNS subjectAltName (any, since the server cannot know which name a client dials) or else an IP subjectAltName for each address of an `s3` interface; it may have both. A leaf that is expired or not yet valid, or a certificate with no subjectAltName, is refused. Both this and the key, or neither. The files are read once, so a new certificate takes a restart. A cache node can use another node's HTTPS front as its upstream (`https://` in its tier's `endpoint`) when the system's CA certificates trust the front's certificate |
| `server.tls_key_file` | path, none | The private key (PEM) of `server.tls_cert_file`. A file that any user can read is refused (mode 0640 or 0600); a key that is not the certificate's is refused. Plain HTTP off loopback prints one warning line on stderr at start, naming the addresses and advising these two keys |
| `server.read_only_key_files` | paths, none | read-only key files |
| `server.presign_key_files` | paths, none | presigning key files |
| `server.gc_key_files` | paths, none | GC key files |
| `server.scoped_key_files` | paths, none | scoped key files |
| `server.presign_max_expires` | duration, `15m` | the longest expiry of any presigned URL, a GET or a PUT |
| `server.grant_key_files` | paths, none | deprecated, ignored: the read grant was removed (use a presigned GET URL). Accepted so that a file written for the release before still starts; the files are not read, and the server logs `tierstore: server.grant_key_files is ignored: the read grant was removed; use a presigned GET URL` |
| `server.grant_max_lifetime` | duration, none | deprecated, ignored, like `server.grant_key_files`; its warning names `server.grant_max_lifetime` |
| `server.max_request_bytes` | bytes, 268435456 (256 MiB) | the longest body of a request: the longest object and the longest part. A body over it is refused with 413 and nothing is stored |
| `server.domains` | list of domain names, none | the domains of virtual-hosted-style addressing: a request to `<bucket>.<domain>` takes the bucket from the host and the whole path as the key; every other host is path-style. Names, not URLs (no scheme, port or path); kept in lower case. The DNS names and the certificate are yours |
| `server.delete_concurrency` | count, 16 | the most keys of one DeleteObjects call (`POST /<bucket>?delete`) deleted at once; at least 1. The call is not limited by it, only how many of its deletes run together |
| `server.max_concurrent_puts` | count, 32 | the most request bodies taken at once: put bodies and parts, which are streamed, and the bodies read whole (a CompleteMultipartUpload, a DeleteObjects, a copy, a CreateBucket), each at most 8 MiB (DeleteObjects: what 1000 keys fill). One more waits for one to end, in the queue of its client (a freed slot goes to the waiting client that holds the fewest), until `server.put_permit_wait` passes with no slot freed. A request with no body takes none. On `/metricz`, `tierstore_s3_bodies_in_flight` is the bodies held now, `tierstore_s3_bodies_waiting` those waiting for a slot and `tierstore_s3_bodies_limit` this value |
| `server.put_permit_wait` | duration, `15s` | How long a request body that finds every slot of `server.max_concurrent_puts` taken waits with no slot freed before it is answered 503 `SlowDown` with `Retry-After: 1`, counted from when it began to wait or from the last slot freed, whichever is later: while slots are freed it waits on, for its turn; `0s` answers at once. No byte of its body is read while it waits, and a waiter counts as in flight in a drain (never past `--drain-deadline`) |
| `server.put_min_bytes_per_sec` | bytes a second, 1024 | the least average rate of a body, counted over the time spent waiting for the client; 0 turns it off |
| `server.put_rate_grace` | duration, `30s` | the time spent waiting for the client before that rate is held |
| `server.body_idle_timeout` | duration, `30s` | how long a body or an answer may go without a byte; more than zero |
| `server.aws_chunked_max_line_bytes` | bytes, 1024 | the longest line of an `aws-chunked` body that the server holds to read it: the header of a chunk, with its signature, and a line of the trailer. The data of a chunk is passed on as it arrives and is not held, so a chunk may be of any length. A body with a longer line is refused with 400 `InvalidRequest` |
| `server.min_secret_bytes` | bytes, 16 | the fewest bytes of the secret of any access key (full, read-only, presigning, GC, scoped); a key file with a shorter secret refuses the start |
| `server.s3_request_timeout` | duration, `60s` | the limit on a request to an `s3` tier (both tiers); more than zero. Set it longer than the longest multipart completion your store takes |
| `server.s3_connect_timeout` | duration, `5s` (1ms to 10m) | how long a connection to an `s3` tier (both tiers, or the upstream of a cache) may take to be opened |
| `server.s3_min_bytes_per_sec` | bytes a second, 1048576 | the slowest rate at which the body of a write to an `s3` tier is taken to go: a write may take `s3_request_timeout` plus its length at this rate; 0 gives every request `s3_request_timeout` however large its body |
| `server.s3_pool_idle_timeout` | duration, `15s` (1ms to 1h) | how long an unused connection to an `s3` tier is kept before it is dropped. Keep it clearly shorter than the idle close of the store and of any proxy before it; MinIO closes idle connections after 30s by default. A proxy that closes sooner, or a restart of the store, can still fail a request on a reused connection |
| `server.s3_read_retries` | count, 2 (0 to 8) | how many times a read of an `s3` tier that failed in transport (a connection closed after the request went out) is sent again; 0 sends it once. A read that timed out is never sent again |
| `server.s3_read_retry_wait` | duration, `50ms` (1ms to 10s) | the wait before the first resend of a read; each resend waits twice the one before |
| `server.s3_endpoint_attempts` | count, 3 (1 to 8) | how many times at most a request to an `s3` tier is sent when each send before it failed to connect to its address (refused, no route, name not resolved, connect timeout): the request never reached a store, so it is sent again to the next address of the tier's `endpoints` (to the same address on a new connection if the tier has one); 1 sends it once. A request that may have reached a store is not sent again by this key: a timeout after the connection was made, a connection reset or closed before the answer was complete, and any answer with a status. A body streamed from the client is not copied: it is sent again only if the connection was never made, so none of it was read |
| `server.header_timeout` | duration, `60s` (1ms to 1h) | how long a client has to send the head of a request, and so how long a connection may wait, idle, for its next request (S3 and OCI fronts); also how long the drain waits for a client to close a connection the server shut. Keep it above the time a client keeps an idle connection in its pool: a client that reuses a connection idle for longer finds it closed (see "A reused connection is closed" in the troubleshooting page) |
| `server.listen_backlog` | count, 1024 (1 to 65535) | the length of the queue of connections the system keeps for a listening socket that is not yet accepted from; the system may cut it to its own limit (`net.core.somaxconn` on Linux) |
| `server.accept_pause` | duration, `100ms` (1ms to 1m) | how long an accept loop (both fronts and the hand-off socket) waits after an accept that failed, so that a listener that keeps failing is not asked again at once |
| `server.door_grace` | duration, `3s` (1ms to 1m) | the longest the closing door of a draining front takes connections whose handshake is still in flight, and how long a new connection has to send its first request after the settle |
| `server.door_look` | duration, `10ms`, or `door_grace` if that is shorter (1ms to 10s, not over `door_grace`) | how far apart the two looks are that must both find no handshake in flight before the door closes |
| `server.put_pieces_queued` | count, 4 (1 to 4096) | how many pieces of a streamed put's body wait for the backend to take them; with the piece in hand and the one the backend has, all a put holds between the client and the backend |
| `server.oci_handshake_timeout` | duration, `10s` (1ms to 1h) | how long a client has to finish the TLS handshake with the OCI front before the connection is closed to free its slot |
| `server.max_connections` | count, 8192 (1 to 1000000) | the most connections of the S3 front open at once. At the bound the front accepts no more until one closes, so a new client waits in the listening socket's queue (`server.listen_backlog`), as for a busy process; nothing is refused. An idle connection holds some tens of KiB, so the default holds a few hundred MiB of them; keep it above the connections the clients of the node pool together. On `/metricz`, `tierstore_resource_held{resource="front_connections"}` is the connections open now (those of the OCI front included) and `tierstore_resource_budget{resource="front_connections"}` the bounds of the fronts together |
| `server.max_concurrent_reads` | count, 512 (1 to 1000000) | the most GETs of objects whose answers the S3 front streams at once. Each holds up to two chunks of its read until its answer is over: on a cache node two of `local_cache.fill_chunk` (8 MiB), so the default holds at most 8 GiB there. A GET over it is answered 503 `SlowDown` with `Retry-After: 1` before the object is opened, and counted in `tierstore_resource_refusals_total{resource="concurrent_read_bytes"}`. A HEAD takes none. On `/metricz`, `tierstore_resource_held{resource="concurrent_read_bytes"}` is the reads held now and `tierstore_resource_budget{resource="concurrent_read_bytes"}` this value, both in bytes (each read counts 16 MiB) |
| `server.max_blocking_threads` | count, 64 (16 to 4096) | the most blocking threads the process runs at once, where tokio's default is 512: the threads that read, write, hash and sync files for the requests, the fills and the cache's loops. A blocking call first takes a slot of one of two lanes: half the threads for a call that does its own work and waits for nothing else, a quarter for a call that waits for other work of the process while it holds its thread (a fill or a lookup of the NFS frontend, which waits for the cache; a write of a `dir` tier, which waits for the lock of its entry); the last quarter is for the calls `tokio::fs` makes and for a few calls made once at a start or a hand-over. A call past the slots of its lane waits for one, holding no thread, as long as its request, fill or loop waits: none is refused. 64 is the 32 reads and writes at once that keep an NVMe drive's queue as deep as it needs to give its full rate, with as many again for the other lanes; a process with more threads holds more idle memory (each thread may keep a malloc arena of its own). On `/metricz`, `tierstore_blocking_threads` is the blocking threads that run now and `tierstore_blocking_threads_limit` this value, and `tierstore_blocking_calls_running`, `tierstore_blocking_calls_waiting` and `tierstore_blocking_calls_limit` say the calls of each lane ([metrics](metrics.md#the-blocking-calls-of-the-process)) |
| `server.s3_chunks_waiting` | count, 1 (1 to 1024) | how many chunks of a part wait for the request to an `s3` tier that sends them |
| `server.dir_copy_chunk` | bytes, 1 MiB (1 to 1 GiB) | the size of the pieces in which a `dir` tier joins the parts of a multipart upload |
| `server.dir_read_chunk` | bytes, 64 KiB (1 to 1 GiB) | the size of the chunks in which a `dir` tier gives a streamed read |
| `server.s3_single_put_max` | size, `5GiB` (1MiB to 5GiB) | the longest object of known length that an `s3` tier (both tiers, or the upstream of a cache) is written with one PUT, whose body is streamed and never held whole; a longer one, and a body of unknown length, is a multipart upload. 5GiB is the most S3 takes in one PUT. Lower it for a store or a proxy that takes a long PUT worse than several short ones |
| `server.s3_part_bytes` | size, `16MiB` (5MiB to 1GiB) | the size of a part of a multipart upload to an `s3` tier. One part is held in memory while it is sent, so a write holds this much; an object too large for 10,000 parts of this size gets larger parts |
| `server.drain_lb_wait` | duration, `10s` (`1s` on macOS) | on SIGTERM, the settle: how long `/readyz` says 503 while the server goes on accepting and serving, so that a load balancer sees it. On a loopback service there is none to wait for, which is why the macOS default is shorter. Given too as `--drain-lb-wait` (a flag of the releases before, still taken), a start that gets both is refused with status 2 |
| `server.drain_deadline` | duration, `15m` (`60s` on macOS) | then how long it waits for requests in flight and for the connections it closes (a lingering close, see [operations](operations.md#drain-and-restart)). Given too as `--drain-deadline`; both is refused as for `server.drain_lb_wait`. The unit's stop timeout is above the sum of the two (see [install](install.md)); if you raise either, raise it too |
| `server.handoff_socket` | path, none | The control socket of the hand-off of the listening sockets (see [Live update by hand-off of the sockets](operations.md#live-update-by-hand-off-of-the-sockets)): an absolute path of at most 103 bytes, in a directory only the node's user may write, and not `hot_store.lock_file`. With it a start takes the sockets of the instance that answers there, or binds its own where none answers, and then answers there itself. Left out, it is `handoff.sock` in the service's state directory when the service manager made one (systemd sets `STATE_DIRECTORY` for a unit with `StateDirectory=`, as hostkeeper's package has: `/var/lib/tierstore/handoff.sock`), and a process with no state directory binds its own sockets and makes no control socket. The default is held to the checks below as a named path is. Every shape reads it. On a node with `[local_cache]` it must not be inside `local_cache.path` (refused, exit 2), and for a cache node `local_cache.path` must then be an absolute path, so that the two can be compared (refused, exit 2) |
| `server.handoff_wait` | duration, `10s` (1ms to 1h) | how long a start waits for the instance that answers on `server.handoff_socket` to hand its sockets over, from the connection to the end of the hand-off; a start that is not answered in that time fails (exit 1) and binds nothing. Refused without `server.handoff_socket` |

## `[hot_store]` and `[cold_store]`

Both tables have `kind` and the keys it needs. `kind` is `memory` (no other key), `dir` (needs `path`) or `s3` (needs `bucket`, `endpoint` or `endpoints`, and `credentials_file` or a `credential_source`; `region` is optional). A key the kind does not take is refused.

| Key | Type, default | What |
|---|---|---|
| `hot_store.kind`, `hot_store.path`, `hot_store.bucket` | required | the hot tier |
| `cold_store.kind`, `cold_store.path`, `cold_store.bucket` | required | the cold tier. Multipart uploads go to it when the hot tier is full, and it is where the reconciler copies them, so it must do them (all three kinds do) |
| `hot_store.endpoint` | `http://host[:port]` or `https://host[:port]`; for `s3`, this or `endpoints`, not both | the hot tier's store. No path. An `https` store's certificate is verified against the system's CA certificates |
| `hot_store.endpoints` | list of `http://host[:port]` or `https://host[:port]`, at least one, none twice; for `s3`, this or `endpoint`, not both | the hot tier's store reached through several addresses: each request goes to the next address in turn (one counter for the tier, not one for each connection), signed for the `Host` it goes to, and each address keeps its own connections. The addresses must be one store: any of them has to serve any request, a multipart upload's parts and its completion included. A request whose connection to its address cannot be made goes to the next address (`server.s3_endpoint_attempts`), and any other failure fails as it does with one address; the caller's retry goes to the next. There is no marking of a down address. A list of one is the same as `endpoint`. The marks bucket of the hot tier uses the same addresses |
| `hot_store.region` | string, `us-east-1` | the signing region of the hot tier's store |
| `hot_store.credentials_file` | path; for `s3`, required unless `hot_store.credential_source` names a source | the key file of the hot tier's store |
| `hot_store.credential_source` | `file` (the default), `auto`, `environment`, `profile`, `web-identity`, `container` or `instance-metadata`; `s3` only | where the hot tier's credentials come from: the key of `hot_store.credentials_file`, or AWS credentials found as the AWS SDKs find them (see [AWS credentials](configuration.md#aws-credentials)). A source takes no `credentials_file` |
| `hot_store.credential_profile` | string, the profile `AWS_PROFILE` names, or `default`; with `credential_source` `profile` or `auto` only | the profile of the shared AWS config and credentials files to use |
| `cold_store.endpoint` | `http://host[:port]` or `https://host[:port]`; for `s3`, this or `endpoints`, not both | the cold tier's store |
| `cold_store.endpoints` | list of `http://host[:port]` or `https://host[:port]`, as `hot_store.endpoints`; for `s3`, this or `endpoint`, not both | the cold tier's store reached through several addresses, in turn, as `hot_store.endpoints`. On a cache node this is the upstream of the cache |
| `cold_store.region` | string, `us-east-1` | the signing region of the cold tier's store |
| `cold_store.credentials_file` | path; for `s3`, required unless `cold_store.credential_source` names a source | the key file of the cold tier's store |
| `cold_store.credential_source` | as `hot_store.credential_source` | where the cold tier's credentials come from |
| `cold_store.credential_profile` | as `hot_store.credential_profile` | the profile of the shared AWS files for the cold tier |
| `hot_store.conditional_delete` | boolean; `false` for `s3`, `true` for `memory` and `dir` | whether a conditional delete of the hot tier is sent as a DELETE with `If-Match` (`true`) or as a read of the tag before a plain DELETE (`false`). Set it `true` for a store that enforces `If-Match` on a DELETE, such as Amazon S3. `false` is refused for `memory` and `dir`, which delete conditionally in one atomic step. For the hot tier set `true` over `s3`, the start checks once that the store refuses a DELETE with a wrong `If-Match`, and is refused (status 2) if it does not; the setting is needed for the one-wave plain put (the object and its marker sent together); see [operations](operations.md#conditional-delete) |
| `cold_store.conditional_delete` | boolean; as for the hot tier | the same, for the cold tier |

Only `[hot_store]` has these, since only a process with a hot tier has them:

| Key | Type, default | What |
|---|---|---|
| `hot_store.marks_bucket` | string, `<hot_store.bucket>-marks`; `s3` only | the bucket of the hot tier's store that holds the markers of the put-without-lock design (one object per key, named by the key). A proxy reads it only when the format object is unreadable so far or says `drain`, `drained`, `active-marks` or a phase this release does not know: on a hot miss, one `GET` of the key's marker beside the cold read, and in a listing, a page of marker names beside the hot page. Under `active-marks` it also writes and deletes the markers of its puts and deletes, so the credentials need write and delete access there before the phase is activated. While the format object says `active` (the entry protocol) or is missing, it makes no request to the bucket, which then need not exist and the hot tier's credentials need no access to it. Before the format leaves `active` the bucket must exist and the credentials must read and list it, or a read of a key only the cold tier has is answered 503. The start opens the second handle on it and refuses a name that is empty or is `hot_store.bucket`. A `dir` hot tier keeps its markers in the directory of its `path` with `-marks` added, and a `memory` one in a map of its own, so the key is refused for them; a `dir` hot tier has no handle yet, so reads no marker. The bucket is made by the operator, and the verbs of [Rolling out the markers](operations.md#rolling-out-the-markers-and-going-back) name it with `--marks-bucket` (the same name, or `<hot bucket>-marks`): `--activate-marks` records it in the format object, and a proxy whose name differs from the recorded one answers writes 503. Not for `[cold_store]` |
| `hot_store.budget` | size, required | the bytes the hot tier is meant to hold. The water marks are shares of it |
| `hot_store.high_water` | percent, 80 | above this share of the budget, eviction begins |
| `hot_store.low_water` | percent, 70 | eviction goes on down to this share |
| `hot_store.critical` | percent, 95 | above this share a read of a cold object is not copied back (a put is not slowed; it goes to the cold tier only when the hot tier is full) |
| `hot_store.copy_parallel` | count, 16 | the most objects the reconciler copies at once |
| `hot_store.lease_ttl` | duration, `30s` | how long the lease object must stand unchanged, on another reconciler's own monotonic clock, before it takes the lease over; the holder renews every `lease_renew` (a third of it unless that is set) |
| `hot_store.lock_file` | absolute path, none | The lock file of the node: the reconciler works only while this process holds an exclusive lock on it. A process that finds the lock held serves reads and writes through its own proxy and tries the lock again every `hot_store.lock_retry` (one second unless that is set); the system frees it when the holder exits or crashes. If the file is replaced, the holder stops its reconciler and waits for the lock on the new file. Give every process of one node the same path, on a local file system, in a directory that nothing removes (`/var/lib/tierstore/`, not a directory under `/run`). The start refuses a path that is not absolute, one that names no file, and one that cannot be opened or is on a network file system. Without it the reconciler works as soon as the process starts |
| `hot_store.lease_renew` | duration, a third of `lease_ttl` (1ms to 1h, below `lease_ttl`) | how often the holder renews the lease, on a timer of its own that runs while a step works. With `lease_margin` it must not be longer than `lease_ttl`; left out, it is a third of `lease_ttl` |
| `hot_store.lease_margin` | duration, a third of `lease_ttl` (0ms to 1h, below `lease_ttl`) | how much of `lease_ttl` the holder keeps in hand: it counts its lease as held until `lease_ttl` less this after its last renewal, and a step that starts with less than this left renews first, and starts no copy to the cold tier or delete with less than this left. Left out, it is a third of `lease_ttl` |
| `hot_store.idle_min` | duration, `1s` (1ms to 1h) | the wait of the reconciler's loop after a round that did nothing, the first time; it is also the wait while a live owner holds an entry. A round that changed something is followed by the next at once |
| `hot_store.idle_max` | duration, `10s` (1ms to 1h, not below `idle_min`) | the longest wait of the loop while nothing is to do; the wait doubles from `idle_min` to it. Keep it below `lease_ttl` less `lease_margin`, or a quiet holder lets its lease run down between rounds and renews it at the next |
| `hot_store.listing_page_size` | count, 100 (1 to 100000) | the objects asked for in one page of a listing of the entries, of the hot tier (the stray sweep and the usage scan) and of the open uploads of the cold tier by the reconciler. It replaces the retired `journal_page_size`, which is still accepted and ignored |
| `hot_store.stop_wait` | duration, `5s` (1ms to 1h) | the longest the reconciler waits, once the process is halted, for its lease to be given up; a hot tier that does not answer does not keep the process from leaving, and the lease then runs out by itself |
| `hot_store.lock_retry` | duration, `1s` (1ms to 1h) | how often a process that finds the `lock_file` held by another process tries the lock again |
| `hot_store.first_beat_poll` | duration, `1ms` (1ms to 1h) | how often the start looks at whether the proxy's first heartbeat was acknowledged, for at most one `heartbeat` period |
| `hot_store.usage_stale_after` | duration, `2m` | how old the published usage may be before `/usagez` says 503; longer than the lease |
| `hot_store.usage_refresh` | duration, `1s` (1ms to 1h) | how long the usage object that was read is used before it is read again, and how long the hot tier is taken to be full after it said so |
| `hot_store.compare_range` | size, `1MiB` (4KiB to 1GiB) | the most bytes of an object that one read of the reconciler's comparison of the two tiers holds |
| `hot_store.listing_heads` | count | no longer read: the key is still accepted, so a file that sets it loads, and it changes nothing (and the start says nothing of it) |
| `hot_store.abandoned_upload_after` | duration, `0s` (0s to 8760h) | how long a multipart upload may stand open in the hot tier before the reconciler's stray sweep (at takeover and daily) aborts it, by the start time the tier gives. The default `0s` aborts none: as in S3, an incomplete upload is kept, and its parts hold hot-tier space, until its client aborts it. Set it, for example `"168h"`, to opt in, as an S3 bucket owner does with an `AbortIncompleteMultipartUpload` lifecycle rule. Uploads are made in the hot tier when it has room (see [Multipart uploads](operations.md#multipart-uploads)) |
| `hot_store.upload_listing_calls` | count, 100 (1 to 100000) | the most calls to one tier that one listing of open uploads makes to fill a page that the filter of reserved keys cut short |
| `hot_store.retry_min` | duration, `1s` (1ms to 1h) | the delay before the reconciler tries again an entry whose item failed once; it doubles for each failure after the first |
| `hot_store.retry_max` | duration, `60s` (1ms to 1h) | the longest delay of a failing item; not below `retry_min` |
| `hot_store.stray_grace` | duration, `10m` (1ms to 8760h) | how old a hot object with no entry and no cold object must be before the stray sweep adopts it |
| `hot_store.stray_interval` | duration, `24h` (1ms to 8760h) | how often the stray sweep runs again after the one at takeover |
| `hot_store.stray_rate` | count, 100 (1 to 1000000) | the most cold lookups a second of the stray sweep |
| `hot_store.copy_back_ttl` | duration, `10m` (1ms to 8760h) | how long a requested copy-back may wait before it is dropped without a copy |
| `hot_store.copy_back_max` | count, 1000 (1 to 1000000) | the most copy-backs copied at a time; the rest are dropped without a copy |
| `hot_store.usage_interval` | duration, `10s` (1ms to 1h) | how often the reconciler publishes the usage figure to `_tiering/usage` |
| `hot_store.usage_scan_interval` | duration, `24h` (1ms to 8760h) | how often the hot tier is listed to measure its usage and pick the objects to evict, after the listing at takeover |
| `hot_store.scan_pages` | count, 100 (1 to 100000) | the most pages of that listing read in one step of the reconciler |
| `hot_store.candidate_limit` | count, 10000 (1 to 10000000) | the most eviction candidates kept from one listing, the oldest |
| `hot_store.tag_record_limit` | count, 100000 (1 to 100000000) | the most keys whose copy tags are remembered, so that the eviction can skip the compare |
| `hot_store.proxy_usage_stale_after` | duration, `30s` (1ms to 1h) | how long a proxy lets the usage object stand unchanged before it ignores it; longer than `usage_interval`. Not `usage_stale_after`, which is the limit of `/usagez` |
| `hot_store.format_refresh` | duration, `5s` (1ms to 1h) | how long a proxy uses the format object it read: a running proxy reads it in the background every half of this, never on a request's path, so a pause reaches a proxy that writes within it |
| `hot_store.entry_rounds` | count, 3 (1 to 100) | how many times a put or a delete looks again at an entry that vanished between its create and its read, before it answers 503 |
| `hot_store.delete_wait` | duration, `30s` (1ms to 1h) | the most time a delete waits for the reconciler to release an entry, as the sum of its sleeps; keep it under the S3 request timeout of the clients |
| `hot_store.delete_poll_min` | duration, `1s` (1ms to 1h) | the first sleep of that wait; each sleep after it is twice the one before; not above `delete_poll_max` or `delete_wait` |
| `hot_store.delete_poll_max` | duration, `10s` (1ms to 1h) | the longest sleep of that wait |
| `hot_store.held_ttl` | duration, `1h` (1ms to 8760h) | how long a held put or delete of a proxy that is still beating may stand unchanged before the reconciler reaps it, as it does at once for one whose proxy has departed, and at its next step for one whose proxy has restarted and no longer names the process that made the entry (the entry names that process's boot; the restarted proxy keeps naming the earlier boot in its registration for `hot_store.departure` of its heartbeats, in case that process is still draining beside it). A proxy that could not hand an entry over in any of its `step_attempts` tries (the hot tier failed its write each time) leaves it held, and every put and delete of that key answers 503 until it is reaped. Counted on the reconciler's own clock from the first step that sees the entry, and again from the start if the entry is written again. When set, it must be longer than `lease_ttl` and `departure`. A put that is still running when its entry is reaped is not acknowledged (its landing finds the entry changed and answers 503), so keep it above the longest put: a body at the rate floor of `put_min_bytes_per_sec` can take hours |
| `hot_store.emergency_cold_landing` | boolean, `false` | whether a plain put that the hot tier refuses with `Full` before it took a byte is written to the cold tier under a lock on the key's marker (the hot object, if there is one, is deleted and the put is acknowledged after that), and not answered 503. Only the format `active-marks` of the put-without-lock design has it, and this release does not write that format, so the key changes nothing yet. Off, because a landing is not ordered against a put of the same key that reached the hot tier (the residual R6' of the design: such a put can be acknowledged and then lose its object, or a reader can see the landed version, the put's, and the landed one again). Not for `[cold_store]` |
| `hot_store.step_attempts` | count, 4 (1 to 100) | the most tries of the last step of a put or a delete, the first included: the landing of a put (the replace that acknowledges it), the hand-over of a delete, and the removal of an entry. A try that the hot tier fails without a definite answer (unavailable, or an error that does not say whether it was done) is made again after a sleep, and a step that the hot tier refuses is not. Before each repeat of a replace the entry is read: if it carries the replace's own nonce the replace landed and is not sent again, and a put is acknowledged only for a replace that is known to have landed. 1 is no retry: a step that fails once leaves its entry held until `held_ttl` |
| `hot_store.step_retry_min` | duration, `100ms` (1ms to 1h) | the sleep before the second try of that step; each sleep after it is twice the one before; not above `step_retry_max`. No try starts once the proxy's registration no longer allows a call to start |
| `hot_store.step_retry_max` | duration, `2s` (1ms to 1h) | the longest sleep between two tries of that step |
| `hot_store.read_window` | duration, `5s` (1ms to 1h) | the longest a read that missed the hot tier may take between the start of its read of the key's marker and cold read and the end of the later one, and, when a round of a listing has a key only the cold tier lists, the longest its cold page and the marker reads that go with it (the marker names read beside it, more marker names, the markers of keys only the cold tier lists) may take from the start of that page, before the round is read again; below `tombstone_hold`. Not used while the format object says `active` |
| `hot_store.read_retries` | count, 3 (1 to 100) | how many times such a read is made again before it is answered 503 |
| `hot_store.list_marker_pages` | count, 4 (1 to 100) | how many more pages of marker names one round of a listing reads to reach the last key it merged; a round that does not reach it keeps the keys the names reach and the listing goes on from there |
| `hot_store.want_retry` | duration, `60s` (1ms to 8760h) | how long a proxy waits before it asks again for the copy-back of a key it read from the cold tier. Used only in the phase `active-marks` |
| `hot_store.want_recent_limit` | count, 100000 (1 to 100000000) | the most keys a proxy remembers it asked a copy-back of; when the memory is full of asks still within `want_retry`, a read asks for none |
| `hot_store.copy_back_max_bytes` | size, `64MiB` (1B to 1TiB) | the largest object a whole read asks to have copied back into the hot tier, and the largest the leader copies back (a larger one is dropped, the lock of its key being held for the whole stream) |
| `hot_store.create_head_min_bytes` | size, `64MiB` (0B to 1TiB) | over a hot tier of stubs (one set `conditional_delete = true` that keeps write tokens), a create-only put sends no request before its object and its marker: the hot store refuses the write of a key held in either tier. A put whose body is longer than this sends one hot HEAD first, so that a large body of a key that exists is not sent in full before the store refuses it at its end; a put whose length is not known (a chunked body, the completion of an upload) sends none. Over any other hot tier a create-only put reads both tiers and the marker first, and this key does nothing |
| `hot_store.stable_etags` | boolean, `false` | whether the `ETag` a client is shown is the object's write token, in whichever tier holds it, and a put with `If-Match` is judged on it. Only over a hot tier of stubs (one set `conditional_delete = true` that keeps write tokens) and a cold tier that keeps write tokens (`memory`, `s3:<bucket>`), under the format `active-marks`: there every plain put writes its object with a token, the leader copies the token with the cold copy, and the stub an eviction leaves keeps the token of the object, so the token names one version of the object in both tiers. With it on, the answer to a put, a HEAD and a GET shows the token (32 hex digits, which has the form of an MD5 and is not one; the proxy no longer says its tags are MD5s, so a local cache in front of it checks no body against its `ETag`), and a put with `If-Match` is answered 404 for a key no tier holds, 412 for another token, 409 `ConditionalRequestConflict` when the key changed while the put waited for its lock (a plain put that lands meanwhile wins), and 200 with the new object's token otherwise. An object written without a token (the completion of a multipart upload) shows the tag of its tier, and a listing shows the tag of the tier for every object (an S3 listing carries no metadata). The completion of a multipart upload with `If-Match` stays 501. Off, or over any other pair of tiers, the `ETag` is the tag of the tier that holds the object, which changes when the object moves, and `If-Match` is 501 `NotImplemented`. Off by default, because it changes the `ETag` a client sees: a client that compares an `ETag` with the MD5 of the body it sent would see a mismatch. Not for `[cold_store]` |
| `hot_store.copy_concurrency` | count, 128 (1 to 100000) | how many keys the leader copies to the cold tier at once, once the store runs on markers (`put-without-lock.md`, 5.9). Nothing reads it before the activation |
| `hot_store.marks_page` | count, 1000 (1 to 100000) | how many markers one listing page of the marks bucket holds when the leader looks for markers to work |
| `hot_store.orphan_after` | duration, `2m` (1ms to 8760h) | how long a marker that says a put is in flight, with no hot object behind it, must have stood unchanged on the leader's clock before the leader clears it; more than the `reassert_after` of the puts (30 s), or a put that streams its body for longer would lose its marker |
| `hot_store.tombstone_hold` | duration, `2m` (1ms to 8760h) | how long the leader keeps the marker of a deleted key after it deleted or overwrote the cold object, so that a reader that began before cannot be served the old cold copy; not below `lease_ttl` plus `lease_margin` |
| `hot_store.lock_lease` | duration, `2m` (1ms to 8760h) | how long a lock may stand unchanged on the leader's clock before the leader reaps it though its holder is alive; not below 120 s (twice the refresh of a lock, 30 s, plus the 60 s a queued delete may still land) |
| `hot_store.evict_min_age` | duration, `10m` (1ms to 8760h) | how old the cold copy of a hot object must be, counted on the leader's clock from the cold write it made (a leader that did not see the copy made counts from its takeover), before the leader evicts the hot object once the store runs on markers (`put-without-lock.md`, 5.10); a key skipped for it is offered again at the listing the eviction then asks for in this time |
| `hot_store.heartbeat` | duration, `10s` | how often a proxy rewrites its registration `_tiering/proxies/<proxy id>` in the hot tier, and the longest one such call may take. The puts and deletes made on entries depend on it through `departure` |
| `hot_store.departure` | duration, `60s` | the time a proxy that is not heard of stays live, less the margin: `Proxy::is_live` is true until the last acknowledged beat plus `departure` less `deadline_margin`. The puts and deletes made on entries read it: one is refused with 503 while the proxy is not live, and a destroying call starts only if the margin is left. |
| `hot_store.deadline_margin` | duration, `10s` | the time taken off `departure` for `is_live`, and the time `Bounded` must find left before it sends a destroying call, which it also cuts at that time. The puts and deletes made on entries use `Bounded` |

The water marks are percents from 1 to 100. The start refuses `low_water` at or above `high_water`, `high_water` above `critical`, and a `usage_stale_after` at or below `lease_ttl`. It refuses a `tombstone_hold` below `lease_ttl` plus `lease_margin` and a `lock_lease` below 120 s. It refuses `retry_max` below `retry_min`, `step_retry_max` below `step_retry_min`, `delete_poll_max` or `delete_wait` below `delete_poll_min`, a `proxy_usage_stale_after` at or below `usage_interval`, a `held_ttl` that is set at or below `lease_ttl` or `departure`, and a value outside the range of its key, naming the key. It also refuses a `heartbeat` or a `deadline_margin` of zero, a `departure` under six times `heartbeat`, a `deadline_margin` over a quarter of `departure`, naming the values.

## AWS credentials

An `s3` tier in an AWS account signs with the credentials of an IAM role, found as the AWS SDKs find them, when its `credential_source` names a source. Each source reads the variables AWS defines for it, from the environment of the process (the service unit's `Environment=`, or what ECS, EKS or the host sets), and nothing else of the environment is read:

| `credential_source` | What it reads |
|---|---|
| `environment` | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and, for temporary keys, `AWS_SESSION_TOKEN` |
| `profile` | the profile `credential_profile` names (or `AWS_PROFILE`, or `default`) of the shared credentials file `AWS_SHARED_CREDENTIALS_FILE` and the shared config file `AWS_CONFIG_FILE` (one of the two is enough; `~/.aws` is not looked in, since `HOME` is not read and the service has no home to read): `aws_access_key_id` and `aws_secret_access_key` (and `aws_session_token`), or `role_arn` with `web_identity_token_file` (and `role_session_name`). A profile that takes its role with `source_profile` or `credential_source`, `credential_process`, and IAM Identity Center (`sso_session`, `sso_start_url`) are refused by name |
| `web-identity` | the token of `AWS_WEB_IDENTITY_TOKEN_FILE`, exchanged with STS `AssumeRoleWithWebIdentity` for the credentials of the role `AWS_ROLE_ARN` (session `AWS_ROLE_SESSION_NAME`), as EKS sets it up for a service account with an IAM role. STS is asked at `AWS_ENDPOINT_URL_STS`, or at the regional endpoint of `AWS_REGION`, `AWS_DEFAULT_REGION` or the tier's `region`. The token file is read again at each exchange |
| `container` | the credentials endpoint of an ECS task (`AWS_CONTAINER_CREDENTIALS_RELATIVE_URI`) or of EKS Pod Identity (`AWS_CONTAINER_CREDENTIALS_FULL_URI`, `https`, or `http` to a loopback address or the agent's), with the token of `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE` (read again at each fetch) or `AWS_CONTAINER_AUTHORIZATION_TOKEN` |
| `instance-metadata` | the role of the EC2 instance profile, from the instance metadata service with an IMDSv2 session token; there is no fall-back to IMDSv1. `AWS_EC2_METADATA_SERVICE_ENDPOINT` (or `AWS_EC2_METADATA_SERVICE_ENDPOINT_MODE=IPv6`) moves it, and `AWS_EC2_METADATA_DISABLED=true` turns it off. In a container on EC2 the instance's metadata hop limit must let the reply reach it (2 for a container with its own network) |
| `auto` | the first of the five above, in that order, that is set up |

`auto` passes over a source that is not set up (none of its variables is set, no file has the profile) and stops at one that is set up and fails, with that source's error, so a broken setup is never answered with another role. The instance metadata service can only be known to be there by asking it: when `auto` comes to it and it does not answer with credentials, the error says why each source was passed over. The source `auto` settles on is the one every renewal asks.

The credentials are fetched by the first request to the tier (a storage node's start reads the format object of its hot tier, so for the hot tier that is at start), not when the file is loaded. Temporary credentials (all but static keys) are kept until 5 minutes before they expire (half their lifetime, for credentials that last under 10 minutes), and the next request then fetches new ones; one fetch serves all the requests waiting on it. A fetch that fails while the credentials kept have more than a minute left is logged as a warning, the kept ones go on signing, and the next fetch is tried 10 seconds later; while a renewal is in flight, requests sign with the kept ones and do not wait for it. A fetch that fails with no credentials that may sign is not tried again for 10 seconds: the requests in between fail with its error. A request is never signed with credentials that have a minute or less left: it fails instead, and the client is answered 503. The session token is sent with each request, signed (`x-amz-security-token`).

The process logs which source gave credentials and when they expire, never a key, a secret, a session token or a token of a file; no message carries one.

## `[local_cache]`

The read cache of a cache node, or of a storage node that keeps it in front of its own proxy (a file with `[hot_store]` too). A cache node also serves its S3 port on 127.0.0.1 (see `[[interface]]`). A GET or HEAD of a key that a `[[policy]]` with `cache = true` holds is answered from the directory; on a miss, the upstream's answer is given to the client as it arrives and copied into the directory as it passes (a range is read alone, and its whole object filled after it); every other call to the front but GET and HEAD is refused 403, unless `write_through` is `true`.

| Key | Type, default | What |
|---|---|---|
| `local_cache.path` | path, required | the directory of the cache, made if it is not there; put it on the file system that the jobs' scratch is on. Its files are not synced to the disk; a file of another size than the one recorded for it is dropped and fetched again (see [the cache and a power cut](operations.md#the-cache-and-a-power-cut)) |
| `local_cache.layout` | string, `"digest-v1"` | the only layout: raw bytes, one file for each object |
| `local_cache.budget` | size, required | the bytes the cache is meant to hold. The marks are shares of it |
| `local_cache.high_water` | percent, 90 | above this share of the budget, a pass evicts |
| `local_cache.low_water` | percent, 75 | a pass evicts down to this share; below `high_water` |
| `local_cache.critical` | percent, 95 | above this share a fill is skipped; not below `high_water` |
| `local_cache.free_floor` | percent, 10 (0 to 99) | the share of the file system that is kept free: below it a pass evicts, even under the budget, and a fill that would leave less free (with the fills that are running) is skipped, once the `packs-v2/` entries no process has open could not make the room. The budget may not be above the size of the file system less this share |
| `local_cache.max_concurrent_fills` | count, 4 (1 to 64) | the most fills that run at once; a miss that finds them all running is served from the upstream and kept nowhere |
| `local_cache.max_concurrent_keeps` | count, 8 (1 to 64) | The most puts (create-only or plain) copied into the cache at once, apart from the fills; a put that finds them all running succeeds and is not kept. A process that does not hold the lock of the cache directory (see [operations](operations.md#the-cache-lock-and-read-only-mode)) keeps no put at all |
| `local_cache.read_buffers` | count, 128 (2 to 65536) | the buffers of 1 MiB the S3 front reads the cells of large objects (served from `packs-v2/`, under the `[cache]` table below) into, taken from a pool and used again, so their memory is at most this many MiB (128 MiB by default). A read holds two from its first cell to its end (the piece being sent and the next); a read that finds fewer free waits for them, as long as it takes, and is never refused or given a buffer of its own. A read holds its two while it waits for a cell that is not in the cache yet, and while a slow client takes its bytes, so reads of objects the cache holds can wait behind reads of objects it does not. On `/metricz`, `tierstore_cache_read_buffers_in_use` is the buffers held now and `tierstore_cache_read_buffer_waits_total` the reads that waited. The default holds 64 reads at once; a node that serves more large reads at once sets more |
| `local_cache.keep_wait` | duration, `0s` | The longest a put waits, once the upstream has the object, for its copy to land in the cache; `0s` does not wait: the put is answered when the upstream has answered. Past it the put is answered and the copy finishes in the background |
| `local_cache.keep_deadline` | duration, `60s` (above 0, not below `keep_wait`) | The longest a copy takes in all, from the upstream's acknowledgement; a copy not done by then is abandoned and its stage file removed |
| `local_cache.write_through` | boolean, `false` | `false`: the node refuses every write with 403. `true`: it takes the writes its keys may do and sends each to the upstream, which must then be read with a key that may write; the upstream is not tested at start. In a file with `[hot_store]` too it is `true` whether left out or given, and `false` is refused |
| `local_cache.upstream_level` | `"hot"` or `"cold"`, `"hot"` | the level of acknowledgement a write reaches once the upstream has it (see [the levels of acknowledgement of a write](configuration.md#the-levels-of-acknowledgement-of-a-write)): `"cold"` for an upstream that is the final store, such as an S3 bucket with no tier behind it; `"hot"` for one that may have a tier behind it, such as a storage node's tierstore. `"page"` and `"disk"` are refused, and so is `"cold"` in a file with `[hot_store]` too, whose cache's upstream is the node's own proxy |
| `local_cache.outbox` | table, none | `[local_cache.outbox]`, the outbox of a node that writes behind: `path`, an absolute directory that is not the cache directory, inside it or around it, and `budget`, a size above 0, both required, and `barrier_wait`, a duration above 0, `30s` when left out: the most a write at `hot`, `cold` or no level, and a flush with no `deadline_ms` of its own, waits for the writes of its order group that went behind before it (see [the levels of acknowledgement](configuration.md#the-levels-of-acknowledgement-of-a-write)), and the most a flush's `deadline_ms` may be; it needs `write_through = true`. Its bounds: `high_water`, the percent of `budget` past which a write behind goes through (1 to 100, 80 if left out), `max_records`, the records not yet copied past which a write behind goes through (at least 1, 1000000 if left out), and `max_age`, a duration above zero (`"60s"` if left out): past it since the oldest record not yet copied was written, a write behind goes through. A write of a key with a record not yet copied is written behind past a bound while the outbox is below `budget` and `max_records`, and refused with `503 SlowDown` and `Retry-After` at either, its message naming the key and the limit with its budget, held and needed (`outbox_records: budget 1000000, held 1000000 (1000000 in use), needed 1: ...`); at either, while the upstream refuses the copies, a write behind of any key is refused so too. A node refuses to start with a `budget` larger than the size of the outbox's file system, less the cache's `budget` when the cache is on the same file system (a node that takes the lock after waiting read-only opens no outbox then, and writes no key under an open prefix until it is started again). A node opens the outbox once its cache holds its lock (at start, or when it takes the lock after waiting read-only), and replays its directory if one is there; a node whose cache does not hold the lock writes no key under an open prefix (see [the outbox at a hand-over](operations.md#the-outbox-at-a-hand-over-and-going-back-to-a-release-without-it)). Its report (see [the report, and a node that is lost](operations.md#the-outboxs-report-and-a-node-that-is-lost)): `state_prefix`, a prefix of keys of the upstream that ends in `/` (it may not be empty), left out by default: with it the node generates its id (32 lowercase hexadecimal digits) into the file `node` of the outbox directory at its first start and reads it from there at every start after, and writes its report under `<state_prefix>nodes/<node id>/report/`; without it the node writes no report and has no id. The id is never set here: a `node` key is warned of as one this release does not know, and ignored; `report_interval`, a duration above 0, `10s` when left out: the most often the report is written, and so how far out of date it may be (it is written only when what it shows has changed); `earlier_max`, a count from 1 to 64, `8` when left out: the most earlier claimants a claim object of a claimable prefix lists (`docs/design/write-behind-ownership.md` 4.4), past which a claim is answered `409 EarlierFull`; and `report_keys`, a count from 1 to 1000000, `10000` when left out: the most keys the report names in each of its lists, the oldest records not copied and the records lost, and the most losses the node names (it counts the rest). The keys of the peer channel, by which a node reads a key another node has written and not yet copied (see [reads of keys not yet copied](operations.md#reads-of-keys-not-yet-copied)): `peer_listen`, a socket address (`"192.0.2.10:9100"`; port 0 lets the system pick one) on which the node serves the channel, left out by default, when the node serves none; `peer_key_file`, the path of a key file (an id and a secret, in the format of the node's other key files, readable by its owner alone), the same file on every node of a cluster, which signs and checks the channel; `peer_advertise`, a string `"host:port"`, the address the node writes as its own in the claim objects it makes, which is the address `peer_listen` is bound to when left out (so port 0 gives the real port), and may not be given with port 0 in `peer_listen`; `peer_read_wait`, a duration above zero, `1s` when left out: the most a read waits for the nodes it asks; and `claim_cache`, a duration above zero, `1s` when left out: how long a node keeps a claim object it has read for such a read. A node with a `peer_key_file` and no `peer_listen` asks the other nodes and serves none. A prefix is open to write-behind when a policy gives it `writers = "node"` (see [the policy keys](configuration.md#the-levels-of-acknowledgement-of-a-write)); without such a policy a write is sent to the upstream before it is answered whether the table is there or not |
| `local_cache.volume` | table, none | `[local_cache.volume]`, the file system the cache directory is on, which the unit `tierstore-cache-volume.service` of the deb and rpm packages makes or takes, as root, before an instance starts (`tierstore cache-volume --config <file>`, see `packaging/README.md`, "The cache volume"); the server itself only checks the table. `mount`, required: an absolute path with no `.` or `..` in it and not `/`, the directory the volume is mounted at, which `local_cache.path` must be below (not the mount itself: its root stays root's, and the cache directory below it is made owned by `tierstore`, mode 0750, when it is not there). It has two forms. A mount the host makes itself (its partition, in the host's fstab): `mount` alone; the unit takes a mount of `xfs` or `ext4` there as it is, and fails when nothing is mounted. An image: `image`, an absolute path that is not the mount, inside it or around it, and `size`, a size above 0 that is a whole number of 4 KiB blocks, needed with `image` and refused without it: when nothing is mounted at `mount`, the unit makes the image, sparse, at `size` when it is not there and formats it with `mkfs.xfs` (only then), attaches it to a loop device with direct I/O on (with `losetup`) and mounts it at `mount` with `noatime`. An image is never resized, formatted again or deleted: one of another size fails the unit, and so the instance's start. A mount of another file system at `mount`, two file systems stacked there, a file system mounted between `mount` and the cache directory, and a cache directory owned by another account than `tierstore` fail it too, each named. A release before this one warns of the table as a key it does not know and ignores it |
| `local_cache.whole_fill_limit` | size, 64 MiB (1 byte to `budget`) | The most an object may be for a ranged read of it to fill the whole of it; of a larger object the range is kept with the 1 MiB cells it touches and the four after them, each byte fetched once. A fill reads 8 MiB at a time whatever the limit, so raising it does not raise the memory of the fills |
| `local_cache.pin_limit` | size, half the `budget` (0 to `budget`) | The most bytes of cached objects that the trees of the cache node's tree store may pin against eviction; a pin that would take the pinned bytes over it is refused and the object is kept by recency only. Pinned bytes stay charged to the budget. `0` refuses every pin |
| `local_cache.cache` | boolean, `true` | `false` is refused: leave `[local_cache]` out to run without a cache |
| `local_cache.scrub_rate` | rate, `"16MiB/s"` | a size and `/s`, such as `"50MiB/s"`: the rate at which the scrub re-reads cached objects and hashes them again; `"off"` or `"0B/s"` turns the scrub off (not in a release yet, see [limits](limits.md)) |
| `local_cache.scrub_min_round` | duration, `"1h"` | the least time between the starts of two scrub rounds, so a small cache is not read again and again; at least `scrub_tick` (`"1s"` unless that is set), or `"0s"` for none |
| `local_cache.pass_interval` | duration, `10s` (1ms to 1h) | how often the eviction pass runs |
| `local_cache.lock_interval` | duration, `1s` (1ms to 1h) | how often a cache that does not hold the lock of its directory tries it again, and one that holds it checks that the lock file is still the file at the path |
| `local_cache.scrub_tick` | duration, `1s` (1ms to 1h) | the time between two ticks of the scrub. `scrub_rate` stays a rate in bytes a second: each tick reads that rate times this, rounded up and at least a byte. `scrub_min_round` is counted in ticks, rounded up to a whole tick, and not below one |
| `local_cache.listing_calls` | count, 100 (1 to 1000000) | the most pages of the upstream that one listing reads to make up for the names it leaves out (the reserved ones); a listing that needs more is answered 503 |
| `local_cache.forget_limit` | count, 65536 (1 to 100000000) | the most keys a read-only cache remembers it deleted or replaced through the upstream; past it the cache is emptied when it takes the lock |
| `local_cache.fill_chunk` | size, `8MiB` (4KiB to 1GiB) | the bytes a fill reads from the upstream at a time; the memory of a fill, whatever `whole_fill_limit` is, except a fill of a range of a pack (a span of a tree's file, a group of a `Prepare`), which asks for up to four chunks at once and holds at most four. Also the most bytes of an S3 GET that missed that may wait for the disk while they are copied into the cache (a disk that falls behind drops the copy, never the read), and the largest piece such a read is given in |
| `local_cache.keep_queue_bytes` | size, `4MiB` (1B to 1GiB) | the most bytes of a put's body that may wait for the disk before its copy is dropped (counted as `slow`), so that the upstream never waits for the disk; the keeps that run at once hold at most `max_concurrent_keeps` times this |
| `local_cache.fill_socket` | any value, ignored | read and ignored, with a line on stderr: `tierstore: local_cache.fill_socket is ignored: no fill socket is served, the file system of an fs interface calls the cache in this process`. The node binds no fill socket: the file system of an `fs` interface calls the node's cache in the same process. The value is not checked and no `fill.sock` is made in the state directory |
| `local_cache.fill_socket_concurrency` | count, 16 (1 to 1024) | the most fills the file system asks of the cache that run at once, a pool of its own that `max_concurrent_fills` does not draw on; a request that finds them all running waits for one, up to `fill_socket_wait`. |
| `local_cache.fill_socket_wait` | duration, `60s` (1ms to 1h) | the longest a fill the file system asks of the cache waits for a permit of its pool before it is answered `busy`. |
| `local_cache.put_ingest` | path, none | the root of the put ingest of a cache node, a Mac's: the directory under which the jobs commit their objects into plain directories under `put_ingest_prefixes`, which the node stores and removes (see [operations](operations.md#the-put-ingest)). An absolute path, not the cache directory, inside it or around it; it needs `write_through = true` and an upstream key that may write. Left out, nothing is ingested. A storage node with a cache refuses it. |
| `local_cache.put_ingest_prefixes` | list of strings, `["cas/b/"]` | the key prefixes of the put ingest's directories: a directory under the root is a put directory when its path, with a `/` after it, is at or under one of them, at any depth up to 32 components, as `fs.put.prefixes` rules the Linux put directory; each prefix is names joined by `/` and ends in `/`, and none is under a prefix the proxy keeps for itself (`_tiering/`, `_entries/`, `_journal/`); the list is not empty. Left out, `cas/b/`, the one layout of the files written before the key. Refused without `put_ingest`, and by a storage node with a cache. |
| `local_cache.revalidate_after` | duration, unset (never; `0s` checks every hit) | how old a hit may be, counted from when its entry was filled or last checked, before it is checked against the upstream with one HEAD that compares the tag the entry was filled with and the size with the HEAD's (also over two tiers) and never reads the body. The same tag and size: the hit is served from the disk. Another tag or size, or no object: the entry is dropped and the read goes upstream as a miss (over two tiers, where a tier's tag is its own, an object that the other tier answers for since the fill may have another tag and is read once more). The HEAD fails: the cached copy is served, the failure is logged and counted, and the next hit asks again. An entry found on the disk at start is checked once by its first hit. It is the setting of every `[[policy]]` that has no `revalidate_after` of its own; an object named by its hash (`<prefix>l/<hex>` of `[content_addressed]`) is never checked, whatever either says. Unset, a hit never calls the upstream (not in a release yet, see [limits](limits.md)) |
| `local_cache.head_before_put` | boolean; left out: the upstream's | `true`: a create-only put asks the upstream for the key (one HEAD) before it reads the body (a plain put never does), so that an upstream which refuses a key it holds only after the whole body has arrived is not sent a large blob it has already; an object that is there is refused at once. `false`: the put goes to the upstream as it is, and its answer (with the tag of the object, where the upstream gives one) is the cache's version of the copy. Left out, only an upstream that refuses a key it holds after the whole body is asked: a proxy of two tiers in the process (under the entry protocol its hot tier takes the body before the refusal) is, an `s3` or `dir` upstream is not (S3 refuses by the put's own `If-None-Match: *`, which also decides between two puts of one key). A proxy of two tiers whose format is `active-marks` is not asked: it refuses a key it holds before it reads the body, or, over a hot tier of stubs, by the hot store's own refusal of the write, which it precedes with a HEAD of its own for a body above `hot_store.create_head_min_bytes`; the put then costs the upstream its own requests and nothing more. Set it to `true` where the `s3` upstream is the front of a tierstore proxy under the entry protocol, and to `true` over a proxy whose format is `active-marks` to keep the HEAD for every body |

A file of the `[local_cache]` table written for an earlier release that still sets `prefetch_concurrency`, `prefetch_queue`, `prefetch_queue_ttl`, `hydrate_max_trees`, `hydrate_max_blobs`, `hydrate_max_bytes`, `hold_max` or `hold_max_count` loads: these keys went with the hydrate and release calls, the holds and the prefetch queue, which were removed, and each is answered by the warning of [the keys this release does not know](configuration.md#keys-this-release-does-not-know) and ignored.

The upstream is `[cold_store]`, with any `kind`. In place of `endpoint` it may have a list `endpoints`, whose addresses the upstream requests go to in turn. With `write_through = true` the node takes create-only puts, plain puts, presigned puts, multipart uploads and deletes, and sends each to the upstream before it answers; the keys' roles apply as on a storage node, and a put that replaces on a tag (`If-Match`) and a copy are still refused. A plain `PUT` (no `If-None-Match`) is sent to the upstream as a plain put, with no HEAD before it, and replaces the object where the upstream replaces: a proxy whose format is `active-marks`, an S3 bucket or a directory (`kind = "dir"`); a proxy on the entry protocol creates only, and refuses a key it holds with 412, as it does for any plain put. A put under a `cache = true` prefix, create-only or plain, is also kept on the node: the copy is finished after the put is answered (or within `keep_wait`, if that is set), and a read that comes before it is served from the upstream, the reads after it are local hits; a plain put forgets the node's older copy of the key, also when the upstream refuses it, and keeps the new one under the tag the upstream answered. A copy that cannot be kept never fails the put; two puts of one key that run at once on the node, one of them plain, keep no copy, and the next read fills it. A cache node leaves out `skip_checks` and the reconciler's keys and `server.backend_check_wait`. It may have an `oci` interface (an `[[interface]]` with `type = "oci"`): the registry front then reads through the cache, and the start refuses the file unless a `[[policy]]` with `cache = true` covers the blobs, the keys under `blobs/sha256/` below `params.prefix`.

## `[cache]`

The new cache of a cache node (`docs/design/fetch-cache-serve.md` of the repository, sections 7 to 9 and 13): the S3 front's GETs of large objects (larger than `local_cache.whole_fill_limit`) that miss in `local_cache.path` are served from `packs-v2/`, filled cell by cell (1 MiB) by the fetch engine, and never kept whole in `obj/`. Smaller objects, HEADs, writes and every other read are served as before. The mount provider's reads of a tree's L2 sidecar and list are never the fetch engine's, whatever their size: they are read whole through `obj/` (a GET that misses, copied as it passes; a hit after it), so a preparation shares none of the read buffers or queues of the S3 front's large reads.

Every cache node whose cold store is of kind `s3` has this read path, with the table or without it (the default is not in a release yet; 0.3.225 and the releases after it up to this one build it only from the table):

- **Without the table**, `packs-v2/` is made in `local_cache.path`, and `local_cache.budget` is the one budget of the local cache and `packs-v2/` together: the local cache keeps to its water marks of it as before, and the eviction of `packs-v2/` keeps it to what the local cache leaves of that budget, at each pass. A mount whose holds need more of the budget than the local cache leaves has the local cache give back what they lack, at once, from its least recently used objects that nothing holds (no tree pins them and no other name links their file), and the budget of `packs-v2/` follows; a mount whose holds fit already asks nothing of it (no call on the blocking pool), one that lacks room waits for the give-back (a call on the blocking pool, which may wait for a pass of the local cache), the local cache gives back nothing when all it holds would not make them fit, and a mount it cannot make room for is refused, or waits, as before. Nothing is halved for the files of `obj/`, which are the local cache's own. The start and `--check-config` check that `packs-v2/` can be made there (naming `local_cache.path`), and do not judge the budget a second time: the local cache's start judges `local_cache.budget` against the file system.
- **With the table**, its two keys below say where `packs-v2/` is and what it may hold, a budget of its own beside `local_cache.budget`.

A cache node over a cold store of another kind (`dir`, `memory`) without the table serves every read as before. The releases before 0.3.225 refuse a file that has the table (status 2, a table they do not know), so a host that may roll back to one of them gives the table only once it runs 0.3.225 or later, and takes it out before it rolls back; a host without the table needs no change to roll back.

| Key | Type, default | What |
|---|---|---|
| `cache.root` | path, required (absolute) | the directory `packs-v2/` is made in: each object is a sparse file `packs-v2/<aa>/<bb>/<hash>.pack` of the object's size, with its journal (`.jnl`) and snapshot (`.meta`) beside it. It may be `local_cache.path` itself, as on the farm's build nodes. The start, and `--check-config` (which the update hook's `prepare` runs, as the service's account, before any cutover), refuse it with status 2 when `packs-v2/` cannot be made or written there: the nearest of `packs-v2/` and the directories above it that exists must be a directory that account may write in and search |
| `cache.budget` | size, required (at least 1 byte) | the bytes the objects of `packs-v2/` may hold, counted by the cells they have. While a file of the old layout (`obj/` or `extents-v1/` under `local_cache.path`) is there at the start, the budget is half of this, so both layouts fit the file system they share; `tierstore gc legacy` removes the old layout (see [operations](operations.md#removing-the-old-layout-gc-legacy)). The start and `--check-config` refuse it with status 2 when it does not fit the file system of `cache.root`, which is its size less `local_cache.free_floor` percent: `cache.budget` alone, or `cache.budget` plus `local_cache.budget` when `local_cache.path` is on the same file system (185 GiB of each on a file system of 210 GiB is refused; 90 GiB of each fits). A file system whose size cannot be read, or that reports 0 bytes, is not judged, and the start says so on stderr |

The table is a cache node's alone: a file with `[hot_store]` that has it is refused, naming `cache`. The cold store must be of kind `s3` (refused otherwise, naming `cache.root`): each part of an object is a ranged GET that carries `If-Match` with the entity tag the HEAD of the object found, so no part reads an object that replaced it, and the answer to every part must name the object its bytes are of in its `ETag` (an answer without one is a failed part, and one that names another object is refused by the engine), so a store that did not keep the `If-Match` still cannot mix the bytes of two objects. A large object is answered with the store's own entity tag, as a HEAD of the key shows it (an object of a multipart upload too), so a GET whose `If-Match` is the tag of a HEAD gets the object.

What the start runs beside the cache, with the table or without it: a commit of the cells written, once a second and once more at the stop, so that a restart in the same boot serves them without reading them again (after a power cut or in another boot they are read again); and the eviction, which one process at a time runs, the one that holds `packs-v2/.lock`. A process that finds that lock held, the new one of a hand-over, serves without evicting and takes the lock once the other has exited. Each second from the moment the lock is taken (there is no grace window: the only reads that hold entries are the S3 front's own), the entries no read holds are removed oldest first, and then cells of held ones, until the budget (without the table, what the local cache leaves of `local_cache.budget`) holds what is left, or less while the file system of `packs-v2/` has less than `local_cache.free_floor` percent of its size free, by what it lacks; while it lacks free space, the closed entries removed free at least what it lacks. The start says the budget and `local_cache.free_floor` on stderr, and `/metricz` shows them as `cache_budget_bytes` and `cache_free_floor_ratio` (with the prefix `tierstore_`). When `packs-v2/` is on the file system of `local_cache.path`, a create of the put directory that finds less than `fs.put.min_free_bytes` free asks this eviction too, for that free space in place of the floor. An entry the process lets go of (it keeps at most a bound of entries open) keeps its files on the disk until its pack is opened again; such entries, and those an earlier process left (counted when the lock is taken, and by the new process of a live update when it takes the cache's write role, while the old one still holds the lock), count against the budget by the blocks of their files, and each pass removes them first, oldest first, before any entry or cell of an open one. An entry another process has open is not removed. Their bytes are the gauge `closed_bytes` of the read path on `/metricz` (with the prefix `tierstore_`). To go back to the release before, stop the node and remove `packs-v2/` while no process holds `packs-v2/.lock`: the release before neither reads nor removes it. The families of the read path are on `/metricz` (see [metrics](metrics.md)).

## `[trees]`

The node-local trees of a cache node (designed in `docs/design/node-local-trees.md` of the repository): a tree is a directory structure whose files are spans of packs in the cache, made from a tree list by the mount provider's `Prepare` (the create call of the design is not built) and placed at locations of the S3 front or of `tierstore fs`. The table is the cache node's, a file with `[local_cache]` and `[cold_store]` and no `[hot_store]`: a file of another shape that has it is refused, naming `trees`, and a file without it takes every default below. No key is required. The trees and their placements are kept in `trees/` and `placements/` of `local_cache.path`, and the bytes of their files are cache entries, held against eviction by the pins of `local_cache.pin_limit`. Nothing is written to a tier or seen by another node.

| Key | Type, default | What |
|---|---|---|
| `trees.enabled` | boolean, `true` | `false` reads nothing and makes no placement |
| `trees.ttl` | duration, `4h` (1s to 7d, not above `ttl_max`) | the lease of a placement made with no `ttl`; making the same tree at the same locations again renews it |
| `trees.ttl_max` | duration, `24h` (1s to 7d) | the longest `ttl` taken: a longer one is taken as this |
| `trees.max_entries` | count, 16777215 (1 to 16777215) | the entries of one tree made, below the root |
| `trees.max_depth` | count, 4096 (1 to 4096) | the names on a path |
| `trees.max_dir_entries` | count, 1000000 (1 to 1000000) | the children of one directory |
| `trees.max_request_bytes` | size, `256MiB` (1KiB to 1GiB) | read and checked at the start, and used by nothing: it limited the calls of the `trees` interface, which was removed |
| `trees.max_bytes` | size, `32GiB` (1MiB to 1TiB) | the file bytes of one tree |
| `trees.max_placements` | count, 1024 (1 to 1000000) | the placements alive at once |
| `trees.max_sources` | count, 16384 (1 to 1000000) | the most sources the mount provider holds, from their `Prepare` to their `Release` or a `Sweep`. A `Prepare` of a new source past it is answered `UNAVAILABLE` and counted in `tierstore_resource_refusals_total{resource="sources"}`; a `Prepare` of a source already held is not refused. A source holds about a KiB, so the default holds some tens of MiB. On `/metricz`, `tierstore_resource_held{resource="sources"}` is the sources held now and `tierstore_resource_budget{resource="sources"}` this value |
| `trees.tree_lists_bytes` | size in bytes (a number, or text such as `"2GiB"`), unset (256MiB to 1TiB) | the budget of the tree lists the mount provider's preparations hold in memory (the account `tree_lists`, [limits](limits.md)). Unset, it is an eighth of the memory budget read at start, and never under 256 MiB, the largest list a preparation reads; set, it is this many bytes, and the provider's start logs it as `tierstore: the budget of a resource resource="tree_lists" ... source=trees.tree_lists_bytes`. A preparation is admitted whole by its list's bytes, waits first in, first out while the budget is full, and is refused `UNAVAILABLE` past the bound of the queue |
| `trees.prefetch_default` | `"none"`, `"background"` or `"wait"`, `"wait"` | read and checked at the start, and used by nothing: it was the default of the `prefetch` of a create call, which is not built |
| `trees.prepare_prefetch` | `"background"` or `"none"`, `"background"` | what the [mount provider](operations.md#the-mount-provider)'s `Prepare` does about the files of a tree once it is placed. A tree placed from its list, or on a node with no read path, is placed with no file read and nothing pinned, with either value: each file is read into the cache when it is first opened, and an open of a file another open is filling waits for that fill. On a cache node with a read path (one over an `s3` cold store, with `[cache]` or without it; Linux and macOS), a tree prepared from its manifest is served from that read path (see [operations](operations.md#the-mount-provider)): `"background"` holds every pack of the tree and asks the planner's runs of the fetch engine, and `"none"` asks nothing and holds nothing until the first `Mount` of the tree. Neither makes `Prepare` or `Mount` wait for the files. Another value is refused at the start, naming the key and the two values. Not `prefetch_default`, which was the default of a create's own `prefetch` and whose `"wait"` `Prepare` does not have |
| `trees.create_timeout` | duration, `120s` (1s to 1h) | read and checked at the start, and used by nothing: the longest a create call that waits for its files would wait, and the call is not built |
| `trees.max_failures` | count, 20 (1 to 1000) | read and checked at the start, and used by nothing: the failed entries a create call's answer would name, and the call is not built |

The store answers where a key or a path falls, and what a path is, from memory, one directory record at a time; `ttl`, `ttl_max`, `enabled`, `max_entries`, `max_depth`, `max_dir_entries`, `max_bytes` and `max_placements` are what this release holds the making of a tree to (the placements of the mount provider's `Prepare` last `ttl_max`, and each `Mount` that answers one renews it to `ttl_max` from then); `max_sources` and `prepare_prefetch` are what the mount provider's `Prepare` reads by. Its preparations are admitted by the bytes of their tree's list from a budget read at start, an eighth of the memory budget and never under 256 MiB, or `tree_lists_bytes` when the file sets it (the account `tree_lists`, [limits](limits.md)), not by a count: `trees.prepare_concurrency`, the count of preparations at once that releases before this one read, is a key this release does not know, so a file that sets it loads, and the start warns `tierstore: config key trees.prepare_concurrency is not known to this release and is ignored`. `trees.fill_concurrency`, the count of reads of files that a `Prepare` ran at once (it reads no file now), is the same: a file that sets it loads, the start warns `tierstore: config key trees.fill_concurrency is not known to this release and is ignored`, and it changes no setting. `max_request_bytes`, `prefetch_default`, `create_timeout` and `max_failures` are read and checked at the start and nothing reads them: they belonged to the create call and its `trees` interface, which was removed (see [the interface table](configuration.md#interface)). A start drops a tree that is short, whose record does not hash to its name, whose bytes the cache lost or whose placement's lease has ended, and removes its files; a cache that does not hold the lock of its directory removes nothing.

## `fs`

The params of the `fs` interface, the virtual build file system of a cache node (see [the virtual build file system](operations.md#the-virtual-build-file-system)): the keys of `params` of an `[[interface]]` entry of type `fs`, named `fs.<key>` here (see [the fs interface](configuration.md#the-fs-interface)). The file of the node's `tierstore` is the only file there is: `tierstore fs`, which read a file of its own with an `[fs]` table, no longer serves, and says `tierstore fs is no longer a process of its own: the file system is the [[interface]] with type = "fs" of the node's file` and exits 2 (the file system is served by the node's `tierstore`). A key an entry has that this release does not know is refused. Two keys are needed: `fs.client_group` and `fs.owner`. The cache directory is `local_cache.path` of the same file. The tables `fs.nfs` (the NFS frontend on a Mac) and `fs.put` (the put directory) are below.

| Key | Type, default | What |
|---|---|---|
| `fs.mountpoint` | path, `/run/tierstore/fs` (absolute) | where the one FUSE mount is made, before the job runtime starts; made if it is not there. Jobs are given `<mountpoint>/trees/<digest>` |
| `fs.runtime_dir` | path, `/run/tierstore-fs` (absolute) | the state that outlives the process: the table of tree numbers, the attachments, the record of the kernel's handshake (`init`), the backing table an earlier release kept (`backing`, read at a take-over) and, across a hand-over, what the kernel holds of `put/` (`put-handover`). The unit's `RuntimeDirectory=`, kept across restarts |
| `fs.control_socket` | path, `control.sock` in `fs.runtime_dir` (absolute, at most 103 bytes) | the Unix socket clients attach and detach on; mode 0660 |
| `fs.client_group` | group name or number, required | the group of the control socket. The process must be a member of it. A name is looked up through the system, as `getgrnam` does (`dscacheutil` on a Mac, so a group of the directory service, such as the package's `_tierstore`, is found; `getent` elsewhere); a name it does not find is refused |
| `fs.owner` | `"user:group"`, required | the user and group every entry of every tree reports: the host id of the user the jobs run as, so that a job may change what it copies up. Each side is a number or a name of this system, looked up as `fs.client_group`'s name is (`dscacheutil` on a Mac, `getent` elsewhere), so a Mac's file can say `_tierstore:_tierstore` whatever ids the package gave the account there; a name the system does not have is refused. The node's `tierstore --config <file> --check-config` loads the file as a start does, names included, and exits 0 printing nothing, or prints the refusal and exits 2 |
| `fs.fetch_timeout` | duration, `60s` (1ms to 1h) | how long an answer of the node's cache is waited for, and the write role of a read-only cache (during a live update's hand-over the request waits for the hand-over, and this counts from its end: see [operations](operations.md#the-fs-interface-the-mount-in-the-nodes-own-process)), and, in whole seconds, how long a request that finds the cache not answering (the node's `tierstore` is being taken over by its successor) is retried before the open fails. A read of a file of a tree served from the read path that waits for its cells waits for the fetch engine's wait for a store that does not answer (`store.unavailable_wait`, 600 s) and then this, and a live update's hand-over where the kernel can send requests again (Linux 6.9 and later) does not shorten it (the new instance parks the read again with its own whole bound); before Linux 6.9 the hand-over cuts it to this, so it is answered `EIO` then. The read of a tree's folder record (a lookup of `trees/<digest>`, an attach, a start) takes at most 30 s, whatever this is (see [operations](operations.md)) |
| `fs.threads` | count, 16 (1 to 252) | the threads that serve the kernel's requests, which read one `/dev/fuse` descriptor between them; an open that waits for a fill holds none of them: it waits on one of as many threads of its own (the mount's fetches), so a node that does not answer fills leaves the readers free for the files the cache holds |
| `fs.read_buffers` | count, 32 (1 to 4096) | the buffers the FUSE front replies to a READ of a file of the cache from, taken from a pool and used again: at most this many READs are answered at once, and their memory is this many times the largest READ (1 MiB on the farm's kernels, so 32 MiB by default). A READ that finds none free waits for one, as long as it takes, and is never refused or given a buffer of its own. The default is one for each thread that serves the kernel's requests and each thread of the opens that wait (`fs.threads` of each), so at the default `fs.threads` no READ waits; a node that raises `fs.threads` raises this with it. On `/metricz`, `tierstore_fs_read_buffers_in_use{mount}` is the buffers held at the mount's last report and `tierstore_fs_read_buffer_waits_total{mount}` the READs that waited |
| `fs.handoff_wait` | duration, `120s` (1s to 1h) | how long a hand-over may last: for the new instance, from its connect to the running instance's `done`; for the running instance, the time it gives the new one to ask, to say `ack` and, once it has stopped, to say `ready` before it reads requests again. The wait for `ready` starts at `done` and covers the new instance's whole start (it makes its attachments again, reading the manifests through the fill socket), so set it above that time on a node with many attached trees: a new instance still starting when it ends is not the one that serves, and its `ready` fails |
| `fs.reattach_concurrency` | integer, `16` (1 to 1024) | how many trees a start reads at once when it makes the attachments in the `attachments` file again, before it serves (FUSE) or behind the serving (NFS, on a Mac: its clients' kernel marks the mount dead when nothing answers it for `fs.nfs.dead_timeout`); each tree is read once however many runs attach it, and 1 reads them one after the other. The root record of a tree is a request of its own to the cold store, so a larger number shortens a start on a cold cache |
| `fs.recover_wait` | duration, `30s` (1s to 1h) | after a restart on a kernel that cannot send requests again (before Linux 6.9): how long the connection is watched for requests no one answers before it is aborted, so that the jobs that wait on them fail. Set it above the longest time the node's builds keep the mount busy without a moment of rest, and not under `fs.fetch_timeout` |
| `fs.tree_idle_secs` | integer, `900` (1 to 604800) | how long, in seconds, a tree that a lookup of `trees/<digest>` attached (no run attached it), or the tree of a placement that a lookup of its fs location attached, stays attached when no request names the tree or one of its inodes; then it is detached (a placement's hold on the node is given back), as at the detach of a tree's last run, and the next lookup attaches it again. The idle trees are looked for every quarter of this time, at least a second and at most a minute apart. A read of a file that is already open is not a request that names the tree (with passthrough, such a read never reaches the process), so a job that only reads files it has open for longer than this does not keep the tree attached, and never loses its files. It also bounds the fs process's memory: a tree that no run and no lookup has attached leaves memory at the first look after no request has named it for this long, whatever inodes of it the kernel holds, and is read again if one is named later. See [operations](operations.md#the-virtual-build-file-system) |
| `fs.tree_list_ram_bytes` | integer, `536870912` (512 MiB; at least `4096`, a page) | the most bytes of version 2 tree lists the process keeps mapped: the image files of the placements' trees that are tree lists, each mapped read-only once however many trees show it (and shared with the node's tree store where the mount runs in the node's process), counted in whole pages. Before a list is attached, the lists that no run attaches and no request is reading are released, the one no request has named for longest first, as the look for idle trees releases them, until the new one fits; a list released is read again, and mapped again, by the next request that names it. If every list mapped is held, the new one is mapped past the cap all the same, counted (`tierstore_fs_tree_list_over_cap_total`) and said at warn at most once every 10 seconds; no mount fails for the cap. The pages are budgeted, not locked: the kernel may drop one under memory pressure and read it again from the file. A value under a page is refused at start. The process that serves takes a new value with no restart, on its control socket (`set tree_list_ram_bytes`), which is how a config package that changes only this key is applied ([update hook](update-hook.md#a-change-applied-in-place)). A busy build host that keeps many hundreds of trees in memory sets more. See [operations](operations.md#the-virtual-build-file-system) |

### `fs.nfs`

On a Mac the `fs` interface has no FUSE: the node's `tierstore` serves the same trees read-only over NFSv3 on a loopback socket and mounts the export itself with `mount_nfs` (on Linux the table is read and ignored). The table is `params.nfs` of the entry; it is optional, and every key has a default. Its hand-over is to the next image of the program (see [drain and restart](operations.md#drain-and-restart)); the hand-off keys of the two-process layout (`handoff_socket`, `handoff_wait`, `handoff_ready_wait`) are not keys of it. A Mac's `fs.mountpoint` must be a directory the mount user owns (`mount_nfs` of a loopback export then needs no root); the process refuses to mount on one that someone else owns, and says who does. It mounts with `vers=3,tcp,ro,rdirplus,locallocks,actimeo=3600,hard,intr,mutejukebox,deadtimeout=<fs.nfs.dead_timeout in seconds>` and the port twice: `ro` so that no read ends in a `SETATTR`, one hour of caching because everything below a tree's root is immutable, `hard` so that a client waits for a server that restarts, `intr` so that a process waiting for a server that does not answer can be killed, `mutejukebox` so that the `NFS3ERR_JUKEBOX` the server answers a read that waits for a fill with is not counted as a server that does not answer, and `deadtimeout` so that a mount whose server has not answered for that long is marked dead by the kernel and every call on it fails instead of waiting (see [the Mac's mount](operations.md#the-macs-mount-a-dead-server-a-stop-and-an-update)). The start writes the whole command on stderr, `tierstore fs: the mount command is /sbin/mount_nfs -o ...`, also when `fs.nfs.mount = false`, so a mount made by hand can use the same options. A name that was absent when it was first asked stays absent in the client's cache for that hour, so a tree must be attached before a job looks for it.

| Key | Type, default | What |
|---|---|---|
| `fs.nfs.listen` | `"ip:port"`, `127.0.0.1:12049` | where the NFS and MOUNT protocols are served, on one port. Must be an IPv4 loopback address. Port 0 takes a free port |
| `fs.nfs.mount` | `true` or `false`, `true` | whether the process makes the mount. `false` serves only (a mount made by hand, or kept from an earlier instance) |
| `fs.nfs.mount_user` | user name, the user of the process | the user the mount is made as, who must own `fs.mountpoint`. A process that is root runs the mount through `sudo -n -u`; one that is neither this user nor root refuses. The launchd job runs the process as `_tierstore`, the store's account (the fill socket answers no other user), and its file leaves this key out |
| `fs.nfs.mount_wait` | duration, `30s` (1s to 1h) | how long a mount that fails is tried again, at the start and at each look of the watch of the mount (a start whose mount still fails serves without it, not ready) |
| `fs.nfs.mount_retry` | duration, `500ms` (1ms to 1m) | the pause between two tries |
| `fs.nfs.fd_cache_shards` | count, 64 (1 to 4096) | the shards of the cache of open cache files, each with a lock of its own |
| `fs.nfs.fd_cache_per_shard` | count, 64 (1 to 65536) | the open files one shard keeps; the oldest is closed first. Shards times this is the most descriptors the cache holds, and the process needs a limit of open files above that (the launchd job sets 1048576; with the default 256 of a shell, a read that cannot open a cache file is `NFS3ERR_IO`) |
| `fs.nfs.jukebox_after` | duration, `20s` (1ms to 10m) | how long a read waits for a fill before the client is told to ask again (`NFS3ERR_JUKEBOX`); the fill goes on. macOS sleeps 4 s, then 8, 16 and at most 30 s, after each JUKEBOX before it asks again, so a fill that ends during a sleep is answered only at the next ask; the default answers a fill of up to 20 s when it ends. The mount is `mutejukebox`, so the client does not count the JUKEBOX answers as the mount unresponsive; a read held more than about 5 s counts only while nothing else on the mount is answered, and `fs.nfs.dead_timeout` bounds that |
| `fs.nfs.drain_wait` | duration, `10s` (1ms to 1h) | how long a process whose socket was taken waits for its clients to close their connections (it has shut down its side of each) before it ends |
| `fs.nfs.dead_timeout` | duration, `fs.fetch_timeout` and `fs.nfs.drain_wait` rounded up to seconds and `20s`, so `90s` with the defaults (more than `fs.fetch_timeout`, and than `fs.nfs.drain_wait` and `fs.fetch_timeout` together; at most 2h) | the mount's `deadtimeout`, in whole seconds rounded up: how long the mount may be unresponsive before the kernel marks it dead. The client counts a read that the server answers with `NFS3ERR_JUKEBOX` again and again as unresponsive, and a fill is waited for as long as `fs.fetch_timeout`, so a value at or below `fs.fetch_timeout` is refused: the mount would end during a fill the server still waits for. A value at or below `fs.nfs.drain_wait` and `fs.fetch_timeout` together is refused too: a hand-over to the next image (SIGUSR2) may leave the mount unanswered that long (see [the Mac's mount](operations.md#the-macs-mount-a-dead-server-a-stop-and-an-update)) |
| `fs.nfs.unmount_wait` | duration, `20s` (1s to 25s) | the most time each command of the mount and the unmount (`mount_nfs`, `umount`, `diskutil`, `mount`, `id`, `sudo`) and the process's own `unmount(2)` may take: a command still running then is killed with its process group and counts as failed. An unmount is at most four such steps and the wait to collect a killed command (5 s each), which the `ExitTimeOut` of the package's job (150 s) covers |

Who is served: every call that names a user (`AUTH_SYS`, as `mount_nfs` sends), whichever user it names, the way the S3 front serves every client that holds a key; a call that names no user is `NFS3ERR_ACCES`. What fences the service is that it listens on loopback only, so only a process of this machine reaches it, and that the export is read-only for every user, root included: a call that would change a tree is `NFS3ERR_ROFS`. Any local user can therefore read an attached tree: through the mount as far as the entries' modes and the directories above the mount point let it, and through the socket whatever the modes say (a `READ` is not checked against them; `ACCESS` is). The modes the NFS frontend reports, and `ACCESS` checks, give group and other the owner's read and execute: a file stored 0600 shows 0644, 0700 shows 0755, 0400 shows 0444; write bits are never added, and setuid, setgid and sticky are not reported. A job runs as a user of its own, never `fs.owner`, and the export is read-only, so a file of a tree that only its owner could read would be unreadable to every job. The mount's root and `trees/` keep 0711. No user can change a tree. The key `fs.nfs.allowed_uids`, the users the releases up to tierstore 0.3.166 served, was removed after that release: an `fs` entry that has it is refused, naming the key.

A restart and a hand-over keep the mount: a process that finds something mounted at `fs.mountpoint` (the `mount` listing names it) makes no mount, whatever `fs.nfs.mount` says, and its clients' hard mount waits for the socket, which must be the same address, so `fs.nfs.listen` needs a fixed port (the default is one). A mount that the runtime directory notes was made from another address reaches no one: the process unmounts it (by force if it is busy) and mounts afresh. A stop unmounts before the serving ends: `umount`, then `diskutil unmount force`, then the process's own `unmount(2)` with `MNT_FORCE`, each within `fs.nfs.unmount_wait`; if all three fail the process says why, serves on and tries again every 10 s. A restart of the process in the same boot reopens the table of tree numbers, so the handles clients hold name the same entries; a start after a reboot makes it afresh, and a handle of the earlier boot is `NFS3ERR_STALE`.

```toml ignore (a fragment of a file; only its keys are checked)
[[interface]]
type = "fs"
[interface.params]
client_group = "_tierstore"
owner = "501:20"
mountpoint = "/Volumes/tierstore"

[interface.params.nfs]
mount_user = "builder"
```

### `fs.put`

The put directory, `<mountpoint>/put/` (Linux), the `params.put` of the entry: a job writes a file under one of the prefixes as `<name>.part` and renames it to `<name>`, and the rename returns once the node's `tierstore` has put it upstream as the object `<path below put/>/<name>`, create-only and with its SHA-256 (the fill socket's `put` request). Without the table, or with `enabled = false`, there is no `put/`. Off Linux an enabled table is refused: the NFS frontend does not serve it in this release.

| Key | Type, default | What |
|---|---|---|
| `fs.put.enabled` | `true` or `false`, `false` | whether `put/` is served |
| `fs.put.prefixes` | list of key prefixes, required when enabled | the prefixes a job may write under, each names joined by `/` and ending in `/` (`["data/outputs/"]`), none under a prefix the proxy keeps for itself (`_journal/`, `_tiering/`, `_entries/`). A directory at or under one exists as soon as it is named, and takes files; `put/` and the directories that lead to a prefix take none and are never listed. A name holds no white space or control character |
| `fs.put.stage_dir` | path, required when enabled (absolute) | where the bytes are staged, with the journal of what is staged; on the volume of `local_cache.path` (checked at the start), made with mode 0700 if it is not there |
| `fs.put.max_object_bytes` | bytes (at least 1), no limit | the most bytes of one file; a write past it is `EFBIG` |
| `fs.put.max_dir_bytes` | bytes (at least 1), no limit | the most staged bytes of one directory; a write past it is `EDQUOT` |
| `fs.put.max_dir_files` | count (at least 1), no limit | the most names of one directory, staged or committed; a create past it is `EDQUOT` |
| `fs.put.min_free_bytes` | bytes, no limit | a create is `ENOSPC` while the stage's volume has less free, after the cache on it was asked to evict until it has (see [operations](operations.md)): only when the cache has nothing left that it may evict. A write that finds the volume full asks the cache the same way for its bytes past this, and is `ENOSPC` only after |
| `fs.put.commit_deadline_secs` | integer, `30` (1 to 3600) | how long a commit rename may take: it waits for the file's last handle to close (FUSE sends the release after the close returns) and asks the upload again with a back-off while the upstream does not take it; past the deadline it is `EBUSY` or `EIO`, and the file stays staged for the same rename |
| `fs.put.stage_ttl_secs` | integer, `43200` (901 to 604800) | how long a staged file is kept from its create; set it above the longest wall time of a job plus 900 |
| `fs.put.committed_ttl_secs` | integer, `600` (1 to 604800) | how long a committed name is shown (for the job's `stat`; it is never read) from its commit |

```toml
[[interface]]
type   = "s3"
params = { port = 9300 }

[[interface]]
type = "fs"
[interface.params]
client_group = "1000"
owner = "1000:1000"

[interface.params.put]
enabled = true
prefixes = ["data/outputs/"]
stage_dir = "/var/lib/tierstore-cache/put-stage"

[server]
proxy_id        = "c1"
bucket          = "tierstore"
access_key_file = "/etc/tierstore/access.key"

[local_cache]
path   = "/var/lib/tierstore-cache"
budget = "185GiB"

[cold_store]
kind             = "s3"
bucket           = "tierstore"
endpoint         = "http://s3-cold.example:9000"
credentials_file = "/etc/tierstore/cold.credentials"

[[policy]]
prefix = "data/"
cache  = true
```

The keys `passthrough` and `max_backing_ids` of the `[fs]` table of releases up to tierstore 0.3.121 were removed with passthrough: an `fs` entry that has them is refused, naming the key.

The mount is made with `allow_other` (unless `fs.owner` is the user the node runs as: then the jobs run as the node's own user, the one user of its mount, and a node that is not root mounts through `fusermount3` without needing `user_allow_other` in `/etc/fuse.conf`) and `default_permissions` (the kernel checks the modes, which are 0644, 0755 for an executable file or a directory, and 0777 for a link), `max_background` 1024, no passthrough (so a stack depth of 0, on which a job's overlay stacks), and, where the kernel offers them, `FUSE_CACHE_SYMLINKS`, `FUSE_PARALLEL_DIROPS`, `FUSE_DO_READDIRPLUS` and `FUSE_READDIRPLUS_AUTO`.

## `params.upstream`

On main, not in v0.0.41. A registry the OCI front pulls from when its store has no such manifest or blob (a pull-through cache). It is an inline table in the params of an `oci` interface, for example `params = { addresses = ["127.0.0.1:5000"], upstream = { url = "https://registry.example" } }`. A storage node's file takes it, with or without `[local_cache]`; a cache node's file is refused with it, because a pull is stored and a cache node takes no writes.

**This makes tierstore an outbound client.** Without the param the process only accepts connections for the registry front. With it, a request for an object the store lacks makes the process open a connection of its own to the upstream's address, and the host it runs on must be allowed to reach it. Nothing else of tierstore dials out for the front. A connection is made for each request and carries a plain `GET` (or a `HEAD` to re-check a tag): nothing is pooled and no state is kept between pulls.

| Key | Type, default | What |
| --- | --- | --- |
| `params.upstream.url` | string, needed | `https://host[:port]` or `http://host[:port]`, with no user name, path or query |
| `params.upstream.username` | string | the user name to log in with; with `password_file`, or neither |
| `params.upstream.password_file` | path | the file that holds the password or token of `username`: owned by the user the server runs as, mode 0600 (any group or other permission bit is refused), not a link; its text without the line end is the password. The password is never in the configuration file |
| `params.upstream.ca_file` | path | PEM certificates the upstream's certificate may be issued by, besides the system's; read once at the start |
| `params.upstream.timeout` | duration, `30s` | how long the upstream has to answer a request, and to send the next piece of a body; the time a whole body takes is not bounded |
| `params.upstream.max_redirects` | count, 4 | the most redirects one request follows |
| `params.upstream.recheck_timeout` | duration, `5s` | how long the whole re-check of a tag the store has may take, its `HEAD`, a login and a `GET` of a moved manifest together; past it the stored tag is served |

For example, a registry at `registry.example` that wants a login is `url = "https://registry.example"` with `username` and `password_file`, as keys of the `upstream` table of the `oci` interface.

How it behaves:

- The login answers only a challenge (401) that the configured `url` itself sends: a 401 that comes after a redirect to another host or port is not answered, and the pull fails with 502. A `Bearer` challenge from `url` names a token `realm`; the realm is trusted with the login as in the registry token flow, over https or to a loopback address, and a realm that is neither is asked without the login.
- A manifest by digest, a manifest by tag and a blob are pulled, as `GET /v2/<name>/manifests/<reference>` and `GET /v2/<name>/blobs/<digest>` of the upstream, with the `<name>` of the request. The store is still one namespace: an object that is in it is served for any name, and the upstream is asked only for what the store lacks. `tags/list` is the store's own and is not pulled.
- A manifest is read whole (at most 4 MiB), must be a manifest, and is stored by the digest its bytes hash to; one asked for by digest that does not hash to it is refused. A tag is then pointed at the manifest. A blob is streamed into the store and hashed in the same pass, with no limit on its size and no copy of it in memory, and nothing is stored if it does not hash to its digest.
- The client's request waits while the object is pulled and stored, and is then answered from the store as any other (a `Range` too; a `HEAD` of a blob that is not there pulls it). A later request never reaches the upstream. A client that goes away does not stop a blob being stored. Two requests for one missing object at once each pull it.
- A tag that is in the store is re-checked on each `GET` or `HEAD` of it: the process sends a `HEAD` of the manifest to the upstream (with the same login, `timeout` and redirects) and reads its `Docker-Content-Digest`. If that is the digest the newest version of the tag holds, the stored manifest is served and no `GET` is made. If it differs, the manifest is pulled by the tag, stored, and the next version of the tag is written (versions are immutable and the newest wins; the old ones stay), and that manifest is served. If the `HEAD` fails (the upstream cannot be reached, answers late, answers 429, 5xx or any status but 200 or 404, or sends no valid digest, or the re-check as a whole takes longer than `recheck_timeout`), or the moved manifest cannot be pulled or stored, the stored tag is served and `tierstore_oci_tag_recheck_failures_total` counts it. A pull by digest is never re-checked. A repository that is pushed to and pulled through has the upstream as the authority for its tags: a tag moved by a push stays while the upstream has the same digest or no such tag (404), and is moved to the upstream's digest by the next pull of the tag if the upstream's differs. A file with no `upstream` re-checks nothing.
- The login follows the upstream's challenge. `Basic` is answered with the user name and password. `Bearer` is answered with a token fetched from the challenge's realm, logged in with the same user name and password (or anonymously, if there is none), and used for that pull only. A password is sent only over HTTPS or to a loopback address: the start refuses a login that would go in the clear, and a token realm that is neither is asked with no password. Redirects are followed and carry no login.
- The client is told 404 when the upstream has no such object, and 502 with the code `UNAVAILABLE` for any other failure of the upstream (it cannot be reached, refuses the login, answers late, sends bytes that are not the object, or cuts a body); what the upstream said is on stderr and not in the answer. A store that cannot take what was pulled answers as it does for any write it cannot make.

The start refuses an `upstream` table whose password file others can read, that is missing or empty, whose `ca_file` holds no certificate, or whose address cannot work; `--check-config` reads the password file and the `ca_file` as the start does.

## `[content_addressed]`

tierstore stores its trees by the content hash of their bytes: a tree's manifest, and a file a manifest names by its hash and no pack, is the object `<prefix>l/<hex of the hash>`, and a tree's index of cells is `<prefix>l2/<hex>`. `[content_addressed]` names that folder and the hash. Clients may use this tree store: an object under `<prefix>l/` whose bytes do not hash to its name is never served from the cache as that name.

A new install names a private folder, `.tierstore/`, as the example files at the top of this page, those of the configuring guide and of the examples, and the example files of the packages do; give a node that has a cache a `[[policy]]` with `cache = true` for that folder too, so that its trees are kept:

```toml ignore (a fragment of a file; only its keys are checked)
[content_addressed]
prefix = ".tierstore/"
hash   = "sha256"
```

| Key | Type, default | What |
|---|---|---|
| `content_addressed.prefix` | string, `".tierstore/"` in a new file; `"cas/"` when left out | the folder: one or more names, each ending in `/`; not under `_journal/`, `_tiering/` or `_entries/` |
| `content_addressed.hash` | string, `"sha256"` | the hash that names the objects; `sha256` is the only value taken |

Every shape of node takes the table and refuses a bad one; only a node with a cache uses it. On a cache node (and a storage node with a cache) a key `<prefix>l/` and 64 lowercase hex digits is named by its bytes: the cache checks its bytes against the name when it fills it, keeps it under the name, and does not look at it upstream again after the fill, not even for the check of an old hit (`revalidate_after`, of `[local_cache]` or of a `[[policy]]`), since its bytes cannot change; the mount provider takes only such a key as the ref of a tree, and reads the tree's index of cells from `<prefix>l2/`. Every other key, `cas/l/<hex>` too when the folder is another, is an ordinary object: its bytes are not checked against its name, and it is looked at upstream again as any key that can change is.

A file without the table means `prefix = "cas/"` and `hash = "sha256"`, the folder of the nodes installed before the table and what every release before it did, and a start from it says so once on stderr, after its start line:

```message
tierstore: the file has no [content_addressed] table: the objects named by their hash are under "cas/l/" and the hash is sha256, the defaults
```

`--check-config` does not print that line, and nor does a start refused before it serves. A release before the table warns of it as a key it does not know and ignores it, so a file whose table gives the defaults starts on that release as on this one. Changing the folder of a cache node that has a cache leaves the entries the cache kept under the old folder's names; they are not served under the new folder's keys and are evicted as space is needed. The update hook reads the folder from the node's file for its check of the mount.

## `[[policy]]`

`[[policy]]` has a `prefix` (empty for all the rest, or ending in `/`) and `cache`, and may have `revalidate_after`, the keys of the levels of acknowledgement, `ack`, `writers` and `order`, and `claim_segments`. Without `[local_cache]` a policy is read and checked and has no effect, and `policy.cache = true` is refused, since there is no cache. With `[local_cache]` (a cache node, or a storage node with a cache) a key is kept if the longest prefix that holds it says `cache = true`, and at least one policy must say so. Two non-empty prefixes may not nest, a prefix may not be listed twice, and none may lie under `_journal/`, `_tiering/` or `_entries/`.

| Key | Type, default | What |
|---|---|---|
| `policy.prefix` | string, required | the keys the policy is about: empty for all the rest, or ending in `/` |
| `policy.cache` | boolean, `false` | `true`: keep the keys under the prefix in the local cache |
| `policy.revalidate_after` | duration, unset (`local_cache.revalidate_after` decides) | how old a hit of a key this policy decides for (the longest prefix that holds it) may be before it is checked against the upstream with one HEAD, as `local_cache.revalidate_after` says, in its place: `0s` checks every hit, so that a key several nodes write reads on each node as the upstream holds it, at one HEAD a hit; a longer one serves a node's own copy of a key another node wrote over for at most that long. An object named by its hash (`<prefix>l/<hex>` of `[content_addressed]`) is never checked. Only a policy with `cache = true` takes it: on any other it is refused |
| `policy.ack` | `"page"`, `"disk"`, `"hot"` or `"cold"`, none | the least level of acknowledgement of a write under the prefix (see the next section); on a node with `[local_cache]`, the answer to such a write names the level it reached (without one, the policy is checked and has no effect). `"page"` and `"disk"` answer a write before the upstream has it and need `writers = "node"`, and are refused at load without it; `"cold"` is refused on a node whose writes do not reach it (every node but a cache node with `local_cache.upstream_level = "cold"`). Left out, a write is answered as before |
| `policy.writers` | `"node"`, none | `"node"` says the prefix is written behind by the one node an application has claimed each of its claimable prefixes on, which opens it to write-behind. Any other value is refused. A policy with it needs `claim_segments`, and the node needs `[local_cache.outbox]` with a `state_prefix`. A prefix that is open needs an upstream that does `If-Match` and `If-None-Match` on a PUT, keeps user metadata, and does `If-Match` on a DELETE (`conditional_delete = true` on the tier of an S3 upstream); the node checks it at its start and does not start when one is missing, and the two-tier proxy as upstream does not do it |
| `policy.claim_segments` | integer, none | how far below the prefix a node's claim reaches (`docs/design/write-behind-ownership.md` 4.1): the claimable prefix of a key is the policy's `prefix` and exactly this many more segments of the key, each ended by `/` (with `claim_segments = 1` under `tables/`, the claimable prefix of `tables/t1/data/0.parquet` is `tables/t1/`), so two claimable prefixes never nest. A key with this many segments below the prefix or fewer has none, and is never written behind. At least 1; every policy of an order group that has a `writers = "node"` policy gives the same value (a policy that gives none differs from one that gives a value). It is required with `writers = "node"`, and has no effect on a policy without it |
| `policy.order` | string, none (the policy's own group) | the order group of the policy, which several policies may name; it may not be empty. On a node with `[local_cache.outbox]`, a `PUT` or `DELETE` at `hot`, `cold` or no level of a key under the policy waits for the writes of its group that went behind before it (see the next section); only records of prefixes open with `writers = "node"` are waited for |

## The levels of acknowledgement of a write

A `PUT` or `DELETE` of an object (a put, a copy, a part of a multipart upload or the abort of one, a delete) may carry the header `x-tierstore-ack` with a level: `page`, `disk`, `hot` or `cold`, weakest first. A level is a floor: a write is answered at the level it asked for or a stronger one, never a weaker one. A write is written behind, and answered at `page` or `disk` before its upstream has it, only on a node with `[local_cache.outbox]`, under a prefix a policy opens with `writers = "node"`, while the node holds the live claim of the key's claimable prefix (`docs/design/write-behind-ownership.md`); every other write reaches its upstream before it is answered, as before, so the level it reaches is the node's own, `cold` on a cache node with `local_cache.upstream_level = "cold"` and `hot` on every other node, and a `page`, `disk` or `hot` ask is answered at it.

Before the body is read, a value that is not one of the four (or the header given twice) is answered 400 `InvalidArgument`, and a level above the node's own is answered 501 `NotImplemented`, naming both levels; nothing is stored. The answer to a write that asked for a level, or, on a node with `[local_cache]`, whose key the longest prefix of a policy with `ack` holds, carries `x-tierstore-ack` with the level reached; a write with neither is answered as before, without the header. The header is read on no other request (a `POST`, such as the completion of an upload or a `DeleteObjects`, ignores it). A release before this one ignores the header and answers without it, which tells a client that the level was not applied.

**Order.** Each `[[policy]]` belongs to one order group: its own, or the one its `order` names, which several policies may share (a table's data prefix and its commit prefix). On a node with `[local_cache.outbox]`, a `PUT` of an object that is not a part or a copy, and a `DELETE` of an object, at `hot`, `cold` or no level, is a barrier: it is sent to the upstream only once every write of its order group, and of its own key, that went behind before it arrived has reached the upstream; a write behind that arrives after it does not hold it. So a commit written at the default level is never stored before the data it names. A barrier waits at most `barrier_wait` of `[local_cache.outbox]` (`30s`): past it, or at once while a write it waits for is kept for the operator (a create-only copy that found other bytes upstream, or one the upstream refused for good), it is answered 503 `SlowDown` with `Retry-After`, naming how many writes it waited for and the keys of the first hundred kept ones, and nothing of it is stored, so the client may retry. A `DeleteObjects` waits the same way for each of its keys, and answers `SlowDown` for a key whose wait gave up. A write that asked for `page` or `disk` is no barrier, wherever it goes. Order holds per order group on the node; only a prefix open to write-behind (a policy with `writers = "node"`) has writes behind, so a barrier waits only under such a prefix's order group.

**The flush call.** `POST /_tierstore/v1/flush`, signed with the full key (any other key is 403 `AccessDenied`), on the S3 listener's host that is not a bucket's, with a JSON body: `{"group": "<name>"}` (a group a policy names with `order`), `{"prefix": "<prefix>"}` (the group of the policy that holds the keys under the prefix) or `{}` (every write), and, optionally, `"level"` (left out, `hot`) and `"deadline_ms"` (left out, `barrier_wait`, which is also the most it may be). It waits as a barrier does, with no write of its own, and is answered `200` with `{"level": "<level>", "through": <n>}` once every write it covers up to number `n`, the last one taken when it arrived, has reached the upstream; `level` is the level the node's upstream counts as. Past its deadline, or at once while a write it covers is kept, it is answered `503` with `Retry-After` and `{"level", "through", "waiting", "kept_records", "kept", "message"}`: how many writes have not reached the upstream, how many of them are kept, and the keys of the first hundred kept ones. A body that is not the shape, a group no policy names, a prefix no policy holds, both `group` and `prefix`, a level that is not one of the four, or a `deadline_ms` above `barrier_wait` is 400 (`InvalidArgument`, naming both numbers); a level above the node's own is 501. A node whose cache does not hold the lock of its directory answers 503 `SlowDown`, and a node without `[local_cache.outbox]` has nothing to wait for and answers `200` with `through` 0. A release before this one answers the call 404 `NoSuchBucket`.

## What is not a key

A value of the code is a key when it is a tuning choice: an interval, a timeout, a limit, a back-off, a retry count or a buffer size that an operator may have a reason to change. These are not keys, because they are not choices of this program:

- the limits of the S3 protocol that the code holds to: the 1024-byte longest key, 1000 keys to a listing page, 5 MiB to 5 GiB for a part, 10000 parts to an upload, the 604800-second longest presigned expiry, the 15-minute clock skew SigV4 allows, and the 64-byte block of the HMAC;
- the limits of the OCI distribution format: the 255-byte longest repository name and the 128-byte longest tag;
- the sizes of the formats the program writes: the 32-byte tag of a directory tier's file, the file-system limits of a directory tier's names and mode bits;
- the bounds a grant token and a key file are held to (a token's size, the number of keys of a grant, the shortest grant secret), which keep hostile input from using memory.

These tuning values are fixed in this release and have no key: the intervals of the cache's passes and of the scrub, the buffer sizes of the OCI front, and the timeouts of the update hook's calls.

## The flags of a run

These describe one run, not the data path, and have no key. `--check-config` and `--capabilities` are for the host updater's hook and are not in `--help`; an operator writes the file and enables the service:

| Flag | Default | What |
|---|---|---|
| `--config` | none | the file; a start without it is refused with status 2 |
| `--check-config` | off | with `--config`: load the file, read the key files it names, the S3 front's certificate and key if it has them, and for an `oci` interface check the prefix, the connection lifetime and the TLS files; then exit 0 and print nothing, or print the refusal and exit 2. It binds nothing and asks no store. What it does not check is listed below. Without `--config` it is a usage error |
| `--capabilities` | off | print what this build can do, one capability to a line, and exit 0 (a build with none prints nothing). It needs no file, and with any other argument it prints nothing on stdout, says `--capabilities takes no other flag` on stderr and exits 2 |
| `--drain-lb-wait` | the key's | kept for the units of the releases before: the same as `server.drain_lb_wait`, not in `--help`; refused when the file sets the key too |
| `--drain-deadline` | the key's | kept as above for `server.drain_deadline` |

`--check-config` finds what the loader refuses (see "What the loader refuses"), a `bucket` that is a probe path name, a zero `body_idle_timeout`, a key file that is not owned by the user, is open to others or is a link, two keys with one id, a zero `s3_request_timeout`, and, in the file of a storage node or of a node with a cache over its storage, the water marks out of order (`low_water` not below `high_water`, or `high_water` above `critical`), `usage_stale_after` not above `lease_ttl`, and the heartbeat values out of the relations above. A start refuses each of these with the same message, and both exit 2. It does not find what a start checks after that: a tier that is down; the cache directory and a `budget` over the size of its file system. A file that passes it can still fail to start.

`--help` and `--version` are the usual: `--version` prints the version, `+` and the commit the binary was built from (`tierstore 0.3.0+0123456789ab`), and the start line ends with ` commit=<commit>`. The commit is twelve hex digits, or `unknown` for a build that had neither a git checkout nor a stamp.

## Settings that were removed

The entry protocol has no per-node journal and no reconciler interval, so eight settings of `[hot_store]` are gone: `journal_linger`, `journal_retention`, `reconcile_interval`, `registration_retention`, `journal_batch_entries`, `journal_page_size`, `copy_rounds` and `delete_rounds`. A file that still has one of them loads: the key is accepted, its value is not used, and the start says once for each key, `tierstore: hot_store.<key> is ignored: the journal and its reconciler were removed`. In `[cold_store]` the key is refused, as it was, since only `[hot_store]` has it. The reconciler now waits `hot_store.idle_min` (one second) after a round that did nothing, doubling to `hot_store.idle_max` (ten seconds), and not at all after a round that changed something. The size of its listing pages, which `journal_page_size` once set, is `hot_store.listing_page_size`.

## What the loader refuses

Each of these exits with status 2 and names the file and the key (a syntax error names the line and the column, never the value):

- a value of the wrong type in a key this release has (a key or a table it does not have is not refused, see the next section);
- a key that holds a secret: keys and credentials are paths of files whose names end in `_file` or `_files`; `secret_access_key`, `access_key_id`, `password`, a name with `token` in it and the like are refused anywhere;
- a file without `[cold_store]`, which is none of a storage node's (`[hot_store]` and `[cold_store]`), a cache node's (`[local_cache]` and `[cold_store]`, no `[hot_store]`), a storage node's with a cache (all three tables) and a front's over the cold tier (`[cold_store]` alone);
- in the file of a front over the cold tier, a `[[policy]]` with `cache = true`, a `[trees]` table, a `mount-provider` interface, a key only `[hot_store]` has, `cold_store.skip_checks` and `server.backend_check_wait`;
- in a storage node's file with a cache, `write_through = false`, a relative cache `path`, `dir` tier directory, `lock_file` or `oci` key file, and a cache `path` that is a tier's directory, inside it or around it (or around the lock file or the key files of an `oci` interface);
- in the file of a cache node or of a storage node with a cache, an `oci` interface whose blobs no `[[policy]]` with `cache = true` keeps, a `layout` other than `digest-v1`, `cache = false`, marks out of order, and no `[[policy]]` with `cache = true`;
- in the file of a cache node or of a storage node with a cache, a `local_cache.upstream_level` other than `"hot"` or `"cold"` (and `"cold"` in a storage node's file with a cache), and a `[local_cache.outbox]` without `write_through = true`, `path` or `budget`, with a relative `path`, a `path` that is the cache directory, inside it or around it, a `budget` of zero, a `barrier_wait` of zero, a `high_water` outside 1 to 100, a `max_records` of zero, a `max_age` of zero, a `state_prefix` that is empty or does not end in `/`, a `report_interval` of zero, a `report_keys` outside 1 to 1000000, a `peer_listen` without a `peer_key_file`, a `peer_advertise` without a `peer_listen`, an unspecified address in `peer_listen` (`0.0.0.0` or `::`) with no `peer_advertise`, a `peer_advertise` that is not `host:port`, or a `peer_read_wait` or `claim_cache` of zero;
- in the file of a cache node or of a storage node with a cache, a `[local_cache.volume]` without `mount`, a `mount` or an `image` that is not an absolute path with no `.` or `..` in it or is `/`, a `local_cache.path` that is not below `mount`, an `image` that is the mount, inside it or around it, an `image` without `size`, a `size` without `image`, and a `size` of zero or that is not a whole number of 4 KiB blocks;
- a `[[policy]]` with a `writers` other than `"node"`, a `writers = "node"` without a `claim_segments`, or on a node whose `[local_cache.outbox]` is missing or has no `state_prefix`, an `ack` of `"page"` or `"disk"` in a policy without `writers = "node"`, an `ack` of `"cold"` on a node whose writes do not reach it, an empty `order`, a `claim_segments` of 0, or a `claim_segments` that differs from that of another policy of its order group when the group has a `writers = "node"` policy (the message names both policies, both values and the group);
- an `s3` tier with both `endpoint` and `endpoints`, with an empty `endpoints` or with an address in it twice, a key a tier's `kind` does not take (`endpoints` included), a `dir` tier without `path`, an `s3` tier without `bucket`, `endpoint` (or `endpoints`) or `credentials_file` (with no `credential_source`, or `credential_source = "file"`), a `credentials_file` with a `credential_source` that names a source, a `credential_profile` with a `credential_source` other than `profile` or `auto`, and a key only one tier has in the other (`budget` and the reconciler's keys belong to `[hot_store]`, `skip_checks` to `[cold_store]`);
- a water mark outside 1 to 100, and a budget, count or limit of zero;
- an `[[interface]]` that breaks the rules of its section above: a type that is not `s3`, `oci`, `mount-provider` or `fs`, an entry of type `trees` (removed, see above), a `mount-provider` or `fs` entry in a file that is not a cache node's, a second `mount-provider` or `fs` entry, an `fs` entry that breaks a rule of [the fs interface](configuration.md#the-fs-interface), a `mount-provider` entry without `params.socket`, neither `params.port` nor `params.addresses` or both, a port of zero, an address listened on twice, a param its type does not take, only one of the certificate and the key, `params.max_connections = 0`, `oci` entries that disagree, and a file with no `s3` entry;
- a `content_addressed.hash` other than `sha256` (the message gives the key and not the value), and a `content_addressed.prefix` that is empty, does not end in `/`, has an empty name (it starts with `/` or has `//`) or lies under `_journal/`, `_tiering/` or `_entries/`;
- a `[[policy]]` that breaks the rules above.

## Keys this release does not know

A key or a table that this release does not have is not a fault. The loader reads the file without it, and says on stderr, once for each such key, with the table and the name of the key (a table of the top level, or a table inside a table, is one key, named by its own name, and what is in it is not read; the keys of `[local_cache.outbox]` are named `local_cache.outbox.<key>`, and those of `[local_cache.volume]` `local_cache.volume.<key>`):

```text
tierstore: config key <table>.<key> is not known to this release and is ignored
```

This is so that a downgrade works: a later release adds an optional key, an operator sets it, and the release before still starts from the same file, without the setting. The warning names only the key, never a value. This holds from the release that introduced it: a release before it still refuses an unknown key, so a file with a key of a later release is downgrade-safe only to a release that has this rule. A key that this release has but whose value is of the wrong type is still refused, and so is a key of an `[[interface]]` entry (its `type` and `params`, and the tables `nfs` and `put` of an `fs` entry's params) that the release does not have, and so is an unknown key whose name says it holds a secret (see above). `--check-config` prints the same warnings and exits 0.

## Moving from flags

A unit that gave flags is moved by writing the file and changing `ExecStart=` to `--config <path>` with the flags of the run. Each key of `[server]`, `[hot_store]` and `[cold_store]` has the name of the flag that held it with `_` for `-`, the flags that were repeated are arrays (`server.read_only_key_files`), the budget flag is `hot_store.budget`, the flag that skipped a check is `cold_store.skip_checks`, the listen flags became the `s3` interfaces and the registry flags the params of an `oci` interface (the `listen` key and the `[oci]` table of a file stay readable, see `[[interface]]`). A start that still gives one of those flags exits with status 2 and a message that names its replacement.

## Not in a release yet

- **Random choice and least-in-flight choice between the endpoints of a tier.** The addresses of `endpoints` are used in turn; a request moves to the next address only when its connection could not be made (`server.s3_endpoint_attempts`).

## Deprecated settings

Two settings belonged to the start-up self-test that earlier releases ran. tierstore no longer tests its stores (see [what tierstore requires of a store](operations.md#what-tierstore-requires-of-a-store)), so they do nothing. They are still accepted, so that a file written for an earlier release starts, and each one given is one line on stderr at the start: `tierstore: cold_store.skip_checks is deprecated and ignored: tierstore no longer tests its stores at start-up; remove it`, and the same for `server.backend_check_wait`. Their values are not used: `skip_checks` takes any list of texts, and `backend_check_wait` is still parsed as a duration, as it always was, so a value that is not one is still refused.

| Key | What |
|---|---|
| `server.backend_check_wait` | a duration; ignored |
| `cold_store.skip_checks` | a list of texts; ignored. A cache-node file still refuses both keys |
