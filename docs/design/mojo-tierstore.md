# tierstore in Mojo: the package map, the threads, the build and the switch

Status: **steps T0, T2, T4, T6, T7, T8 and T9 of section 6.2 are in this repository; nothing else on this page is built.** T0 is the
komira cell and one package, `src/tierstore_cache`, which reads and writes the cache sidecar with komira's `json`. T2
is `src/tierstore_config`, which loads a node file with komira's `toml` and checks it as `--check-config` does. T6
adds the entry store of `packs-v2/` to `src/tierstore_cache`, on komira's `libc` and `crypto`. T7 adds the journal
of an entry (`.jnl` and `.meta`, on komira's `hashing`) and the file system in memory its crash tests run on; no
entry of the store uses it yet, and the journal over the real files of a directory waits for a read-write open in
komira's `libc` (its `renameat` is in the pinned commit since T9). T8 adds the evictor of `packs-v2/` (whole unheld entries, least recently
used first; the cell groups of held entries wait for holds of a group), its lock, admission, the `obj/` index on
komira's `containers` (`LruIndex`) and the reader of its saved index. T9 adds the hash lane (a fixed number of
hash threads on komira's `async_rt` I/O lane, sized by the Rust rule) and the tree store: the files `trees/<T>/` and
`placements/<id>`, written and read as the Rust release does (shared fixtures), on komira's `tstr_codec` and
`tstree_codec`; its pins, leases held by attachments and reads, and the tree core wait for later steps. T4 is
`src/tierstore_service`: the start from a node file, the lane and pool sizes of section 3 (the workers and the I/O
lane, which is the blocking pool of komira's work-stealing runtime, sized by the Rust release's `server.max_blocking_threads`;
the read pool), the listeners of the S3 front and the drain; the FUSE readers, the hash lane's place in the start
and the cell pool wait for the steps that serve them. All seven build from a commit of komira main (section 4.2). No other komira package work and
no port work starts before the owner approves this page. The Rust tierstore keeps running every node until that node
switches. Until then the Rust tree gets bug fixes, the build-agnostic clean-up, write-behind and the other changes of
section 1.1, and nothing else.

This page says where every part of tierstore goes when tierstore is written in Mojo on top of komira. The rule is simple.
A part that another komira module would plausibly use goes to komira. A part that only tierstore needs stays in this
repository. Section 1 is the end state. Section 2 is the package map. Sections 3 to 5 say how it works: threads and
buffers (with how tierstore shares a host with the jobs), the build, and the switch. Section 6 is the order of work, one pull request per step, with the tests that fail
first. Section 7 lists the decisions this page makes. Section 8 lists the open questions.

How the facts were found. Every claim names a file. Line counts are production lines: `wc -l` of the `*.rs` files
without `*_tests.rs`, `tests.rs`, `testing*.rs`, `tests/`, `*_tests/`, `benches/` and `examples/` (the command is in
the appendix). komira was read at its main branch on the day this page was written: the `README.md` of all 295 packages
under `src/` and of the packages under `src/tests/`, and the code of each package this page names. Where this page says
komira does not have a thing, the search is named.

## 1. The end state

- One `tierstore` binary, written in Mojo, built in this repository against komira packages.
- The binary does what the Rust binary does on the farm, in the cleaned-up shape that the Rust tree is moving to now
  (section 1.1), not in today's names. It reads the same configuration file. It writes the same files on disk. It speaks
  the same wire formats. It exports the same metric names. Section 5.1 lists them.
- It serves the new names first and still accepts the old ones. It never ports a build-specific name as the primary
  name.
- It shares the host with the jobs: its workers run on komira's work-stealing runtime, never pinned; it keeps a CPU
  weight (reserved cores only if the farm measurement of section 3.5 asks for them); and its fixed memory pools fit
  beside the jobs' memory.
- The reusable parts are komira packages: 24 reused as they are, 15 extended, 6 new (section 2.1).
- tierstore keeps only tierstore logic, in about nine Mojo packages under `src/` (section 2.3).
- The Rust workspace is deleted after the last node has run the Mojo binary for a set time (step T24).

### 1.1 What the first Mojo release serves

The first Mojo release serves what the farm runs, and no more, with the changes that are under way in the Rust tree.
The farm's Linux node file is
`crates/tierstore/tests/live_configs/linux-build-node.toml`. It uses these parts:

- the `s3` interface (the S3 front), with the access key, scoped keys and read-only keys (the file lists no presign
  key files; it sets only `presign_max_expires`);
- the `mount-provider` interface (gRPC on a Unix socket);
- the `fs` interface (FUSE, with the put directory);
- `[local_cache]`, over an S3 `[cold_store]`;
- `[[policy]]` entries;
- `server.handoff_socket` (the hand-over between two instances).

The Mac node file (`mac-build-node.toml`) adds the loopback NFS front and the put ingest.

The end state includes these changes to the Rust tree. Each Mojo step ports the shape that main has when the step
starts (Decision D12):

