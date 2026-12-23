# tierstore: an example unit

`tierstore` (`crates/tierstore`) is an S3 server over a hot and a cold tier of S3-compatible
stores: it writes new objects to the hot tier, copies them to the cold tier in the background, and
frees the hot tier when it fills. It is a release asset for Linux (x86_64, arm64) and macOS (Apple
silicon), as a tarball with its SBOM and its provenance bundle, and as a hostkeeper package of each
of those platforms with its provenance bundle and one release index, `index.json`
(`docs/ci-and-release.md`; `cargo xtask release hostkeeper-package` builds the package from
`hostkeeper/`, see its README), and as a Debian package for the two Linux platforms
(`tierstore_<version>_<arch>.deb`, built by `cargo xtask release deb`; an RPM package holds the
same files). The package installs the binary, the instance template `tierstore@.service`, the
nft guard unit `tierstore-guard.service` and the cache volume's unit `tierstore-cache-volume.service`
at `/usr/lib/systemd/system`, the CPU weight and memory floor of the instances' slice, the sysusers entry, and the example configuration as
`/usr/share/doc/tierstore/examples/config.toml`, which nothing reads. It writes nothing in
`/etc`, enables and starts no instance, and leaves the configuration to the host
([The Debian and RPM template](#the-debian-and-rpm-template)). No container image is released.
These files, for Linux hosts, go beside the binary.

The Linux binaries (and so the Debian and RPM packages, which hold the same bytes) are linked by
`cargo zigbuild` against glibc 2.28, so they run on Debian 10, Ubuntu 18.10, RHEL 8, AlmaLinux 8,
Amazon Linux 2023 and newer, and on nothing older (RHEL 7, Amazon Linux 2 and Ubuntu 18.04 have a
glibc below 2.28). The Debian package says `Depends: systemd, libc6 (>= 2.28)` and the RPM package
`Requires: glibc >= 2.28`, so `apt` and `dnf` refuse a host below the floor at install time; the
floor is `FLOOR` in `crates/xtask/src/release/glibc.rs`, and `cargo xtask release check-glibc`
fails a build whose binary asks for a newer `GLIBC_` symbol version (`docs/ci-and-release.md`).

| file | what |
|---|---|
| `system-tierstore.slice.d/10-resources.conf` | the resource settings of the slice of the template's instances, `CPUWeight=1000` and the memory floor of both instances, `MemoryMin=9626M`, which the deb and rpm packages install at `/usr/lib/systemd/system/system-tierstore.slice.d/` ([The slice's CPU weight and memory floor](#the-slices-cpu-weight-and-memory-floor)) |
| `tierstore.service` | the unit to place by hand: the binary as `tierstore` run with `/etc/tierstore/config.toml` (from `storage-node.toml`), an account that is not root, a stop that waits for the drain, and the hardening of the other example units |
| `tierstore@.service` | the instance template the deb and rpm packages install at `/usr/lib/systemd/system`: `tierstore@a` and `tierstore@b`, each running `/usr/libexec/tierstore/tierstore --config /etc/tierstore/config.toml`, with no start marker ([The Debian and RPM template](#the-debian-and-rpm-template)) |
| `tierstore.conf` | the sysusers.d entry of the `tierstore` account (no login, no home) |
| `tierstore-cache-volume.service` | the cache volume's unit the deb and rpm packages install at `/usr/lib/systemd/system`: run as root, it makes or takes the file system of `[local_cache.volume]` and the cache directory on it, and `tierstore@.service` requires it and starts after it ([The cache volume](#the-cache-volume)) |
| `tierstore-guard.service` | the nft guard the deb and rpm packages install at `/usr/lib/systemd/system`: it loads `/etc/tierstore/guard.nft` when the host has that file, and `tierstore@.service` wants it and starts after it ([The nft guard unit](#the-nft-guard-unit)) |
| `config.toml` | the example of `/etc/tierstore/config.toml` for the templates (`tierstore@.service`, hostkeeper's template), which the packages install: a cache node over an S3 store with an `s3`, an `fs` and a `mount-provider` interface, so that `tierstore tree put` and `tierstore mount` work with no `--config`; the keys, a cache in the state directory that takes writes, and the store |
| `storage-node.toml` | the example of `/etc/tierstore/config.toml` for `tierstore.service`, whose hardening leaves no writable cache directory and no FUSE mount: a storage node, with one `s3` interface, the keys, and an S3 bucket for each tier |
| `hostkeeper/units/tierstore@.service` | the instance template of the update hook on Linux: `tierstore@a.service` and `tierstore@b.service`, each running `/usr/local/libexec/tierstore/tierstore`, the copy that every start makes of the binary of hostkeeper's release link `current`, with no marker deciding which starts ([Moving to the update hook](#moving-to-the-update-hook)) |
| `hostkeeper/units/tierstore.plist` | the LaunchDaemon of the update hook on a Mac: one job, labelled `tierstore`, running the same copy, which serves the whole Mac, the file system of its `fs` interface included |

The values in the example files are examples (`192.0.2.10`, `s3-hot.example`, `s3.example`, the
bucket names, the sizes): edit them to the setup's. `crates/tierstore/tests/packaging.rs` reads
`tierstore.service` and its files and checks that the command line parses as the binary parses it and names a file
that the binary's loader takes, that no secret is on it or in the file (every key and credential
names a file), that the stop timeout covers the drain, and that nothing starts the unit by itself.
`crates/tierstore/tests/packaging_hostkeeper.rs` reads the files of `hostkeeper/units` and checks
that the template and the plist serve with the copy of the binary (`/usr/local/libexec/tierstore/tierstore`,
never a path inside hostkeeper's package directories) with flags the binary parses, and put the copy in place
at every start through `current` alone (the template's first `ExecStartPre=`, the unit's one `+` line; the plist's program),
that the template has no start condition, runs the file check before it serves, restarts with a growing wait and no start limit,
is enabled at boot, that both wait for the drain, that no secret is on the command line, that the plist is the file the hook bootstraps,
and that the binary takes both templates' command line with the example `config.toml` (`--check-config`).
The unit tests of `tierstore mount` (`crates/tierstore/src/server/verbs/mount_node_tests.rs`) check that the example
`config.toml` gives the verb, which reads `/etc/tierstore/config.toml` when it is given no `--config`, its mount service.


## Installing from a package manager

A user who wants tierstore on a host without hostkeeper has three package channels, besides the
script (`curl -fsSL https://tierstore.dev/install.sh | sh`, which puts the binary in
`~/.local/bin`, checks its SHA-256 and starts nothing) and the tarball. The same steps are in the
install guide (`crates/tierstore/docs/install.md`), which is the site's install page. Every channel serves a release that has passed the install
checks (`docs/ci-and-release.md`); none starts a server.

Homebrew (macOS on Apple silicon, Linux x86_64 and aarch64) puts `tierstore` on the `PATH`:

```sh
brew install komira-ai/tap/tierstore
tierstore --version
```

apt (Debian and Ubuntu, amd64 and arm64) uses the repository `packages.komira.ai`, suite `stable`.
The first lines fetch the repository's key and trust it for this source only (`Signed-By`):

```sh
sudo install -d -m 0755 /usr/share/keyrings
sudo curl -fsSL https://packages.komira.ai/apt/komira-archive-keyring.gpg -o /usr/share/keyrings/komira-archive-keyring.gpg
sudo tee /etc/apt/sources.list.d/komira.sources >/dev/null <<'EOF'
Types: deb
URIs: https://packages.komira.ai/apt
Suites: stable
Components: main
Signed-By: /usr/share/keyrings/komira-archive-keyring.gpg
EOF
sudo apt update
sudo apt install tierstore
/usr/libexec/tierstore/tierstore --version
```

dnf (AlmaLinux, Rocky Linux and RHEL 8 and newer, Fedora, Amazon Linux 2023; x86_64 and aarch64)
saves the repository file, which names the repository's key, then installs:

```sh
sudo curl -fsSLo /etc/yum.repos.d/komira.repo https://packages.komira.ai/rpm/komira.repo
sudo dnf install tierstore
/usr/libexec/tierstore/tierstore --version
```

The `.deb` and the `.rpm` put the binary at `/usr/libexec/tierstore/tierstore` and nothing on the
`PATH`. They add the service account, the unit template `tierstore@.service` and an example
configuration, and start no instance: write `/etc/tierstore/config.toml` and start an instance as
"Starting it" below says. The suite `testing` of the apt and rpm repositories holds a release before
it is promoted; it is for the release process, not for users.

## Placing the binary

The release carries `tierstore-<commit>-linux-x86_64.tar.gz` and
`tierstore-<commit>-linux-arm64.tar.gz`, each with `<tarball>.sigstore.json` and listed in
`SHA256SUMS`. Take the tarball of the host's architecture by its digest, and verify it as every
tarball is verified (`docs/ci-and-release.md`). The release also carries
`tierstore-<commit>-macos-arm64.tar.gz`; the files here are for Linux hosts (a Mac's: `macos/README.md`),
and the install guide (`crates/tierstore/docs/install.md`) covers taking and verifying the macOS
binary.
The tarball holds the binary under its own name and `THIRD-PARTY-LICENSES.txt`, the licences of
the crates linked into it (the units are not in it: place them from `hostkeeper/units`, below;
extracting `tierstore` by name leaves the notice in the tarball):

```sh
tar -xzf tierstore-<commit>-linux-x86_64.tar.gz tierstore
install -d -m 0755 /usr/libexec/tierstore
install -m 0755 -o root -g root tierstore /usr/libexec/tierstore/tierstore
```

With `tierstore.service`, nothing updates it afterwards: whoever runs the setup places the next
binary the same way and restarts the unit. A host that runs the instance units of hostkeeper's
package instead is updated by hostkeeper through `tierstore update-hook`
([Moving to the update hook](#moving-to-the-update-hook)).

## Placing the unit

```sh
install -m 0644 tierstore.conf /etc/sysusers.d/tierstore.conf
systemd-sysusers /etc/sysusers.d/tierstore.conf
install -d -m 0750 -o root -g tierstore /etc/tierstore
install -m 0640 -o root -g tierstore storage-node.toml /etc/tierstore/config.toml
install -m 0644 tierstore.service /etc/systemd/system/tierstore.service
systemctl daemon-reload
```

Then write the four key files, each owned by `tierstore` with mode 0600 or 0400 (the process
refuses a key file that its group or others can read):

- `/etc/tierstore/access.key`: the full key, the one clients that write sign their requests to
  `tierstore` with (`server.access_key_file`). It may do everything the server serves: put, get, head,
  list, delete, and the calls of a multipart upload;
- `/etc/tierstore/daemons.key`: a read-only key (`server.read_only_key_files`), for the daemons that
  read blobs and must not write or delete them. A request signed with it may get and head an
  object, list the bucket (objects, and the open multipart uploads), head the bucket, read its region
  (GetBucketLocation), list the buckets (ListBuckets) and read the settings of the bucket
  (versioning, policy, ACL and the rest, answered as S3 does for a bucket with none set); a put, a delete,
  CreateBucket, DeleteBucket or any call that starts, feeds, completes or aborts a multipart upload is
  answered 403 `AccessDenied`, before its body is read, and changes nothing.
  List one file for each read-only key, to give each reader a key of its own. The access key
  ids of all the keys of one server must differ: a request names its key by its id, so a start
  with two keys that have one id is refused with exit status 2;
- `/etc/tierstore/hot.credentials` and `/etc/tierstore/cold.credentials`: the keys `tierstore`
  signs its requests to the two stores with (`hot_store.credentials_file`,
  `cold_store.credentials_file`). The two tiers may be two stores, and have a key each. A tier
  in an AWS account may have no key file and take an IAM role's credentials instead
  (`credential_source`, see the configuration guide's "AWS credentials"); the `AWS_*` variables
  a source reads are then set in the unit's environment, never on its command line.

Every one of these files holds its key in one of two forms, and the process tells them apart by
the first byte of the file that is not white space: `{` is JSON, anything else is two lines.

```json
{"access_key_id": "AKIDEXAMPLE", "secret_access_key": "the secret"}
```

or, as two lines, the access key id and then the secret access key:

```text
AKIDEXAMPLE
the secret
```

The JSON form is the one that the pack flags of the frontend and of the daemon read
(`--pack-store-credentials-file`), but `tierstore` is stricter than they are: it needs exactly
the two fields, both non-empty strings, and refuses a file with another field, with a field
misspelled or with an empty value. So one file holds both the key that a daemon signs with and
the key that `tierstore` checks only if it has exactly those two non-empty fields; a pack-flags
file that has another field must be trimmed to be shared. `tierstore` takes the values of the
JSON form as they are, without trimming. No message of the process carries a secret.

A role belongs to a key, not to a prefix: a read-only key may read every object of the bucket. A key limited to prefixes is a GC key or a scoped key (below).
A write limited to one object under a prefix is a presigned PUT URL (below).

## Moving to the update hook

hostkeeper puts a new release of tierstore in place through `tierstore update-hook`
(`crates/tierstore/docs/update-hook.md`). The files of `hostkeeper/units` are the units of
hostkeeper's package of tierstore, and hostkeeper installs and links them; nothing here is placed
by hand. There are no slots, no nftables redirect, no polkit rule, no account of the hook's own and
no declaration file (the nft guard is the separate `tierstore-guard.service` of the deb and rpm packages, see
[The nft guard unit](#the-nft-guard-unit)): the hook runs as root, as hostkeeper's step, and reaches the machine through
`systemctl` or `launchctl` only.

On Linux the package has one template, `tierstore@.service`, and the hook alternates between its
two instances, `tierstore@a` and `tierstore@b`. Both run `/usr/local/libexec/tierstore/tierstore`
and serve port 9300: a copy of the binary of the release hostkeeper's link `current` names, which
every start makes first (the template's first `ExecStartPre=`, which runs
`tierstore update-hook install-binary` of that release as root, the unit's one root command),
since hostkeeper keeps its package directories closed to every user but root and the instances run
as `tierstore`; so a restart after a crash, a boot and hostkeeper's force run the binary of the
release `current` names. The second `ExecStartPre=` is the copy with `--check-config`: a file the
process refuses fails the start before it serves, and a start beside a serving instance never
touches the file. An update starts the idle instance, which takes the listening sockets of the live one over
the hand-over socket (`server.handoff_socket` in `/etc/tierstore/config.toml`, which defaults to
`handoff.sock` in the unit's state directory, `/var/lib/tierstore/handoff.sock`, so the file need not name it), and the live one drains and exits 0. No marker file decides which instance starts: both units are enabled and either may start at any time, and a start takes its turn (a lock
beside the hand-over socket, `handoff.sock.start`, held until its control socket is bound) and takes
the sockets of the instance that serves, so of two starts at once the later one serves and the
earlier one drains and exits 0. The hook still writes the markers `/var/lib/tierstore/run-a` and
`run-b`, which no unit of this release reads. A failed start is tried again after 2 s, with a wait
that grows to 60 s, and the unit has no start limit. A host whose releases cannot hand over (a node with `[local_cache]` needs `handoff-cache-v1` as well as `handoff-socket-v1`, and a configuration that leaves the socket out needs `handoff-state-dir-v1`) restarts, and so does a node with a `dir:` hot tier, which the hook reads from the configuration; `mode = "restart"` in the package's params forces it too:
the update then stops the live instance and starts the other, with a gap in serving.

On a Mac the package has one job, `tierstore.plist` (label `tierstore`, installed as
`/Library/LaunchDaemons/tierstore.plist`), and an update is a restart with a gap: `launchctl
bootout`, then `launchctl bootstrap`.

The edits of the host's configuration file (the bucket, the store, the endpoints, `local_cache.budget`)
go into `/etc/tierstore/config.toml` on Linux and `/usr/local/tierstore/etc/tierstore.toml` on a
Mac, the files the two units name. `packaging/macos/tierstore.toml` is the example of that
file for a Mac (only a read cache on loopback, its proxy id from hostkeeper's facts file, its upstream the storage nodes' S3 servers); the file has the Mac's `fs` interface, so that the one process serves the mount; the declaration and plist that directory held for the earlier update path are removed.

## Presigned PUT URLs

A client that holds a presigned URL writes one object with a plain `PUT` of the URL: the server
checks SigV4 query-string authentication as the AWS documentation has it (`X-Amz-Algorithm`,
`X-Amz-Credential`, `X-Amz-Date`, `X-Amz-Expires`, `X-Amz-SignedHeaders`, `X-Amz-Signature`;
payload `UNSIGNED-PAYLOAD`; `host` signed), so any SDK presigner or `tierstore::server::presign_put`
makes one. Only a presigning key (`server.presign_key_files`, once per key, mode 0600) can sign a URL; the
full and read-only keys cannot, and a presigning key is refused for any request signed in the
header. The file holds the key and its ceiling, all required (a file without one is refused at
start):

```json
{"access_key_id": "uploads-presign", "secret_access_key": "the secret",
 "ceiling": {"prefix": "uploads/", "max_expires_secs": 600, "max_object_bytes": 134217728}}
```

A URL is good for one `PUT` of a key that starts with the prefix (after the path is decoded: no
`..` or `.` segment, no character XML 1.0 forbids, never `_journal/`, `_tiering/` or `_entries/`), with an
`X-Amz-Expires` of at most the smaller of `max_expires_secs` and `server.presign_max_expires` (default
15m), and a body of at most `max_object_bytes` (5 GiB at most, the S3 single-PUT limit; each key file chooses its own), checked on
`Content-Length` and on the bytes received (and held to `server.max_request_bytes`, 256 MiB by default, too: a key with a larger
cap needs that raised, and the smaller of the two applies; the body is streamed to the tier and
never held whole). It is refused from `X-Amz-Date` plus `X-Amz-Expires` on, with no grace. The
object appears only after a complete body, a second `PUT` of the key is `412`, and no multipart
call, `If-Match`, read, list or delete is allowed. The signature does not cover the body, so the
reader of the object must check its content. The query string is never logged.

A secret is never on the command line or in the environment: the process reads no environment
variable, and the unit sets none.

## GC keys

A GC key (`server.gc_key_files`, once per key; JSON of `access_key_id`, `secret_access_key` and `prefix`,
mode 0600, not a symbolic link, owned by the user the server runs as) is for the process that
collects the objects that presigned PUTs wrote. It signs in the header only (a presigned URL signed
with it is refused) and may do these, only for a key that starts with its prefix (which ends in `/`)
and is longer than it:

| call | allowed |
|---|---|
| ListObjectsV2 | with a `prefix` inside the key's; a list with no prefix or another is 403, not filtered |
| ListMultipartUploads | with a `prefix` inside the key's, the open uploads under it; no prefix or another is 403, not filtered |
| HeadObject | yes |
| DeleteObject | yes: from both tiers, on the entry of the key as for any delete |
| DeleteObjects (`POST ?delete`) | no: the keys are in the body, which is not read |
| AbortMultipartUpload | of an upload of such a key |
| GetObject | no: a GC key never reads a body |
| put, part, start or completion of an upload, copy, CreateBucket, HeadBucket, GetBucketLocation, ListBuckets, the reads of the settings of the bucket | no |
| `_journal/`, `_tiering/`, `_entries/`, any key outside the prefix, the prefix itself | no |

A call the key may not do is refused with 403 `AccessDenied` without its body being read. The
refusals are made in this order: the signature and key id, the method, the decoding of the path and
query (400, or 404 for an unknown bucket), the checksum headers (400 or 501), and last the key or
list prefix; so a call that is both refused and malformed may get the malformed-request error. A delete by a GC key is not
create-only; it is the only way an object leaves the prefix that presigned PUTs write.

## Scoped keys

A scoped key (`server.scoped_key_files`, once per key; mode 0600, not a symbolic link, owned by the user
the server runs as) reads, creates and deletes under prefixes that its file lists, and does nothing
else. It is for a process that must touch some prefixes of the bucket and not the rest, and that
neither replaces nor deletes what it did not write. It signs in the header, and
signs presigned GET URLs for objects under its read prefixes (see Presigned GET URLs; a URL of it for
any other method is refused). The file is JSON of exactly these five fields, all required:

```json
{"access_key_id": "writer-1", "secret_access_key": "the secret",
 "read_prefixes": ["data/"],
 "write_prefixes": ["data/writers/writer-1/"],
 "delete_prefixes": []}
```

A read prefix lets the key list as well.

Every prefix ends in `/` and is not empty. None may be `_journal/`, `_tiering/` or `_entries/`, be under one, be
a prefix of one, or have one as a segment (`data/_journal/`); a file that has one is refused at
start. A list may be empty, but a key whose lists are all empty is refused, since it could do
nothing. The lists may overlap: a prefix in `read_prefixes` and in `write_prefixes` is one the key
reads and creates under. A key file that is refused (bad JSON, a missing or unknown field, a bad
prefix, a mode other than 0600) exits 1 at start with a message that names the key and the file and
never the secret, as a bad GC key file does. The access key id differs from those of all other
keys: two keys with one id are refused with exit status 2 (the command line does this; a
`ServerConfig` built in code, as a library user does, is not checked for distinct ids by the server).

A call is allowed only for a key (or, for a listing, a `prefix` parameter) that starts with a prefix
of the list the call needs, after the path is percent-decoded and with no `..` or `.` segment (a path
segment, text between `/`, that is exactly that) and no character XML 1.0 forbids (U+0000-U+0008, U+000B, U+000C,
U+000E-U+001F, U+FFFE, U+FFFF) in it. A key must be longer than the prefix: the prefix itself is not an object.
A key or a listing `prefix` with such a segment or character is refused, even inside a prefix; a name that only has dots
in it (`a..b`, `.hidden`) is a name, and tab, line feed, carriage return, U+007F and the C1 controls are allowed.

| call | list | allowed |
|---|---|---|
| GetObject | `read_prefixes` | yes, whole or by range |
| HeadObject | `read_prefixes` (a GC key: its list prefix) | yes |
| ListObjectsV2 | `read_prefixes` (a GC key: its list prefix) | with a `prefix` parameter inside such a prefix; no prefix or another is 403, not filtered |
| ListMultipartUploads | `read_prefixes` (a GC key: its list prefix) | the same rule: a `prefix` inside such a prefix |
| PutObject | `write_prefixes` | create-only: no `If-Match`, and `If-None-Match` absent or `*`; a key that exists is `412 PreconditionFailed` |
| CreateMultipartUpload, UploadPart, CompleteMultipartUpload | `write_prefixes` | of a key inside a write prefix, each call checked |
| AbortMultipartUpload | `write_prefixes` (a GC key: its abort prefix) | of an upload of such a key (a delete prefix does not allow an abort) |
| DeleteObject | `delete_prefixes` | from both tiers, on the entry of the key as for any delete |
| DeleteObjects (`POST ?delete`) | none | no: the keys are in the body, and only the full key calls it |
| a put with `If-Match` or any other `If-None-Match` | none | no: a scoped key never replaces |
| a copy (`x-amz-copy-source`, CopyObject or UploadPartCopy) | `read_prefixes` for the source and `write_prefixes` for the destination | of a source such a key may read into a key it may write; a CopyObject creates only (`412` if the key exists) |
| the calls on the bucket (CreateBucket, HeadBucket, GetBucketLocation, the reads of its settings, delete) and the root (ListBuckets), any other method | none | no |
| `_journal/`, `_tiering/`, `_entries/`, any key outside the list the call needs | none | no |

The lists are not interchangeable: a write prefix does not let the key read what it wrote (add the
prefix to `read_prefixes` too), and a read prefix does not let it write. A key with a write
prefix and no read prefix can still learn that a key exists, by the `412` of a put over it. A
call the key may not do is refused with 403 `AccessDenied` without its body being read. The refusals are made in the order
of the GC key's (see above): the signature and key id, the method, the decoding of the path and
query, the checksum headers, and last the key, the listing prefix and the conditions of the put; so
a call that is both refused and malformed may get the malformed-request error.

Two uses, for clients that keep their objects in a tierstore bucket:

- **A client that writes only its own objects**, a pack store for example (a client set up with
  an endpoint and a credentials file in the JSON form of the key above). The client reads objects
  that other processes wrote under `data/` and writes its own under `data/writers/<writer>/`,
  where `<writer>` names it, one key `data/writers/<writer>/<boot>/<sequence>` for each object. It
  writes with a plain `PUT` with `If-None-Match: *`, one request for an object, and reads with
  ranged `GET`s. So the key is `read_prefixes: ["data/"]`,
  `write_prefixes: ["data/writers/<writer>/"]`, `delete_prefixes: []`. With no delete prefix, the
  best-effort deletes such a client makes are refused with a logged warning and change nothing: a
  pack store, for one, removes its create-only self-test object
  (`data/writers/<writer>/<boot>/selftest`, one small object left for each start of the client)
  and the object of a write that failed. To have them removed, give
  `delete_prefixes: ["data/writers/<writer>/"]`: the key then deletes only what the client itself wrote.
- **An append-only history** (a writer set up with `--history-objects
  's3://<bucket>/history?endpoint=...&conditional-put=true'`, the key
  pair in `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`). The history objects are under
  `history/`. The writer makes only create-only single `PUT`s with `If-None-Match: *`
  (without `conditional-put=true` it is a plain `PUT`, and tierstore answers a retry of a chunk
  whose first reply was lost with `412`, which the writer does not take for "already there", so it
  retries the chunk for good: keep `conditional-put=true`) and the reader makes only ranged
  `GET`s; neither lists, deletes, overwrites or starts a multipart upload (the code makes no list or
  delete call at all, so the expiry of old objects is for a lifecycle rule of the bucket, not the
  server, and a sweeper that deletes would need `delete_prefixes: ["history/"]`). So the key is
  `read_prefixes: ["history/"]`, `write_prefixes: ["history/"]`, `delete_prefixes: []`.

## Presigned GET URLs

A presigned GET URL lets a client that holds no S3 key read one object for a short time with a
plain `GET` of the URL. The process that starts a job signs it with a key that may read (SigV4
query-string authentication, the algorithm of every AWS SDK presigner); tierstore checks it. No
new flag and no new key file: the key is the full key, a read-only key or a scoped key the server
already has. It works on a storage node and on a cache node.

The URL carries `X-Amz-Algorithm`, `X-Amz-Credential`, `X-Amz-Date`, `X-Amz-Expires`,
`X-Amz-SignedHeaders` (`host` at least) and `X-Amz-Signature`; the payload is the literal
`UNSIGNED-PAYLOAD`. It has the rights of its key and no more: a URL of the full or a read-only key
reads any object a header-signed request of that key reads, and a URL of a scoped key reads an
object under one of its `read_prefixes` and is `403` for any other. A GC key and a presigning key
sign no read URL (a URL naming either is refused). A URL is good from its `X-Amz-Date` for at most
`server.presign_max_expires` (default 15 minutes), counted on the server's clock, so a URL made by a
service whose clock runs ahead of the server's must be made shorter than the cap by at least that
skew. It is a bearer credential: whoever holds the URL can replay it until it expires, and on
plain HTTP anyone on the path can read it, so use TLS where that matters.

A valid URL allows `GET` or `HEAD` of one object, whichever method it was signed for, with or
without a `Range` header (the header is not signed, so one URL serves any number of ranges: that
is how a large object is fetched in parallel parts and put together). Everything else is `403
AccessDenied` before any body is read:

| request | answer |
|---|---|
| GET or HEAD of an object the key may read, whole or ranged, with the method the URL was signed for | served |
| a scoped key's URL for an object outside its read prefixes | 403 |
| PUT, POST or DELETE of anything (parts too) with the URL of a key that reads | 403 |
| a listing, a call on the bucket or the root | 403 |
| GET or HEAD with `response-content-type`, `-disposition`, `-encoding`, `-language`, `-cache-control` or `-expires` signed into the URL | served, with that header set (see Response headers of a GET) |
| GET with `partNumber`, `uploadId`, `uploads` or any other parameter than the seven above, `x-id` and the six `response-*` ones | 403 |
| a URL that is expired, has `X-Amz-Expires` of zero or over the cap, is malformed, is signed with another secret, names a key id the server does not have, or was edited after it was signed | 403 |

A program in Rust that links the `tierstore` library with its `server` feature makes the URL with
`tierstore::server::presign_get(&key, &request)`, as `presign_put` makes a PUT URL (see Presigned
PUT URLs); any SDK presigner makes the same URL.

### Response headers of a GET

A GET or HEAD of an object, signed in the header or in a presigned URL, may carry `response-content-type`,
`response-content-disposition`, `response-content-encoding`, `response-content-language`,
`response-cache-control` and `response-expires` in its query, and the answer (200 or 206, and the
HEAD) carries that header with the value given, in place of the object's own (the content type of an
object is `application/octet-stream`), as S3 answers. The value is sent as it was given; a value that
is not a header value (a line feed, a NUL) is `400 InvalidArgument`, and a parameter with an empty value
is not applied. A 304, a 412 and every error answer carry none of them. A presigned URL signs the
parameters with the rest of its query, so one added after the URL was made is `SignatureDoesNotMatch`.
A GET or HEAD with one of the parameters and no signature at all (no `Authorization` header and no SigV4
parameter in the query) is `400 InvalidRequest` ("Request specific response headers cannot be used for
anonymous GET requests."), as S3 answers, and not the `403` of an unsigned request without them.

## The configuration file

`tierstore --config <path>` reads one TOML file, the only place the data path is described: the
interfaces it serves (`[[interface]]`), the tiers, the key files, the limits and the reconciler's
settings. The process takes no flag for any of it: the flags of earlier builds that did are
refused at the start, with exit status 2 and the key that replaces each. The unit above gives the
file, and nothing else. `crates/tierstore/docs/configuration.md`
lists every key with its default and what the loader refuses; this section has what only the
packaging needs. The example for the unit is `storage-node.toml`, placed as
`/etc/tierstore/config.toml`; it lists one `s3` interface, the full and one read-only key, and
an S3 bucket for each tier. `crates/tierstore/tests/packaging.rs` loads it with the binary's own
loader. The example of the templates, `config.toml`, is a cache node's (see "A cache node" and
"The mount provider of a cache node" below); `crates/tierstore/tests/packaging_hostkeeper.rs` has
the binary check it with `--check-config`.

A file holds no secret, and a message about it repeats no value except a `[[policy]]` prefix (a
prefix is a key name, not a secret) and the address of an interface that is listed twice: a syntax
refusal names the line, the column and the key; any other refusal names the key. A number above
9223372036854775807 (the largest TOML integer) cannot go in a file.

A file has one of four shapes, told apart by its tables: a storage node (`[server]`,
`[hot_store]` and `[cold_store]`, `[[interface]]` entries (an `s3` one is needed, an `oci` one,
the registry front, is optional) and `[[policy]]`), a cache node (`[server]`,
`[local_cache]` and `[cold_store]` with no `[hot_store]`, the same interfaces, and `[[policy]]`),
which is a read cache (see "A cache node" below), a storage node with a cache in front of its
own proxy (all three tables; see the end of "A cache node"), and a front over the cold tier
(`[cold_store]` alone, the fronts over the cold store with nothing kept on the node).

### A cache node

A file with `[local_cache]` and `[cold_store]` and no `[hot_store]` runs a read cache in front of
one upstream: typically an S3 endpoint that is the tierstore of a storage node, read with a
read-only key. It has no entries, no lease and no reconciler; the only things that run beside the
front are the fills that a miss starts and the eviction pass. It is not a tier that is written to:
every call but GET and HEAD (a put, a part, the start or completion of an upload, a delete, a copy,
CreateBucket) is refused 403 `AccessDenied` with a message that says this is a read cache, before
the body is read. The key files of `[server]` are those of the front, as for a storage node.

With `write_through = true` in `[local_cache]` (default `false`) the node takes the writes its keys
may do and sends each to the upstream; the answer is given only after the upstream has the object,
and a put (create-only or plain) under a `cache = true` policy is also kept on the node, so the next read of
it is a hit (a multipart upload is not kept: the first read fills it; see "What a put keeps"
below). Create-only
puts (`If-None-Match: *`), plain puts (no `If-None-Match`), presigned PUTs, multipart uploads (start, part,
completion, abort) and deletes go to the upstream; the roles of the full, read-only, scoped,
presigning and GC keys apply as on a storage node, and a copy is still refused. A put or a
completion with `If-Match` (the full key's, with no `If-None-Match`) goes to the upstream with its
`If-Match`, and the upstream compares the ETag and replaces in one step: another ETag is `412
PreconditionFailed`, a key with no object `404 NoSuchKey` (`NoSuchUpload` for a completion of an
upload that is not open), and the answer to a put that replaced carries the new `ETag`; of two
writers that name one ETag, one replaces and the other gets 412. The cache forgets the key before
and after such a write and keeps no copy of it: the next read fills the object. An upstream of two
tiers does not replace on a tag and answers it 501 `NotImplemented`, saying why, unless it has
`hot_store.stable_etags` on: then it judges a put's `If-Match` on the object's write token, and a put
whose key changed while it waited for the key's lock is `409 ConditionalRequestConflict`. A create-only put makes one HEAD of the key at the upstream before the body is
read, and answers 412 at once if the object is there; the upstream's conditional put is the
arbiter of two writers. A plain put makes no HEAD: it is sent to the upstream as its plain put and
replaces the object where the upstream does (a proxy on `active-marks`, an S3 bucket; a proxy on the
entry protocol creates only and answers 412 for a key it holds). The cache forgets its older copy of
the key before the put and when the upstream has answered, also when it refused, and keeps the new
copy under the tag the upstream answered; two puts of one key at once, one of them plain, keep no copy. A full upstream (507) is 503 `SlowDown` with `Retry-After`; an upstream that
does not answer is 503. A delete drops the cache's copy and then deletes at the upstream, and a fill
that was reading the object does not keep it; the completion of an upload drops the cache's copy of
the key. Listings leave out the keys under `_journal/`, `_tiering/` and `_entries/`, always. The upstream key
must now be one that writes: with `write_through` the start does not test the upstream (tierstore
verifies nothing of the stores it is given; see "What tierstore requires of a store" below), so a
key that may not write shows as the failure of the first write, and an upstream that cannot be
reached as the error of the first request. The upstream's key is also the cache's: only the front's roles keep one client from another's objects.
The start line then says `mode=write-through-cache`.

What a put keeps. The body of a put (create-only or plain) under a `cache = true` policy is copied into
`.stage/` as it streams to the upstream. When the upstream has acknowledged the object, the node
takes the object's tag from the upstream's answer to the put (S3's `ETag`, which for a large body is
not an MD5; where the answer has none, one HEAD asks for it), puts the copy in the cache, and then
answers 200. The
copy is best effort and never fails the put: if every keep slot is busy (`max_concurrent_keeps`),
the object does not fit the budget, the stage directory cannot be written, the HEAD fails, the disk
falls behind the body, or the object was deleted or replaced meanwhile, the copy is dropped, the put is still
200 with the object at the upstream, and the skip is counted. The body is written to the stage file
by a task of its own through a queue of at most 16 chunks and 4 MiB (the bytes bound the memory,
whatever the size of the chunks; at most `max_concurrent_keeps` times 4 MiB in all), so a slow or
hung disk never makes the upload wait: the copy is dropped instead. Once the upstream has
acknowledged the object, the rest of the keep runs on its own task, so a client that goes away at
that point does not leave a half-made copy. The put is answered when the upstream has answered
(or, with `keep_wait` set, after waiting that long for the task at most); the task ends within
`keep_deadline` with the object kept or abandoned. A read of a key
whose copy is still being made never waits for it: it is answered from the upstream. The eviction
pass that a kept object may call for runs on its own task, and the put does not wait for it. A link
that is under way when a copy is abandoned cannot be called back and is undone when it ends; if its
thread never returns (a disk that hangs for good) the staged file and a reference to the cache stay
until the process ends, and the undoing may remove the entry of a fill of the same key made after
the abandonment, which costs one more trip to the upstream and never serves stale data.
A key named by its content (`cas/l/<sha256>`) is hashed as the body streams, copied or not;
a body that does not hash to the name is answered 400 `BadDigest`, the upstream stores nothing, and
nothing is kept. A body that is cut leaves nothing at the upstream or in the cache.
`/metricz` has `tierstore_cache_writes_through_total` (puts the upstream took),
`tierstore_cache_write_exists_total` (puts answered 412) and
`tierstore_cache_write_keep_skipped_total{reason}` with the reasons `budget` (also a body of no
declared length), `io`, `busy`, `head`, `deleted`, `slow` (the disk did not keep up), `deadline` (the copy was abandoned) and `read_only` (the cache does not hold the lock of its directory, so it copies nothing);
`tierstore_cache_keeps_expired_total` counts the puts answered before their copy was done.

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
scrub_rate = "50MiB/s"

[cold_store]
kind             = "s3"
bucket           = "tierstore"
endpoint         = "http://s3-upstream.example:9300"
credentials_file = "/etc/tierstore-cache/upstream-read.key"

[[policy]]
prefix = "data/"
cache  = true

[[policy]]
prefix = "logs/"
cache  = true

[[policy]]
prefix = ""
cache  = false
```

What it keeps: a key is kept if the longest `[[policy]]` prefix that holds it says `cache = true`
(and it is not under `_journal/`, `_tiering/` or `_entries/`: a GET, ranged GET or HEAD of such a key is refused with 403 `AccessDenied` without a look at the disk or the upstream, and a listing leaves them out). Every other key that is not kept, and every other listing, goes to the upstream as it is and is never kept. A HEAD, GET or ranged GET of a kept object is answered from the
disk and makes no call to the upstream. A GET of an object that is not there reads it from the
upstream in chunks of 8 MiB into `<path>/.stage/`, hashing the bytes as they pass, and links it into
`<path>/obj/<aa>/<bb>/<hex>` (raw bytes, mode 0444; `<hex>` is the SHA-256 of the key, or, for a
key `cas/l/<sha256>`, the SHA-256 in the key, which the bytes must hash to or the fill is
discarded and counted, and the read is answered with an error, since the upstream's bytes are known
to be wrong) only when the object is whole; a sidecar `<hex>.meta` holds the key, the
size, the hash of the bytes and the upstream's tag. The misses of one key share one fill. A ranged
GET of an object that is not there fills the whole object if it is at most `whole_fill_limit` (64
MiB by default), and otherwise passes the range through and keeps nothing; each such ranged read
costs the upstream a HEAD and a GET. A node that serves container layers through the registry front
(see The registry front) should raise the limit to its largest layer: a layer over it is never kept. A fill that fails (a short body, an object written over
while it was read, an upstream error, a directory that cannot be written) never fails the reader for
the cache's reasons: the reader is answered from the upstream. A kept object is never checked
against the upstream again, and a hit is not hashed again (the scrub below does that, later): put
`cache = true` only on prefixes whose objects are never rewritten (the content-addressed ones), and
note that the start reads the sizes of the files, not their bytes. Anyone who may read through the front may read everything the upstream's
read key can read, so give each client a scoped key. The directories the cache makes are mode 0755
whatever the umask.

Memory. A fill holds one chunk (8 MiB) at a time, so the memory of the fills is at most
`max_concurrent_fills` chunks (4 by default: 32 MiB). A miss of a key with no fill running, when
that many fills are running, does not wait for one: it is served from the upstream as a
pass-through, keeps nothing, and is counted in `fills_skipped_total` and `fills_skipped_busy_total`.
The misses of a key whose fill is running share it and need no slot. A pass-through is not retried:
the object is filled by the next miss of its key that finds a free slot, so with every slot busy
for long, as under a sustained cold load, new keys are warmed more slowly (watch
`fills_skipped_busy_total`; raise `max_concurrent_fills` if it climbs). That bound is only for the
fills. A read of the cache is streamed: a hit is read from its file, a miss is given to the client
as the fill writes the bytes (every reader of a key reads the staged file through the descriptor
the fill writes it with, never a copy in memory), and a pass-through is read from the upstream a
chunk at a time, so a GET holds at most two chunks of 8 MiB in memory (the front keeps the last one
back) whatever the size of the object. The last chunk of the bytes a client asked for is held back
until the fill has checked the object, so a ranged read of an object of at most 64 MiB waits for
the whole fill before its last chunk. A `cas/l` object whose bytes do not hash to its name, or an
object written over during its fill, ends the response with an error (the connection is closed,
and a client never sees a complete answer), and nothing is kept. A write or delete through the
cache that comes during a fill, or a fill that fails for a reason of the cache, is finished from
the upstream: a reader given no byte is answered as if there had been no fill, and one given
bytes goes on only if the upstream still has the version they came from (otherwise its response
ends with an error). A read of more than one chunk from the upstream is held to the version it
began with (a HEAD before the first chunk and another before the last); the bytes of a `cas/l`
object read from the upstream this way are not hashed, as a pass-through never was. A client that
stops reading keeps the unlinked file of an object that is evicted meanwhile, with its blocks,
until the connection's idle time ends it; those blocks are outside the budget. The cache needs the upstream to give a content tag (an entity tag, a checksum) that changes with the bytes: a fill of an object whose tag is empty, and a read held to one version, are refused with `Unsupported`, since a same-size overwrite could not be seen. A storage node
still holds the bytes of a GET whole. A fill that panics or is cancelled frees its slot and its
key, and the readers that waited for it get a 503 (`fill_failures_total{reason="aborted"}`).

Scrub. A hit is not hashed again, so a background scrub reads the objects at `scrub_rate` (16 MiB a
second by default) and hashes each against the digest it must have: the name for a key
`cas/l/<sha256>`, and for any other key the `sha256` that the sidecar recorded at the fill (every
sidecar has it, so every object is checked). An object whose bytes do not match, or whose sidecar
can no longer be read, is removed from the index and the disk, counted in
`scrub_mismatches_total` and named on stderr; the next read of its key fills it again from the
upstream. The scrub walks the objects in name order, takes the names at the start of a round, and
starts over when it is done; it reads an object to its end, so one object larger than the rate is read
in one go and the next reads wait until the rate has paid for it. It never drops an object whose
fill is still ending, and never one whose file was replaced after it was read. A file or a sidecar that
cannot be read (a failing disk, out of descriptors) is left alone and counted in
`scrub_errors_total`; a sidecar that is missing or does not parse drops the object. The bytes are
hashed in chunks of 1 MiB and a shutdown ends the pass at the next chunk; inside one object the
read is not paced. A round (every object once) starts at most once in `scrub_min_round`. An
object whose check panics is counted in `scrub_errors_total` and skipped for the round. `scrub_rate = "off"`
turns it off; a restart still checks sizes only. A hard link that a job holds to a dropped object
keeps the old bytes for that job: the scrub removes the cache's name only.

Eviction keeps the cache under `budget` bytes: above `high_water` percent of it, and when the free
space of the file system (`statvfs`) is under `free_floor` percent, a pass removes the least
recently used objects until the cache is at `low_water` percent and the free space is back at the
floor. The order of use is in memory, seeded at start from the times of the files and written back
to them (once for each object each pass); an object with a link count over one is in use by another
tree, so it is skipped, counted and stays charged to the budget. A fill is skipped, and counted,
when the object is larger than the budget or would take the cache, with the fills that are running,
above `critical`. The free-space floor is a trigger of the eviction and nothing else: it does not
stop a fill, so on a disk that the jobs fill, the cache may fill the file system below the floor
until the next pass (every 10 seconds) frees it. The start refuses (exit status 2) a `budget` larger
than the size of the file system less `free_floor` percent of it; a file system whose size cannot be
read, or that reports 0 bytes, is not judged: the start warns on stderr and goes on. The files of
`.stage/` are never evicted and are removed at start. `put_permit_wait`, like `max_concurrent_puts` and `put_min_bytes_per_sec`, is accepted in
`[server]` of a cache node and does nothing there without write-through, since the node answers every
put 403.

| key | what |
|---|---|
| `local_cache.path` | the directory of the cache, made if it is not there; put it on the file system that jobs' scratch is on, outside every job's mount |
| `local_cache.layout` | `"digest-v1"`, the only layout: raw bytes, hard-linkable |
| `local_cache.budget` | the bytes the cache is meant to hold: a number, or a string such as `"40GiB"`; needed |
| `local_cache.high_water` | percent of the budget above which a pass evicts (default 90) |
| `local_cache.low_water` | percent of the budget a pass evicts down to (default 75, below `high_water`) |
| `local_cache.critical` | percent of the budget above which a fill is skipped (default 95, not below `high_water`) |
| `local_cache.free_floor` | percent of the file system that is kept free (0 to 99, default 10): below it a pass evicts, even under the budget; it does not stop a fill, and `budget` may not be above the file system's size less the floor (exit status 2), unless its size cannot be read or is 0, which the start warns of and does not judge |
| `local_cache.max_concurrent_fills` | the most fills that run at once (1 to 64, default 4); a miss that finds them all running is served from the upstream and kept nowhere |
| `local_cache.max_concurrent_keeps` | the most puts (create-only or plain) that are copied into the cache at once (1 to 64, default 8), apart from the fills; a put that finds them all running succeeds and is not kept |
| `local_cache.read_buffers` | the buffers of 1 MiB the S3 front reads the cells of large objects into from disk, a pool used again (2 to 65536, default 128, so 128 MiB); a GET holds two from its first cell to its end, and one that finds fewer free waits for them and is never refused |
| `local_cache.keep_wait` | the longest a put waits, once the upstream has the object, for its copy to be put in the cache (default `0s`: the put is answered when the upstream has answered). Past it the put is answered 200 and the copy is finished in the background; counted in `tierstore_cache_keeps_expired_total`. Safe because the upstream already holds the object: a read of it that misses costs only the trip, so read-your-write on the node is best effort past this wait |
| `local_cache.keep_deadline` | the longest a copy takes in all, from the upstream's acknowledgement (default `60s`, above 0 and not below `keep_wait`); a copy that is not done by then (a hung disk or upstream) is abandoned: its stage file is removed, its slot and room are given back, and it is counted as `deadline` |
| `local_cache.write_through` | `false` by default: a read cache that refuses every write with 403 before the role of the key is looked at. `true`: the node takes the writes its keys may do and sends each to the upstream, which must be written with a key that may write; the upstream is not tested at start. With it, `local_cache.upstream_level` and `local_cache.outbox`: `local_cache.upstream_level` is `"hot"` (the default) or `"cold"`, the level of acknowledgement a write reaches once the upstream has it (`"cold"`: the upstream is the final store, so a write that asks `x-tierstore-ack: cold` is answered `cold`; with `"hot"` that ask is refused 501; a storage node with a cache refuses `"cold"`); `local_cache.outbox` is the table `[local_cache.outbox]` of a node that writes behind, with `path` (absolute, apart from the cache directory) and `budget` (above 0), both required, which this release checks and makes no directory of. A policy's `ack`, `writers` and `order` and the header `x-tierstore-ack` are in `crates/tierstore/docs/configuration.md`, "The levels of acknowledgement of a write" |
| `local_cache.volume` | the table `[local_cache.volume]`: the file system `local_cache.path` is on, which the cache volume's unit of the deb and rpm packages makes or takes before an instance starts; `mount` (required; `path` must be below it), and for an image, `image` and `size` (a whole number of 4 KiB blocks, required with `image`). Left out, the cache directory is wherever the host put it ([The cache volume](#the-cache-volume)) |
| `local_cache.whole_fill_limit` | the most an object may be for a ranged read of it to fill the whole of it: a number or a size such as `"512MiB"`, from 1 byte to the `budget` (default 64 MiB); a larger object is passed through and kept nowhere. A fill reads 8 MiB at a time whatever the limit, so raising it does not raise the memory of the fills |
| `local_cache.pin_limit` | the most bytes of cached objects that trees may pin against eviction: a number or a size such as `"20GiB"`, from 0 to the `budget` (default half the budget); a pin that would take the pinned bytes over it is refused and the object is kept by recency only |
| `local_cache.cache` | `true`, the default; `false` is refused (leave `[local_cache]` out to run without a cache) |
| `local_cache.scrub_min_round` | the least time between the starts of two rounds of the scrub (default `"1h"`; at least `scrub_tick`, `"1s"` unless that is set, or `"0s"`: a round starts as soon as the last is done): a small cache is not read again and again at the rate |
| `local_cache.scrub_rate` | the bytes a second the scrub reads, a size and `/s` such as `"50MiB/s"` (default `"16MiB/s"`); `"off"` turns the scrub off |
| `local_cache.pass_interval` | how often the eviction pass runs (1ms to 1h, default `10s`) |
| `local_cache.lock_interval` | how often a cache that does not hold the lock of its directory tries it again, and one that holds it checks that the lock file is still the file at the path (1ms to 1h, default `1s`) |
| `local_cache.scrub_tick` | the time between two ticks of the scrub (1ms to 1h, default `1s`); `scrub_rate` stays a rate in bytes a second, and `scrub_min_round` may not be shorter than a tick |
| `local_cache.listing_calls` | the most pages of the upstream one listing reads to make up for the names it leaves out (1 to 1000000, default 100); a listing that needs more is answered 503 |
| `local_cache.forget_limit` | the most keys a read-only cache remembers it deleted or replaced through the upstream (1 to 100000000, default 65536); past it the cache is emptied when it takes the lock |
| `local_cache.fill_chunk` | the bytes a fill reads from the upstream at a time (4KiB to 1GiB, default `8MiB`) |
| `local_cache.keep_queue_bytes` | the most bytes of a put's body that may wait for the disk before its copy is dropped (1 byte to 1GiB, default `4MiB`) |
| `local_cache.fill_socket` | read and ignored, with a line on stderr: no fill socket is served, the file system of an `fs` interface calls the cache in the process (see crates/tierstore/docs/configuration.md) |
| `local_cache.fill_socket_concurrency` | the most fills of the file system the cache runs at once (1 to 1024, default 16), a pool apart from `max_concurrent_fills` |
| `local_cache.fill_socket_wait` | the longest a fill of the file system waits for a permit of that pool (1ms to 1h, default `60s`) |
| `local_cache.put_ingest` | a Mac's: the root of the jobs' put directories (those under `put_ingest_prefixes`), whose committed objects the node stores and removes; an absolute path apart from the cache, and it needs `write_through = true` (default none: nothing is ingested; see `crates/tierstore/docs/operations.md`, "The put ingest") |
| `local_cache.put_ingest_prefixes` | the key prefixes the put ingest's directories are at or under, at any depth, as `fs.put.prefixes` (default `["cas/b/"]`; the Macs' file names it: jobscheduler's agent makes `cas/b/<build>/<nonce>`) |
| `local_cache.revalidate_after` | how old a hit may be (since its entry was filled or last checked) before one HEAD to the upstream checks it, comparing the version and never reading the body; unset, the default, never checks, and `0s` checks every hit. A changed or missing object drops the entry and the read goes upstream; a HEAD that fails serves the cached copy and is logged and counted. A `[[policy]]` with `cache = true` may set its own `revalidate_after`, which its keys take in place of this one; an object named by its hash (`cas/l/<sha256>`) is never checked |
| `local_cache.head_before_put` | `true`: a create-only put first asks the upstream for the key with one HEAD and refuses a key it holds before the body is read. `false`: the put goes to the upstream as it is; for an upstream that refuses a key it holds before it reads the body (a proxy whose format is `active-marks`), where the HEAD is three requests more for every put of a new key. Left out (the default), only a proxy of two tiers in the process is asked; an `s3` upstream is not, as S3 refuses a key it holds by the put's own `If-None-Match: *`. Set `true` for an `s3` upstream that is the front of a tierstore proxy under the entry protocol |
| `cold_store.endpoints` | a list of exactly one endpoint, in place of `endpoint`: several are refused as not supported yet, since the cache reads from one upstream |

`[cold_store]` is the upstream: any `kind` (an `s3` bucket, with `endpoint` and a `credentials_file`
of a read-only key, in practice, or of a key that writes with `write_through`), and without `skip_checks` and the keys of the reconciler. `[server]`
is as for a storage node, without `backend_check_wait`. A `[[policy]]` with `cache = true` is needed.
The three tables `[hot_store]`, `[local_cache]` and `[cold_store]` together are a storage node with
a cache in front of its own proxy: the S3 and OCI fronts read through the
cache, the cache reads from and writes to the proxy, `write_through` is true (left out or given;
`false` is refused), and the upstream is the proxy, so the table's `write_through` row below does
not apply to it.
The cache path may not be a tier's directory, inside it or around it. The start line says
`mode=storage-cache`. The node's tables are a storage node's, and the cache's those of this section.

At start the process makes the directory, removes what a fill that was running left in `.stage/`,
reads `obj/` back (an object whose sidecar does not say what the file holds is deleted), and asks
the file system under the cache four questions with a probe object: a second link to a name that
exists is refused (`create-only`), a name made by a link shows the whole file (`atomic-visibility`),
the bytes read back are the bytes written (`raw-bytes`), and the link count reports the second
name (`st_nlink`). A file system that answers one wrongly is not served over: the process says which
check and exits with status 3. The upstream is not asked anything at start. On SIGTERM the process drains as a storage node does.

`GET /metricz` is not signed, and a bucket cannot be called `metricz`. It answers in the Prometheus
text format, `tierstore_cache_<name>`, with: `hits_total`, `misses_total`, `bytes_served_local_total`,
`bytes_served_upstream_total` (the bytes of every read that was not a hit, the read that follows a
fill included, so the byte hit ratio is the first over the sum of the two), `fills_total`,
`fills_skipped_total`, `fills_skipped_busy_total` (those of the skipped fills that found every fill
slot taken), `fill_failures_total{reason}` (`hash_mismatch`, `upstream_error`,
`short_body`, `local_io`, `changed`, `aborted`), `evictions_total{reason}` (`budget`, `floor`), `pinned_skips_total`, `scrubbed_objects_total`, `scrubbed_bytes_total`, `scrub_mismatches_total`, `scrub_errors_total`,
`discarded_at_start_total`, and the gauges `bytes`, `objects`, `fs_free_bytes` and `staging_files`.
A storage node has the proxy's counters instead, the same path on a node with the OCI front (a
storage node, or a cache node with an `oci` interface) also has the OCI counters (see Counters), and
a cache node with the front shows the OCI block and then the cache block; a process with none of
the three has one line that says so; the proxy's series are in "Metrics" in
`crates/tierstore/README.md`.

### The mount provider of a cache node

A cache node that runs jobs can also serve the mount provider, which makes a job's input tree
local while jobscheduler's agent readies the job's container. It is a `mount-provider` entry of
`[[interface]]` of `/etc/tierstore/config.toml` (the example `config.toml` has it, beside its `fs`
interface, so that `tierstore mount` finds the mount service in the file it reads by default;
`storage-node.toml` has none), on a Unix socket in the unit's `StateDirectory`
(`/var/lib/tierstore`, the account's own, mode 0700):

```toml
[[interface]]
type   = "mount-provider"
params = { socket = "/var/lib/tierstore/provider.sock", mountpoint = "/run/tierstore/fs" }
```

`mountpoint` is the node's file system mount, under which the provider places each job's tree:
the `fs` interface's `params.mountpoint` in the same file. Since 0.3.196 `tierstore fs` is no longer
a process of its own (it exits 2 and names the interface; the unit that ran it is gone), so a file
with a `mount-provider` entry and no `fs` interface has no process serving the mount, and the load
refuses it. jobscheduler's agent on the node takes the socket and the provider's directory as a
read-only mount root, in flags of its own:

```text
--mount-provider tierstore=/var/lib/tierstore/provider.sock
--mount-root-ro tierstore-fs=/run/tierstore/fs/mount-provider
```

The socket is mode 0600 and owned by `tierstore`; the agent, which runs as root, connects to it. It
is bound while the instance holds the lock of the cache directory; during a hand-over the old
instance keeps it after `ready`, answering every call `UNAVAILABLE`, until the new one, which binds
right after the hand-over's conversation, renames its own socket over the path, and the new one's
calls wait up to 4 s for the lock. A Mac's file
(`macos/tierstore.toml`) has the entry with its own paths. What the provider does, and what each of
its answers means to a job, is in `crates/tierstore/docs/operations.md`, "The mount provider".

### A unit that needs the mount

The mount at `/run/tierstore/fs` is made by the one process, which is `tierstore@a` or
`tierstore@b`, and every update moves it to the other letter. A unit that needs the mount
(jobscheduler's agent on a build node, say) names both letters, in a drop-in of its own:

```ini
[Unit]
Wants=tierstore@a.service tierstore@b.service
After=tierstore@a.service tierstore@b.service
```

This is right for either letter, at boot and after any number of updates, with nothing to edit:
both instances are enabled and no marker decides which starts, so the `Wants=` starts both, and the
one that handed its sockets and mount over drains and exits 0 (not a failure, so it fails nothing
that wants it). The unit is `Type=simple`, so `After=` orders the unit after the process has started, not
after it has made the mount; a unit that must see the mount waits for it. A unit that names one
letter is right only until the next update: after it, the instance it names has drained and exited.

Use `Wants=`, not `Requires=` or `BindsTo=`: after a hand-over the old instance ends by itself, and
a unit bound to it would be stopped with it. Do not name the mount point instead
(`RequiresMountsFor=/run/tierstore/fs`): the process makes the mount itself, through
`/dev/fuse`, so systemd knows `run-tierstore-fs.mount` only while the mount exists, and at boot
there is no such unit to order after. The package ships no target of its own for the same reason
the two letters are enough: a target would only collect the same two `Wants=`.

### The registry front

The registry front (see The OCI read front) is an `[[interface]]` of type `oci` in a storage
node's file or in a cache node's, left out for a server with no front. The two shapes have the
same params and the same rules. On a storage node the front reads through the proxy; on a build
node it reads through the local cache, so a blob or a manifest under a `[[policy]]` prefix with
`cache = true` is served from the disk when it is there and filled from the upstream when it is
not, as an S3 GET is. The blobs the front reads are the keys under `<prefix>blobs/sha256/`
(`oci/` by default), so the file is refused at load, naming `params.prefix` of the `oci`
interface, unless the longest `[[policy]]` prefix that covers them has `cache = true`: a front whose
blobs are kept nowhere would send every pull to the upstream, and there is no use of that to keep
(a registry that passes through is a storage node's front). A blob over
`local_cache.whole_fill_limit` is passed through, still checked against its digest, and not kept.

A kept object is not checked again on a hit, so a blob that rotted on the cache's disk is detected
by the front when it is read whole (the response ends in an error or a cut connection, and
`tierstore_oci_digest_mismatches_total` counts it) but it is not evicted: it stays until the budget
evicts it, and every pull of it fails until then. To refill it, remove its data file and its
`.meta` sidecar under `local_cache.path`: both are named by the SHA-256 of the object's key (for
`oci/blobs/sha256/<digest>` that is the hash of that text, not the digest) and sit in
`obj/<first two hex digits>/<next two>/`. The next
read finds the file gone, drops the entry and fills the object again from the upstream.

The front is another listener of the same process: it starts with the node, drains with it,
and its counters are on the `/metricz` of the S3 listener beside the cache's. The entry, with
the params at their defaults spelled out:

```toml
[[interface]]
type   = "oci"
params = { addresses = ["192.0.2.10:5000"], tls_cert_file = "/etc/tierstore/oci.crt", tls_key_file = "/etc/tierstore/oci.key", prefix = "oci/", max_connections = 64, connection_lifetime = "1h", stage_read = 1048576 }
```

`tls_cert_file` and `tls_key_file` go together; `max_connections` is at least one;
`connection_lifetime` is a duration as elsewhere; `stage_read` is a count of bytes, at least one
(on main, not in v0.0.41, which refuses the param). The certificate and the key are named by path,
as every key file is, so the names end in `_file`. Several `oci` entries make one front on every
address of theirs, and must agree on these params.

### Moving from flags

A unit that gave the flags of earlier builds is moved by writing the file and changing
`ExecStart=` to `--config <path>` (the drain is `server.drain_lb_wait` and `server.drain_deadline` in the file; `crates/tierstore/docs/configuration.md`,
"Moving from flags", says where each setting went). A start that still gives one of the removed
flags exits with status 2 and a message that names the key that replaces it, so the unit stops
instead of running with settings it did not read.

## Filling in the file

`/etc/tierstore/config.toml` is the file to edit, and the unit does not change:

| key | what |
|---|---|
| `[[interface]]` of type `s3` | the address the S3 API, `/healthz`, `/readyz` and `/usagez` are served on: `params.addresses`, or `params.port` for the IPv4 wildcard. Further entries or addresses are served by the same server |
| `server.proxy_id` | names this process's registration in the hot tier and the entries it holds; give each process over the same tiers one of its own. Or give `server.proxy_id_from_facts = { path, prefix }` instead: the id is the prefix and the `host_id` of the facts file hostkeeper writes (`/var/lib/hostkeeper/facts.json`), read at each start and each `--check-config`; exactly one of the two keys |
| `server.bucket` | the name of the one bucket clients see |
| `server.access_key_file`, `server.read_only_key_files` | the full key, and the read-only keys (a list); see above |
| `server.tls_cert_file`, `server.tls_key_file` | the certificate chain and the key (PEM) that make the S3 front serve HTTPS; both, or neither (plain HTTP, the default) |
| `server.min_secret_bytes` | the fewest bytes of the secret of any access key (default 16); a key file with a shorter secret refuses the start |
| `server.presign_key_files`, `server.presign_max_expires` | presigning keys with their ceilings, and the longest expiry of any URL (a presigned GET needs no key file of its own: see Presigned GET URLs); see Presigned PUT URLs |
| `server.gc_key_files` | GC keys; see GC keys |
| `server.scoped_key_files` | scoped keys; see Scoped keys |
| `server.grant_key_files`, `server.grant_max_lifetime` | deprecated and ignored (the read grant was removed; use a presigned GET URL, see Presigned GET URLs): accepted so that an old file starts; the server logs a warning and does not read the files |
| `hot_store.kind`, `cold_store.kind` | the tiers: `s3` for a bucket of an S3-compatible store (also `dir` with a `path`, owned by the account of the unit; under `ProtectSystem=strict`, which `tierstore.service` has and the template `tierstore@.service` has not, add it to `ReadWritePaths=`; and `memory`) |
| `hot_store.endpoint`, `cold_store.endpoint` | where the tier's store is, `http://host[:port]` or `https://host[:port]` (the store's certificate is verified against the system's CA certificates; for AWS S3, `https://s3.<region>.amazonaws.com`, which takes the bucket in the host name, virtual-hosted style; any other store takes it in the path); `hot_store.region` and `cold_store.region` set the signing region of a tier, `us-east-1` if not given (for AWS S3, the bucket's region) |
| `hot_store.budget` | the bytes the hot tier is meant to hold; the water marks are shares of it (`hot_store.high_water`, `hot_store.low_water`, `hot_store.critical`) |
| `hot_store.usage_stale_after` | how old the usage that the reconciler publishes may be (2m by default, longer than `hot_store.lease_ttl`) before `/usagez` says 503 with the reason |
| an `oci` interface | the registry front (read-only unless it asks for keys), off unless the file has one; see The OCI read front |
| a `mount-provider` interface | a cache node's mount provider for jobscheduler's agent: `params.socket` and the mount of the node's `fs` interface; see The mount provider of a cache node |

The drain on SIGTERM is two keys of `[server]`: `drain_lb_wait` is how long `/readyz` says 503
while the server goes on accepting and serving (the settle, `10s`; `1s` on macOS), and `drain_deadline` is how long it
then waits for requests in flight and for the connections it closes (`15m`; `60s` on macOS). The units pass no flag for them; the flags of the releases before, `--drain-lb-wait` and `--drain-deadline`, are still taken, and a start that gets a part by the flag and the key is refused.

## Virtual-hosted-style addressing

By default every request is path-style: the bucket is the first segment of the path. With
`server.domains = ["s3.example.com"]` (a list; names are kept in lower case) a request whose `Host`
is `<bucket>.s3.example.com` (any case, with a port or a trailing dot) is virtual-hosted-style: the
bucket is read from the host, the whole path is the key, and `/` is the bucket (`GET /?list-type=2`
lists it, `PUT /` and `HEAD /` are CreateBucket and HeadBucket, `GET /?uploads` lists the open
uploads). A bucket name may hold dots; the longest listed domain the host is under decides. A host
under no listed domain (an IP address, a load balancer's name, the bare domain) is path-style as
before, so both forms work at once. A label that is not the served bucket is `404 NoSuchBucket` with
the name. The signature covers the `Host` header the client sent, so a request signed for one
bucket's host and sent to another is `SignatureDoesNotMatch`; a presigned URL for a bucket's host
is signed over that host and the path `/<key>`. tierstore does not make the DNS names or the
certificate: a wildcard record for `*.s3.example.com` must point to the server, and a TLS listener
needs a certificate that covers `*.s3.example.com`. On a bucket's host `/healthz`, `/readyz`,
`/usagez` and `/metricz` are keys; the probes are answered on the other hosts.

## DeleteObjects

`POST /<bucket>?delete` with a `Delete` document (up to 1000 `Object` elements with a `Key`, and
`Quiet`) deletes the keys, each by the path of a single DeleteObject (both tiers, on the entry of the
key), at most `server.delete_concurrency` (16 by default) at a time, and answers `200` with a
`DeleteResult`: a `Deleted` for each key, in the order asked (a key that is not there is deleted, as
in S3; a key asked twice is deleted once and answered twice), none of them if `Quiet` is `true`, and
an `Error` with a `Code` and a `Message` for each key that was not deleted. The result is the S3 one
for these cases:

| request | answer |
|---|---|
| a key of the proxy (`_journal/`, `_tiering/`, `_entries/`) | `Error` `AccessDenied` for that key, the others are deleted |
| an object with a `VersionId` | `Error` `NotImplemented` for that key |
| a key the tier fails to delete | `Error` for that key, with the code a single delete of it gives (`ServiceUnavailable`, `SlowDown`), others are deleted |
| neither `Content-MD5` nor an `x-amz-checksum-crc32`, `-crc32c`, `-sha1` or `-sha256` header | `400 InvalidRequest`, nothing deleted |
| a document that does not hash to the header | `400 BadDigest` (or `InvalidDigest` for a header that is no hash), nothing deleted |
| not a `Delete` document, no object, an object with no key, `Quiet` not `true` or `false`, or more than 1000 objects | `400 MalformedXML`, nothing deleted |
| a document over what 1000 keys fill (about 6 MiB) | `413 EntityTooLarge` |
| `x-amz-checksum-crc64nvme` that does not match the document | `400 BadDigest`, nothing deleted |
| a read-only, scoped, GC or presigning key, or a presigned URL | `403 AccessDenied`, nothing deleted |

The batch runs to its end if the client goes away. It is not atomic: a failure of one key does not
undo the others. A cache node (a read cache) refuses it, as it refuses every write.

## Using a stock SDK

The front serves one bucket, path-style or (with `server.domains`) virtual-hosted-style, over plain HTTP (over HTTPS when the file has `server.tls_cert_file` and `server.tls_key_file`), and checks SigV4 in the `Authorization`
header only. An SDK with its defaults sends some things the front refuses, so a client needs these
settings. `crates/tierstore/tests/s3_front/sdk.rs` drives the front with aws-sdk-rust (the
`aws-sdk-s3` crate, version 1.162.0, in this repository's tests only) set this way, and that test is
what "tested" means below.

| setting | value | why |
|---|---|---|
| endpoint | `http://<host>:<port>` of the `s3` interface (`https://` when the file has `server.tls_cert_file` and `server.tls_key_file`) | without a certificate the front has no TLS, and an `https://` endpoint fails |
| addressing | path-style (`force_path_style`), or the default of the SDK if `server.domains` lists the domain of the endpoint | the bucket is in the path, `/<bucket>/<key>`. With `server.domains = ["s3.example.com"]` a request to `<bucket>.s3.example.com` takes the bucket from the host and the whole path as the key, as S3 does (see Virtual-hosted-style addressing); a host under no listed domain, an IP address included, is path-style |
| bucket | the `server.bucket` name | there is one; other names are not served |
| region | tierstore's own `server.region` (not `hot_store.region` or `cold_store.region`, which are for the tiers' stores), `us-east-1` by default | the region is in the credential scope of the signature, and a client with another is refused 403 `InvalidAccessKeyId` |
| credentials | a static key id and secret: the full key, or a read-only key | the front has no session tokens, no STS and no presigned URLs |
| request checksums | the SDK's defaults, or only when an operation requires one | the SDK default sends a checksum with every upload, and for a streamed body sends it as a trailer in an `aws-chunked` body; the front takes both and checks the checksum against the data it decodes |
| response checksums | the SDK's defaults, or only when required (`response_checksum_validation = when_required`) | the front sends no checksum on a download, so there is nothing for the SDK to validate |
| checksum algorithm | none, or CRC-32, CRC-32C, CRC-64/NVMe, SHA-1 or SHA-256 | CRC-64/NVMe is the default of the AWS CLI and current SDKs; each is checked, as `Content-MD5` is, in the one pass that stores the body |
| `x-id` | nothing to set | the AWS SDKs add `x-id=<Operation>` to the query of the calls of an object, and no setting stops it; S3 ignores it, and so does the front |
| listing | nothing to set | `delimiter` and `encoding-type=url` are served, on ListObjectsV2 and ListMultipartUploads; the Rust SDK leaves the names percent-encoded when it is asked for `url`, and decoding them is the caller's (a space is `+`) |

Payload signing, read from the front's code and not tested as such (not checked: whether the Rust
SDK signs the hex hash or `UNSIGNED-PAYLOAD` for an in-memory body): a body whose signed `x-amz-content-sha256` is its hex SHA-256 is checked against it;
`UNSIGNED-PAYLOAD` with no checksum header is accepted unchecked. The three streaming payloads
(`STREAMING-AWS4-HMAC-SHA256-PAYLOAD`, `STREAMING-AWS4-HMAC-SHA256-PAYLOAD-TRAILER` and
`STREAMING-UNSIGNED-PAYLOAD-TRAILER`, with `Content-Encoding: aws-chunked`) are decoded on a put and on a part: the
signature of each chunk is checked against the one before it, the trailing checksum against the decoded data, and the
length of the object is `x-amz-decoded-content-length`. The tests drive the SDK on its defaults, which sends the unsigned trailer.

aws-sdk-rust, as the test sets it (the test also passes the SDK's HTTP client built without TLS,
`aws_smithy_http_client::Builder::new().build_http()`, which the lines below leave out):

```rust
use aws_sdk_s3::config::{Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation};

let config = aws_sdk_s3::Config::builder()
    .behavior_version_latest()
    .endpoint_url("http://tierstore.example:9000")
    .force_path_style(true)
    .region(Region::new("us-east-1"))
    .credentials_provider(Credentials::new(KEY_ID, SECRET, None, None, "static"))
    .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
    .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
    .build();
let client = aws_sdk_s3::Client::from_conf(config);
```

With these, the test puts an object, gets it whole and by byte ranges, heads it, lists with a prefix
and a continuation token, deletes it, uploads in parts (create, two parts, complete) and aborts an
upload. A second put of a key, with `If-None-Match: *` or without, comes back as an error with
status 412 and code `PreconditionFailed`. A read-only key gets, heads and lists, and its put and
delete come back as 403 `AccessDenied`.
The aws CLI and boto3 are **not tested** by the repository's tests: the lines below are from their
documentation. The checksum settings are not needed (the aws CLI 2.23 on its defaults puts and
gets a 1 KiB and a 20 MB file against the front, by hand, not in a test); they only keep the client
from sending a checksum with every upload. They need a version that has the checksum settings (aws
CLI 2.23 or later, boto3 1.36 or later).

```ini
# ~/.aws/config
[default]
region = us-east-1
endpoint_url = http://tierstore.example:9000
request_checksum_calculation = when_required
response_checksum_validation = when_required
s3 =
    addressing_style = path
```

```python
# boto3
import boto3
from botocore.config import Config

s3 = boto3.client(
    "s3",
    endpoint_url="http://tierstore.example:9000",
    region_name="us-east-1",
    aws_access_key_id=KEY_ID,
    aws_secret_access_key=SECRET,
    config=Config(
        signature_version="s3v4",
        s3={"addressing_style": "path"},
        request_checksum_calculation="when_required",
        response_checksum_validation="when_required",
    ),
)
```

boto3 and the aws CLI are said to add `encoding-type=url` to a ListObjects or ListObjectsV2 call on
their own, with no setting to stop it. The front serves it (and `delimiter`, which `aws s3 ls` sends),
and answers with percent-encoded names, as S3 does (the set of characters it leaves unencoded is
the one a listing of MinIO showed, since the S3 reference does not give it); that is tested with
the Rust SDK and not checked with a real boto3 or aws CLI.

A put or a CreateMultipartUpload of a key with a character XML 1.0 forbids (U+0000-U+0008, U+000B,
U+000C, U+000E-U+001F, U+FFFE or U+FFFF) is answered 400 `InvalidArgument` and stores nothing: the
front's listings are XML 1.0, which cannot carry those characters, and a client that does not ask
for `encoding-type=url` gets keys as they are. (A listing with `encoding-type=url` carries such a
key, if a store holds one.) Tab, line feed, U+007F and the C1 controls are allowed.

## The OCI read front

With an `oci` interface (`[[interface]]` with `type = "oci"` in the file), the process also
serves the objects of the store as a read-only container registry, over HTTPS or over plain HTTP
(see Two modes), so that podman (and the other clients of the OCI distribution API) pulls an image
by digest from the same hot and cold tiers the S3 front writes to. It reads through the proxy in
the process: no S3 credential and no hop through the S3 listener. It is off unless the file has
such an interface, and then nothing else about the process changes.

The front is the `oci` interfaces of the file (see The configuration file). A cache node's file
takes the same interfaces: the front then reads through the node's local cache, not a proxy (see
The registry front). The params of the entry:

| param | what |
|---|---|
| `port`, `addresses` | where the registry front listens (one of the two): `port` is the IPv4 wildcard, `addresses` a list. With `params.tls_cert_file` and `params.tls_key_file` it is HTTPS; with neither it is plain HTTP, at any address; off loopback (127/8 and `::1` are loopback; `0.0.0.0` and `::` are not) the start prints one warning line on stderr for each such address, and a certificate and key are advised |
| `params.tls_cert_file`, `params.tls_key_file` | both or neither (one without the other is refused, exit 2). The certificate chain (leaf first) and the private key, PEM. Clients dial an IP address, so the leaf must carry an IP subjectAltName for each address of the interface; the certificate and key are read once at start, so a new certificate takes a restart |
| `params.prefix` | the key prefix, ending in `/`, `oci/` if not given. A prefix inside `_journal/`, `_tiering/` or `_entries/`, or one that is not plain path segments, is refused at start (exit 2) |
| `params.max_connections` | connections open at once, 64 if not given; the others wait in the kernel's backlog. Memory is bounded by connections times the buffer a connection holds (up to 4 MiB), about 256 MiB at the default |
| `params.connection_lifetime` | the longest a connection lives, 1h if not given; a request being answered is finished first |
| `params.stage_read` | the most bytes of a stored chunk that the end of a push reads in one call, 1048576 (1 MiB) if not given; at least 1. On main, not in v0.0.41, which refuses a file with it |
| `params.max_manifest_bytes` | the largest manifest the front stores, serves or pulls, 4194304 (4 MiB) if not given; at least 1. On main, not in v0.0.41, which refuses a file with it |
| `params.read_chunk_bytes` | the most bytes asked of the store in one call when a blob is served, 4194304 (4 MiB) if not given; at least 1. On main, not in v0.0.41, which refuses a file with it |
| `params.echo_bytes` | the longest piece of a request an error answer repeats, 256 if not given; at least 1. On main, not in v0.0.41, which refuses a file with it |
| `params.require_auth` | `true`: every request must carry `Authorization: Basic` with an access key id of the server and its secret, else 401 with `WWW-Authenticate: Basic realm="tierstore"`. The full key and the read-only keys pull; scoped keys pull with a read prefix and push with a write prefix over `<prefix>blobs/sha256/`; the full key pushes; a key without the right is 403. Without it the front is read-only. Refused at start (exit 2) on plain HTTP off loopback. `false` if not given: anonymous |

A client has 10 seconds to finish the TLS handshake and then the S3 front's header timeout (a
minute) to send the head of a request, which is also how long an idle connection may wait for its
next request. A connection holds one of the `params.max_connections` slots from accept to close and
there is no limit per client address, so a host that opens that many connections and says nothing
can keep the others waiting: the host's firewall rules are the control for that. A client that takes no byte of an answer for `server.body_idle_timeout`
is cut. A connection that reaches its lifetime finishes the answer it is sending for at most
`server.drain_deadline`, and is cut then. On the drain the front goes on serving through `server.drain_lb_wait`, takes no new connection,
lets the requests being answered finish, and closes what is left at `server.drain_deadline`. The start
line on stdout gets ` oci-listen=<address> (https)` or ` (http)` after `listen=<address>`, and `/metricz`
has `tierstore_oci_front_info{mode="https"}` or `{mode="http"}`. In plain mode there is no handshake,
so the handshake time does not apply; the other limits are the same.

### Two modes

- **HTTPS**: with `params.tls_cert_file` and `params.tls_key_file`, at any address.
- **Plain HTTP**: with neither, at any address. A node's own container engine can pull from the
  front of its own tierstore over loopback, so the pull is a connection from the host to itself and
  the traffic never leaves it. A connection to any address beyond loopback can be read and changed on
  its way: the process starts, prints one warning line on stderr, and a certificate and key are
  advised there. Loopback is reachable by every local process, and by containers that
  share the host's network namespace; the front is anonymous in either mode unless `params.require_auth` is true.

A container engine that pulls over plain HTTP has to be told it may:

- podman: mark the registry insecure for that location in `registries.conf`, e.g.

  ```toml
  [[registry]]
  location = "127.0.0.1:9500"
  insecure = true
  ```

  or pull with `--tls-verify=false`. No `certs.d` directory is needed.
- js-oci needs to be allowed plain HTTP to a loopback registry address for such a pull; that is a
  setting of js-oci, not of tierstore.

What it serves, and nothing else (any other path is 404 and any method but GET and HEAD is 405
`UNSUPPORTED` with `Allow: GET, HEAD`, both with the OCI error document):

| request | answer |
|---|---|
| `/v2/` | 200, `{}`, `Docker-Distribution-API-Version: registry/2.0` |
| `/v2/<name>/manifests/sha256:<hex>` | the manifest (at most 4 MiB), with `Content-Type` from its `mediaType`, `Content-Length`, `Docker-Content-Digest` and an `ETag` of the digest. A tag in place of the digest is read first and the manifest it points at is served; a tag nobody pushed is 404 `MANIFEST_UNKNOWN` |
| `/v2/<name>/tags/list` | `{"name","tags"}`, the tags of the name in ascending order, paged with `n` and `last` (a `Link` header names the next page); a name with no tag is an empty list |
| `/v2/<name>/blobs/sha256:<hex>` | the blob, streamed, `application/octet-stream`, with `Accept-Ranges: bytes`; one `Range` is 206 with `Content-Range`, one past the end 416 |

The `Content-Type` of a manifest is its `mediaType` when that is the OCI image manifest or index or
the Docker schema 2 manifest or manifest list. A manifest with none, or another, is served as an OCI
image manifest if it is `schemaVersion` 2 with a `config` object and a `layers` array, as an OCI
image index if it is `schemaVersion` 2 with a `manifests` array (an index may leave `mediaType`
out), and is 500 `MANIFEST_INVALID` with the reason otherwise.

A malformed digest (not `sha256:` and 64 lowercase hex digits) is 400 `DIGEST_INVALID`, a repository
name that is not valid by the distribution grammar is 400 `NAME_INVALID`, an object that is not in
the store is 404 `BLOB_UNKNOWN` or `MANIFEST_UNKNOWN`, a store that cannot be reached is 503, and
what the store said stays in the log.

### Keys, and one namespace

An object is at `<prefix>blobs/sha256/<64 lowercase hex digits>`, the same for a manifest, an index,
a layer and a config: manifests are blobs. The `<name>` in a URL is checked against the grammar and
then ignored, so there is one content-addressed namespace and any name pulls any digest. A key is
built only from a validated digest, so nothing outside the prefix can be named.

### Integrity

A manifest is read whole and its SHA-256 is checked against its digest before a byte is sent; one
that does not match is 500 `DIGEST_INVALID`, is never served and is counted. The size is asked
before the read, so a manifest replaced by an object of another size between the two can be
answered 500 `DIGEST_INVALID` once; a retry succeeds. A blob is hashed as it is
read, in chunks of 4 MiB, and its last chunk is held back until the hash is right: a blob that does
not match its digest ends the connection before the response is complete, so no client receives a
whole wrong body, and the mismatch is counted. That holds for a read of the whole blob, and for a
`Range` that covers all of it (which is still 206). A blob `HEAD` and a `Range` of part of a blob
report what the store holds and verify nothing; the client verifies the digest of what it
assembles. (A manifest `HEAD` reads and verifies the manifest.) A client that sends several ranges
(as a partial pull of a `zstd:chunked` or `estargz` layer does) is sent the whole blob with 200,
which the specification allows, and falls back to splitting it. `If-Range`, `If-None-Match` and
`Accept` are ignored.

### Anonymous reads

Unless `params.require_auth` is true, the front never asks for a token: a request with an `Authorization` header is served as one without.
Anyone who can connect can read any digest under the prefix, and nothing else. That is the intent:
the images in it are public (a public registry's images are the first thing put there), and the
network decides who can connect (the host's firewall rules). Do not put an image in
the prefix that is not meant to be read by whoever can reach the port.

### Putting an image in the store

Take the blobs of an OCI layout (the files under `blobs/sha256/` of a layout made with
`skopeo copy ... oci:<dir>` or `podman save --format oci-dir`) and put each, create-only, at
`<prefix>blobs/sha256/<hex>` through the S3 front with the full key: the layers, the config, the
manifest, and the index of a multi-platform image, all by the file's own name, which is its digest.
`index.json` of the layout is not put; the digest of the manifest (or index) to pull is in it, and
is what a client is given. A layer larger than `server.max_request_bytes` (256 MiB if not given) needs the
key raised, or a multipart upload, or a presigned PUT whose key has a `max_object_bytes` of up to
5 GiB (see Presigned PUT URLs; the ceiling prefix must cover `oci/`). An object that is already
there is refused (412), which is a retry that is safe.

Check a put with `HEAD` on the front: the `Docker-Content-Digest` of a manifest is the digest of the
bytes it read, after they were checked.

### Pulling

Over plain HTTP on loopback there is no CA to trust; see Two modes for the client settings.

podman, from a host that trusts the CA of the certificate:

```sh
# the CA that issued params.tls_cert_file, in the directory named like the registry in the reference
# (the address, with :port when the reference has one)
install -D -m 0644 farm-ca.crt /etc/containers/certs.d/192.0.2.10/ca.crt
podman pull 192.0.2.10/library/app@sha256:<manifest digest>
```

The reference is a digest or a tag: a tag is a mutable pointer, pushed with `PUT` of a manifest under it. A tag is moved by writing a new
small object, `<prefix>tags/<name>/<tag>/<20 digits>` (the `/` of a name written `~`), whose digits count down so that the newest version lists
first; no stored object is overwritten, and the tag is the newest version. Of two overlapping pushes of one tag with different digests one is
201 and the other 409 `TAG_CONFLICT` (the loser pushes again); pushes of the same digest are both 201. A pull by tag lists the versions of that tag and
reads one 71-byte object before the manifest, and `tags/list` reads every version of the name; old versions are kept (nothing deletes them yet),
one 71-byte object per move. The store must list consistently with the writes before the listing (S3 and MinIO do); on a `dir:` tier the whole
key, `oci/tags/<name>/<tag>/` and 20 digits, is one file, hashed if its name would be over 255 bytes. The repository name (`library/app`) is any name that
fits the grammar. Blobs and manifests are shared by digest whatever the name; tags are scoped to the name. A registry on another port than 443 is written
`192.0.2.10:8443/library/app@sha256:...` and its directory is `certs.d/192.0.2.10:8443`.

A client that allows only `https` registries on port 443 (or the port in the reference), and
registries at a private address only when told to, pulls the same references; allow the address in
that client's own settings.

### Counters

`GET /metricz` on the S3 listener (unsigned, like `/healthz`; a bucket cannot be called `metricz`)
shows, in the Prometheus text format, `tierstore_oci_requests_total{route,outcome}` (routes `ping`,
`manifest`, `blob`, `tags`, `upload`, `other`; outcomes `ok`, `partial`, `not_found`, `invalid`, `not_allowed`,
`range_not_satisfiable`, `unauthorized`, `denied`, `failed`, `conflict`), `tierstore_oci_bytes_served_total` (bytes of blobs read for
responses), `tierstore_oci_digest_mismatches_total` and `tierstore_oci_front_info{mode="https"|"http"}` (1; the mode the front runs in). They are not on the registry listener,
which serves nothing else. Without an `oci` interface the path says the front is not enabled.

## Starting it

The unit placed by hand (`tierstore.service`) does not start at install and does not start at
boot: it has no `[Install]` section, so `systemctl enable` has nothing to link, and it is skipped
while `/etc/tierstore/access.key` does not exist. (The deb and rpm template has no start condition: see below.) Start it by hand when the files are in place:

```sh
systemctl start tierstore
```

To start it at boot, add the section in a drop-in (`systemctl edit tierstore` takes
`[Install]` and `WantedBy=multi-user.target`) and run `systemctl enable tierstore`; that is
the operator's choice, and the shipped file does not make it.

### The Debian and RPM template

The deb and rpm packages install `tierstore@.service`, the a/b template of the update hook, in
place of a single unit. It is the template of `hostkeeper/units` except that it runs
`/usr/libexec/tierstore/tierstore --config /etc/tierstore/config.toml`, with no step that puts a
binary in place (the package manager replaces it), and that it requires the cache volume's unit and
starts after it, and starts before the job agent of a build node (`Before=js-agent-crun.service`,
an order that a host without the agent ignores), which the archive package has no unit for. No marker decides which instance starts (no
`ConditionPathExists=`); before it serves, an instance runs the binary with `--check-config`
(`ExecStartPre=`). The template has `StateDirectory=tierstore` (mode 0700, the hand-over socket and the lock of a start) and `[Install] WantedBy=multi-user.target`. It is the one unit of `docs/design/one-service.md`
(section 1.4): it sets no option that gives the service a mount namespace of its own
(`ProtectSystem=`, `PrivateTmp=`, `PrivateDevices=`, the path options such as `ReadWritePaths=`,
and the others of section 2.2), so that a FUSE mount the process makes reaches the host; it limits
the devices with `DevicePolicy=closed` and `DeviceAllow=/dev/fuse rw` instead, grants
`CAP_SYS_ADMIN` and no other capability, has a descriptor store of one and the runtime directories
`/run/tierstore-fs` and `/run/tierstore`, and restarts a failed start after 2 seconds, growing to 60 seconds, with no start limit. It weighs the process ten times a default unit (`CPUWeight=1000`, `IOWeight=1000`) and gives it a memory floor and no memory limit (`MemoryMin=4813M`, [The slice's CPU weight and memory floor](#the-slices-cpu-weight-and-memory-floor)). The process writes where its account may, with no path to make writable; a
drop-in of the host's that adds a path option (`ReadWritePaths=` for a cache directory, say) gives
the service a mount namespace again, which a node whose file system is served by this process
cannot run under. The packages write no file in
`/etc` (no conffile, no `%config` file) and no marker, and nothing starts or enables an instance,
so a fresh install with no configuration starts no server. The post-install step creates the
account and, only when nothing is at `/etc/tierstore`, that directory (mode 0750, group
`tierstore`); an existing `/etc/tierstore` and its files are left as they are. Removing the package
runs `daemon-reload` only, and keeps the account and `/etc/tierstore`.

#### The slice's CPU weight and memory floor

systemd runs the instances of a template in a slice of the template's name, so `tierstore@a` and
`tierstore@b` run in `system-tierstore.slice`. The template's own `CPUWeight=1000` weighs the two
instances against each other inside that slice; the packages also install
`/usr/lib/systemd/system/system-tierstore.slice.d/10-resources.conf`
(`system-tierstore.slice.d/10-resources.conf` here), the one file of the package that sets the
slice's resources, in a `[Slice]` section: `CPUWeight=1000`, which weighs the slice against the
other units of `system.slice`, the job agent and its jobs among them, and `MemoryMin=9626M`, the
memory floor of both instances, which both run during a hand-over.

The floor is there for a build node, whose jobs run with no memory cap and have the host's swap
as their margin. Under reclaim, the kernel takes nothing of a unit's memory below its floor while
it finds other memory to take, so the jobs' pages go to swap and the memory tierstore serves them
from stays resident. The template's `MemoryMin=4813M` is what one instance must keep, with no
margin: 2765M (2.7 GiB) of anonymous memory, the most the instances held on six build nodes
(`memory.stat` anon of their cgroups, 2.5 to 2.7 GiB each), and 2048M of page cache, the tree lists
the process keeps mapped, which every lookup in a build's tree reads (`fs.tree_list_ram_bytes` as
the build nodes set it, the budget the process holds them to; `tierstore_fs_tree_list_mapped_bytes`
says how much it maps). The rest of the process's page cache is of its cache files, which a read
the kernel's cache misses reads again from the cache's own disk, and the copy of a file that a job
reads hot is the mount's, charged to the job's cgroup, which no floor of tierstore's can keep. The
slice's floor is twice the template's. A floor is not a limit: memory under it that tierstore does
not use is not held from anyone, and no file of the package sets `MemoryMax=` or `MemoryHigh=`.
A unit's floor holds only as far as its parents' do, so the floor protects tierstore once
`system.slice`'s `MemoryMin=`, which is the host's, covers this slice's beside the floors of its
other units. A floor does not decide which process a host that runs out of memory and swap ends;
the `OOMScoreAdjust=` a host gives the units does. hostkeeper's package places no slice drop-in,
so a host of it gives the slice the same values in a drop-in of its own.

A drop-in of the host's of another name in `/etc/systemd/system/system-tierstore.slice.d/` is read
beside it; one named `10-resources.conf` there replaces it.

#### Files placed by hand before the package

Before the package provided its slice weight, its guard unit and its cache volume's unit, hand
steps placed files with the same effect in `/etc/systemd/system`. On `configure`, the Debian
package's `postinst` removes each of them that is a regular file holding exactly the text the hand
step wrote, compared byte for byte, before its `daemon-reload`:

| path | what the package provides in its place |
|---|---|
| `system-tierstore.slice.d/storage-reservation.conf` | the slice drop-in above, with the same weight |
| `tierstore-cache-dio.service` | the cache volume's unit, which attaches the image with direct I/O |
| `tierstore-guard.service` | the package's own guard unit in `/usr/lib/systemd/system`; the file is removed when it holds the hand step's text for any nft path and table, which the script reads from its `ExecStart=` and `ExecStop=` lines |
| `tierstore@.service.d/10-guard.conf` | the template's own `Wants=` and `After=` of the guard |
| `tierstore@.service.d/20-cache-mount.conf` | the template's order on the cache volume's unit |

A file at one of those paths that holds any other bytes is left in place, and the install's output
names it with its SHA-256 digest (`tierstore: left <path> in place: it holds other bytes than the
known text, sha256 <hex>`); a link or anything else that is not a regular file is left and named
too, and none of them fails the install: each says what the package says, or orders the same
units, so a host where one stays runs as before. The script edits and replaces no file, and removes
no directory and no link, so a `.wants` link that an enable of a removed unit made stays, dangling.
The hand mount unit of the cache, `var-lib-tierstore\x2dcache.mount`, is not removed. The RPM
package's `%post` removes none of these files.

#### The nft guard unit

The packages also install `tierstore-guard.service`, a `Type=oneshot` unit with
`RemainAfterExit=yes` that runs `/usr/sbin/nft -f /etc/tierstore/guard.nft` to start, the same
command to reload (`ExecReload=`), and `nft delete table inet tierstore_guard` to stop (the leading
`-` makes a table that is already gone no failure). The package does not ship `guard.nft`: another
package of the host's places it (root, mode 0644, in `/etc/tierstore`), and it must define
`table inet tierstore_guard`, starting with `table inet tierstore_guard` and `delete table inet
tierstore_guard` before the definition, so that `nft -f` replaces the table atomically; a ruleset
in a table of another name is not removed by the stop. A host without `/etc/tierstore/guard.nft`
skips the unit (`ConditionPathExists=`), and it stays inactive without a failure.

`tierstore@.service` has `Wants=tierstore-guard.service` and `After=tierstore-guard.service`, so
starting an instance loads the guard first when the file is there; a `Wants=` of a unit that is
absent or skipped does not stop the instance from starting. The guard is a unit of its own, not an
`ExecStartPre=` and `ExecStopPost=` of the instance, because in a hand-over the old instance stops
while the new one serves, and the stop of one instance would delete the guard under the other.
Stopping an instance leaves the guard loaded. The package enables nothing, so on a host with the
file, `systemctl enable --now tierstore-guard.service` makes it load at boot, and after a change of
the file `systemctl reload-or-restart tierstore-guard.service` replaces the table in one step. A
config package's hook does that reload itself (`tierstore config-hook`, in
`crates/tierstore/docs/update-hook.md`, "The config hook").

#### The cache volume

The packages also install `tierstore-cache-volume.service`, a `Type=oneshot` unit with
`RemainAfterExit=yes` that runs `/usr/libexec/tierstore/tierstore cache-volume --config
/etc/tierstore/config.toml` as root, after `local-fs.target`. `tierstore@.service` has
`Requires=tierstore-cache-volume.service` and `After=tierstore-cache-volume.service`, so the first
start of an instance in a boot runs it, and an instance starts only when it succeeded; the other
instance of a hand-over, and a restart, find it active and do not run it again. A host without
`/etc/tierstore/config.toml` skips it (`ConditionPathExists=`). It has no `[Install]` section and
the package enables nothing: an instance's start is what starts it.

It works from `[local_cache.volume]` of the file (`crates/tierstore/docs/configuration.md`, the
key `local_cache.volume`); a file without the table has nothing to do, and the unit succeeds. At
every start, in this order:

- a file system already mounted at `mount`, of `xfs` or `ext4`, is taken as it is (the host's own
  partition, say); another file system there, or two stacked there, fails the unit;
- with nothing mounted and an `image` named: an image that is not there is made sparse at `size`
  and formatted with `mkfs.xfs` (made under the name `<image>.making` and renamed when formatted,
  so a format cut short is made again, never taken); an image that is there is never resized,
  formatted again or deleted, and one of another size fails the unit. It is attached to a loop
  device with direct I/O (`losetup --direct-io=on`: the cache's own direct I/O then reaches the
  disk once, not through the page cache of the image's file system too), or the device it is
  attached to already is given direct I/O, and mounted at `mount` with `noatime`;
- with nothing mounted and no image, the unit fails: the host's mount is missing, and the cache is
  never put on the root file system under the mount point;
- a file system mounted between `mount` and the cache directory fails the unit;
- a `mount` with a link on its path fails the unit (the host's list of mounts names where a link
  leads), and so does a second run while one runs (it holds `/run/tierstore-cache-volume.lock`);
- the cache directory, `local_cache.path`, is made owned by `tierstore`, mode 0750, when it is not
  there (the directories between, mode 0755); one owned by `tierstore` is taken as it is, and one
  owned by another account fails the unit, naming the directory and its owner: the owner of a
  directory that is there, with its files, is never changed. The root of the mount stays root's.

A unit that fails stops no instance that is running, and the instance that required it does not
start: `systemctl status tierstore-cache-volume` and its journal say why. Mend the cause (move a
wrong-size image away, free the mount, give a directory to `tierstore`), then start the instance
again. The unit mounts into the host's own namespace, where the instances and the jobs see the
mount, so it sets no option that gives it a mount namespace of its own (`ProtectSystem=`,
`PrivateMounts=`, `PrivateTmp=` and the others). Stopping it unmounts nothing. `mkfs.xfs` is
in the package `xfsprogs`, which a first install under the update hook waits for when an image is
to be made (`crates/tierstore/docs/update-hook.md`).

On a host that does not run the update hook, write `/etc/tierstore/config.toml` (from the
example `config.toml`, a cache node's) and its key files, `access.key`, `daemons.key` and
`cold.credentials` (the store's key, which may read and write), each in the form and with the
mode "Placing the unit" gives (that section's file and tiers are `tierstore.service`'s), then
start an instance by hand:

```sh
install -d -m 0700 -o tierstore -g tierstore /var/lib/tierstore   # optional; systemd makes it
systemctl enable --now tierstore@a
```

After `apt upgrade`, `systemctl restart tierstore@a` takes the new binary, with a gap in serving;
under hostkeeper the update hook hands over instead.

A configuration that writes outside the state directory (a `dir` hot tier, the path of
`[local_cache]`, `hot_store.lock_file`) needs those paths owned by the account `tierstore`: the
template has no `ProtectSystem=`, so the process writes wherever its account may. The cache
directory of a file with `[local_cache.volume]` is the cache volume's unit's, which mounts its
volume and makes the directory owned by `tierstore` before an instance starts
([The cache volume](#the-cache-volume)): it needs no drop-in. Another path on a mount of its own
wants `RequiresMountsFor=` in a drop-in of the host's own,
`/etc/systemd/system/tierstore@.service.d/*.conf`; do not add `ReadWritePaths=` or another path
option there, which gives the service a mount namespace of its own again. The package never writes
there.

An earlier package shipped `tierstore.service` and the conffile `/etc/tierstore/tierstore.toml`.
Upgrading from it removes `tierstore.service` (a running process runs on until stopped) and keeps
the old file on disk (dpkg as an obsolete conffile, rpm as `.rpmsave` when it was edited). Move or
copy that file to `/etc/tierstore/config.toml`, stop `tierstore.service`, and start `tierstore@a`
as above.

## Stopping it

systemd sends SIGTERM. The process answers `/readyz` 503 and puts `Connection: close` on every
answer from then on, serves for `server.drain_lb_wait` (the settle) so that a load balancer sees it,
stops accepting (the connections the kernel has already set up for it are taken and served, for
3 seconds at most, as is the first request of a new connection), and
closes each idle connection with a lingering close (it shuts its end for
writing, so that the client reads a clean end of stream, and reads until the client closes, for 60
seconds at most). A request already on the wire is served, with `Connection: close`, never
answered 503; one that arrives within a round trip of the end of the stream cannot be answered
and is counted in `tierstore_drain_late_requests_total`. It waits for the requests in flight and
the connections for at most `server.drain_deadline`, gives up the reconciler's lease and exits 0.
`TimeoutStopSec=` is set above
the sum of the two drain keys and the lease's wait, so that systemd does not send SIGKILL to a drain
in progress; if `server.drain_deadline` is raised, raise it too. A start that fails is tried again
after 2 seconds under every Linux unit, with a wait that grows to 60 seconds (see "What tierstore requires of a store" below) and no start limit. Exit status 2 (a command line or a file the process refused: an unknown flag, a flag of the data
path that went, a file that does not load; or two keys with one access key id) is tried again too, so a mended file is picked up. Exit status 3 (a cache directory whose file system answered the cache's check wrongly)
and exit status 4 (a `dir` hot tier that another instance holds) are not: a restart would ask the same questions, and the other instance serves. Other combinations of settings and key files refused after parsing exit 1, and are tried again.

## What tierstore requires of a store

tierstore is a proxy over a hot store and a cold store. It does not test either store, at start or
later, and writes no probe key: it does not verify what is said here.

- The hot store must provide an atomic conditional PUT, create-only (`If-None-Match: *`) and
  `If-Match`, and strong read-after-write consistency for GET, HEAD and LIST. The lease, the
  checkpoint and the registration of the proxies are written with those conditional puts.
- The cold store must provide the same create-only PUT, on a single PUT and on the completion of a
  multipart upload, and an atomic `If-Match` PUT (the completion of a multipart upload included),
  which the reconciler uses to replace a reservation with its object.
- Known to meet them: Amazon S3, MinIO (for the conditional PUT) and tierstore's `dir` store,
  among the calls of one process only (a second process over one `dir` hot tier is refused at start with exit status 4, by a lock
  on `.instance.lock` in the directory; `hot_store.lock_file` decides which process over one node reconciles).
- A cold store that cannot be reached at start does not fail the start; the first request that
  needs it fails as an ordinary request does. Opening the proxy reads and writes the hot tier's own
  state, so a hot tier that cannot be reached fails the start (exit 1, `opening the proxy: ...`).
  That, an address in use or a key file refused exits 1 and is tried again under every Linux unit,
  after 2 seconds at first and after a wait that grows in ten steps to 60 seconds (systemd 254's
  `RestartSteps=` and `RestartMaxDelaySec=`; an earlier systemd waits 2 seconds each time), with no
  start limit. Exit 3 (`RestartPreventExitStatus=3 4`) is a cache directory's file system answering the
  cache's start-up check wrongly, and exit 4 a `dir` hot tier that another instance holds (see above).
- `conditional_delete` (`hot_store.conditional_delete`, `cold_store.conditional_delete`) says whether a
  conditional delete of an `s3` tier is sent with `If-Match` (`true`, for a store that enforces it
  on a DELETE, as Amazon S3 does) or as a read of the tag before a plain DELETE (`false`, the
  default, right on every store with a window between the two requests).

`cold_store.skip_checks` and `server.backend_check_wait`, which belonged to the self-test earlier
releases ran, are accepted and ignored, each with one warning on stderr. Probe keys under
`_tiering/selftest/` that an earlier release left are not deleted by this one.
