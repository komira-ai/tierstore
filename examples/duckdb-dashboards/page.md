# Dashboards: DuckDB over Parquet on tierstore

[DuckDB](https://duckdb.org) reads Parquet straight from an S3 bucket with its httpfs extension:
a query lists the files a glob matches, reads each file's footer, and then reads only the row
groups and columns it needs, each with a ranged GET. A dashboard runs the same few queries over
and over, often each time in a new process (a worker of a web app, a job of a scheduler), so
whatever DuckDB caches in memory is gone by the next run and every footer and row group is
fetched again. This example points DuckDB at tierstore's S3 front. What it shows: every
process gets the results the same queries give over local files; tierstore answers every footer
and row group read from its disk, with no request and no byte to the tier behind it; and the
listings of the globs still go to that tier, since a listing is never cached.

The checks are of reads and of correct results only. The example claims nothing about speed.

It runs in CI as a test of the workspace (`crates/tierstore/tests/examples`), with DuckDB 2.0.1
and its httpfs extension fetched by their version and SHA-256. Nothing is in a cloud: both of
tierstore's tiers are directories of the run.

## Run it

You need the `tierstore` binary, the DuckDB 2.0.1 command line (`duckdb`) on `PATH`, and beside
it, in the same directory, httpfs as DuckDB's extension repository serves it for that version
and your platform (for Linux on x86-64,
`https://extensions.duckdb.org/v2.0.1/linux_amd64/httpfs.duckdb_extension.gz`, kept under that
name). From the repository:

```sh
cargo run -p tierstore-examples -- run examples/duckdb-dashboards \
  --tierstore "$(command -v tierstore)" --work /path/to/an/empty/directory
```

The runner checks that this page shows each file of the example as it is, starts tierstore on a
free port with `tierstore.toml`, checks DuckDB's version, runs the steps with a reading of
tierstore's `/metricz` before and after each, evaluates the checks and compares their lines with
`expected.txt`. It prints the report and exits 0 when they are the same, and prints what differs
and exits 1 when they are not. Each command runs with an environment of its own: `PATH`, a
`HOME` in the work directory, a `TMPDIR`, `LC_ALL=C`, and nothing else of yours: DuckDB's
extensions and secrets are those the run puts in that `HOME`. `${client_dir}` in a command is
the directory the search path finds `duckdb` in, so the setup installs the httpfs file from
there and DuckDB never downloads anything (every SQL file that reads or writes through tierstore
turns `autoinstall_known_extensions` off). The logs are in `logs/` of the work directory.

## tierstore

A node with a disk cache in front of a cold tier and no hot tier (see
[the configuration guide](../../crates/tierstore/docs/configure.md#a-node-that-owns-the-data-with-a-cache-and-the-cold-tier)).
A put is written to the cold tier before it is answered and, under the prefix that the policy
keeps, to the cache too, so every later read of the file is a hit. That is the shape of a
dashboard's data: a job writes the day's files once, and every query after it reads them.
`127.0.0.1:0` is a free port: tierstore prints the address it bound, which the runner reads.

```toml file=tierstore.toml
# tierstore for the DuckDB example: one process, no hot tier, a disk cache in front of a cold
# tier. Both are directories in the run's work directory; nothing is in a cloud.
# `${work}` is the work directory, which the runner fills in. The SQL files of the example name
# the bucket, `examples`.

[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:0"] }

[server]
proxy_id        = "example-duckdb-dashboards"
bucket          = "examples"
access_key_file = "${work}/access.key"
drain_lb_wait   = "1s"

# Every put goes to the cold tier before it is answered, and a put under a kept prefix is
# kept in the cache too, so a read of it is a local hit from then on.
[local_cache]
path          = "${work}/cache"
budget        = "1GiB"
write_through = true

[cold_store]
kind = "dir"
path = "${work}/cold"

# The keys the cache keeps: the dataset's.
[[policy]]
prefix = "events/"
cache  = true
```

## The dataset

400,000 sales events over eight days, written by DuckDB as Parquet partitioned by day, one file
for each day (about 320 KB, five row groups). The same `COPY` writes the files to `dataset/` in
the work directory and through tierstore to `s3://examples/events/`, so the local run and the
runs through tierstore read the same rows.

```sql file=generate.sql
-- The dataset: 400,000 sales events over eight days, written twice as Parquet partitioned by
-- day (one file a day, row groups of 10,000 rows): to dataset/ in the work directory, the copy
-- the local run reads, and through tierstore to s3://examples/events/. One thread, so that the
-- files are the same bytes on every machine; every value is a function of the row number.
SET autoinstall_known_extensions = false;
SET threads = 1;
CREATE TABLE events AS
SELECT i AS event_id,
       DATE '2026-10-01' + CAST(i % 8 AS INTEGER) AS day,
       'region-' || (i % 5) AS region,
       'product-' || lpad(CAST((i * 7) % 40 AS VARCHAR), 2, '0') AS product,
       (i * 37) % 1000 AS user_id,
       CAST(((i * 13) % 10000) / 100 AS DECIMAL(10, 2)) AS amount
FROM range(400000) AS t(i);
COPY events TO 'dataset' (FORMAT parquet, PARTITION_BY (day), ROW_GROUP_SIZE 10000);
COPY events TO 's3://examples/events' (FORMAT parquet, PARTITION_BY (day), ROW_GROUP_SIZE 10000);
```

## The dashboard

Five queries over the files the variable `events` matches: the local run sets it to
`dataset/*/*.parquet`, the runs through tierstore to the S3 glob.

```sql file=queries.sql
-- The dashboard: five queries over the files that the variable `events` matches, with their
-- day partitions as a column. Every result has an order, and every sum is a DECIMAL, so that a
-- result is the same text on every run.
CREATE VIEW events AS FROM read_parquet(getvariable('events'), hive_partitioning = true);
SELECT day, count(*) AS events, sum(amount) AS revenue FROM events GROUP BY day ORDER BY day;
SELECT region, count(DISTINCT user_id) AS users FROM events GROUP BY region ORDER BY region;
SELECT product, sum(amount) AS revenue FROM events WHERE day >= DATE '2026-10-06'
GROUP BY product ORDER BY revenue DESC, product LIMIT 5;
SELECT region, CAST(avg(amount) AS DECIMAL(10, 2)) AS average FROM events
WHERE day = DATE '2026-10-08' GROUP BY region ORDER BY region;
SELECT count(*) AS big_orders FROM events WHERE amount > 99.5;
```

A process that reads through tierstore first reads these settings. DuckDB's cache of remote
files is on by default and keeps what a process read for as long as it runs: with it, the five
queries of one pass make 8 requests to tierstore, and the rest of their reads come from DuckDB's
memory. It is off here, so that a count of tierstore's hits is a count of the reads
the queries make (171 in a pass), and a change of tierstore's cache shows in it. A dashboard
whose every query is a new process gets nothing from that cache either.

```sql file=dashboard.sql
-- The settings of a dashboard process that reads the dataset through tierstore. DuckDB's own
-- cache of remote files is off (it is on by default and lasts as long as the process), so every
-- read a query makes is a request to tierstore; its caches of HTTP and Parquet metadata are off
-- by default. Four threads, whatever the machine has.
SET autoinstall_known_extensions = false;
SET enable_external_file_cache = false;
SET threads = 4;
SET VARIABLE events = 's3://examples/events/*/*.parquet';
```

## The refresh

The last day is rebuilt with its late events and written over the old file, as a job that
corrects a day does.

```sql file=refresh.sql
-- The refresh of the last day: its partition is rebuilt with 10,000 late events and written
-- over the old file, through tierstore and then in dataset/. The write through tierstore is a
-- plain PUT of a key that exists, which tierstore refuses today (komira-ai/tierstore#599).
SET autoinstall_known_extensions = false;
SET threads = 1;
CREATE TABLE rebuilt AS
FROM read_parquet('dataset/*/*.parquet', hive_partitioning = true)
WHERE day = DATE '2026-10-08'
UNION ALL BY NAME
SELECT i AS event_id,
       DATE '2026-10-08' AS day,
       'region-' || (i % 5) AS region,
       'product-late' AS product,
       i % 1000 AS user_id,
       CAST(5 AS DECIMAL(10, 2)) AS amount
FROM range(400000, 410000) AS t(i);
COPY rebuilt TO 's3://examples/events'
  (FORMAT parquet, PARTITION_BY (day), ROW_GROUP_SIZE 10000, OVERWRITE_OR_IGNORE);
COPY rebuilt TO 'dataset'
  (FORMAT parquet, PARTITION_BY (day), ROW_GROUP_SIZE 10000, OVERWRITE_OR_IGNORE);
```

## The steps and the checks

The checks of tierstore count over one step: `tierstore_cache_hits_total` (a read answered from
the cache's disk), `tierstore_cache_misses_total` (a read of a kept key that was not), and
`tierstore_cache_upstream_reads_total` and `tierstore_cache_upstream_bytes_read_total` (the
requests and bytes the cache sent to the cold tier, by kind). The check of the results compares
the text of a pass's answers, every query's, with the local run's.

```toml file=example.toml
# The DuckDB example: short-lived DuckDB processes run a dashboard's queries over a Parquet
# dataset through tierstore's S3 front.
#
# - setup installs DuckDB's httpfs extension from the file beside duckdb and stores the S3
#   secret in the run's home directory, as a worker image would have them.
# - load writes the dataset, eight day partitions, locally and through tierstore.
# - local runs the queries over the local files: the results every other run must give.
# - pass1 and pass2 are two fresh processes with DuckDB's own cache of remote files off: every
#   footer and row group they read is a request to tierstore, which answers each from its disk
#   cache, with no read of the cold tier.
# - refresh rewrites the last day's partition, which tierstore refuses
#   (komira-ai/tierstore#599); pass3 then still reads the old day.

[client]
program      = "duckdb"
version_args = ["--version"]
version      = "v2.0.1 (Cyanoptera) 8d78114e90"

[[step]]
name     = "setup"
commands = [
  { argv = ["duckdb", "-c", "INSTALL '${client_dir}/httpfs.duckdb_extension.gz'"] },
  { argv = ["duckdb", "-c", "CREATE PERSISTENT SECRET tierstore (TYPE s3, KEY_ID '${access_key_id}', SECRET '${secret_access_key}', REGION 'us-east-1', ENDPOINT '${endpoint}', URL_STYLE 'path', USE_SSL false)"] },
]

[[step]]
name     = "load"
commands = [
  { argv = ["duckdb", "-c", ".read ${example}/generate.sql"] },
]

[[step]]
name     = "local"
commands = [
  { argv = ["duckdb", "-csv", "-c", "SET VARIABLE events = 'dataset/*/*.parquet'", "-c", ".read ${example}/queries.sql"], stdout = "local.csv" },
]

[[step]]
name     = "pass1"
commands = [
  { argv = ["duckdb", "-csv", "-c", ".read ${example}/dashboard.sql", "-c", ".read ${example}/queries.sql"], stdout = "pass1.csv" },
]

[[step]]
name     = "pass2"
commands = [
  { argv = ["duckdb", "-csv", "-c", ".read ${example}/dashboard.sql", "-c", ".read ${example}/queries.sql"], stdout = "pass2.csv" },
]

# `.bail off`: DuckDB goes on past the refused write and exits 0, so that the run reaches its
# checks; the refusal is in logs/refresh.log.
[[step]]
name     = "refresh"
commands = [
  { argv = ["duckdb", "-c", ".bail off", "-c", ".read ${example}/refresh.sql"] },
  { argv = ["duckdb", "-csv", "-c", "SET VARIABLE events = 'dataset/*/*.parquet'", "-c", ".read ${example}/queries.sql"], stdout = "local-refreshed.csv" },
]

[[step]]
name     = "pass3"
commands = [
  { argv = ["duckdb", "-csv", "-c", ".read ${example}/dashboard.sql", "-c", ".read ${example}/queries.sql"], stdout = "pass3.csv" },
]

[[check]]
name = "load.tierstore.puts"
metric = { series = "tierstore_cache_upstream_puts_total", step = "load" }

[[check]]
name = "pass1.results"
same = { a = "local.csv", b = "pass1.csv" }

[[check]]
name = "pass1.tierstore.hits"
metric = { series = "tierstore_cache_hits_total", step = "pass1" }

[[check]]
name = "pass1.tierstore.upstream_gets"
metric = { series = "tierstore_cache_upstream_reads_total{op=\"get\"}", step = "pass1" }

[[check]]
name = "pass2.results"
same = { a = "local.csv", b = "pass2.csv" }

[[check]]
name = "pass2.tierstore.hits"
metric = { series = "tierstore_cache_hits_total", step = "pass2" }

[[check]]
name = "pass2.tierstore.misses"
metric = { series = "tierstore_cache_misses_total", step = "pass2" }

[[check]]
name = "pass2.tierstore.upstream_gets"
metric = { series = "tierstore_cache_upstream_reads_total{op=\"get\"}", step = "pass2" }

[[check]]
name = "pass2.tierstore.upstream_heads"
metric = { series = "tierstore_cache_upstream_reads_total{op=\"head\"}", step = "pass2" }

[[check]]
name = "pass2.tierstore.upstream_bytes"
metric = { series = "tierstore_cache_upstream_bytes_read_total", step = "pass2" }

[[check]]
name = "pass2.tierstore.upstream_lists"
metric = { series = "tierstore_cache_upstream_reads_total{op=\"list\"}", step = "pass2" }

[[check]]
name = "refresh.tierstore.rewrite_refused"
metric = { series = "tierstore_cache_upstream_put_failures_total{reason=\"exists\"}", step = "refresh" }
expected_failure = { issue = "komira-ai/tierstore#599", passing = "0" }

[[check]]
name = "pass3.results"
same = { a = "local-refreshed.csv", b = "pass3.csv" }
expected_failure = { issue = "komira-ai/tierstore#599", passing = "same, 1 files" }

[[check]]
name = "store.objects"
objects = { prefix = "events/" }
```

## What it gives

```text file=expected.txt
load.tierstore.puts 8
pass1.results same, 1 files
pass1.tierstore.hits 171
pass1.tierstore.upstream_gets 0
pass2.results same, 1 files
pass2.tierstore.hits 171
pass2.tierstore.misses 0
pass2.tierstore.upstream_gets 0
pass2.tierstore.upstream_heads 0
pass2.tierstore.upstream_bytes 0
pass2.tierstore.upstream_lists 6
refresh.tierstore.rewrite_refused 1 (expected failure: komira-ai/tierstore#599)
pass3.results differ at local-refreshed.csv (expected failure: komira-ai/tierstore#599)
store.objects 8
tierstore.stop exit status: 0
```

The load puts the eight files. Each pass gives the local run's results (`same, 1 files`), and
tierstore answers all 171 of its reads, footers and row groups, from the disk cache: no miss, and
no GET, HEAD or byte to the cold tier. The first pass is already all hits, since the load's puts
are kept; the second shows that a new process gets the same, with nothing of the first left in
DuckDB. The six listings of a pass (one for each query and one for the view) are read from the
cold tier every time: tierstore does not cache a listing.

A cache that does not keep the dataset fails here and nowhere else: DuckDB still gets its
results, from the cold tier, so the lines of the results do not change, but tierstore's hits drop
to 0, and its GETs and bytes from the cold tier rise to those of every read. The test runs the
example that way too
(`the_duckdb_example_over_a_cache_that_keeps_nothing_differs_at_tierstores_lines`).

## The expected failure

The refresh writes the last day's file over the old one with a plain PUT. Over a `dir` cold
tier, tierstore refuses a plain put of a key that exists with 412 (komira-ai/tierstore#599), and
DuckDB stops the write with `HTTP 412 Precondition Failed`; `.bail off` lets it go on to write
the local copy. `refresh.tierstore.rewrite_refused` counts the refused put, and `pass3.results`
shows that the queries through tierstore still read the old day while the local run reads the
new one. When the put replaces the object, the count is 0 and the results are the same: the
values the checks give once the issue is done (`passing`), and the run fails until they are made
ordinary checks.