- **Write-behind.** The acknowledgement levels and the outbox of `ack-levels.md` (komira-ai/tierstore#601), with
  write-behind only under a prefix that one node owns (komira-ai/tierstore#723). The Rust slices are
  komira-ai/tierstore#736 (lane files), #732 (outbox index), #735 (copier) and #734 (the keys and the ack header). The
  outbox is part of the end state (step T22).
- **Trees for users** (komira-ai/tierstore#731): `tierstore tree put <dir>` and `tierstore mount <id> <path>`, with a
  private `.tierstore/` folder as the default, which a setting can change.
- **A content-addressed setting** (komira-ai/tierstore#729): `[content_addressed]` names the folder and the hash.
  Nothing is hard-coded to `cas/`.
- **No pin index** (komira-ai/tierstore#724): keys under `pins/` are ordinary objects.
- **New names.** The mount protocol is served as `tierstore.mount.v1` beside `jobscheduler.provider.v1`
  (komira-ai/tierstore#728). "Build node" becomes "cache node", and "job" becomes "client". The old words are still
  accepted.
- **The hot tier, reworked.** The two-tier store comes back in a new form: a put is answered once the object and its
  marker are in the hot store (S3 Express), and the cold store is S3 Standard. Its design is
  [hot-tier-reworked.md](hot-tier-reworked.md) (proposed). The map places it (section 2.2), and its step waits on that
  design (step T25).

These parts are not in the first release:

- **The storage tier** (`fetch-cache-serve.md` sections 10 and 24). The owner decided not to build it (`status.md`,
  Decisions, item 1). Its crates are dropped: `tierstore-index`, `tierstore-store-api` and most of `tierstore-format`.
- **Today's two-tier hot and cold store** (the proxy, the entries, the marks, the reconciler and the lease). The
  reworked hot tier above replaces it. Its Mojo form follows the new design, not today's Rust code.
- **The OCI front** and the `dir` tier kind. No farm node file uses them. They are tierstore-only code, ported only on
  demand.

The Mojo `--check-config` refuses, by name, a file that asks for a part it does not serve (section 5.2). So a node
whose file asks for such a part cannot switch by mistake.

### 1.2 What does not change

- The paths: `/etc/tierstore/config.toml`, the cache directory, the runtime directory, the mount point
  (`/run/tierstore/fs` on Linux, `/private/var/tierstore/fs` on a Mac).
- The units and the launchd job (`packaging/`), the user the service runs as, and the hostkeeper package shape.
- The trees under the mount, their inode numbers, and the tree ids.
- Every configuration key that the first release serves.

## 2. The package map

Each row has one of five letters:

- **(a)** an existing komira package, used as it is;
- **(b)** an existing komira package, extended (the row says what is added);
- **(c)** a new komira package (the row names it and says who else in komira can use it);
- **(d)** tierstore-only Mojo code, in this repository;
- **(e)** dropped: not written in Mojo.

### 2.1 komira packages

**Reused as they are (a): 24 packages.**

| Package | What tierstore uses it for |
|---|---|
| `async_api` | `ParallelDispatch` and `fork_join_shared` for parallel CPU work (rule M7), `CancellationToken` |
| `sync` | `SpinMutex` for short sections |
| `spsc_ring` | bounded rings between threads |
| `atomic_alias` | the atomic cell-state bytes of the cache |
| `log` | structured logs (replaces Rust `tracing`) |
| `trace` | the stage trace of one demand read (`tierstore-metrics/src/trace.rs`) |
| `retry` | `Backoff`, `RetryPolicy`, the `Sleeper` and `MonotonicClock` seams: upstream retries, reconnects |
| `json` | sidecars, the hook record, registration bodies, the version 1 tree list |
| `xml` | S3 XML bodies, through `s3_server` |
| `encoding` | hex and base64 (Content-MD5, checksum headers) |
| `datetime` | HTTP dates and ISO 8601 times in S3 answers |
| `protobuf`, `proto_codec` | the mount-provider messages (`provider.proto`) |
| `connect` | the gRPC server of the mount provider (one method table answers gRPC) |
| `grpc` | the gRPC client of the update hook's mount check |
| `http_core` | server TLS (s2n) for the S3 front |
| `http_client` | upstream connections, through `aws_core` |
| `awslc` | through `crypto` |
| `komira_error` | the error type komira packages raise |
| `host_probe` | the CPUs the process may use (`CpuTopology`: the cpuset and the `cpu.max` quota) and the memory (`proc_probe`), to size the thread lanes and to check the pools (section 3.5) |
| `runtime_paths` | `test_tmpdir()` in tests, in place of `tierstore-testkit`'s `TestDir` |
| `net` | `resolve_host` for upstream endpoint names (called on the I/O lane, never on a reactor) |
| `fs` | `write_file_atomic` (temp file, fsync, rename, directory fsync) |

**Extended (b): 15 packages.**

| Package | What is added | Who else in komira gains |
|---|---|---|
| `libc` | New calls: `fdatasync`; `fallocate` with keep-size and punch-hole; `flock` with "held by another" as its own answer; `statvfs`; `sendmsg` and `recvmsg` with `SCM_RIGHTS`; `splice` and `F_SETPIPE_SZ`; an anonymous `mmap` (today `libc` maps files read-only, `komira_mmap_ro`). No komira library has these (`grep` of `src/` outside tests). Calls that exist only as private copies move here: `lstat` and the directory walk of `fs`'s private shim (`fs/_fs_shim.c`, which gives no modes and no symlink targets), `readlink` (`runtime_paths/paths.mojo`), the create-only `link` (`objectstore`'s shim), and the `AF_UNIX` socket and `socketpair` code that a `libc` test declares for itself. | the packages that hold those private copies; `udf_python`, which has its own `SCM_RIGHTS` code (`udf_python/wire.c`) |
| `async_rt` | `UnixListener` and `UnixStream` with descriptor passing. A way to size the I/O lane by a configured count: `attach_io_workers(n)` takes any `n`, and each I/O worker has a bounded queue of 1024 tasks, but `engine_runtime_build` sizes the lane from the SMT sibling CPUs behind an opt-in flag, so the lane is empty on a small host without SMT. A submit call for blocking file work that returns the result, or "full" when the queue is full (today the spill prefetcher only posts and forgets). A `Sleeper` conformer that parks the task on the timer wheel. The work-stealing runtime (section 3.5, step K24): a new runtime model, the `MODEL_WORK_STEALING` slot that `runtime/runtime_trait.mojo` reserves, designed in komira's `docs/design/work_stealing_runtime.md` (planned, not yet written). It is a separate runtime; the engine keeps `PerCoreAsyncRuntime`. | every komira service that does blocking file work beside a reactor; the work-stealing runtime: any komira program that runs as a long-lived service on a shared host (`job_supervisor`, a future server) |
| `byte_buffer` | `BufferPool`: a fixed number of fixed-size `OwnedAlignedBuffer`s in one anonymous mapping, held in a `Slab` (rule M14). `lease()` returns `Optional` (empty means wait). A `PooledRegion` conformer of `MemoryRegion`, so a leased buffer can be shared as `SharedAlignedBuffer[PooledRegion]`; the last share returns it. `memory_region.mojo` lists a pinned page pool (`DmaMappedRegion`) as a future plug-point, and `shared_aligned_buffer.mojo` describes the same return: "the pool returns the page when the last shared buffer's Arc decrements to 0". `PooledRegion` follows that shape. | S3 and HTTP range reads, which use one `HeapRegion` per response today |
| `containers` | `LruIndex`: a recency order with a byte budget and a count budget. | komira has five private LRU caches (`authz_live/decision_cache.mojo`, `dispatch_scan/scan_dedup_cache.mojo`, `http_client/session_cache.mojo`, `sdk_exec/plan_compile_cache.mojo`, `parquet/page_index_cache.mojo`) |
| `hashing` | CRC-32C, one copy. | komira has four private copies (`parquet_codec`, `objectstore_gcs`, `kafka_server`, `gcp_secret_store`); each can move to it in its own komira pull request |
| `crypto` | streaming `Md5` over aws-lc, the same shape as `Sha1` ("kept for checksums a protocol demands"). | `aws_s3` (Content-MD5), `s3_server` (the S3 ETag) |
| `clock` | a `Clock` trait with real, monotonic and manual conformers. Today `clock` holds only the functions `now_ns`, `now_unix_ms`, `now_unix_us` and `thread_cpu_ns`. `http_client.Clock` (with `SystemClock` and `MockClock`) moves to it. | komira has 17 private clock traits (`grep -rnE '^trait [A-Za-z]*Clock'` outside tests), for example `http_client.Clock`, `retry.MonotonicClock`, `kg_enrich.LeaseClock`, `job_supervisor.LoopClock` and `aws_core.AwsClock`; each can move to it in its own komira pull request |
| `metrics` | a Prometheus text renderer (`# HELP`, `# TYPE`, labels, `_bucket`, `_sum`, `_count`); labelled families held by the service (not process-global); per-family histogram bounds. `metrics/README.md` says the package exports nothing over a network. `histogram.mojo` says only that a Prometheus endpoint can lower a histogram to `le` buckets at export time. No renderer exists. | `aws_metrics`, `gcp_monitoring`, any komira server with a scrape endpoint |
| `http_server` | a streamed request body (the handler gets the headers first and then pulls the body in pieces, with back-pressure); listening on a Unix socket. Today `max_body_bytes` caps the body and the body is read whole before dispatch (`http_server/dispatch.mojo`). | every komira server that takes uploads |
| `aws_core` | a streaming request and response transport over `http_client`'s `StreamingBody` (today `send_buffered` reads every body whole, `aws_send.mojo`); the SigV4 verifier, header form and presigned form, with the chunk-signature chain; the `aws-chunked` decoder; S3 Express session signing, a speed question (separate komira work, section 6). | `s3_server`; the test-only verifier `tests/e2e/komira_secrets_e2e/sigv4_check.mojo` moves into it |
| `aws_s3` | the generated operations `ListParts`, `ListMultipartUploads` and `UploadPartCopy` (not in the generator's list today). | `objectstore_s3` |
| `objectstore` | refining traits: streamed get and put, a paged flat listing, `delete_if_match`, multipart upload, copy; the error kinds tierstore needs (`AlreadyExists` apart from `Conflict`, `BadDigest`, `TooLarge`, `InvalidPart`, `InvalidKey`); the in-memory and local stores conform; a fault wrapper and a gate wrapper beside the slow and latency test stores. | `broker`, `table_store`, `shuffle` and the search engine conform to these traits; `job_supervisor` and `kg_enrich` tests write their own fault stores today |
| `objectstore_s3` | streaming get and put with no whole-body copy (rule B16); `CopyObject`, `UploadPartCopy`, `DeleteObjects`; `If-Match` on DELETE, on multipart completion and on the whole-object `get` (the ranged and suffix reads already send it); `x-amz-checksum-sha256` on PUT and on each part; a private CA for a custom endpoint; S3 Express session signing, a speed question (separate komira work, section 6). | every komira user of S3 |
| `tstr_codec` | `build_tree`: walk the entries of a folder and return its records bottom-up, with their digests (from `tree_record.rs`). The package already encodes and decodes the records, checks the limits (`MAX_DIR_ENTRIES`, modes up to 07777) and gives the key text (`TreeDigest.hex()`). The caller stores the records, as its README says. | any komira client that writes a tree |
| `supervisor` | `run_with_timeout(spec, limit_ms, max_output_bytes)`: run to completion with a time limit and an output cap. | every caller of `supervisor` that runs a command and waits |

**New (c): 6 packages.** Each name was checked against the 295 package names and their READMEs.

| Package | What it holds | Who else in komira can use it |
|---|---|---|
| `fuse` | The Linux FUSE protocol over `/dev/fuse`: the ABI structs, the request decoder and reply encoder, INIT, the clone ioctl (`FUSE_DEV_IOC_CLONE`) with reply affinity, the cancel tokens, `mount(2)` and `fusermount3`, unmount and abort, the READ reply path (splice through pooled pipes, `pread` and `writev` below 16 KiB) and the takeover of a live connection. From `crates/tsfuse` without `src/uring/` (2,082 lines, dropped: section 2.4). Its FFI is in its own C shim, because it owns `/dev/fuse` (rule M9). | any komira service that shows data as files: a mount of an object store prefix or of a table snapshot. No komira package needs it today (open question 3). |
| `nfs3_server` | XDR, ONC RPC with TCP record marking and AUTH_SYS, NFSv3 (the procedures `nfsserve` dispatches today), MOUNT v3 and portmap GETPORT, behind a file-system trait. It replaces the external crate `nfsserve` (a fork pinned in the root `Cargo.toml`). XDR stays inside it until a second RPC program needs it. | the same users as `fuse`, on macOS; no komira package needs it today (open question 3) |
| `s3_server` | The server side of the S3 REST API: path and virtual-host addressing, the operation from the query, SigV4 verification through `aws_core`, the body hash checks, the S3 error document, the XML answers, the listing walk with delimiter and continuation tokens, `DeleteObjects`. A service implements the `objectstore` traits behind it. From the generic files of `server/` (`request.rs`, `reply.rs`, `xml.rs`, `auth.rs`, `presign.rs`, `chunked.rs`, `listing.rs`, `list_token.rs`, `delete_objects.rs`, `bucket.rs`, part of `keys.rs`). | a fake S3 that checks signatures for komira's own tests: `objectstore_s3`, `so` and `sdk_exec` depend on `komira_test_fake_s3` today, which does not check signatures. It sits beside `kafka_server`, `imap_server` and `flight_server`. |
| `toml` | A TOML reader: the node file and the hook's `--params` file are TOML, and both are wire formats. komira has no TOML reader (`ls src`, and `grep` of the READMEs). | any komira tool that reads `mopm.toml` or another TOML file |
| `tstree_codec` | The tree list codecs: version 2 (`TSTREE`), L2 (`TSL2TREE`, with the CRC-32C header check and `pack_root`), version 1 (JSON Lines), the reader of the version 1 tree manifest (`tree_manifest.rs`, with its `flatten`), and an in-place reader over a `ByteView` (the `ListImage` logic). Pure bytes, like `tstr_codec`, on which it depends. | any komira client that writes or reads a tree list |
| `komira_objectstore_conformance` | The object-store conformance suite, in `src/tests/conformance/` beside the 22 `komira_*_conformance` suites: the 10 cases of `crates/objstore-conformance` (claims, create-only, identical put, create race, streamed, range, head, delete, list, pages), then multipart, copy and `If-Match` cases. | every backend: the in-memory and local stores, S3 (on komira's fake S3), GCS and Azure. komira has no cross-backend suite today. |

**Not used, and why.** `hashing` as it is (FNV only). `rate_limit` (a fixed window per key, not a byte rate or a fair
queue). `app_framework` (its flags are tied to the komira environment). `secret_env` (reads secrets from the
environment; tierstore reads key files). `oci` (a client; the OCI front is deferred). `chunk` and `bump_arena`
(query-engine arenas). `snapshotter` and `viewport` (other meanings of the words). `uuid` (tierstore does not use
UUIDs). `objectstore_gcs` and `azure_blob` (tierstore has no GCS or Azure upstream; they gain from the conformance suite
only).

### 2.2 Every Rust crate and every major module of `crates/tierstore`

The disposition column gives the main letter. The "goes to" column names the komira packages (from 2.1) and the
tierstore packages (from 2.3).

| Rust unit | Lines | Disp. | Goes to | Notes |
|---|---:|---|---|---|
| `objstore-s3` | 10,999 | b | `aws_core`, `aws_s3`, `objectstore`, `objectstore_s3`; rest to `tierstore_upstream` | komira has SigV4, the credential chain, addressing, ranges and the multipart calls. It lacks streaming, `ListParts`, `UploadPartCopy`, conditional DELETE and the SHA-256 checksum. The SeaweedFS cut-put repair, the abort clean-up and the endpoint failover stay in tierstore. |
| `objstore-conformance` | 1,442 | c | `komira_objectstore_conformance` | The Rust CLI runner stays until the switch: it checks the Mojo S3 front from outside (step T5). |
| `compat` | 26 | e | — | Cross-release tests become the shared fixtures and the two-binary switch case (section 5). |
| `tsfuse` | 7,899 | c | `fuse` | `src/uring/` (2,082) is dropped. The tierstore `Fs` code goes to `tierstore_fs`. |
| `tierstore-mount-client` | 3,190 | e | — | The cache and the mount are in one process. The mount calls the cache directly (Decision D5). |
| `tierstore-mount-server` | 1,482 | e | — | Same as the client. |
| `tierstore-fetch-api` | 3,528 | d | `tierstore_fetch`; `clock` | The traits and fakes. `wire.rs` (the mount protocol frames) is dropped with the mount client. |
| `tierstore-fetch` | 3,974 | d | `tierstore_fetch` | The engine: single-flight fills, the three classes, claims, hedges, the dirty-byte gate. Its fixed 1 MiB buffer pool becomes a `BufferPool`. |
| `tierstore-plan` | 513 | d | `tierstore_fetch` | The Prepare planner. |
| `tierstore-budget` | 1,693 | d | `tierstore_fetch`; `async_rt` `Semaphore` | Flow control for fetches. No second komira user. |
| `tierstore-entry` | 2,543 | d | `tierstore_cache`; `libc` | The `packs-v2` entry store: sparse data file, cell states, holds. |
| `tierstore-journal` | 2,764 | d | `tierstore_cache`; `libc`, `hashing` | The per-entry journal: CRC records, group commit, replay, the crashable fake file system. Open question 2. |
| `tierstore-evict` | 910 | d | `tierstore_cache`; `containers` | LRU of whole entries, then of cell groups. |
| `tierstore-hashpool` | 584 | d | `tierstore_cache`; `crypto`, `async_rt` | The sizing rule stays; SHA-256 is `crypto`. |
| `tierstore-list` | 1,929 | c | `tstree_codec` | The L2 list. The `ListL2` binding stays in `tierstore_fetch`. |
| `tierstore-tree` | 946 | d | `tierstore_fs`; `tstree_codec`, `byte_buffer` | `Image` (363) is the in-place reader of `tstree_codec`; the reader protocol goes to `tierstore_fs`. |
| `tierstore-trees-api` | 104 | a | `protobuf`, `proto_codec`, `connect` | The `.proto` files stay: `tierstore.mount.v1` and, beside it, `jobscheduler.provider.v1`, which jobscheduler calls today (komira-ai/tierstore#728). |
| `tierstore-format` | 3,881 | e | `tierstore_cache` for the ids | The storage-tier formats are dropped. The cache ids and the CRC-32C use move to `tierstore_cache` and `hashing`. blake3 is used only by the storage tier (`grep -l blake3`). |
| `tierstore-index` | 6,432 | e | — | Storage tier, not planned. |
| `tierstore-store-api` | 3,183 | e | — | Storage tier, not planned. |
| `tierstore-metrics` | 2,815 | d | `tierstore_service`; `metrics`, `trace` | The family tables and the sealed labels (about 1,900 lines) stay. The renderer (about 610) is the `metrics` extension. |
| `tierstore-node` | 6 | e | — | A Mojo binary needs no wrapper crate. |
| `tierstore-testkit` | 1,264 | a | `runtime_paths`, `supervisor` | Scratch directories and reaped children. |
| `tierstore-harness` | 6,324 | d | tests of `tierstore_cache` and `tierstore_fetch` | `FakeDisk`, `CellUpstream`, progress gates, the `EntryStore` suite. The `seal` and `locate` models are storage tier and are dropped. The `loom` model has no Mojo form; stress tests replace it. |
| `tierstore-model` | 7,381 | d | tests, with the hot tier (waits on its design, [hot-tier-reworked.md](hot-tier-reworked.md)) | It models today's marks protocol (open question 9). |
| `tierstore-blackbox` | 8,679 | d | stays Rust until the switch ends | The switch gate (section 5.3). Ported to Mojo after the last switch, or kept as Rust test tooling (open question 8). |
| the reference generator (deleted since) | 2,897 | e | — | A Rust AST tool, deleted from the workspace after this count; komira README examples run as tests. |
| `tierstore-measure` | 8,951 | e | — | One-time farm measurements. The results stay in `docs/measurements/`. |
| `storebench` | 6,865 | e | — | komira-ai/tierstore#727 removes it. |
| `readbench` | 5,978 | e | — | komira-ai/tierstore#727 removes it. |
| `fsbench` | 5,534 | e | — | Its storm check becomes a bench of the `fuse` package. |
| `coverage-gate` | 837 | e | — | buildrules measures each Mojo package; each package holds its own floor (rule T3). |
| `xtask` | 20,919 | e | — | Not written in Mojo. It stays as Rust tooling while it holds the workflow lint, the `AGENTS.md` check and the release packaging (open question 7). |
| `nfsserve` (external crate) | about 4,900 | c | `nfs3_server` | Counted from its sources, not in this repository. |
| `tierstore`: S3 front, generic part | 4,234 | c | `s3_server`; `aws_core`, `xml` | The file list is in the `s3_server` row of 2.1. |
| `tierstore`: S3 front, dispatch and ops (`server/mod.rs`, `front*.rs`, `ops.rs`, `ops/`) | 3,700 | d | `tierstore_front` | Reserved prefixes, create-only and immutable puts, placed trees. The pin index is not ported: komira-ai/tierstore#724 removes it. `CopyObject` goes to `s3_server`. |
| `tierstore`: server plumbing (`listen.rs`, `door.rs`, `drain.rs`, `linger.rs`, `s3_tls.rs`, `admission.rs`, `bounds.rs`, `handover.rs`, `launch.rs`, `process.rs`, `metricz.rs`, `detached.rs`, `idle.rs`, `instance_lock.rs`, `lock.rs`, `ready.rs`, `stop_watcher.rs`, `pipes.rs`, `rounds.rs`, `time.rs`, `counted.rs`) | 4,053 | d | `tierstore_service`; `http_server`, `async_rt` | The fair PUT admission and the bounds stay; the listeners use `async_rt`. |
| `tierstore`: `server/config*.rs` | 5,913 | d | `tierstore_config`; `toml` | |
| `tierstore`: CLI (`cli*.rs`, `cache_cli*.rs`, `combined_cli.rs`, `cold_cli.rs`) | 3,587 | d | `tierstore` binary | |
| `tierstore`: write-behind outbox (komira-ai/tierstore#736, #732, #735, #734; open pull requests) | not merged | d | `tierstore_cache` | The lane files, the outbox index and the copier (step T22). |
| `tierstore`: `server/local_cache` | 23,187 | d | `tierstore_cache` | The `obj/` layout of the S3 front's local cache with its saved index and sidecars, and `packs-v2/`. Not the per-blob path, pinning, prefetch and extents, which komira-ai/tierstore#493 deletes (Decision D6). |
| `tierstore`: `server/treefs/core` | 6,492 | d | `tierstore_fs` | Inode numbers, the trees table, tree reads, attach, prefetch. |
| `tierstore`: `server/treefs/nfs` | 3,678 | d | `tierstore_fs`; `nfs3_server`, `supervisor` | Handles, the uid fence, `mount_nfs`, the remount watch. |
| `tierstore`: `server/treefs/put` | 4,371 | d | `tierstore_fs` | The put directory. |
| `tierstore`: rest of `server/treefs` | about 9,100 | d | `tierstore_fs`; `fuse` | The FUSE adapter, serving, the mount lock. This count includes some test-support files. |
| `tierstore`: `server/provider` | 3,165 | d | `tierstore_trees`; `connect`, `proto_codec` | The mount provider. One socket answers both service names. |
| `tierstore`: `server/put_ingest` | 1,521 | d | `tierstore_fs` | |
| `tierstore`: `server/handoff` | 2,635 | d | `tierstore_service`; `libc`, `async_rt` | The `take 1` conversation. |
| `tierstore`: `server/update_hook` | 11,581 | d | `tierstore_service`; `supervisor`, `toml`, `fs` | hostkeeper's hook contract: `update-hook` and `config-hook` (the hook of config packages). No komira package installs host services, and no second user exists. |
| `tierstore`: `server/verbs` | 2,939 | d | `tierstore` binary | `format-epoch` and `entries` go with the hot tier. |
| `tierstore`: `server/oci` | 5,001 | d | `tierstore_front` (deferred) | No farm node uses it. |
| `tierstore`: `server/build_info.rs`, `server/build_info/` | 288 | d | `tierstore_service` | The capability words (section 5.4) and the start line. |
| `tierstore`: tree formats (`tree_record*`, `tree_list*`, `tree_image*`, `tree_manifest*`, `input_tree.rs`) | 4,484 | c | `tstree_codec`, `tstr_codec` | The fs core still reads version 1 manifests when it attaches a tree (`server/treefs/core/attach.rs`), so the manifest reader goes to `tstree_codec`. `input_tree.rs` goes to `tierstore_trees`. |
| `tierstore`: store contract and wrappers (`backend*.rs`, `error.rs`, `bounded.rs`, `memory.rs`, `faulty.rs`, `gate.rs`, `cache.rs`, `clock.rs`, `sleeper.rs`) | 3,204 | b | `objectstore`, `clock`, `retry`; rest to `tierstore_upstream` | The `Backend` trait becomes the extended `objectstore` traits. `memory.rs`, `faulty.rs` and `gate.rs` become komira test stores. `cache.rs` (the RAM cache) stays, on `LruIndex`. |
| `tierstore`: S3 binding (`s3.rs`, `s3/`, `store_copy.rs`, `put_sha256.rs`, `put_digests.rs`) | 1,566 | d | `tierstore_upstream`; `objectstore_s3`, `crypto` | |
| `tierstore`: two-tier proxy (`tiered.rs`, `tiered/`) | 5,753 | d | `tierstore_upstream` (waits on the hot-tier design) | The reworked hot tier replaces it; the design decides what is kept. |
| `tierstore`: reconciler (`entry_reconciler*`, `reconciler.rs`) | 3,266 | d | `tierstore_upstream` (waits on the hot-tier design) | The reworked hot tier replaces it; the design decides what is kept. |
| `tierstore`: marks (`marks*.rs`, `marker.rs`) | 2,238 | d | `tierstore_upstream` (waits on the hot-tier design) | The reworked hot tier replaces it; the design decides what is kept. |
| `tierstore`: entries, lease, format, registrations, deadline | 1,616 | d | `tierstore_upstream` (waits on the hot-tier design) | A lease package for komira is a question for when it returns: `kg_enrich/drain_lease.mojo` is komira's only object-store lease, with other rules. |
| `tierstore`: `dir*.rs` | 1,852 | d | deferred | Its file layout is a stored format, so it stays tierstore code if it is kept. |
| `tierstore`: `lib.rs`, `main.rs`, `metrics.rs`, `build_commit.rs`, `build_version.rs` | 630 | e | — | `build_version.rs` is dead code. The counters of `metrics.rs` go to `tierstore_service`. |

**Counts of the rows above (main letter):** (a) 2, (b) 2, (c) 6, (d) 36, (e) 15. That is 61 rows: the 33 Rust crates
other than `tierstore`, the external crate `nfsserve`, and 27 rows for the modules of `crates/tierstore` (one of them,
the outbox, is in open pull requests). Five rows of (d) wait on the hot-tier design: the four two-tier rows and
`tierstore-model`. Two rows of (d) are deferred: `dir*.rs` and `server/oci`.

### 2.3 The tierstore Mojo packages

The Mojo code of this repository goes under `src/`, one package per layer. Each package has a README with examples that
run as tests, a BUCK file, and its own coverage floor. This is a starting list; a step may split a package.

| Package | What it holds | Depends on (komira) |
|---|---|---|
| `tierstore_config` | the node file's schema (with `[content_addressed]` and the `.tierstore/` default), the loader, the unknown-key rule, the secret-name refusal, the old names accepted beside the new, `--check-config` | `toml`, `host_probe` |
| `tierstore_upstream` | the store contract over the `objectstore` traits; the S3 binding; cut-put repair, abort clean-up, endpoint failover and health; the RAM cache; later the reworked hot tier | `objectstore`, `objectstore_s3`, `crypto`, `containers`, `retry` |
| `tierstore_cache` | the `obj/` and `packs-v2` stores, the journal, the evictor, admission, the hash lane, the tree store and placements, the write-behind outbox; the sidecar of an `obj/` entry (step T0) | `libc`, `hashing`, `crypto`, `byte_buffer`, `containers`, `async_rt`, `json` |
| `tierstore_fetch` | the fetch traits, the planner, the engine, the budget | `async_rt`, `byte_buffer`, `retry`, `clock` |
| `tierstore_trees` | `tree put`, `mount <id> <path>`, the input tree, the mount provider service under both names | `tstr_codec`, `tstree_codec`, `connect`, `proto_codec` |
| `tierstore_fs` | the tree file system core, the FUSE adapter, the NFS adapter, the put directory, the put ingest | `fuse`, `nfs3_server`, `byte_buffer`, `supervisor` |
| `tierstore_front` | the S3 front's tierstore rules over `s3_server`; later the OCI front | `s3_server`, `http_server` |
| `tierstore_service` | launch, the lane and pool sizes (section 3), drain, the hand-over, the update hook, the metric families, the capability words | `metrics`, `log`, `supervisor`, `async_rt`, `host_probe`, `libc` |
| `tierstore` | the binary: `main` forwards to `tierstore_service` (rule T4) | |

The Mojo rules of komira apply to all of this code and to every komira package above:

- no pointer type in a public signature (M1);
- a `# SAFETY:` comment on every `UnsafePointer` (M3), and no wildcard origins outside FFI internals (M4);
- FFI only in the module that owns the resource (M9): `/dev/fuse` in `fuse`, files and sockets in `libc` and `async_rt`;
- `ParallelDispatch` and `fork_join_shared`, never stdlib `parallelize` (M7);
- `.mojoc` packages, with `deps` as the full closure (M11);
- movable-only values in `Slab` or behind `OwnedPointer` (M14);
- files under 1000 lines (M15).

### 2.4 Choices, and why

- **`fs` is not extended. `libc` is.** `fs` holds the `FileSystem` trait for analytics sources. The missing system calls
  (`fdatasync`, `fallocate`, `flock`, `statvfs`, Unix sockets) are POSIX wrappers, and komira keeps those in `libc`
  (`libc/README.md`). Some packages keep private copies of such calls today; the `libc` row moves them there.
- **There is no `buffer_pool` package.** `byte_buffer` already has the region trait and plans a pooled region
  (`memory_region.mojo`). A second package would overlap it.
- **There is no `segment_log` package.** `broker` stores everything as objects (`broker/README.md`), and `table_store`'s
  log is an object-store manifest. No komira package writes a local log, so no komira package would use it today. The journal and the write-behind lane files stay in `tierstore_cache`, as
  a module that imports nothing from tierstore, so it can move later (open question 2).
- **The io_uring FUSE transport is dropped.** It is "no-go as the default" and no node enables it
  (`tsfuse-kernel-findings.md`, "Go or no-go"). It fails the storm bench (`tsfuse-conformance.md`, item 9). komira has no
  io_uring code (`async_rt/reactor/reactor.mojo` names `BACKEND_IO_URING` only).
- **The storage tier, the mount protocol and the model checker are not ported.** See the rows above.
- **`xtask` is not dropped yet.** buildrules has no hostkeeper, `.deb` or `.rpm` packaging, and `xtask` holds the
  workflow lint and the `AGENTS.md` check (`AGENTS.md`, section 3).
- **`objectstore_s3` already has more than tierstore's client in places.** Tierstore's Rust client has no
  `DeleteObjects` call, no delimiter listing and no presign. komira has all three. The real gaps are streaming bodies,
  `ListParts`, `ListMultipartUploads`, `UploadPartCopy`, conditional DELETE and completion, and the SHA-256 checksum.

## 3. Threads, I/O and buffers

### 3.1 Today

The Rust server builds one tokio runtime (`server/runtime.rs`, `Builder::new_multi_thread()`).
`server.max_blocking_threads` (64 unless the file gives a count, from 16 to 4096; `blocking.rs`) caps tokio's blocking pool,
where tokio's default is 512, and a call past the slots of its lane waits for one, holding no thread. About 45 call sites use
`spawn_blocking`: cache reads, fills, eviction, NFS reads, the fetch engine and the mount server. The bounds that exist
are counts of requests, not of threads (`server/bounds.rs`: 8,192 connections, 512 reads). Each read allocates its
buffer (`local_cache/stream.rs`: `vec![0; len]`; `treefs/core/read.rs`: `vec![0u8; size]`). The memory finding showed
the result: glibc keeps arenas per thread, so freed read buffers stay in the arenas of hundreds of threads. The Rust tree
fixes this in its own work; the Mojo design must not have the problem at all.

### 3.2 In Mojo: fixed lanes, sized at start

Every thread belongs to one lane. Each lane has a fixed size, set at start from the configuration, checked against
`host_probe`, and written to the log at start. No lane grows. There is no pool that adds a thread for a blocking call.

| Lane | Size | Runs | Never does |
|---|---|---|---|
| Workers (`async_rt`, the work-stealing runtime of step K24) | the CPUs the process may use, from `host_probe`; never pinned; an idle worker parks (section 3.5) | the S3 front, the mount provider, the NFS connections, upstream HTTP, the fetch engine, timers | a blocking system call on a file |
| I/O lane | the work-stealing runtime's fixed blocking pool (komira's design provides one; open question 13), with a queue of 64 places per thread. Fixed; `server.max_blocking_threads` threads, the Rust release's key with its default (64) and bounds (16 to 4096), so a node's file means the same in both. A full queue answers busy where the Rust release has the call wait (step T4) | `pread`, `pwrite`, `fdatasync`, `fallocate`, `open`, `link`, `rename`, `unlink`, `statvfs`, directory scans, `resolve_host` | wait on the network |
| FUSE readers (`fuse`) | `fs.threads` (default 16, at most 252), as today | a blocking `read` of one cloned `/dev/fuse` descriptor; an answer from memory or from a present cell | wait on a fill, the network or a hash |
| Hash lane | the Rust rule: `ceil(1.2 × target rate / core rate)`, from 1 to `min(cpus, 32)` | SHA-256 of 1 MiB cells | anything else |
| Background | 2 | the journal committer, the evictor | |

A new configuration key is additive. The Rust release ignores it with its unknown-key warning (`config_unknown.rs`).

### 3.3 How a request moves

- **A FUSE request.** A reader decodes the request. If the answer is in memory, or the cells are present, the reader
  answers at once: a short `pread` or a splice, as `tsfuse` does now (`session.rs`). If not, the reader parks the
  request. It copies the fields it needs into a small work item, posts the item to the engine through a bounded queue,
  and reads the next request. When the cells are present, an I/O worker reads them into a pooled buffer. It writes the
  reply to the descriptor that read the request (reply affinity, `tsfuse-kernel-findings.md` K1), and returns the
  buffer.
- **An NFS request.** A connection is one task on the runtime. The task owns the socket and the connection's state, so
  its replies go out in order. It is not fixed to a worker: when the socket is ready, any idle worker may resume it, so a
  core that a job takes does not stall the connection. A READ (at most 1 MiB, the `rtmax` of today) goes to the I/O
  lane. A pending fill answers `NFS3ERR_JUKEBOX`, as today.
- **An S3 GET.** The front streams the object in 1 MiB pieces with one piece of read-ahead, as today
  (`local_cache/stream.rs`). Each piece is a pooled buffer, read on the I/O lane and sent by a worker.
- **An S3 PUT.** The streamed request body (the `http_server` extension) is read into pooled buffers. Each piece is
  hashed and written once (rule B16).
- **A full queue** is back-pressure, not a new thread. A task waits. A request that can be refused gets the
  answer it gets today: 503 `SlowDown` on the S3 front, `EAGAIN` or a wait on FUSE.

### 3.4 Buffers: pooled by construction

- At start, each pool takes one anonymous mapping of fixed size (the `byte_buffer` extension). Request buffers never come
  from `malloc`. So no allocator arena holds a freed read buffer.
- **Cell pool:** 1 MiB buffers. The count is the fetch engine's dirty-byte cap divided by 1 MiB. The Rust engine already
  has this pool (`tierstore-fetch/src/pool.rs`).
- **Read pool:** 1 MiB buffers. The count comes from the read bounds of `server/bounds.rs` (two pieces per read).
- **FUSE request buffers:** one per reader, sized from the negotiated `max_write`, as today.
- An empty pool makes the caller wait. The caller does not allocate.
- The memory of the process is the sum of the pools, the per-connection state (bounded by the connection limit) and the
  tree-list budget (`fs.tree_list_ram_bytes`). Each bound is a value at start. No watchdog is needed.

### 3.5 Sharing the host with the jobs

komira's runtime assumes that it owns the machine: a program asks for one reactor worker per core. A cache node is not
like that. tierstore shares every CPU with the jobs, and the jobs' slice may take 85% of the memory (`MemoryMax=85%` on
`jobscheduler.slice`; jobscheduler books at most `memory_schedulable_percent`, default 90%, of that). No komira program
has yet run as a long-lived service beside many other processes. So the Mojo tierstore sizes itself as a service.

**Which runtime, and how many workers.** komira's `PerCoreAsyncRuntime` fixes each task to the worker that started it.
On a shared host that fails: when a job takes one worker's core, every connection of that worker stalls, while other
workers sit idle. A small fixed count makes it worse, not better: with 4 workers, a quarter of the connections stall
each time one core goes to a job. So tierstore runs on a different runtime: komira's work-stealing runtime, in the
style of tokio, where an idle worker takes ready tasks from a busy one. Its workers are as many as the CPUs the process
may use (`host_probe`), are never pinned, and park when idle, so an idle tierstore costs no CPU. The engine keeps
`PerCoreAsyncRuntime`. tierstore mostly waits on disk and on the network; its CPU work on the workers is HTTP and SigV4
parsing, CRC-32C and copies into pooled buffers, while SHA-256 runs on the hash lane and file calls on the I/O lane.

**The options for its CPU share.**

1. **A higher weight on all cores.** This is today's setting: `CPUWeight=1000` on `tierstore@.service` (ten times the
   default), a sibling of `jobscheduler.slice`. The jobs keep every core. Under contention tierstore gets ten times
   the share of a default unit. A weight is a share, not a reserve: on a core where jobs run, tierstore waits for its
   turn, and its latency grows with the number of runnable job threads.
2. **Reserved cores.** `AllowedCPUs=` on `jobscheduler.slice` leaves some cores out of the jobs, and tierstore's unit
   runs on those cores. The jobscheduler agent counts the CPUs its own process may use (`Cpus_allowed_list` and
   `cpu.max`, in komira-ai/jobscheduler `crates/js-agent/src/container.rs`), so the host offers the smaller count, and
   placement books less. jobscheduler has no setting for this today; it is a unit setting of hostkeeper's host package.
3. **Both.** Reserved cores for the workers, and the weight for the rest of the lanes.

**Recommendation.** Keep option 1 for the first switch: it costs the jobs no core, and it is what the Rust release runs
with. Move to option 3 only if the measurement fails. The measurement is a Buck2 target that runs on the farm, against
the Mojo tierstore on the work-stealing runtime: on one cache node, every core busy with jobs, it reads trees through
the mount and objects through the S3 front, and it reports tierstore's p99 read latency with the weight only, and with
two reserved cores. The bound is open question 11.

**The runtime is komira's, not tierstore's.** The owner decided that komira's runtime, as built, owns a whole host or
a whole VM and is not cooperative. A long-lived service beside other processes needs a work-stealing runtime instead
of pinned cores. That runtime is komira work, designed in komira's `docs/design/work_stealing_runtime.md` (planned, not
yet written). It fills the `MODEL_WORK_STEALING` slot that `async_rt/runtime/runtime_trait.mojo` reserves. This page does not design it. tierstore only needs what is above: as
many workers as the CPUs the process may use, read through `host_probe` (`CpuTopology`, which already follows the
cpuset and the `cpu.max` quota), no pinning, and parking when idle. If option 2 is chosen, the cpuset of the unit is
the only change: the runtime sees fewer CPUs and needs no code.

**Memory.** The fixed pools of 3.4 are tierstore's memory, and they live outside the jobs' 85%. That 15% also holds
the other storage services and the kernel. jobscheduler's host runbook (komira-ai/jobscheduler,
`docs/runbooks/crun-host-setup.md`) measured tierstore at 8.4 GiB beside them, and at 10.1 GiB with two instances during
a switch. So the pools are sized for the host, not grown with it. `--check-config` adds up the pools, the connection
state and the tree-list budget. It refuses a sum above a configured limit, which leaves room for a second instance
during a hand-over, and above the memory that `host_probe` reports. This is one check at deploy
time, not a runtime gate (rule B20).

### 3.6 Not in this design

io_uring. komira's reactor names it but has no code for it. If a komira `io_uring` back end comes later, the I/O lane
can use it, and nothing above the lane changes.

## 4. The build

### 4.1 The recorded limit no longer holds

The recorded limit says that a Mojo package in another Buck2 cell cannot depend on komira Mojo libraries
(facebook/buck2#683). komira has removed this limit. Buck2 loads a `.bzl` file once for each cell that loads it. So the two loads make two
`MojoPkgTSet` types. komira's `MojoInfo` now records which load built its set, and `mojo_pkg_children` re-wraps a set
from the other load (`tools/build/mojo/providers.bzl`).

`tools/build/README.md`, "Your own Mojo packages may depend on komira's", documents this. komira test 7 ("Umbrella
cache", `tools/build/tests/README.md`) builds a package in a consumer cell that depends on
`komira//tools/build/examples:hellopkg`. It builds it as a git submodule and as a git external cell. An older paragraph
of the same README (under "Rules are loaded from one cell") still states the old limit. That text is out of date.

buildrules' own Mojo rules use no transitive sets for the same reason (`rules/mojo/providers.bzl`: "never a tset").

**Not proven yet:** a dependency on a library under `komira//src/` from another cell. Such a library is a buildrules
`mojo_package` adopted into komira's rules (`src/json/BUCK`). Its BUCK file loads buildrules. buildrules is one cell
name, and the root's pin wins. tierstore and komira pin different buildrules commits today (`.buckconfig` of each). The
two pins must agree.

### 4.2 The answer

1. tierstore adds komira as a git external cell, pinned by commit (`[external_cell_komira] commit_hash`), as
   `tools/build/consumer.buckconfig` shows. The cell is named `komira`.
2. tierstore's Mojo packages use komira's rules: `load("@komira//tools/build/mojo:defs.bzl", "mojo_library")`, and
   `mojo_binary` and `mojo_test`. They name komira packages in `deps`.
3. tierstore pins buildrules at the same commit as komira.
4. Step T0 proves it: one tierstore package that depends on `komira//src/json:json`, with a test, built in CI.
5. **Fallback, if step T0 fails:** consume komira's released `.conda` packages, pinned by sha256 and size in
   `mopm.lock`, through buildrules' registry dependencies (`docs/contract.md`). **This fallback is not available
   today.** Only the 66 komira packages that have a `mopm.toml` are packaged (`release/readme_e2e/packages.bzl`).
   `async_rt`, `http_server`, `http_client`, `aws_core`, `objectstore`, `objectstore_s3`, `connect`, `supervisor` and
   other packages on this page are not among them. They would first have to move to mopm and be published.

**The toolchains are the risk of step T0.** tierstore's `toolchains/BUCK` calls buildrules' `rust_toolchains()`, which
declares `:rust`. komira's `komira_toolchains()` declares `:rust` too (`tools/build/toolchains/defs.bzl`), so the two
cannot be called as they are. komira's own toolchains package also calls `mopm_toolchains()` and `mojo_toolchains()`
with generated pins files, and a buildrules `mojo_package` such as `src/json` looks its tools up there. The komira
target platform (`komira//tools/build/platforms:host`) differs from the one tierstore's Rust targets use
(`buildrules//platforms:linux_x86_64`). Step T0 had to settle each point; the next paragraph says how.

**What step T0 settled.** `toolchains/BUCK` calls `komira_toolchains(omit = ["proto"])` beside
`rust_toolchains`, `mopm_toolchains` and `mojo_toolchains`, with komira's `mojo_pins.bzl` and `mopm_pins.bzl`
(nothing here generates Mojo from a `.proto`). komira's Rust toolchain is named `:komira_rust` since
komira-ai/komira#2747, so it stands beside buildrules' `:rust`; step T1 declares it, for the generator of
`aws_s3`'s client that `objectstore_s3` needs.
Every cell is configured for one platform, `tierstore//platforms:linux_x86_64`, which carries buildrules'
constraints and the prelude's, and it is also the configuration of the one execution platform, so the Rust
targets and the Mojo targets run on the same workers. `.buckconfig` aliases komira's `tests` cell to `komira`, as
mopm's does; komira's README examples tool adds its test on data from that cell only when the root cell lists
`tests` under `[cells]`, which the alias is not. The komira pin is a komira main with komira-ai/komira#2605, which makes
`tools/build/mojo/cxx.bzl` load under buck2 2026-11-15 (the release farm.yml installs); at that pin `//:mojo`,
the packages `src/tierstore_cache` and `src/tierstore_config`, builds on the farm from this repository.

So the tierstore-only Mojo code lives in this repository, under `src/`. Putting tierstore code inside komira is not
needed. The Cargo workspace and the Mojo packages build side by side in one Buck2 graph until the last
Rust crate is deleted. A pull request builds and tests on Linux x86_64 only, as now (rule B9 of this repository).

## 5. The formats and the switch

### 5.1 What the two binaries share

Both binaries read and write these formats byte for byte. Each format has fixture files. Each binary's tests read the
same fixture files (rule B8).

| Format | Defined in | Fixtures |
|---|---|---|
| Tree record `TSTR`; tree lists version 2 and version 1; L2 list `TSL2TREE`; tree manifest version 1 | `tree_record.rs`, `tree_list*.rs`, `tierstore-list`, `tree_manifest.rs` | `crates/tierstore/tests/stored_formats/fixtures/`, `crates/tierstore-list/tests/fixtures/` |
| The S3 front's local cache: `obj/aa/bb/<hex>` with its `.meta` sidecar, and the saved `index` | `server/local_cache/` | `cache_sidecar*.json`, `cache_index*.jsonl` |
| Cache entry `packs-v2/aa/bb/<hash>.pack`, `.jnl`, `.meta` | `tierstore-journal`, `tierstore-entry` | golden bytes in `tierstore-journal/tests/format.rs`; its row in `docs/stored-formats.md` ("Cache entry"), which a test of `src/tierstore_cache` reads. |
| Tree store files (`trees/<T>/…`, `placements/`) | `server/local_cache/trees/` | `crates/tierstore/tests/stored_formats/fixtures/tree_store/` (a records tree and an image tree with their placements; the Rust test `tree_store.rs` writes and reads them) |
| `tierstore fs` INIT record, trees table, put journal, put hand-over | `server/treefs/` | `fs_init_record*.txt`, `fs_trees_table.bin`, `fs_put_journal*.jsonl`, `fs_put_handover*.txt` |
| Hand-over conversation `take 1` | `server/handoff/` | `handoff/fixtures/previous_offer.frames`, `previous_taker.frames` |
| The hook records (`state.json` of `update-hook` and of `config-hook`) | `server/update_hook/record.rs`, `server/update_hook/config_hook/` | `hook_record_*.json` |
| Write-behind lane files and outbox index (when built) | the write-behind slices | fixtures land with each slice |
| The node file (TOML): keys, the unknown-key warning, the secret-name refusal, `--check-config` exit codes | `server/config*.rs` | `tests/live_configs/*.toml`, `docs_examples_tests.rs` |
| The S3 API (the operations of `crates/tierstore/docs/s3-front.md`), `/healthz`, `/readyz`, `/usagez`, `/metricz` | `server/` | `tests/s3_front/`, `objstore-conformance` |
| The mount-provider service (`tierstore.mount.v1` and `jobscheduler.provider.v1`: the same messages under two names) | `tierstore-trees-api` | the black-box driver |
| The tree namespace and inode numbers under the mount; NFS handles | `server/treefs/` | black-box cases |
| CLI verbs and flags, the start line, the capability words | `server/cli*.rs`, `server/build_info.rs` | `server/docs_commands.rs` (every command the docs name), `tests/packaging.rs` |
| Metric names | `tierstore-metrics`, `server/metricz.rs` | `crates/tierstore/docs/metrics.md` and its test |
| The update-hook protocol: steps, exit codes 0, 1 and 75, the JSON last line | `server/update_hook/` | `update-hook.md`, `packaging_hostkeeper.rs` |

Not shared: `extents-v1/` and the per-blob fill path, which komira-ai/tierstore#493 deletes; today's two-tier objects (entries, marks, lease, `_tiering/format`), which the reworked hot-tier design replaces or keeps;
the OCI sessions and the `dir` tier files, until those parts are ported; the pin index entries, which
komira-ai/tierstore#724 removes; the storage-tier formats; the mount-protocol frames (Decision D5).

### 5.2 Refusals, not silence

The Rust loader warns about an unknown key and ignores it. That is right for a key that a later release adds. It is
wrong for a key that the Rust release serves and the Mojo release does not: the node would run in a shape that the
operator did not ask for. So the Mojo loader knows every key of the Rust release. It refuses each key of a part it does
not serve (for example `[hot_store]` or an `oci` interface) with exit 2. The hook then stops the update with
`config_refused`, and the node stays on Rust (`update-hook.md`).

### 5.3 The gate for switching a node

A node may switch to a Mojo release only when that release passes all of these, run on the release commit (in
`beta.yml`, not on a pull request: rule B9 of this repository):

1. **The black-box suite** (`crates/tierstore-blackbox`), every case, against the Mojo binary. The driver already takes
   the binary as a flag (`--tierstore <binary>`, `src/driver.rs`), so no driver change is needed for this item.
2. **A two-binary switch case.** The `switch` case runs units `a` and `b` (`src/manager.rs`). With `--tierstore-from`
   and `--tierstore-to` (step T17, `src/driver.rs`) unit `a` runs the first binary and unit `b` the second, on the same
   cache directory and the same node file; a run with the two flags the other way round switches back. The case then
   switches Rust to Mojo and Mojo to Rust: by restart first (section 5.4, item 3), and by hand-over after step T20.
3. **The object-store suite against the S3 front:** the Rust `objstore-conformance` runner, pointed at the Mojo front.
4. **`--check-config`** with the Mojo binary, as `crates/tierstore/tests/live_configs.rs` runs it: the files moved onto a
   scratch directory, with fixture key files and the host's own owner ids. `linux-build-node.toml` and
   `mac-build-node.toml` exit 0 and print nothing. `mac-build-node-before-switch.toml` exits 2 with the same refusal as
   the Rust binary. `mac-fs.toml` is read by the config hook and has no `--check-config` run.
5. **The shared fixtures** of 5.1, read and written by the Mojo tests.

The mount cases need `/dev/fuse` in the job. The farm does not pass it yet (`tierstore-blackbox/README.md`). Until it
does, items 1 and 2 run on a farm node by hand, and the report is attached to the release (open question 4).

### 5.4 How a node switches, and how it switches back

1. The Mojo release is a hostkeeper package with the same units, the same manifest and the same parameters. Its
   `bin/tierstore` is the Mojo binary. That binary implements `update-hook <step>`, `install-binary`, `config-hook
   <step>`, `--check-config`, `--capabilities` and `--version` (`crates/tierstore/docs/update-hook.md`).
2. `prepare` runs `--capabilities` and `--check-config` of both releases against the same node file. Either can refuse.
3. **A drained node first, by restart.** The first Mojo releases list none of the hand-over words (`handoff-socket-v1`,
   `handoff-cache-v1`, `handoff-state-dir-v1`, `handoff-service-v1`; `server/build_info.rs`). On a node whose file has an
   `fs` interface, `prepare` then refuses the update with `mode_unsupported`, because a restart drops the mount under
   running jobs (`update-hook.md`). The operator sets `mode = "restart"` in the params only on a node whose jobs are
   drained. The hook stops the serving instance and starts the other one. The other unit's descriptor store is empty, so
   the new process mounts afresh. The same holds for the switch back to Rust. A Mojo release that ships before step T20
   lists only the words it honours.
4. **Hand-over mode later.** After step T20 the Mojo binary both offers and takes `take 1` with the sockets, the mount
   and the cache lock (`tierstore-handover.md`), and it adopts a stored FUSE descriptor after a crash of its own unit
   (`one-service.md`). It then lists the hand-over words. A switch in either direction then has no gap, and jobs keep
   their mount.
5. **`verify`** checks `/readyz` and reads a tree through the mount (`mount_check.rs`). A failure makes hostkeeper roll
   back.
6. **Switch back** is hostkeeper's `rollback`, or the operator's choice of the last Rust release. The Rust hook reads the
   Mojo hook's `state.json`. The Rust binary reads the same node file, the same `obj/` and `packs-v2/` cache and the same
   runtime files. The cache stays warm in both directions.
7. **macOS** hands over by an exec of the next image on `SIGUSR2` (`handoff/exec.rs`). The Mojo binary accepts
   `--handed 0` for this. Until it does, a Mac switches only by restart with `mode = "restart"` in the params (otherwise
   `prepare` refuses with `mode_unsupported`), and the NFS mount drops (open question 10).
8. **The order:** one node, then one host group, then all nodes. The Rust release keeps getting bug fixes until the last
   node switches.

## 6. The order of work

One step is one pull request, except step T21, which is an operator step. Each step writes its Mojo unit tests first.
They fail before the code exists, and the pull request check runs them. A step names the steps it needs. Steps K are in
komira-ai/komira. Steps T are in this repository. Steps without a dependency can run at the same time.

Some checks cannot run in a pull request: the black-box cases need `/dev/fuse` (open question 4), and
`tierstore-mac-check` needs a Mac (rule B9). These checks are marked "beta" below. They run on the merged commit, beside
`beta.yml`, and they are the gate of section 5.3. They do not replace the unit tests of the step.

Step K24, the work-stealing runtime, is a need of T4 and of every server step after it. The komira package steps,
`tierstore tree put` (T1, a client tool), the configuration (T2), the upstream (T3) and the cache stores (T6 to T9) do
not wait for it.

A komira test that reads a tierstore fixture uses a copy of it, checked in to the komira package. The copy names its
origin path in this repository and its SHA-256. komira never reads this repository at build time.

S3 Express needs no step of its own. A directory bucket accepts plain SigV4 requests on its zonal endpoint: the Rust
tierstore, which has no `CreateSession` code, wrote 2,020 objects to one through its zonal endpoint with no failure and
read them back. Session signing
(`CreateSession`) in `aws_core` and `objectstore_s3` may be faster, but that is not measured. It is a speed question,
and separate komira work: komira's `docs/design/object_store_urls.md` lists it out of its scope today. Whoever takes it
up measures both forms against the same directory bucket.

### 6.1 komira, bottom up

| Step | Change | Needs | Tests written first |
|---|---|---|---|
| K1 | `hashing`: CRC-32C | — | the check value of `"123456789"` is `0xE3069283`; the header CRC of a copy of tierstore's L2 fixture matches |
| K2 | `crypto`: streaming `Md5` | — | the RFC 1321 vectors; split updates equal one update |
| K3 | `clock`: the `Clock` trait and a manual clock | — | a manual clock moves only when the test moves it |
| K4 | `libc`: `fdatasync`, `fallocate`, `flock`, `statvfs`, create-only `link`, `lstat`, `readlink`, the directory walk, anonymous `mmap` | — | on scratch files: a punched hole reads zeros and keeps the size; a second `flock` answers "held"; `link` over a name answers "exists" |
| K5 | `libc`: Unix sockets, `SCM_RIGHTS`, `socketpair`, `splice`, pipe size | — | a descriptor sent over a socketpair reads the same file; a frame with no descriptor gets none |
| K6 | `async_rt`: `UnixListener` and `UnixStream`; the fixed I/O lane with a bounded queue; the parking `Sleeper` | K3, K5 | the lane has exactly N threads after M submissions; a full queue answers "full"; the sleeper wakes on the manual clock |
| K7 | `byte_buffer`: `BufferPool` and `PooledRegion` | K4 | `lease()` on an empty pool answers none; the last share returns the buffer; the pool never maps more than its size |
| K8 | `containers`: `LruIndex` | — | eviction order; the byte budget and the count budget each hold |
| K9 | `toml`: new package | — | TOML conformance vectors, checked in to the package; a duplicate key and a bad escape are refused with the line number |
| K10 | `metrics`: the text renderer, labelled families, per-family bounds | — | a golden text page; a label value with a quote is escaped |
| K11 | `objectstore`: the refining traits, the error kinds, the fault and gate wrappers | — | the in-memory and local stores pass the new trait tests |
| K12 | `komira_objectstore_conformance`: new suite | K11 | the 10 cases on each store; a store that accepts a second create-only write fails the suite (rule T15) |
| K13 | `aws_core` and `http_client`: the streaming transport | — | a body larger than the response cap passes in pieces, and at most N pieces are held at once |
| K14 | `aws_s3`: `ListParts`, `ListMultipartUploads`, `UploadPartCopy` | — | the generated golden files |
| K15a | `objectstore_s3`: streaming get and put | K11, K12, K13 | the suite of K12 on komira's fake S3; a get and a put of a body larger than the pool hold at most N pieces |
| K15b | `objectstore_s3`: copy, `DeleteObjects`, conditional GET, DELETE and completion, SHA-256 checksum, private CA | K14, K15a | on the fake S3: a wrong checksum is refused; a `DeleteObjects` that fails one key reports that key alone; an `If-Match` that does not match answers "precondition"; a custom CA is accepted and an unknown CA is refused |
| K16 | `tstr_codec`: the builder | — | the digests of copies of tierstore's tree-record fixtures |
| K17 | `tstree_codec`: new package | K1, K16 | copies of tierstore's list and manifest fixtures, byte for byte; the `*_newer` fixtures read |
| K18 | `aws_core`: the SigV4 verifier and the `aws-chunked` decoder | — | the AWS SigV4 test suite verifies; one changed byte is refused; an expired presign is refused |
| K19 | `http_server`: streamed request bodies; a Unix-socket listener | K6 | a body larger than `max_body_bytes` reaches the handler in pieces; the handler sees the headers before the body |
| K20 | `s3_server`: new package, and a fake S3 on it | K11, K12, K15b, K18, K19 | `objectstore_s3` against `s3_server` passes K12; a bad signature gets 403 `SignatureDoesNotMatch` |
| K21a | `fuse`: the kernel ABI and the codec | — | encode and decode goldens from `tsfuse`'s tests; a short or unknown frame is refused by name |
| K21b | `fuse`: mount, unmount and the cloned descriptor | K4, K5, K21a | kernel tests, each skipped with a stated reason where `/dev/fuse` is missing; a mount on a missing folder is refused |
| K21c | `fuse`: the read path and the takeover of a live descriptor | K6, K21b | on a socketpair: a reply goes to the descriptor that read the request; a request past the pool waits and is not dropped |
| K22 | `nfs3_server`: new package | K6 | RPC frames captured from tierstore's NFS wire client; a READ past the end answers EOF |
| K23 | `supervisor`: `run_with_timeout` | — | a command past its limit is killed with its group; output past the cap is cut and the cut is reported |
| K24 | `async_rt`: the work-stealing runtime, per komira's `docs/design/work_stealing_runtime.md` (planned, not yet written) | — | the tests that design names |

### 6.2 tierstore

| Step | Change | Needs | Tests written first |
|---|---|---|---|
| T0 | The komira cell; one package that depends on `komira//src/json:json` | — | that package's test, built in CI on Linux x86_64 |
| T1 | `tierstore tree put <dir>` in Mojo: walk the folder, write the records and lists to the folder that `[content_addressed]` names (default `.tierstore/`), print the tree id | K1, K4, K9, K13, K15a, K16, K17, T0 | the tree id of a fixture folder equals the Rust encoder's; a second put writes nothing; modes and symlinks survive; a bad name is refused |
| T2 | `tierstore_config` and `--check-config` | K9 | the `--check-config` runs of 5.3 item 4; the unknown-key warning, word for word; a secret-like key is refused; `[hot_store]` is refused by name; an old name and its new name load to the same settings; pools that add up past the memory limit of 3.5 are refused |
| T3 | `tierstore_upstream` | K8, K11, K15b | the `objstore-s3` behaviour tests, ported: cut-put repair, abort retry, failover |
| T4 | `tierstore_service`: start, the listeners, drain, and the lane and pool sizes of section 3 | K6, K7, K24, T2 | a full I/O lane answers "busy" and does not grow; drain finishes the running requests and refuses new ones; a pool larger than the node's limit is refused at start |
| T5 | The S3 front with no cache (pass-through) | K7, K20, K24, T2, T3, T4 | reserved prefixes; a key under `pins/` is an ordinary object; beta: the Rust `objstore-conformance` runner against the Mojo front |
| T6 | `tierstore_cache`: the entry store | K1, K3, K4, K7 | the `packs-v2` paths of a hash; a short `.pack` is refused; the `packs-v2` row in `docs/stored-formats.md` |
| T7 | `tierstore_cache`: the journal | T6 | the journal's golden bytes; a crash at every step of the fake file system |
| T8 | `tierstore_cache`: the evictor and admission | K8, T7 | the byte and count budgets hold; a held entry is not evicted; the `obj/` saved index fixtures load |
| T9 | `tierstore_cache`: the hash lane and the tree store | K6, T8 | the lane hashes with a fixed thread count; the tree-store files, read by the Rust release |
| T10 | `tierstore_fetch` | K3, K7, K17, K24, T3, T9 | the engine's tests on the manual clock: single flight, hedges, the dirty-byte gate, the lost path |
| T11 | The mount provider | K6, K17, K19, K24, T1, T4, T10 | the provider's Prepare, Mount and Release, under `tierstore.mount.v1` and under `jobscheduler.provider.v1` |
| T12 | `tierstore_trees`: the tree core | K24, T2, T4, T11 | lookup, readdir and read on a fixture tree; a version 1 manifest attaches |
| T13 | `tierstore_fs`: the FUSE adapter | K21a, K21b, K21c, K24, T12 | the adapter's replies on a fake channel; its black-box cases run at T19a |
| T14 | The put directory and the put ingest | K24, T13 | the put journal fixtures; a put survives a restart |
| T15 | The NFS front (macOS) | K22, K23, K24, T13 | the front's replies to the captured frames; beta: `tierstore-mac-check` against the Mojo binary |
| T16 | The metric families and `/metricz` | K10, K24, T4, T5 | the families of `/metricz` equal those of `docs/metrics.md` |
| T17 | The black-box driver: `--tierstore-from` and `--tierstore-to` (Rust) | — | the `switch` case with both flags on the Rust binary passes; a missing binary is refused by name |
| T18 | `update-hook` and `config-hook` in Mojo | K23, K24, T2, T5, T14 | the hook-record fixtures; `prepare` on an `fs` node with no hand-over words refuses with `mode_unsupported` |
| T19 | Packaging and the capability words (restart mode) | K24, T13, T16, T18 | the units' command line parses; `--capabilities` lists no hand-over word; the switch case by restart runs at T19a |
| T19a | Compose the serving node from the node file: the cache path into the S3 front, the mount with a real fill (T9/T10 behind the tree core), the mount provider on its socket, SIGTERM to the drain, sd_notify READY, the real host probe for CPUs and memory, and the update hook's real host ports | T4, T5, T10, T11, T13, T16, T18, T19 | beta: the switch case Rust to Mojo and back by restart; black-box `start-without-fs`, `t1-cycles`, `t2-placements`, `t3-stall`, `restart` against the Mojo binary |
| T20 | The hand-over: offer and take, and adoption from the descriptor store | K5, K24, T19a | the `take 1` fixtures; beta: the switch case in hand-over mode, both ways |
| T21 | The first switch of a drained node: an operator step, not a pull request | T19a, T26, komira-ai/tierstore#493 | the gate of 5.3 on that release |
| T22 | Write-behind: the outbox's lane files, index and copier, and the ack levels, after the Rust slices merge | K24, T3, T8, T10 | the lane-file fixtures of the Rust slices; a prefix that no node owns is refused for write-behind |
| T23 | The rest of the verbs: `gc legacy`, `attachments`, `mount <id> <path>` and `unmount <path>` (komira-ai/tierstore#1024). `mcp stdio` is not ported: Rust main removed the verb (komira-ai/tierstore#711), and the Mojo version ports main (Decision D12) | K24, T2, T8, T11, T13 | each verb's reference page holds; `mount` of an unknown id is refused |
| T24 | Delete the Rust crates, after every node has run the Mojo binary for a set time | all | a deletion with no test of its own: the gate of 5.3 passes with no Rust crate left except the black-box driver and `xtask`, and the supersession check (rule B22) |
| T25 | The reworked hot tier: waits on its design, [hot-tier-reworked.md](hot-tier-reworked.md) (proposed) | K24, T3, T8, T22, that design | the tests that design names (its section 6) |
| T26 | The farm measurement of 3.5: p99 read latency with every core busy, weight only and with reserved cores (a Buck2 target on the farm) | K24, T5, T13 | a measurement, not a test (rule T10): the target reports both latencies, and the owner compares them with the bound of open question 11; its own unit tests check the report format on a fake run |

The OCI front and the `dir` tier come after T24, each one only if it is wanted. T26 runs before step T21 switches the
first node.

## 7. Decisions this page makes

- **D1.** The first Mojo release serves what the farm's node files use, in the cleaned-up shape of 1.1. The rest is
  deferred or dropped.
- **D2.** The storage tier crates are not ported: the owner decided not to build that tier.
- **D3.** Proposed, for the owner to confirm (open question 3): `fuse` and `nfs3_server` go to komira, on the owner's
  rule "anything we would eventually want to reuse". No komira package needs them today.
- **D4.** The io_uring FUSE transport is not ported.
- **D5.** The mount protocol between the mount and the cache (`tierstore-mount-client`, `-server`, `wire.rs`) is not
  ported. The cache and the mount are one process (`one-service.md`), and library mode is closed as not planned
  (komira-ai/tierstore#488). The mount calls the cache directly.
- **D6.** The Mojo cache keeps the `obj/` layout of the S3 front (with its sidecars and saved index) and the `packs-v2`
  layout. It does not port `extents-v1/`, the per-blob fill path or pinning. The first switch waits until
  komira-ai/tierstore#493 has deleted them from the Rust release.
- **D7.** The journal and the lane files stay in tierstore until a second komira user exists (open question 2).
- **D8.** Threads come in fixed lanes, and buffers come from fixed pools (section 3). There is no growing pool.
- **D9.** tierstore consumes komira as a git external cell pinned by commit. Released packages are not a fallback today
  (section 4).
- **D10.** The Mojo loader refuses, by name, the keys of the parts it does not serve (5.2).
- **D11.** The black-box suite stays Rust until the last switch. It is the one oracle that both binaries face.
- **D12.** The Mojo version ports main as it is at each step. Work that lands in Rust before a step (the build-agnostic
  clean-up, write-behind, the read-buffer fixes) is ported with that step.
- **D13.** The Mojo binary serves the new names (`tierstore.mount.v1`, cache node, client) and accepts the old ones. It
  never ports a build-specific name as the primary one.
- **D14.** tierstore runs as a service on a shared host: on komira's work-stealing runtime (step K24), with as many
  unpinned workers as the CPUs it may use, today's CPU weight, and pools that fit outside the jobs' memory. The engine
  keeps `PerCoreAsyncRuntime`.

## 8. Open questions

1. Are the OCI front and the `dir` tier kind ever ported, or dropped with the Rust tree?
2. Which second user moves the local record log (the journal and the write-behind lane files) into a komira package?
3. Does the owner confirm D3: `fuse` and `nfs3_server` start in komira with no second user?
4. When does the farm pass `/dev/fuse` to a job, so that the mount cases of the gate run in CI?
5. Under which package name or channel does hostkeeper offer the Mojo release while both builds ship from this repository?
6. Does `tierstore tree put` ship first in Rust (komira-ai/tierstore#731) or first in Mojo (step T1)?
7. Does `xtask`'s release packaging move to buildrules before the Rust tree is deleted?
8. After the last switch, is the black-box driver ported to Mojo or kept as Rust test tooling?
9. Does the reworked hot tier keep today's marks model (`tierstore-model`), or does its design replace it? [hot-tier-reworked.md](hot-tier-reworked.md) section 2 proposes to replace it.
10. Does the first Mojo Mac release switch by restart, which drops the NFS mount, or wait for the exec hand-over?
11. What p99 read latency, with every core busy, is good enough to keep the weight only and reserve no cores (3.5)?
12. Does the hand-over (step T20) land before the first switch, or do the first switches stay restarts of drained nodes?
13. Do the I/O lane and the FUSE readers become the work-stealing runtime's blocking pool? komira's design answers it.

## Appendix: how the numbers were measured

Production lines, from the root of this repository:

```text
prod() { find "$@" -name '*.rs' ! -name '*_tests.rs' ! -name 'tests.rs' ! -name 'testing*.rs' \
  ! -path '*/tests/*' ! -path '*_tests/*' ! -path '*/benches/*' ! -path '*/examples/*' | xargs cat | wc -l; }
prod crates/<crate>                           # one crate
prod crates/tierstore/src/server/local_cache  # one module
```

The total is about 122,000 lines for `crates/tierstore` and about 136,000 for the other 33 crates (measured). The
`nfsserve` count is from its sources in the Cargo git cache. That checkout's revision is not the pinned revision, so the
count is approximate. The komira facts are from `src/<package>/README.md` and the files named in each row.
