# A put at `page`, `disk` and `hot` on the farm (December 2026)

Slice 10 of [ack-levels.md](../design/ack-levels.md) (section 16): the `page`, `disk` and `hot` rows of its table 2.2, measured on the
build farm, and an 8 MiB create-only put at `disk` and at `hot` ([write-behind-ownership.md](../design/write-behind-ownership.md), 2.2).
Each figure below is **measured** unless it is marked **inferred**. Two runs, the same day, are given whole. No run was made on AWS, so
the rows for an instance-store NVMe volume, a gp3 volume, S3 Standard and S3 Express One Zone are still to be measured (Q4 of
ack-levels.md, and "Not measured here" below).

## How the measurement was taken

**The tool.** `ts-measure ack` (`crates/tierstore-measure/src/ack.rs`), run on the farm by the Buck2 target
`//crates/tierstore-measure:ack_levels` (`crates/tierstore-measure/measure.bzl`). The target runs the verb from the member's optimized
binary as one build action, so the measurement runs where the farm runs actions: on one of its workers, in the action's own directory,
with no network. Its report is the action's output:

```sh
buck2 build -c ts_measure.nonce=<a value not used before> //crates/tierstore-measure:ack_levels --out <dir>
```

The nonce changes the action's key and nothing else, so the farm measures again instead of answering from its action cache. Run 1
used the nonce `wb10-run1`, run 2 `wb10-run2`.

**The node.** An in-process tierstore node, `tierstore::server::ack_bench::AckBench`: the S3 front of the server, which checks each
request's SigV4 signature and hashes its body as it does for a client, over a write-through cache whose outbox has `wb/` open to
write-behind, with the design's defaults (16 lanes, 64 MiB lane files, 16 copies in flight). No configuration file can open a prefix
in this release, since `writers = "node"` waits for the claims of write-behind-ownership.md, so the node opens it in code. Requests
reach the front as calls, not over a socket: the times below have no connection, TCP or TLS in them. The outbox copies to a `dir:`
upstream (`DirBackend`, which syncs each file and its directory) in the same action directory. The file system of that directory, read
with `statfs`, was `overlay` on both runs. The device under it is not visible from an action.

**The cells.** One put in flight, each put of a key of its own. A put is signed and its body made before the clock is read; its time
runs from the call of the front to the whole answer. Each cell makes its warm-up puts first and does not summarise them, then
the measured ones, then a flush (`POST /_tierstore/v1/flush`) that waits until every record of the cell has reached the upstream, so
no cell's copies run under the next one. The level each answer names is counted: a put written through past a bound (7.3) would be
answered `hot` and counted so. Every put of both runs was answered at the level it asked for.

| cell | level | body | put | warm-up | measured |
|---|---|---|---|---|---|
| `page-4k` | `page` | 4 KiB | plain | 30 | 300 |
| `disk-4k` | `disk` | 4 KiB | plain | 30 | 300 |
| `hot-4k` | `hot` | 4 KiB | plain | 30 | 300 |
| `disk-8m-create` | `disk` | 8 MiB | create-only | 3 | 30 |
| `hot-8m-create` | `hot` | 8 MiB | create-only | 3 | 30 |

Latency is in milliseconds; p50 and p99 are nearest-rank. "flush" is the time of the flush after the cell: how long the copier took to
copy what the cell's puts left behind.

## Results

**Run 1** (`wb10-run1`):

| cell | answered | p50 | p99 | mean | max | flush |
|---|---|---|---|---|---|---|
| `page-4k` | page 330 | 0.318 | 0.561 | 0.346 | 0.588 | 1877.0 |
| `disk-4k` | disk 330 | 22.392 | 56.774 | 22.656 | 538.845 | 6.9 |
| `hot-4k` | hot 330 | 5.210 | 30.965 | 8.288 | 43.442 | 0.2 |
| `disk-8m-create` | disk 33 | 204.467 | 602.330 | 232.715 | 602.330 | 241.0 |
| `hot-8m-create` | hot 33 | 218.020 | 728.692 | 253.613 | 728.692 | 0.2 |

