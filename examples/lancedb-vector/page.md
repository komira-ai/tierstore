# Vector search: LanceDB on tierstore

[LanceDB](https://lancedb.com) keeps a table, and the vector index over it, as files in a bucket.
Each version of the table is committed by one create-only put of a small file, its commit record;
a query reads the index and then the rows it points to, in many small reads, some of which wait
on others. This example points LanceDB 0.41.0, from Python, at tierstore's S3 front. What it shows:
LanceDB's nearest neighbours are the exact ones; a writer that commits over a version it has not
seen is refused, and nothing it wrote is lost; and a new LanceDB process with its own caches off
gets every read of its queries from tierstore's disk, with no request to the tier behind it but
the listings of the table's versions.

The checks are of reads, of commits and of correct results only. The example claims nothing about
speed.

It runs in CI as a test of the workspace (`crates/tierstore/tests/examples`), with uv 0.13.8
fetched by its version and SHA-256, the CPython 3.12.16 that uv pins, and LanceDB and every
package it needs pinned by version and SHA-256 (`requirements.txt`). Nothing is in a cloud: both
of tierstore's tiers are directories of the run.

## Run it

You need the `tierstore` binary and [uv](https://docs.astral.sh/uv/) on Linux x86_64. The example
calls its Python `lancedb-python`, a name of its own, so that no other Python on `PATH` is taken
for it. From the repository:

```sh
uv venv --python 3.12.16 /path/to/lancedb
uv pip install --python /path/to/lancedb/bin/python --require-hashes --only-binary :all: \
  -r examples/lancedb-vector/requirements.txt
ln -s python /path/to/lancedb/bin/lancedb-python
PATH="/path/to/lancedb/bin:$PATH" cargo run -p tierstore-examples -- run examples/lancedb-vector \
  --tierstore "$(command -v tierstore)" --work /path/to/an/empty/directory
```

The link is made in the environment's own `bin/`: Python finds the environment, and LanceDB in
it, from the directory of the name it was started by.

The runner checks that this page shows each file of the example as it is, starts tierstore on a
free port with `tierstore.toml`, checks LanceDB's version, runs the four steps with a reading of
tierstore's `/metricz` before and after each, evaluates the checks and compares their lines with
`expected.txt`. It prints the report and exits 0 when they are the same, and prints what differs
and exits 1 when they are not. Each command runs with an environment of its own: `PATH`, a `HOME`
in the work directory, a `TMPDIR`, `LC_ALL=C`, and what `example.toml` sets; nothing else of yours
reaches LanceDB. The logs are in `logs/` of the work directory.

## The client

`vectors.py` is the whole of the client: LanceDB's own calls, and for one step three S3 calls of
its own. The table is 4,096 vectors of 32 dimensions in 16 clusters, made from a fixed seed, so
every run writes the same vectors; the 16 queries are one near the centre of each cluster.
`generate` finds each query's ten nearest neighbours by brute force, without the store, and the
two query runs must give exactly those.

The index is an IVF index over the vectors themselves (`IvfFlat`) with one partition. Its answers
are exact, and its layout is the same on every run. With more partitions the answers would still
be right, but LanceDB trains the partitions by k-means from a random draw, with no seed to give
it, so the layout of the index, and with it the count of reads of a query, would change from run
to run; the counts of this example are exact.

```python file=vectors.py
"""The client of the LanceDB example: LanceDB on tierstore's S3 front.

    lancedb-python vectors.py <command> s3://<bucket>/<database>

Each command prints one JSON object on standard output:

- generate: the nearest neighbours of each query, by brute force over the generated vectors; it
  reads nothing from the store.
- create: the table `vectors` from the generated vectors, and its vector index.
- commit: two writers open the table at one version. The first adds rows. The second, which has
  not seen that commit, sends its commit record for the same version, and the store refuses it;
  then it adds its rows as LanceDB does, which reads the new version and commits the next one.
- query: the nearest neighbours of each query, by LanceDB with its caches off.

The endpoint, region and key are those of the environment (AWS_ENDPOINT, AWS_REGION,
AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY), which LanceDB reads itself.
"""

import datetime
import hashlib
import hmac
import json
import os
import sys
import urllib.error
import urllib.parse
import urllib.request

import lancedb
import numpy as np
import pyarrow as pa
from lancedb.index import IvfFlat

# 16 clusters of 256 vectors of 32 dimensions, and one query near the centre of each cluster.
DIMENSIONS, CLUSTERS, PER_CLUSTER = 32, 16, 256
# The neighbours a query asks for.
K = 10
# The rows each writer of `commit` adds: far from every query, so the answers do not change.
ADDED = 8


def generated():
    """The vectors of the table, cluster after cluster, and the queries: the same on every run."""
    rng = np.random.default_rng(20261207)
    centres = rng.standard_normal((CLUSTERS, DIMENSIONS)) * 10
    vectors = np.concatenate(
        [centre + rng.standard_normal((PER_CLUSTER, DIMENSIONS)) for centre in centres]
    )
    queries = centres + rng.standard_normal((CLUSTERS, DIMENSIONS)) * 0.5
    return vectors.astype(np.float32), queries.astype(np.float32)


def rows(first_id, vectors):
    """A table of `vectors` with the ids from `first_id` on."""
    ids = pa.array(np.arange(first_id, first_id + len(vectors)), pa.int64())
    flat = pa.array(vectors.astype(np.float32).ravel())
    return pa.table({"id": ids, "vector": pa.FixedSizeListArray.from_arrays(flat, DIMENSIONS)})


def far_rows(first_id, value):
    """ADDED rows whose every coordinate is `value`, far from every query."""
    return rows(first_id, np.full((ADDED, DIMENSIONS), value))


def generate(_uri):
    vectors, queries = generated()
    nearest = []
    for query in queries.astype(np.float64):
        distances = ((vectors.astype(np.float64) - query) ** 2).sum(axis=1)
        nearest.append(sorted(int(i) for i in np.argsort(distances)[:K]))
    return {"nearest": nearest}


def create(uri):
    vectors, _ = generated()
    table = lancedb.connect(uri).create_table("vectors", rows(0, vectors))
    # One partition: the k-means of more partitions starts from a random draw, and with it the
    # layout of the index and the reads of a query would change from run to run.
    table.create_index("vector", config=IvfFlat(num_partitions=1))
    return {"version": table.version, "rows": table.count_rows()}


def commit(uri):
    first = lancedb.connect(uri).open_table("vectors")
    second = lancedb.connect(uri).open_table("vectors")
    seen = second.version
    first.add(far_rows(100_000, 100.0))
    store = Store(uri)
    record = store.record_key(seen + 1)
    committed = store.get(record)
    # The second writer's commit record of the version after the one it saw: its own view of the
    # table, under the name of the version the first writer has just committed.
    stale = store.put_new(record, store.get(store.record_key(seen)))
    second.add(far_rows(200_000, -100.0))
    reopened = lancedb.connect(uri).open_table("vectors")
    return {
        "first": first.version,
        "stale_put": stale,
        "record_kept": store.get(record) == committed,
        "second": second.version,
        "version": reopened.version,
        "rows": reopened.count_rows(),
    }


def query(uri):
    _, queries = generated()
    # A session with no index or metadata cache: every query reads what it needs from the store.
    session = lancedb.Session(index_cache_size_bytes=0, metadata_cache_size_bytes=0)
    table = lancedb.connect(uri, session=session).open_table("vectors")
    nearest = []
    for vector in queries:
        found = table.search(vector).limit(K).select(["id"]).to_list()
        nearest.append(sorted(int(row["id"]) for row in found))
    return {"nearest": nearest}


class Store:
    """The few S3 calls `commit` makes itself, signed with AWS Signature Version 4."""

    def __init__(self, uri):
        parts = urllib.parse.urlsplit(uri)
        self.bucket, self.table = parts.netloc, parts.path.strip("/") + "/vectors.lance"
        self.endpoint = os.environ["AWS_ENDPOINT"].rstrip("/")
        self.region = os.environ["AWS_REGION"]
        self.key_id = os.environ["AWS_ACCESS_KEY_ID"]
        self.secret = os.environ["AWS_SECRET_ACCESS_KEY"]

    def record_key(self, version):
        """The key of the commit record of `version`: LanceDB names it by 2^64 - 1 - version, so
        that the newest is listed first."""
        return f"{self.table}/_versions/{(1 << 64) - 1 - version:020d}.manifest"

    def get(self, key):
        with urllib.request.urlopen(self.request("GET", key, b"", {})) as answer:
            return answer.read()

    def put_new(self, key, body):
        """A put of `key` that only creates it (`If-None-Match: *`); gives the HTTP status."""
        try:
            with urllib.request.urlopen(self.request("PUT", key, body, {"if-none-match": "*"})) as answer:
                return answer.status
        except urllib.error.HTTPError as refused:
            return refused.code

    def request(self, method, key, body, extra):
        path = "/" + self.bucket + "/" + urllib.parse.quote(key)
        now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
        payload = hashlib.sha256(body).hexdigest()
        headers = {
            "host": urllib.parse.urlsplit(self.endpoint).netloc,
            "x-amz-content-sha256": payload,
            "x-amz-date": now,
            **extra,
        }
        names = ";".join(sorted(headers))
        canonical = "\n".join(
            [method, path, "", *(f"{name}:{headers[name]}" for name in sorted(headers)), "", names, payload]
        )
        scope = f"{now[:8]}/{self.region}/s3/aws4_request"
        to_sign = "\n".join(
            ["AWS4-HMAC-SHA256", now, scope, hashlib.sha256(canonical.encode()).hexdigest()]
        )
        signing = ("AWS4" + self.secret).encode()
        for part in (now[:8], self.region, "s3", "aws4_request"):
            signing = hmac.new(signing, part.encode(), hashlib.sha256).digest()
        signature = hmac.new(signing, to_sign.encode(), hashlib.sha256).hexdigest()
        headers["authorization"] = (
            f"AWS4-HMAC-SHA256 Credential={self.key_id}/{scope}, "
            f"SignedHeaders={names}, Signature={signature}"
        )
        data = body if method == "PUT" else None
        return urllib.request.Request(self.endpoint + path, data=data, method=method, headers=headers)


COMMANDS = {"generate": generate, "create": create, "commit": commit, "query": query}

if __name__ == "__main__":
    command, uri = sys.argv[1:]
    json.dump(COMMANDS[command](uri), sys.stdout, sort_keys=True)
    sys.stdout.write("\n")
```

LanceDB 0.41.0 and the packages it needs, one wheel each, for CPython 3.12 on Linux x86_64:

```text file=requirements.txt
# LanceDB 0.41.0 and every package it needs, each pinned to one wheel by its SHA-256: the wheels
# that CPython 3.12 installs on Linux x86_64 (glibc 2.28 or later). Install with
# `uv pip install --require-hashes --only-binary :all: -r requirements.txt`.
annotated-types==0.8.0 \
    --hash=sha256:f072f4d804ea359e4eaf198b1af7a8b0943881a87f31bb764f8bf219bb9419e0
deprecation==2.1.0 \
    --hash=sha256:a10811591210e1fb0e768a8c25517cabeabcba6f0bf96564f8ff45189f90b14a
lance-namespace==0.13.0 \
    --hash=sha256:438c7b17aef421c21c138196e715f2510d62f07e865372047f87c1e75e618c7a
lance-namespace-urllib3-client==0.13.0 \
    --hash=sha256:fb361eb4f6c7f2d1f9e92809609657b73e38241393e9c4516e12d6b6ee643a0a
lancedb==0.41.0 \
    --hash=sha256:e3da8fbde2c916d41fc324a91a25b3f57a7b8ac5eb2981d5fb8fd0914901c44e
numpy==2.5.5 \
    --hash=sha256:704d819265e5d1064d932968e9ee85fff2103ccc78c05b878c06943ba27b8507
packaging==26.4 \
    --hash=sha256:81383611a09c1bc0b08b76e0fd5829d7c6824c65b27a6aee339da133f4233ea2
pyarrow==26.0.1 \
    --hash=sha256:c718bf97a92a6dea97fd1062c3b9f9e2e83cb9cc926e752289fa4ffff41738f9
pydantic==2.14.4 \
    --hash=sha256:653a2ad9f6d8858529c77c72717d0ea991d6c6837fe683246b2f4b2bbfc3fadc
pydantic-core==2.50.5 \
    --hash=sha256:470bbc2495367f60d3ca849a8039e4c164701d10637e7743f4427d92651bdb6d
python-dateutil==4.0.0 \
    --hash=sha256:a5e246f79eb80475e691bf93862cead98decd8a498cf53ba0516fcdc0f50dc1c
tqdm==4.70.1 \
    --hash=sha256:c293e525e6fef9c20e8728fd4612df02a0aa31bb5fe91ecd93e123b1b7bffa73
typing-extensions==4.16.0 \
    --hash=sha256:481caa481374e813c1b176ada14e97f1f67a4539ce9cfeb3f350d78d6370c2e8
typing-inspection==0.4.5 \
    --hash=sha256:bc210535442b39e1bf2805e0c7a17dfd6a4ace760c84c7f7d16245d23a6b1c39
tzdata==2026.6 \
    --hash=sha256:0a10eec6e13ef16b627fabed9a5f2ba61a62b1c67f327305f4e7e412a70b4aec
urllib3==2.8.0 \
    --hash=sha256:0cf3cae568d36aa9576b28dfb35f11328f1cb974ca7647d9475ebb86c75ac6e3
```

## tierstore

A node with a disk cache in front of a cold tier and no hot tier (see
[the configuration guide](../../crates/tierstore/docs/configure.md#a-node-that-owns-the-data-with-a-cache-and-the-cold-tier)).
A put is written to the cold tier before it is answered and, under a prefix that a policy keeps,
to the cache too; `keep_wait` makes the put wait for that copy, so the next read of the object is
a hit whatever the timing. `127.0.0.1:0` is a free port: tierstore prints the address it bound,
which the runner reads.

**The commit records.** LanceDB commits version `v` of the table by a put of
`db/vectors.lance/_versions/<2^64 - 1 - v>.manifest` with `If-None-Match: *`, and the version
exists once that put has succeeded. These are the keys that must be durable before they are
answered: a commit record that a node acknowledged and then lost would be a version that readers
were told about and that is gone. The files a record names (`data/`, `_indices/` and
`_transactions/`) are put before it. On this node every put reaches the cold tier before it is
answered: `upstream_level = "cold"` says the cold tier is the final store, and the `_versions/`
policy's `ack = "cold"` makes that a floor for the commit records. tierstore refuses to start
with that policy where its writes would be answered before the cold tier has them, and answers
each commit record's put with `x-tierstore-ack: cold`.

```toml file=tierstore.toml
# tierstore for the LanceDB example: one process, no hot tier, a disk cache in front of a cold
# tier. Both are directories in the run's work directory; nothing is in a cloud.
# `${work}` is the work directory, which the runner fills in.

[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:0"] }

[server]
proxy_id        = "example-lancedb-vector"
bucket          = "examples"
access_key_file = "${work}/access.key"
drain_lb_wait   = "1s"

# Every put goes to the cold tier before it is answered, and the cold tier is the final store
# (`upstream_level`), so a write is answered at `cold`. A put under a kept prefix is kept in the
# cache too, and the put waits for that copy (`keep_wait`), so the next read of it is a hit.
[local_cache]
path                 = "${work}/cache"
budget               = "1GiB"
write_through        = true
upstream_level       = "cold"
keep_wait            = "60s"
max_concurrent_keeps = 64

[cold_store]
kind = "dir"
path = "${work}/cold"

# The table `vectors` of the database `db`: one policy for each directory LanceDB writes. The
# commit records, `_versions/*.manifest`, are answered only once the cold tier has them.
[[policy]]
prefix = "db/vectors.lance/_indices/"
cache  = true

[[policy]]
prefix = "db/vectors.lance/_transactions/"
cache  = true

[[policy]]
prefix = "db/vectors.lance/_versions/"
cache  = true
ack    = "cold"

[[policy]]
prefix = "db/vectors.lance/data/"
cache  = true
```

## The steps and the checks

LanceDB keeps no cache of its own across the query runs: each is a new process, and its session
has no index cache and no metadata cache. So every read a query needs is a request to tierstore,
and a check of tierstore's counters is a check of tierstore, not of LanceDB.

The checks of tierstore count over one step: `tierstore_cache_hits_total` (a read answered from
the cache's disk), `tierstore_cache_misses_total` (a read of a kept key that was not),
`tierstore_cache_upstream_reads_total` and `tierstore_cache_upstream_bytes_read_total` (the
requests and bytes the cache sent to the cold tier), `tierstore_cache_upstream_puts_total` (the
puts the cold tier took) and `tierstore_cache_upstream_put_failures_total{reason="exists"}` (the
create-only puts it refused because the key was there).

```toml file=example.toml
# The LanceDB example: LanceDB 0.41.0, from Python, keeps a table of vectors and its vector index
# on tierstore's S3 front.
#
# - create: the nearest neighbours of each query by brute force (no store), then the table
#   (version 1) and its index (version 2).
# - commit: two writers open version 2. The first adds rows (version 3). The second sends its
#   commit record of version 3, which the store refuses; then LanceDB reads version 3 and commits
#   the second writer's rows as version 4.
# - query1 and query2: a new LanceDB process each, with its caches off, asks for the ten nearest
#   neighbours of 16 queries. Every read of both is answered from tierstore's disk cache, with no
#   request to the cold tier but the listings of the table's versions.

[client]
program      = "lancedb-python"
version_args = ["-c", "import lancedb; print('lancedb', lancedb.__version__)"]
version      = "lancedb 0.41.0"

[env]
AWS_ENDPOINT              = "${endpoint}"
AWS_REGION                = "us-east-1"
AWS_ALLOW_HTTP            = "true"
AWS_ACCESS_KEY_ID         = "${access_key_id}"
AWS_SECRET_ACCESS_KEY     = "${secret_access_key}"
AWS_EC2_METADATA_DISABLED = "true"

[[step]]
name     = "create"
commands = [
  { argv = ["lancedb-python", "${example}/vectors.py", "generate", "s3://${bucket}/db"], stdout = "nearest.json" },
  { argv = ["lancedb-python", "${example}/vectors.py", "create", "s3://${bucket}/db"], stdout = "create.json" },
]

[[step]]
name     = "commit"
commands = [
  { argv = ["lancedb-python", "${example}/vectors.py", "commit", "s3://${bucket}/db"], stdout = "commit.json" },
]

[[step]]
name     = "query1"
commands = [
  { argv = ["lancedb-python", "${example}/vectors.py", "query", "s3://${bucket}/db"], stdout = "query1.json" },
]

[[step]]
name     = "query2"
commands = [
  { argv = ["lancedb-python", "${example}/vectors.py", "query", "s3://${bucket}/db"], stdout = "query2.json" },
]

[[check]]
name = "create.version"
json = { file = "create.json", pointer = "/version" }

[[check]]
name = "create.rows"
json = { file = "create.json", pointer = "/rows" }

[[check]]
name = "create.tierstore.puts"
metric = { series = "tierstore_cache_upstream_puts_total", step = "create" }

[[check]]
name = "commit.first"
json = { file = "commit.json", pointer = "/first" }

[[check]]
name = "commit.stale_put"
json = { file = "commit.json", pointer = "/stale_put" }

[[check]]
name = "commit.record_kept"
json = { file = "commit.json", pointer = "/record_kept" }

[[check]]
name = "commit.second"
json = { file = "commit.json", pointer = "/second" }

[[check]]
name = "commit.version"
json = { file = "commit.json", pointer = "/version" }

[[check]]
name = "commit.rows"
json = { file = "commit.json", pointer = "/rows" }

[[check]]
name = "commit.tierstore.refused"
metric = { series = "tierstore_cache_upstream_put_failures_total{reason=\"exists\"}", step = "commit" }

[[check]]
name = "query1.answers"
same = { a = "query1.json", b = "nearest.json" }

[[check]]
name = "query1.tierstore.hits"
metric = { series = "tierstore_cache_hits_total", step = "query1" }

[[check]]
name = "query1.tierstore.misses"
metric = { series = "tierstore_cache_misses_total", step = "query1" }

[[check]]
name = "query1.tierstore.upstream_gets"
metric = { series = "tierstore_cache_upstream_reads_total{op=\"get\"}", step = "query1" }

[[check]]
name = "query1.tierstore.upstream_heads"
metric = { series = "tierstore_cache_upstream_reads_total{op=\"head\"}", step = "query1" }

[[check]]
name = "query1.tierstore.upstream_bytes"
metric = { series = "tierstore_cache_upstream_bytes_read_total", step = "query1" }

[[check]]
name = "query1.tierstore.upstream_lists"
metric = { series = "tierstore_cache_upstream_reads_total{op=\"list\"}", step = "query1" }

[[check]]
name = "query2.answers"
same = { a = "query2.json", b = "nearest.json" }

[[check]]
name = "query2.tierstore.hits"
metric = { series = "tierstore_cache_hits_total", step = "query2" }

[[check]]
name = "query2.tierstore.misses"
metric = { series = "tierstore_cache_misses_total", step = "query2" }

[[check]]
name = "query2.tierstore.upstream_gets"
metric = { series = "tierstore_cache_upstream_reads_total{op=\"get\"}", step = "query2" }

[[check]]
name = "query2.tierstore.upstream_heads"
metric = { series = "tierstore_cache_upstream_reads_total{op=\"head\"}", step = "query2" }

[[check]]
name = "query2.tierstore.upstream_bytes"
metric = { series = "tierstore_cache_upstream_bytes_read_total", step = "query2" }

[[check]]
name = "query2.tierstore.upstream_lists"
metric = { series = "tierstore_cache_upstream_reads_total{op=\"list\"}", step = "query2" }

[[check]]
name = "store.objects"
objects = { prefix = "db/" }
```

## What it gives

```text file=expected.txt
create.version 2
create.rows 4096
create.tierstore.puts 7
commit.first 3
commit.stale_put 412
commit.record_kept true
commit.second 4
commit.version 4
commit.rows 4112
commit.tierstore.refused 1
query1.answers same, 1 files
query1.tierstore.hits 513
query1.tierstore.misses 0
query1.tierstore.upstream_gets 0
query1.tierstore.upstream_heads 0
query1.tierstore.upstream_bytes 0
query1.tierstore.upstream_lists 2
query2.answers same, 1 files
query2.tierstore.hits 513
query2.tierstore.misses 0
query2.tierstore.upstream_gets 0
query2.tierstore.upstream_heads 0
query2.tierstore.upstream_bytes 0
query2.tierstore.upstream_lists 2
store.objects 13
tierstore.stop exit status: 0
```

**create.** The table and its index are two versions, from seven puts: the data file, the two
files of the index, and a transaction file and a commit record for each version.

**commit.** Both writers open version 2. The first adds eight rows, as version 3. The second has
not seen version 3, so the commit record it sends for its next version is the record of version
3: tierstore refuses the put with 412 (`commit.stale_put`, and `commit.tierstore.refused` counts
it at the cold tier), and the record the first writer put is still there, byte for byte
(`commit.record_kept`). Then the second writer adds its own eight rows through LanceDB, as an
application would: LanceDB lists the versions, finds version 3, checks that its own change does
not conflict with it, and commits version 4 (`commit.second`). The table then holds the rows of
both writers (`commit.rows`, 4,096 + 8 + 8). The added rows are far from every query, so the
answers of the query runs do not change.

**query1 and query2.** Each run's answers are the brute-force ones (`same, 1 files`). Each is 513
reads. Runs of the same steps by hand with fewer queries split them: one read when LanceDB opens
the table, then 32 for each query (about 850 KB in all), 8 of them of the rows under `data/` that
the search found in the index; those counts are not checked here. tierstore answers all 513
from its disk, both times: the first run already reads nothing from the cold tier, because every
object LanceDB wrote was kept when it was put. The two
listings of each run (`upstream_lists`) are LanceDB's when it opens the table: tierstore sends
every listing to the cold tier, so a reader sees a version as soon as it is committed, as the
second writer did.

**store.objects.** The 13 objects of the table: the 7 of `create` and the data file, transaction
file and commit record of each of the two writers.

A cache that does not keep the table's keys fails here and nowhere else: LanceDB still gets its
answers, from the cold tier, and its commits are judged the same, so its own lines do not change,
but tierstore's hits drop to 0 and its GETs and bytes from the cold tier rise to all 513 reads of
each run. The test runs the example that way too
(`the_lancedb_vector_example_over_a_cache_that_keeps_nothing_differs_at_tierstores_lines`).

## Expected failures

None. Every S3 call LanceDB makes in this example works on tierstore: puts and create-only puts,
GETs, HEADs and listings. So did the calls of LanceDB's upkeep that the example does not run,
tried by hand once against tierstore 0.3.249: `optimize` with the clean-up of old versions, a
tag, and the drop of the table (a bulk delete).
