# Scrape the metrics

A program that probes a node's `/healthz` and `/readyz`, makes a few S3 requests, and reads the counters they moved from `/metricz`.

## What it is for

Wiring a node into monitoring: a load balancer's health check needs `/healthz` and `/readyz`, and a Prometheus scrape job needs `/metricz`. All three are plain GET requests on the S3 listener, with no signature, so nothing but the node's address is needed to reach them. The build runs this page as written: its doc_examples target `cookbook_metrics_scrape` (`crates/tierstore/BUCK`) starts the `tierstore` of the same commit on the node file below, runs the program against it and compares what it prints with the expected output, byte for byte.

```diagram
alt: The program sends unsigned probe and metrics requests and signed S3 requests to the S3 listener of tierstore. tierstore counts each read by tier and reports the counts on the metrics path.
node program 0 1 "program" "SDK and GET"
node tierstore 1 1 "tierstore" "S3 front" main
node hot 2 0.5 "hot dir" "new objects" hot
node cold 2 1.5 "cold dir" "every object" remote
edge program tierstore "requests" both
edge tierstore hot "read/write"
edge hot cold "copy" dashed
```

## The file

The node file, saved as `/srv/tierstore-example/tierstore.toml`:

```toml
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:9400"] }

[server]
proxy_id        = "cookbook"
bucket          = "cookbook"
access_key_file = "/srv/tierstore-example/access.key"

[hot_store]
kind   = "dir"
path   = "/srv/tierstore-example/hot"
budget = "64MiB"

[cold_store]
kind = "dir"
path = "/srv/tierstore-example/cold"
```

The program is [main.rs](../../examples/cookbook/metrics-scrape/main.rs), a Rust program over the AWS SDK. It signs its S3 requests with the key of [access.key](../../examples/cookbook/metrics-scrape/access.key), which is also the node's `server.access_key_file`, and sends its probes and its scrape unsigned, over hyper.

## Commands

From a checkout of the repository, with `tierstore` on the PATH and a Cargo project `metrics-scrape` whose `src/main.rs` is the program (its first lines name the dependencies).

```sh ignore (starts a node that serves until it is stopped, and builds the program with cargo)
mkdir -p /srv/tierstore-example/hot /srv/tierstore-example/cold
install -m 600 crates/tierstore/examples/cookbook/metrics-scrape/access.key /srv/tierstore-example/access.key
tierstore --config /srv/tierstore-example/tierstore.toml &
cd metrics-scrape && cargo run -- http://127.0.0.1:9400 /srv/tierstore-example/access.key
```

## What to expect

The program prints the lines of [expected.txt](../../examples/cookbook/metrics-scrape/expected.txt).

- `/healthz` answers 200 `ok` while the process runs, and `/readyz` answers 200 `ready` until a drain begins, then 503 `draining` ([operations](../operations.md)). Neither is signed.
- The put goes to the hot directory, so the two gets of it are hot hits: `tierstore_hits_total{tier="hot",op="get"}` is 2, and `tierstore_bytes_served_total{tier="hot"}` is 42, two answers of 21 bytes.
- The get of `missing.txt` is a hot miss, which goes on to the cold directory and is a miss there too: `tierstore_misses_total` is 1 for each tier. `tierstore_reads_total{tier="hot",op="get"}` is the hot hits and misses added up, 3. The cold tier counts no hit, because no read found an object only there.
- `tierstore_s3_put_failures_total` has one series for each reason, shown at 0 until a put fails for it: `exists` is a create-only put of a key that exists, `upstream` a put answered 503 or 500 because the store behind the node did not answer or failed. The put here succeeded, so neither moved.
- `tierstore_build_info` is on every node and is always 1. Its labels name the version and commit of the build that answered, which the program does not print because they change with each release.
- Point a Prometheus scrape job at the node with `metrics_path` set to `/metricz` and the S3 listener's address as the target ([metrics](../metrics.md)). The path needs no key. The text has no `# TYPE` line for the tier series, so Prometheus stores them as untyped, and `rate()` works on them anyway.

## Limits

- `/metricz` is not signed and is on the S3 listener, so whoever can reach that port can read it. Bind the listener to an address only the scraper and the clients reach.
- A series is the count since the process started and goes back to 0 when it restarts; the program reads one scrape, not a rate. Prometheus's `rate()` over several scrapes gives that ([metrics](../metrics.md)).
- The page prints a chosen few series. [metrics](../metrics.md) lists every one, with what increments it and what it does not count.
- A node with a bucket host (`server.domains`) answers `/healthz`, `/readyz` and `/metricz` as keys on that host, not as probes.