**Run 2** (`wb10-run2`):

| cell | answered | p50 | p99 | mean | max | flush |
|---|---|---|---|---|---|---|
| `page-4k` | page 330 | 0.404 | 0.499 | 0.414 | 2.890 | 1954.8 |
| `disk-4k` | disk 330 | 16.102 | 234.949 | 30.330 | 1444.545 | 37.3 |
| `hot-4k` | hot 330 | 6.561 | 17.309 | 7.321 | 41.135 | 0.2 |
| `disk-8m-create` | disk 33 | 241.316 | 2510.235 | 335.008 | 2510.235 | 469.3 |
| `hot-8m-create` | hot 33 | 344.153 | 1047.820 | 376.153 | 1047.820 | 0.1 |

The two runs may have run on different workers; the farm does not say which.

## What the figures say

- **`page` meets its target.** 0.32 and 0.40 ms p50, 0.56 and 0.50 ms p99, against the target of under 1 ms (2.2). That time is the
  front's signature check and hash of the body, one write to a lane in the page cache and an index insert.
- **`disk` does not meet its target here, and is slower than `hot`.** 22.4 and 16.1 ms p50 against under 2 ms on NVMe and under 5 ms
  on gp3. The target was for a local NVMe or gp3 volume, and this is an overlay file system on a farm worker's device, so the miss
  says nothing yet about those volumes. That `disk` is slower than `hot` here is **inferred** to come from the `dir:` upstream sharing
  the device: during the `disk-4k` cell the copier copies each record as soon as it is answered, and each copy syncs a file and a
  directory, so a group commit's `fdatasync` waits behind the copier's syncs. A `hot` put has no copier running beside it. On the
  layouts of the design the upstream is S3 over the network, and the copier's work does not sync the local disk. A run that separates
  the two (the copier held during the cell, or an upstream off the device) has not been made.
- **`hot` on a `dir:` upstream** is 5.2 and 6.6 ms p50. It is a local store's write path (the barrier with nothing to wait for, the
  cache's write-through and `DirBackend`'s synced create), not today's figure for an upstream over the network (2.1 has 47.3 ms
  through a storage node on the farm's MinIO, a different path), and not a figure for S3.
- **An 8 MiB create-only put** takes 204 and 241 ms p50 at `disk`, and 218 and 344 ms at `hot`, with a p99 up to 2.5 s. That is about
  25 to 40 MB/s for one put in flight (**inferred**: 8 MiB divided by the p50), which says the device, not the protocol, sets it.
  write-behind-ownership.md 2.2's estimate of 5 to 15 ms at `disk` assumed 1 GB/s or more; this device is far from that, so the row
  needs the NVMe run before the broker decides anything from it.
- **The copier's own rate** on this upstream: 330 records of 4 KiB at `page` took 1.88 and 1.95 s to flush, about 5.7 to 5.9 ms
  per record (**inferred**: the flush time divided by the records), the same order as a `hot` put. At `disk` the copier had kept up
  during the cell, so its flush was short.

## Not measured here

- **AWS.** An instance-store NVMe volume, a gp3 EBS volume, S3 Standard and S3 Express One Zone. Runs on AWS cost money and are made
  by the operator, not by this change. `ts-measure ack` takes an S3 upstream (`--s3-endpoint`, `--s3-bucket`, `--s3-region` and
  `--credentials`, a file in the form `~/.aws/credentials` writes) for the 8 MiB create-only rows against S3 Standard. S3 Express One
  Zone cannot be reached by tierstore's S3 client in this release: it has no `CreateSession` flow (ack-levels.md, section 13).
- **The farm's MinIO as the upstream.** A farm action has no network, so the measurement cannot reach it from the farm's own target.
- **More than one put in flight**, where `disk` puts share a group commit (6.2). Table 2.2's targets are for one in flight.
