# Vector search: LanceDB on tierstore

[LanceDB](https://lancedb.com) keeps a table, and the vector index over it, as files in a bucket.
Each version of the table is committed by one create-only put of a small file, its commit record;
a query reads the index and then the rows it points to, in many small reads, some of which wait
on others. This example points LanceDB 0.41.0, from Node, at tierstore's S3 front. What it shows:
LanceDB's nearest neighbours are the exact ones; a writer that commits over a version it has not
seen is refused, and nothing it wrote is lost; and a new LanceDB process with its own caches off
gets every read of its queries from tierstore's disk, with no request to the tier behind it but
the listings of the table's versions.

The checks are of reads, of commits and of correct results only. The example claims nothing about
speed.

It runs in CI as a test of the workspace (`crates/tierstore/tests/examples`), with Node 22.23.5
and npm 10.9.9 fetched by their versions and SHA-256, and LanceDB and every package it needs
pinned by version and integrity hash (`package-lock.json`). Nothing is in a cloud: both of
tierstore's tiers are directories of the run.

## Run it

You need the `tierstore` binary and [Node](https://nodejs.org) 22 with npm on Linux x86_64. The
example calls its Node `lancedb-node`, a name of its own, so that no other Node on `PATH` is taken
for it. From the repository:

```sh
mkdir -p /path/to/lancedb/bin
cp "$(command -v node)" /path/to/lancedb/bin/lancedb-node
cp examples/lancedb-vector/package.json examples/lancedb-vector/package-lock.json /path/to/lancedb/
npm ci --prefix /path/to/lancedb --omit=optional --ignore-scripts
PATH="/path/to/lancedb/bin:$PATH" cargo run -p tierstore-examples -- run examples/lancedb-vector \
  --tierstore "$(command -v tierstore)" --work /path/to/an/empty/directory
```

`vectors.js` loads LanceDB from the directory above the `bin/` of the Node that runs it, where
`npm ci` put it, so nothing is installed in the example's own directory.

The runner checks that this page shows each file of the example as it is, starts tierstore on a
free port with `tierstore.toml`, checks LanceDB's version, runs the four steps with a reading of
tierstore's `/metricz` before and after each, evaluates the checks and compares their lines with
`expected.txt`. It prints the report and exits 0 when they are the same, and prints what differs
and exits 1 when they are not. Each command runs with an environment of its own: `PATH`, a `HOME`
in the work directory, a `TMPDIR`, `LC_ALL=C`, and what `example.toml` sets; nothing else of yours
reaches LanceDB. The logs are in `logs/` of the work directory.

## The client

`vectors.js` is the whole of the client: LanceDB's own calls, and for one step three S3 calls of
its own. The table is 4,096 vectors of 32 dimensions in 16 clusters, made from a fixed seed, so
every run writes the same vectors; the 16 queries are one near the centre of each cluster.
`generate` finds each query's ten nearest neighbours by brute force, without the store, and the
two query runs must give exactly those.

The index is an IVF index over the vectors themselves (`IvfFlat`) with one partition. Its answers
are exact, and its layout is the same on every run. With more partitions the answers would still
be right, but LanceDB trains the partitions by k-means from a random draw, with no seed to give
it, so the layout of the index, and with it the count of reads of a query, would change from run
to run; the counts of this example are exact.

The session that turns LanceDB's caches off is given to `connect` in its options: LanceDB
0.41.0 for Node leaves out a session given as `connect`'s third argument, and a query run with
its caches on was 75 reads, not 513, when that was tried by hand.

```js file=vectors.js
// The client of the LanceDB example: LanceDB on tierstore's S3 front.
//
//     lancedb-node vectors.js <command> s3://<bucket>/<database>
//
// Each command prints one JSON object on standard output:
//
// - generate: the nearest neighbours of each query, by brute force over the generated vectors;
//   it reads nothing from the store.
// - create: the table `vectors` from the generated vectors, and its vector index.
// - commit: two writers open the table at one version. The first adds rows. The second, which
//   has not seen that commit, sends its commit record for the same version, and the store
//   refuses it; then it adds its rows as LanceDB does, which reads the new version and commits
//   the next one.
// - query: the nearest neighbours of each query, by LanceDB with its caches off.
//
// The endpoint, region and key are those of the environment (AWS_ENDPOINT, AWS_REGION,
// AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY), which LanceDB reads itself.

"use strict";

const crypto = require("node:crypto");
const { createRequire } = require("node:module");

// LanceDB and Arrow are installed next to the Node that runs this file (`npm ci` of this
// directory's package.json and package-lock.json into the directory above its `bin/`), not
// next to this file.
const installed = createRequire(process.execPath);
const lancedb = installed("@lancedb/lancedb");
const arrow = installed("apache-arrow");

// 16 clusters of 256 vectors of 32 dimensions, and one query near the centre of each cluster.
const DIMENSIONS = 32;
const CLUSTERS = 16;
const PER_CLUSTER = 256;
// The neighbours a query asks for.
const K = 10;
// The rows each writer of `commit` adds: far from every query, so the answers do not change.
const ADDED = 8;

// Numbers from a fixed seed (mulberry32), normal by Box-Muller: the same on every run.
function normals(seed) {
  let state = seed >>> 0;
  const uniform = () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return (((t ^ (t >>> 14)) >>> 0) + 1) / 4294967297;
  };
  return () => Math.sqrt(-2 * Math.log(uniform())) * Math.cos(2 * Math.PI * uniform());
}

// The vectors of the table, cluster after cluster, and the queries, as float32.
function generated() {
  const normal = normals(20261207);
  const centres = [];
  for (let c = 0; c < CLUSTERS; c++) {
    centres.push(Array.from({ length: DIMENSIONS }, () => normal() * 10));
  }
  const vectors = [];
  for (const centre of centres) {
    for (let i = 0; i < PER_CLUSTER; i++) {
      vectors.push(Float32Array.from(centre, (x) => x + normal()));
    }
  }
  const queries = centres.map((centre) => Float32Array.from(centre, (x) => x + normal() * 0.5));
  return { vectors, queries };
}

// A table of `vectors` with the ids from `first` on.
function rows(first, vectors) {
  const schema = new arrow.Schema([
    new arrow.Field("id", new arrow.Int64(), false),
    new arrow.Field(
      "vector",
      new arrow.FixedSizeList(DIMENSIONS, new arrow.Field("item", new arrow.Float32(), true)),
      false,
    ),
  ]);
  const data = vectors.map((vector, i) => ({ id: BigInt(first + i), vector: Array.from(vector) }));
  return lancedb.makeArrowTable(data, { schema });
}

// ADDED rows whose every coordinate is `value`, far from every query.
function farRows(first, value) {
  return rows(first, Array.from({ length: ADDED }, () => new Float32Array(DIMENSIONS).fill(value)));
}

// The ids of `found`, sorted.
function ids(found) {
  return found.map((row) => Number(row.id)).sort((a, b) => a - b);
}

async function generate() {
  const { vectors, queries } = generated();
  const nearest = queries.map((query) => {
    const distances = vectors.map((vector, i) => {
      let sum = 0;
      for (let d = 0; d < DIMENSIONS; d++) {
        sum += (vector[d] - query[d]) ** 2;
      }
      return { i, sum };
    });
    distances.sort((a, b) => a.sum - b.sum || a.i - b.i);
    return distances.slice(0, K).map(({ i }) => i).sort((a, b) => a - b);
  });
  return { nearest };
}

async function create(uri) {
  const { vectors } = generated();
  const db = await lancedb.connect(uri);
  const table = await db.createTable("vectors", rows(0, vectors));
  // One partition: the k-means of more partitions starts from a random draw, and with it the
  // layout of the index and the reads of a query would change from run to run.
  await table.createIndex("vector", { config: lancedb.Index.ivfFlat({ numPartitions: 1 }) });
  return { version: await table.version(), rows: await table.countRows() };
}

async function commit(uri) {
  const first = await (await lancedb.connect(uri)).openTable("vectors");
  const second = await (await lancedb.connect(uri)).openTable("vectors");
  const seen = await second.version();
  await first.add(farRows(100000, 100.0));
  const store = new Store(uri);
  const record = store.recordKey(seen + 1);
  const committed = await store.get(record);
  // The second writer's commit record of the version after the one it saw: its own view of the
  // table, under the name of the version the first writer has just committed.
  const stale = await store.putNew(record, await store.get(store.recordKey(seen)));
  await second.add(farRows(200000, -100.0));
  const reopened = await (await lancedb.connect(uri)).openTable("vectors");
  return {
    first: await first.version(),
    stale_put: stale,
    record_kept: (await store.get(record)).equals(committed),
    second: await second.version(),
    version: await reopened.version(),
    rows: await reopened.countRows(),
  };
}

async function query(uri) {
  const { queries } = generated();
  // A session with no index or metadata cache: every query reads what it needs from the store.
  // It is given in the options: `connect(uri, options, session)` of this release leaves it out.
  const session = new lancedb.Session(0n, 0n);
  const table = await (await lancedb.connect({ uri, session })).openTable("vectors");
  const nearest = [];
  for (const vector of queries) {
    nearest.push(ids(await table.search(Array.from(vector)).limit(K).select(["id"]).toArray()));
  }
  return { nearest };
}

// The few S3 calls `commit` makes itself, signed with AWS Signature Version 4.
class Store {
  constructor(uri) {
    const parsed = new URL(uri);
    this.bucket = parsed.host;
    this.table = `${parsed.pathname.replace(/^\/+|\/+$/g, "")}/vectors.lance`;
    this.endpoint = process.env.AWS_ENDPOINT.replace(/\/+$/, "");
    this.region = process.env.AWS_REGION;
    this.keyId = process.env.AWS_ACCESS_KEY_ID;
    this.secret = process.env.AWS_SECRET_ACCESS_KEY;
  }

  // The key of the commit record of `version`: LanceDB names it by 2^64 - 1 - version, so that
  // the newest is listed first.
  recordKey(version) {
    const name = ((1n << 64n) - 1n - BigInt(version)).toString().padStart(20, "0");
    return `${this.table}/_versions/${name}.manifest`;
  }

  async get(key) {
    const answer = await this.send("GET", key, Buffer.alloc(0), {});
    if (!answer.ok) {
      throw new Error(`GET ${key}: ${answer.status}`);
    }
    return Buffer.from(await answer.arrayBuffer());
  }

  // A put of `key` that only creates it (`If-None-Match: *`); gives the HTTP status.
  async putNew(key, body) {
    const answer = await this.send("PUT", key, body, { "if-none-match": "*" });
    await answer.arrayBuffer();
    return answer.status;
  }

  send(method, key, body, extra) {
    const path = `/${this.bucket}/${key.split("/").map(encodeURIComponent).join("/")}`;
    const now = new Date().toISOString().replace(/[-:]/g, "").replace(/\.\d+/, "");
    const sha256 = (data) => crypto.createHash("sha256").update(data).digest("hex");
    const hmac = (secret, data) => crypto.createHmac("sha256", secret).update(data).digest();
    const payload = sha256(body);
    const headers = {
      host: new URL(this.endpoint).host,
      "x-amz-content-sha256": payload,
      "x-amz-date": now,
      ...extra,
    };
    const names = Object.keys(headers).sort();
    const canonical = [
      method,
      path,
      "",
      ...names.map((name) => `${name}:${headers[name]}`),
      "",
      names.join(";"),
      payload,
    ].join("\n");
    const scope = `${now.slice(0, 8)}/${this.region}/s3/aws4_request`;
    const toSign = ["AWS4-HMAC-SHA256", now, scope, sha256(canonical)].join("\n");
    let signing = Buffer.from(`AWS4${this.secret}`);
    for (const part of [now.slice(0, 8), this.region, "s3", "aws4_request"]) {
      signing = hmac(signing, part);
    }
    const signature = hmac(signing, toSign).toString("hex");
    headers.authorization =
      `AWS4-HMAC-SHA256 Credential=${this.keyId}/${scope}, ` +
      `SignedHeaders=${names.join(";")}, Signature=${signature}`;
    delete headers.host;
    return fetch(this.endpoint + path, {
      method,
      headers,
      body: method === "PUT" ? body : undefined,
    });
  }
}

// The object `value` as JSON with its keys sorted, as every command prints it.
function sortedJson(value) {
  if (Array.isArray(value)) {
    return `[${value.map(sortedJson).join(", ")}]`;
  }
  if (value !== null && typeof value === "object") {
    const keys = Object.keys(value).sort();
    return `{${keys.map((key) => `${JSON.stringify(key)}: ${sortedJson(value[key])}`).join(", ")}}`;
  }
  return JSON.stringify(value);
}

const COMMANDS = { generate, create, commit, query };

async function main() {
  const [command, uri] = process.argv.slice(2);
  const result = await COMMANDS[command](uri);
  process.stdout.write(`${sortedJson(result)}\n`);
}

main().catch((error) => {
  process.stderr.write(`${error.stack}\n`);
  process.exitCode = 1;
});
```

LanceDB 0.41.0 for Node, its native part for Linux x86_64, and the Arrow it reads tables with:

```json file=package.json
{
  "name": "lancedb-vector-example",
  "private": true,
  "description": "The client of the LanceDB example: LanceDB 0.41.0 for Node and the Arrow it reads tables with. The native part is the Linux x86_64 package alone.",
  "license": "Apache-2.0",
  "dependencies": {
    "@lancedb/lancedb": "0.41.0",
    "@lancedb/lancedb-linux-x64-gnu": "0.41.0",
    "apache-arrow": "21.2.0"
  }
}
```

Every package that installs, pinned by version and integrity hash, as npm wrote it (the entries
marked optional, LanceDB's other platforms and its embedding providers, are not installed:
`--omit=optional`):

<details>
<summary>package-lock.json</summary>

```json file=package-lock.json
{
  "name": "lancedb-vector-example",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": {
      "name": "lancedb-vector-example",
      "license": "Apache-2.0",
      "dependencies": {
        "@lancedb/lancedb": "0.41.0",
        "@lancedb/lancedb-linux-x64-gnu": "0.41.0",
        "apache-arrow": "21.2.0"
      }
    },
    "node_modules/@emnapi/runtime": {
      "version": "1.11.3",
      "resolved": "https://registry.npmjs.org/@emnapi/runtime/-/runtime-1.11.3.tgz",
      "integrity": "sha512-Xz4Tpyki7XyrpbUK1jR1AhdAdaXyhhY4lZ3neLodmhpuWfy2PAQN5B46sAiU4liOXGLkHypn/qU+jvfWSCYYLA==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "tslib": "^2.4.0"
      }
    },
    "node_modules/@huggingface/jinja": {
      "version": "0.3.4",
      "resolved": "https://registry.npmjs.org/@huggingface/jinja/-/jinja-0.3.4.tgz",
      "integrity": "sha512-kFFQWJiWwvxezKQnvH1X7GjsECcMljFx+UZK9hx6P26aVHwwidJVTB0ptLfRVZQvVkOGHoMmTGvo4nT0X9hHOA==",
      "license": "MIT",
      "optional": true,
      "engines": {
        "node": ">=18"
      }
    },
    "node_modules/@huggingface/transformers": {
      "version": "3.0.2",
      "resolved": "https://registry.npmjs.org/@huggingface/transformers/-/transformers-3.0.2.tgz",
      "integrity": "sha512-lTyS81eQazMea5UCehDGFMfdcNRZyei7XQLH5X6j4AhA/18Ka0+5qPgMxUxuZLU4xkv60aY2KNz9Yzthv6WVJg==",
      "license": "Apache-2.0",
      "optional": true,
      "dependencies": {
        "@huggingface/jinja": "^0.3.0",
        "onnxruntime-node": "1.19.2",
        "onnxruntime-web": "1.21.0-dev.20241024-d9ca84ef96",
        "sharp": "^0.33.5"
      }
    },
    "node_modules/@img/sharp-darwin-arm64": {
      "version": "0.33.5",
      "resolved": "https://registry.npmjs.org/@img/sharp-darwin-arm64/-/sharp-darwin-arm64-0.33.5.tgz",
      "integrity": "sha512-UT4p+iz/2H4twwAoLCqfA9UH5pI6DggwKEGuaPy7nCVQ8ZsiY5PIcrRvD1DzuY3qYL07NtIQcWnBSY/heikIFQ==",
      "cpu": [
        "arm64"
      ],
      "license": "Apache-2.0",
      "optional": true,
      "os": [
        "darwin"
      ],
      "engines": {
        "node": "^18.17.0 || ^20.3.0 || >=21.0.0"
      },
      "funding": {
        "url": "https://opencollective.com/libvips"
      },
      "optionalDependencies": {
        "@img/sharp-libvips-darwin-arm64": "1.0.4"
      }
    },
    "node_modules/@img/sharp-darwin-x64": {
      "version": "0.33.5",
      "resolved": "https://registry.npmjs.org/@img/sharp-darwin-x64/-/sharp-darwin-x64-0.33.5.tgz",
      "integrity": "sha512-fyHac4jIc1ANYGRDxtiqelIbdWkIuQaI84Mv45KvGRRxSAa7o7d1ZKAOBaYbnepLC1WqxfpimdeWfvqqSGwR2Q==",
      "cpu": [
        "x64"
      ],
      "license": "Apache-2.0",
      "optional": true,
      "os": [
        "darwin"
      ],
      "engines": {
        "node": "^18.17.0 || ^20.3.0 || >=21.0.0"
      },
      "funding": {
        "url": "https://opencollective.com/libvips"
      },
      "optionalDependencies": {
        "@img/sharp-libvips-darwin-x64": "1.0.4"
      }
    },
    "node_modules/@img/sharp-libvips-darwin-arm64": {
      "version": "1.0.4",
      "resolved": "https://registry.npmjs.org/@img/sharp-libvips-darwin-arm64/-/sharp-libvips-darwin-arm64-1.0.4.tgz",
      "integrity": "sha512-XblONe153h0O2zuFfTAbQYAX2JhYmDHeWikp1LM9Hul9gVPjFY427k6dFEcOL72O01QxQsWi761svJ/ev9xEDg==",
      "cpu": [
        "arm64"
      ],
      "license": "LGPL-3.0-or-later",
      "optional": true,
      "os": [
        "darwin"
      ],
      "funding": {
        "url": "https://opencollective.com/libvips"
      }
    },
    "node_modules/@img/sharp-libvips-darwin-x64": {
      "version": "1.0.4",
      "resolved": "https://registry.npmjs.org/@img/sharp-libvips-darwin-x64/-/sharp-libvips-darwin-x64-1.0.4.tgz",
      "integrity": "sha512-xnGR8YuZYfJGmWPvmlunFaWJsb9T/AO2ykoP3Fz/0X5XV2aoYBPkX6xqCQvUTKKiLddarLaxpzNe+b1hjeWHAQ==",
      "cpu": [
        "x64"
      ],
      "license": "LGPL-3.0-or-later",
      "optional": true,
      "os": [
        "darwin"
      ],
      "funding": {
        "url": "https://opencollective.com/libvips"
      }
    },
    "node_modules/@img/sharp-libvips-linux-arm": {
      "version": "1.0.5",
      "resolved": "https://registry.npmjs.org/@img/sharp-libvips-linux-arm/-/sharp-libvips-linux-arm-1.0.5.tgz",
      "integrity": "sha512-gvcC4ACAOPRNATg/ov8/MnbxFDJqf/pDePbBnuBDcjsI8PssmjoKMAz4LtLaVi+OnSb5FK/yIOamqDwGmXW32g==",
      "cpu": [
        "arm"
      ],
      "license": "LGPL-3.0-or-later",
      "optional": true,
      "os": [
        "linux"
      ],
      "funding": {
        "url": "https://opencollective.com/libvips"
      }
    },
    "node_modules/@img/sharp-libvips-linux-arm64": {
      "version": "1.0.4",
      "resolved": "https://registry.npmjs.org/@img/sharp-libvips-linux-arm64/-/sharp-libvips-linux-arm64-1.0.4.tgz",
      "integrity": "sha512-9B+taZ8DlyyqzZQnoeIvDVR/2F4EbMepXMc/NdVbkzsJbzkUjhXv/70GQJ7tdLA4YJgNP25zukcxpX2/SueNrA==",
      "cpu": [
        "arm64"
      ],
      "license": "LGPL-3.0-or-later",
      "optional": true,
      "os": [
        "linux"
      ],
      "funding": {
        "url": "https://opencollective.com/libvips"
      }
    },
    "node_modules/@img/sharp-libvips-linux-s390x": {
      "version": "1.0.4",
      "resolved": "https://registry.npmjs.org/@img/sharp-libvips-linux-s390x/-/sharp-libvips-linux-s390x-1.0.4.tgz",
      "integrity": "sha512-u7Wz6ntiSSgGSGcjZ55im6uvTrOxSIS8/dgoVMoiGE9I6JAfU50yH5BoDlYA1tcuGS7g/QNtetJnxA6QEsCVTA==",
      "cpu": [
        "s390x"
      ],
      "license": "LGPL-3.0-or-later",
      "optional": true,
      "os": [
        "linux"
      ],
      "funding": {
        "url": "https://opencollective.com/libvips"
      }
    },
    "node_modules/@img/sharp-libvips-linux-x64": {
      "version": "1.0.4",
      "resolved": "https://registry.npmjs.org/@img/sharp-libvips-linux-x64/-/sharp-libvips-linux-x64-1.0.4.tgz",
      "integrity": "sha512-MmWmQ3iPFZr0Iev+BAgVMb3ZyC4KeFc3jFxnNbEPas60e1cIfevbtuyf9nDGIzOaW9PdnDciJm+wFFaTlj5xYw==",
      "cpu": [
        "x64"
      ],
      "license": "LGPL-3.0-or-later",
      "optional": true,
      "os": [
        "linux"
      ],
      "funding": {
        "url": "https://opencollective.com/libvips"
      }
    },
    "node_modules/@img/sharp-libvips-linuxmusl-arm64": {
      "version": "1.0.4",
      "resolved": "https://registry.npmjs.org/@img/sharp-libvips-linuxmusl-arm64/-/sharp-libvips-linuxmusl-arm64-1.0.4.tgz",
      "integrity": "sha512-9Ti+BbTYDcsbp4wfYib8Ctm1ilkugkA/uscUn6UXK1ldpC1JjiXbLfFZtRlBhjPZ5o1NCLiDbg8fhUPKStHoTA==",
      "cpu": [
        "arm64"
      ],
      "license": "LGPL-3.0-or-later",
      "optional": true,
      "os": [
        "linux"
      ],
      "funding": {
        "url": "https://opencollective.com/libvips"
      }
    },
    "node_modules/@img/sharp-libvips-linuxmusl-x64": {
      "version": "1.0.4",
      "resolved": "https://registry.npmjs.org/@img/sharp-libvips-linuxmusl-x64/-/sharp-libvips-linuxmusl-x64-1.0.4.tgz",
      "integrity": "sha512-viYN1KX9m+/hGkJtvYYp+CCLgnJXwiQB39damAO7WMdKWlIhmYTfHjwSbQeUK/20vY154mwezd9HflVFM1wVSw==",
      "cpu": [
        "x64"
      ],
      "license": "LGPL-3.0-or-later",
      "optional": true,
      "os": [
        "linux"
      ],
      "funding": {
        "url": "https://opencollective.com/libvips"
      }
    },
    "node_modules/@img/sharp-linux-arm": {
      "version": "0.33.5",
      "resolved": "https://registry.npmjs.org/@img/sharp-linux-arm/-/sharp-linux-arm-0.33.5.tgz",
      "integrity": "sha512-JTS1eldqZbJxjvKaAkxhZmBqPRGmxgu+qFKSInv8moZ2AmT5Yib3EQ1c6gp493HvrvV8QgdOXdyaIBrhvFhBMQ==",
      "cpu": [
        "arm"
      ],
      "license": "Apache-2.0",
      "optional": true,
      "os": [
        "linux"
      ],
      "engines": {
        "node": "^18.17.0 || ^20.3.0 || >=21.0.0"
      },
      "funding": {
        "url": "https://opencollective.com/libvips"
      },
      "optionalDependencies": {
        "@img/sharp-libvips-linux-arm": "1.0.5"
      }
    },
    "node_modules/@img/sharp-linux-arm64": {
      "version": "0.33.5",
      "resolved": "https://registry.npmjs.org/@img/sharp-linux-arm64/-/sharp-linux-arm64-0.33.5.tgz",
      "integrity": "sha512-JMVv+AMRyGOHtO1RFBiJy/MBsgz0x4AWrT6QoEVVTyh1E39TrCUpTRI7mx9VksGX4awWASxqCYLCV4wBZHAYxA==",
      "cpu": [
        "arm64"
      ],
      "license": "Apache-2.0",
      "optional": true,
      "os": [
        "linux"
      ],
      "engines": {
        "node": "^18.17.0 || ^20.3.0 || >=21.0.0"
      },
      "funding": {
        "url": "https://opencollective.com/libvips"
      },
      "optionalDependencies": {
        "@img/sharp-libvips-linux-arm64": "1.0.4"
      }
    },
    "node_modules/@img/sharp-linux-s390x": {
      "version": "0.33.5",
      "resolved": "https://registry.npmjs.org/@img/sharp-linux-s390x/-/sharp-linux-s390x-0.33.5.tgz",
      "integrity": "sha512-y/5PCd+mP4CA/sPDKl2961b+C9d+vPAveS33s6Z3zfASk2j5upL6fXVPZi7ztePZ5CuH+1kW8JtvxgbuXHRa4Q==",
      "cpu": [
        "s390x"
      ],
      "license": "Apache-2.0",
      "optional": true,
      "os": [
        "linux"
      ],
      "engines": {
        "node": "^18.17.0 || ^20.3.0 || >=21.0.0"
      },
      "funding": {
        "url": "https://opencollective.com/libvips"
      },
      "optionalDependencies": {
        "@img/sharp-libvips-linux-s390x": "1.0.4"
      }
    },
    "node_modules/@img/sharp-linux-x64": {
      "version": "0.33.5",
      "resolved": "https://registry.npmjs.org/@img/sharp-linux-x64/-/sharp-linux-x64-0.33.5.tgz",
      "integrity": "sha512-opC+Ok5pRNAzuvq1AG0ar+1owsu842/Ab+4qvU879ippJBHvyY5n2mxF1izXqkPYlGuP/M556uh53jRLJmzTWA==",
      "cpu": [
        "x64"
      ],
      "license": "Apache-2.0",
      "optional": true,
      "os": [
        "linux"
      ],
      "engines": {
        "node": "^18.17.0 || ^20.3.0 || >=21.0.0"
      },
      "funding": {
        "url": "https://opencollective.com/libvips"
      },
      "optionalDependencies": {
        "@img/sharp-libvips-linux-x64": "1.0.4"
      }
    },
    "node_modules/@img/sharp-linuxmusl-arm64": {
      "version": "0.33.5",
      "resolved": "https://registry.npmjs.org/@img/sharp-linuxmusl-arm64/-/sharp-linuxmusl-arm64-0.33.5.tgz",
      "integrity": "sha512-XrHMZwGQGvJg2V/oRSUfSAfjfPxO+4DkiRh6p2AFjLQztWUuY/o8Mq0eMQVIY7HJ1CDQUJlxGGZRw1a5bqmd1g==",
      "cpu": [
        "arm64"
      ],
      "license": "Apache-2.0",
      "optional": true,
      "os": [
        "linux"
      ],
      "engines": {
        "node": "^18.17.0 || ^20.3.0 || >=21.0.0"
      },
      "funding": {
        "url": "https://opencollective.com/libvips"
      },
      "optionalDependencies": {
        "@img/sharp-libvips-linuxmusl-arm64": "1.0.4"
      }
    },
    "node_modules/@img/sharp-linuxmusl-x64": {
      "version": "0.33.5",
      "resolved": "https://registry.npmjs.org/@img/sharp-linuxmusl-x64/-/sharp-linuxmusl-x64-0.33.5.tgz",
      "integrity": "sha512-WT+d/cgqKkkKySYmqoZ8y3pxx7lx9vVejxW/W4DOFMYVSkErR+w7mf2u8m/y4+xHe7yY9DAXQMWQhpnMuFfScw==",
      "cpu": [
        "x64"
      ],
      "license": "Apache-2.0",
      "optional": true,
      "os": [
        "linux"
      ],
      "engines": {
        "node": "^18.17.0 || ^20.3.0 || >=21.0.0"
      },
      "funding": {
        "url": "https://opencollective.com/libvips"
      },
      "optionalDependencies": {
        "@img/sharp-libvips-linuxmusl-x64": "1.0.4"
      }
    },
    "node_modules/@img/sharp-wasm32": {
      "version": "0.33.5",
      "resolved": "https://registry.npmjs.org/@img/sharp-wasm32/-/sharp-wasm32-0.33.5.tgz",
      "integrity": "sha512-ykUW4LVGaMcU9lu9thv85CbRMAwfeadCJHRsg2GmeRa/cJxsVY9Rbd57JcMxBkKHag5U/x7TSBpScF4U8ElVzg==",
      "cpu": [
        "wasm32"
      ],
      "license": "Apache-2.0 AND LGPL-3.0-or-later AND MIT",
      "optional": true,
      "dependencies": {
        "@emnapi/runtime": "^1.2.0"
      },
      "engines": {
        "node": "^18.17.0 || ^20.3.0 || >=21.0.0"
      },
      "funding": {
        "url": "https://opencollective.com/libvips"
      }
    },
    "node_modules/@img/sharp-win32-ia32": {
      "version": "0.33.5",
      "resolved": "https://registry.npmjs.org/@img/sharp-win32-ia32/-/sharp-win32-ia32-0.33.5.tgz",
      "integrity": "sha512-T36PblLaTwuVJ/zw/LaH0PdZkRz5rd3SmMHX8GSmR7vtNSP5Z6bQkExdSK7xGWyxLw4sUknBuugTelgw2faBbQ==",
      "cpu": [
        "ia32"
      ],
      "license": "Apache-2.0 AND LGPL-3.0-or-later",
      "optional": true,
      "os": [
        "win32"
      ],
      "engines": {
        "node": "^18.17.0 || ^20.3.0 || >=21.0.0"
      },
      "funding": {
        "url": "https://opencollective.com/libvips"
      }
    },
    "node_modules/@img/sharp-win32-x64": {
      "version": "0.33.5",
      "resolved": "https://registry.npmjs.org/@img/sharp-win32-x64/-/sharp-win32-x64-0.33.5.tgz",
      "integrity": "sha512-MpY/o8/8kj+EcnxwvrP4aTJSWw/aZ7JIGR4aBeZkZw5B7/Jn+tY9/VNwtcoGmdT7GfggGIU4kygOMSbYnOrAbg==",
      "cpu": [
        "x64"
      ],
      "license": "Apache-2.0 AND LGPL-3.0-or-later",
      "optional": true,
      "os": [
        "win32"
      ],
      "engines": {
        "node": "^18.17.0 || ^20.3.0 || >=21.0.0"
      },
      "funding": {
        "url": "https://opencollective.com/libvips"
      }
    },
    "node_modules/@isaacs/fs-minipass": {
      "version": "4.0.1",
      "resolved": "https://registry.npmjs.org/@isaacs/fs-minipass/-/fs-minipass-4.0.1.tgz",
      "integrity": "sha512-wgm9Ehl2jpeqP3zw/7mo3kRHFp5MEDhqAdwy1fTGkHAwnkGOVsgpvQhL8B5n1qlb01jV3n/bI0ZfZp5lWA1k4w==",
      "license": "ISC",
      "optional": true,
      "dependencies": {
        "minipass": "^7.0.4"
      },
      "engines": {
        "node": ">=18.0.0"
      }
    },
    "node_modules/@lancedb/lancedb": {
      "version": "0.41.0",
      "resolved": "https://registry.npmjs.org/@lancedb/lancedb/-/lancedb-0.41.0.tgz",
      "integrity": "sha512-kJ5LOR7NPJIcqXq0rAZWM7hLyJ7ej97LzVI7FHTHFJM+7XExcBeEHJgslnPtba6KlD6BtmuvZYmHLKtmc+2vfA==",
      "cpu": [
        "x64",
        "arm64"
      ],
      "license": "Apache-2.0",
      "os": [
        "darwin",
        "linux",
        "win32"
      ],
      "dependencies": {
        "@opentelemetry/api": "^1.9.0",
        "reflect-metadata": "^0.2.2"
      },
      "engines": {
        "node": ">= 22"
      },
      "optionalDependencies": {
        "@huggingface/transformers": "3.0.2",
        "@lancedb/lancedb-darwin-arm64": "0.41.0",
        "@lancedb/lancedb-linux-arm64-gnu": "0.41.0",
        "@lancedb/lancedb-linux-arm64-musl": "0.41.0",
        "@lancedb/lancedb-linux-x64-gnu": "0.41.0",
        "@lancedb/lancedb-linux-x64-musl": "0.41.0",
        "@lancedb/lancedb-win32-arm64-msvc": "0.41.0",
        "@lancedb/lancedb-win32-x64-msvc": "0.41.0",
        "openai": "4.29.2"
      },
      "peerDependencies": {
        "@types/node": ">=22",
        "apache-arrow": ">=15.0.0 <22.0.0"
      },
      "peerDependenciesMeta": {
        "@types/node": {
          "optional": true
        }
      }
    },
    "node_modules/@lancedb/lancedb-darwin-arm64": {
      "version": "0.41.0",
      "resolved": "https://registry.npmjs.org/@lancedb/lancedb-darwin-arm64/-/lancedb-darwin-arm64-0.41.0.tgz",
      "integrity": "sha512-Q1dRAD9LmZ12CCuXqZRJDJutkmw2c/X5c18Cf2PMwiYRKJlV/jWLMCvgUp0IdYq+X9r20P+nuKjiHxAsOcHuAg==",
      "cpu": [
        "arm64"
      ],
      "license": "Apache-2.0",
      "optional": true,
      "os": [
        "darwin"
      ],
      "engines": {
        "node": ">= 18"
      }
    },
    "node_modules/@lancedb/lancedb-linux-arm64-gnu": {
      "version": "0.41.0",
      "resolved": "https://registry.npmjs.org/@lancedb/lancedb-linux-arm64-gnu/-/lancedb-linux-arm64-gnu-0.41.0.tgz",
      "integrity": "sha512-dH8h+8BNwO6fYPE2IStGYifzxun31eBiMsayI9hY3/hIK9FAxZnndwC08CvvZ0cCn9/tS1FKUSiVSk0hnf1JiA==",
      "cpu": [
        "arm64"
      ],
      "license": "Apache-2.0",
      "optional": true,
      "os": [
        "linux"
      ],
      "engines": {
        "node": ">= 18"
      }
    },
    "node_modules/@lancedb/lancedb-linux-arm64-musl": {
      "version": "0.41.0",
      "resolved": "https://registry.npmjs.org/@lancedb/lancedb-linux-arm64-musl/-/lancedb-linux-arm64-musl-0.41.0.tgz",
      "integrity": "sha512-Zm9waR7WMmCROWupHov1X4sZ1099l1JWxErbr/I0RKZUJGvuPm+UzroIgkQCfWYxtoUkg3t2nM6mu1U1oGnLJg==",
      "cpu": [
        "arm64"
      ],
      "license": "Apache-2.0",
      "optional": true,
      "os": [
        "linux"
      ],
      "engines": {
        "node": ">= 18"
      }
    },
    "node_modules/@lancedb/lancedb-linux-x64-gnu": {
      "version": "0.41.0",
      "resolved": "https://registry.npmjs.org/@lancedb/lancedb-linux-x64-gnu/-/lancedb-linux-x64-gnu-0.41.0.tgz",
      "integrity": "sha512-M2k8elKQxbUxmKLiekBRGUTupdHh+Hdc/riYkhT3TQwMxsg7w6kwU9fleooKVahRD+e7YxdzY+7dwd69gPlu0w==",
      "cpu": [
        "x64"
      ],
      "license": "Apache-2.0",
      "os": [
        "linux"
      ],
      "engines": {
        "node": ">= 18"
      }
    },
    "node_modules/@lancedb/lancedb-linux-x64-musl": {
      "version": "0.41.0",
      "resolved": "https://registry.npmjs.org/@lancedb/lancedb-linux-x64-musl/-/lancedb-linux-x64-musl-0.41.0.tgz",
      "integrity": "sha512-mgWiXSqg9ikg0aSbOyXfzBwQleVKTSapqvvQQgKSKXxJElRe3vXGPLwr78bnb+SQN051Kjh4a9W9JQS3yCo4ng==",
      "cpu": [
        "x64"
      ],
      "license": "Apache-2.0",
      "optional": true,
      "os": [
        "linux"
      ],
      "engines": {
        "node": ">= 18"
      }
    },
    "node_modules/@lancedb/lancedb-win32-arm64-msvc": {
      "version": "0.41.0",
      "resolved": "https://registry.npmjs.org/@lancedb/lancedb-win32-arm64-msvc/-/lancedb-win32-arm64-msvc-0.41.0.tgz",
      "integrity": "sha512-lc8YyEBK2GeoKk6sfBbRQAe20I0f7SLfLP+B4NZ2q8hamcvaNDpWC82bD7813q3T34Hp/ORGNBYTb+m571+N2w==",
      "cpu": [
        "arm64"
      ],
      "license": "Apache-2.0",
      "optional": true,
      "os": [
        "win32"
      ],
      "engines": {
        "node": ">= 18"
      }
    },
    "node_modules/@lancedb/lancedb-win32-x64-msvc": {
      "version": "0.41.0",
      "resolved": "https://registry.npmjs.org/@lancedb/lancedb-win32-x64-msvc/-/lancedb-win32-x64-msvc-0.41.0.tgz",
      "integrity": "sha512-tLKdFMcWR9ayVPcZdIpPsPr3M35JsB42i/FIkRPdI9vMtqiIbd4Fm1DraeSsdeStmN6NUabNVvLUsqg4CSrbzQ==",
      "cpu": [
        "x64"
      ],
      "license": "Apache-2.0",
      "optional": true,
      "os": [
        "win32"
      ],
      "engines": {
        "node": ">= 18"
      }
    },
    "node_modules/@opentelemetry/api": {
      "version": "1.10.0",
      "resolved": "https://registry.npmjs.org/@opentelemetry/api/-/api-1.10.0.tgz",
      "integrity": "sha512-lMkyes8iHrG+mk6WH7X70MdCLI2RS0FwNBY1PyQ8UemaijE2m5mv5A0Niy3HtbYTFrgkUEQjFMXmSAk2hQDuPQ==",
      "license": "Apache-2.0",
      "engines": {
        "node": ">=8.0.0"
      }
    },
    "node_modules/@protobufjs/aspromise": {
      "version": "1.1.2",
      "resolved": "https://registry.npmjs.org/@protobufjs/aspromise/-/aspromise-1.1.2.tgz",
      "integrity": "sha512-j+gKExEuLmKwvz3OgROXtrJ2UG2x8Ch2YZUxahh+s1F2HZ+wAceUNLkvy6zKCPVRkU++ZWQrdxsUeQXmcg4uoQ==",
      "license": "BSD-3-Clause",
      "optional": true
    },
    "node_modules/@protobufjs/base64": {
      "version": "1.1.2",
      "resolved": "https://registry.npmjs.org/@protobufjs/base64/-/base64-1.1.2.tgz",
      "integrity": "sha512-AZkcAA5vnN/v4PDqKyMR5lx7hZttPDgClv83E//FMNhR2TMcLUhfRUBHCmSl0oi9zMgDDqRUJkSxO3wm85+XLg==",
      "license": "BSD-3-Clause",
      "optional": true
    },
    "node_modules/@protobufjs/codegen": {
      "version": "2.0.5",
      "resolved": "https://registry.npmjs.org/@protobufjs/codegen/-/codegen-2.0.5.tgz",
      "integrity": "sha512-zgXFLzW3Ap33e6d0Wlj4MGIm6Ce8O89n/apUaGNB/jx+hw+ruWEp7EwGUshdLKVRCxZW12fp9r40E1mQrf/34g==",
      "license": "BSD-3-Clause",
      "optional": true
    },
    "node_modules/@protobufjs/eventemitter": {
      "version": "1.1.1",
      "resolved": "https://registry.npmjs.org/@protobufjs/eventemitter/-/eventemitter-1.1.1.tgz",
      "integrity": "sha512-vW1GmwMZNnL+gMRaovlh9yZX74kc+TTU3FObkkurpMaRtBfLP3ldjS9KQWlwZgraRE0+dheEEoAxdzcJQ8eXZg==",
      "license": "BSD-3-Clause",
      "optional": true
    },
    "node_modules/@protobufjs/fetch": {
      "version": "1.1.1",
      "resolved": "https://registry.npmjs.org/@protobufjs/fetch/-/fetch-1.1.1.tgz",
      "integrity": "sha512-GpptLrs57adMSuHi3VNj0mAF8dwh36LMaYF6XyJ6JMWlVsc+t42tm1HSEDmOs3A8fC9yyeisgLhsTVQokOZ0zw==",
      "license": "BSD-3-Clause",
      "optional": true,
      "dependencies": {
        "@protobufjs/aspromise": "^1.1.1"
      }
    },
    "node_modules/@protobufjs/float": {
      "version": "1.0.2",
      "resolved": "https://registry.npmjs.org/@protobufjs/float/-/float-1.0.2.tgz",
      "integrity": "sha512-Ddb+kVXlXst9d+R9PfTIxh1EdNkgoRe5tOX6t01f1lYWOvJnSPDBlG241QLzcyPdoNTsblLUdujGSE4RzrTZGQ==",
      "license": "BSD-3-Clause",
      "optional": true
    },
    "node_modules/@protobufjs/path": {
      "version": "1.1.2",
      "resolved": "https://registry.npmjs.org/@protobufjs/path/-/path-1.1.2.tgz",
      "integrity": "sha512-6JOcJ5Tm08dOHAbdR3GrvP+yUUfkjG5ePsHYczMFLq3ZmMkAD98cDgcT2iA1lJ9NVwFd4tH/iSSoe44YWkltEA==",
      "license": "BSD-3-Clause",
      "optional": true
    },
    "node_modules/@protobufjs/pool": {
      "version": "1.1.0",
      "resolved": "https://registry.npmjs.org/@protobufjs/pool/-/pool-1.1.0.tgz",
      "integrity": "sha512-0kELaGSIDBKvcgS4zkjz1PeddatrjYcmMWOlAuAPwAeccUrPHdUqo/J6LiymHHEiJT5NrF1UVwxY14f+fy4WQw==",
      "license": "BSD-3-Clause",
      "optional": true
    },
    "node_modules/@protobufjs/utf8": {
      "version": "1.1.2",
      "resolved": "https://registry.npmjs.org/@protobufjs/utf8/-/utf8-1.1.2.tgz",
      "integrity": "sha512-b1UQwcEZ4yCnMCD8DAL1VlbvBJE9/IX4FTIp7BG1xYpf29SLazLSrqUkj4w7Y5y7cCVP6E5tcqqcI0xemPkHug==",
      "license": "BSD-3-Clause",
      "optional": true
    },
    "node_modules/@types/node": {
      "version": "25.9.12",
      "resolved": "https://registry.npmjs.org/@types/node/-/node-25.9.12.tgz",
      "integrity": "sha512-49uWGmIcvfuuEnFIm83Pn7MGcDvdY8UQ3v3DF4O0ouWbElWTaT/HudacSntQwFrnLAgiMoKtXEVV5dFC+DZ2cQ==",
      "license": "MIT",
      "dependencies": {
        "undici-types": ">=7.24.0 <7.24.7"
      }
    },
    "node_modules/@types/node-fetch": {
      "version": "2.6.13",
      "resolved": "https://registry.npmjs.org/@types/node-fetch/-/node-fetch-2.6.13.tgz",
      "integrity": "sha512-QGpRVpzSaUs30JBSGPjOg4Uveu384erbHBoT1zeONvyCfwQxIkUshLAOqN/k9EjGviPRmWTTe6aH2qySWKTVSw==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "@types/node": "*",
        "form-data": "^4.0.4"
      }
    },
    "node_modules/abort-controller": {
      "version": "3.0.0",
      "resolved": "https://registry.npmjs.org/abort-controller/-/abort-controller-3.0.0.tgz",
      "integrity": "sha512-h8lQ8tacZYnR3vNQTgibj+tODHI5/+l06Au2Pcriv/Gmet0eaj4TwWH41sO9wnHDiQsEj19q0drzdWdeAHtweg==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "event-target-shim": "^5.0.0"
      },
      "engines": {
        "node": ">=6.5"
      }
    },
    "node_modules/agentkeepalive": {
      "version": "4.6.0",
      "resolved": "https://registry.npmjs.org/agentkeepalive/-/agentkeepalive-4.6.0.tgz",
      "integrity": "sha512-kja8j7PjmncONqaTsB8fQ+wE2mSU2DJ9D4XKoJ5PFWIdRMa6SLSN1ff4mOr4jCbfRSsxR4keIiySJU0N9T5hIQ==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "humanize-ms": "^1.2.1"
      },
      "engines": {
        "node": ">= 8.0.0"
      }
    },
    "node_modules/apache-arrow": {
      "version": "21.2.0",
      "resolved": "https://registry.npmjs.org/apache-arrow/-/apache-arrow-21.2.0.tgz",
      "integrity": "sha512-Hxe6Agq26gQOM954qpzYSllJBPJl+e16U5CkfuMUhLrNba+5nKkttIVlflaovN6oaTratqMGAO8H5u/aNhmHWQ==",
      "license": "Apache-2.0",
      "dependencies": {
        "@types/node": "^25.2.0",
        "flatbuffers": "^25.1.24",
        "json-with-bigint": "^3.5.3",
        "tslib": "^2.6.2"
      },
      "bin": {
        "arrow2csv": "bin/arrow2csv.js"
      }
    },
    "node_modules/asynckit": {
      "version": "0.4.0",
      "resolved": "https://registry.npmjs.org/asynckit/-/asynckit-0.4.0.tgz",
      "integrity": "sha512-Oei9OH4tRh0YqU3GxhX79dM/mwVgvbZJaSNaRk+bshkj0S5cfHcgYakreBjrHwatXKbz+IoIdYLxrKim2MjW0Q==",
      "license": "MIT",
      "optional": true
    },
    "node_modules/base-64": {
      "version": "0.1.0",
      "resolved": "https://registry.npmjs.org/base-64/-/base-64-0.1.0.tgz",
      "integrity": "sha512-Y5gU45svrR5tI2Vt/X9GPd3L0HNIKzGu202EjxrXMpuc2V2CiKgemAbUUsqYmZJvPtCXoUKjNZwBJzsNScUbXA==",
      "optional": true
    },
    "node_modules/call-bind-apply-helpers": {
      "version": "1.0.2",
      "resolved": "https://registry.npmjs.org/call-bind-apply-helpers/-/call-bind-apply-helpers-1.0.2.tgz",
      "integrity": "sha512-Sp1ablJ0ivDkSzjcaJdxEunN5/XvksFJ2sMBFfq6x0ryhQV/2b/KwFe21cMpmHtPOSij8K99/wSfoEuTObmuMQ==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "es-errors": "^1.3.0",
        "function-bind": "^1.1.2"
      },
      "engines": {
        "node": ">= 0.4"
      }
    },
    "node_modules/charenc": {
      "version": "0.0.2",
      "resolved": "https://registry.npmjs.org/charenc/-/charenc-0.0.2.tgz",
      "integrity": "sha512-yrLQ/yVUFXkzg7EDQsPieE/53+0RlaWTs+wBrvW36cyilJ2SaDWfl4Yj7MtLTXleV9uEKefbAGUPv2/iWSooRA==",
      "license": "BSD-3-Clause",
      "optional": true,
      "engines": {
        "node": "*"
      }
    },
    "node_modules/chownr": {
      "version": "3.0.0",
      "resolved": "https://registry.npmjs.org/chownr/-/chownr-3.0.0.tgz",
      "integrity": "sha512-+IxzY9BZOQd/XuYPRmrvEVjF/nqj5kgT4kEq7VofrDoM1MxoRjEWkrCC3EtLi59TVawxTAn+orJwFQcrqEN1+g==",
      "license": "BlueOak-1.0.0",
      "optional": true,
      "engines": {
        "node": ">=18"
      }
    },
    "node_modules/color": {
      "version": "4.2.3",
      "resolved": "https://registry.npmjs.org/color/-/color-4.2.3.tgz",
      "integrity": "sha512-1rXeuUUiGGrykh+CeBdu5Ie7OJwinCgQY0bc7GCRxy5xVHy+moaqkpL/jqQq0MtQOeYcrqEz4abc5f0KtU7W4A==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "color-convert": "^2.0.1",
        "color-string": "^1.9.0"
      },
      "engines": {
        "node": ">=12.5.0"
      }
    },
    "node_modules/color-convert": {
      "version": "2.0.1",
      "resolved": "https://registry.npmjs.org/color-convert/-/color-convert-2.0.1.tgz",
      "integrity": "sha512-RRECPsj7iu/xb5oKYcsFHSppFNnsj/52OVTRKb4zP5onXwVF3zVmmToNcOfGC+CRDpfK/U584fMg38ZHCaElKQ==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "color-name": "~1.1.4"
      },
      "engines": {
        "node": ">=7.0.0"
      }
    },
    "node_modules/color-name": {
      "version": "1.1.4",
      "resolved": "https://registry.npmjs.org/color-name/-/color-name-1.1.4.tgz",
      "integrity": "sha512-dOy+3AuW3a2wNbZHIuMZpTcgjGuLU/uBL/ubcZF9OXbDo8ff4O8yVp5Bf0efS8uEoYo5q4Fx7dY9OgQGXgAsQA==",
      "license": "MIT",
      "optional": true
    },
    "node_modules/color-string": {
      "version": "1.9.1",
      "resolved": "https://registry.npmjs.org/color-string/-/color-string-1.9.1.tgz",
      "integrity": "sha512-shrVawQFojnZv6xM40anx4CkoDP+fZsw/ZerEMsW/pyzsRbElpsL/DBVW7q3ExxwusdNXI3lXpuhEZkzs8p5Eg==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "color-name": "^1.0.0",
        "simple-swizzle": "^0.2.2"
      }
    },
    "node_modules/combined-stream": {
      "version": "1.0.8",
      "resolved": "https://registry.npmjs.org/combined-stream/-/combined-stream-1.0.8.tgz",
      "integrity": "sha512-FQN4MRfuJeHf7cBbBMJFXhKSDq+2kAArBlmRBvcvFE5BB1HZKXtSFASDhdlz9zOYwxh8lDdnvmMOe/+5cdoEdg==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "delayed-stream": "~1.0.0"
      },
      "engines": {
        "node": ">= 0.8"
      }
    },
    "node_modules/crypt": {
      "version": "0.0.2",
      "resolved": "https://registry.npmjs.org/crypt/-/crypt-0.0.2.tgz",
      "integrity": "sha512-mCxBlsHFYh9C+HVpiEacem8FEBnMXgU9gy4zmNC+SXAZNB/1idgp/aulFJ4FgCi7GPEVbfyng092GqL2k2rmow==",
      "license": "BSD-3-Clause",
      "optional": true,
      "engines": {
        "node": "*"
      }
    },
    "node_modules/delayed-stream": {
      "version": "1.0.0",
      "resolved": "https://registry.npmjs.org/delayed-stream/-/delayed-stream-1.0.0.tgz",
      "integrity": "sha512-ZySD7Nf91aLB0RxL4KGrKHBXl7Eds1DAmEdcoVawXnLD7SDhpNgtuII2aAkg7a7QS41jxPSZ17p4VdGnMHk3MQ==",
      "license": "MIT",
      "optional": true,
      "engines": {
        "node": ">=0.4.0"
      }
    },
    "node_modules/detect-libc": {
      "version": "2.1.2",
      "resolved": "https://registry.npmjs.org/detect-libc/-/detect-libc-2.1.2.tgz",
      "integrity": "sha512-Btj2BOOO83o3WyH59e8MgXsxEQVcarkUOpEYrubB0urwnN10yQ364rsiByU11nZlqWYZm05i/of7io4mzihBtQ==",
      "license": "Apache-2.0",
      "optional": true,
      "engines": {
        "node": ">=8"
      }
    },
    "node_modules/digest-fetch": {
      "version": "1.3.0",
      "resolved": "https://registry.npmjs.org/digest-fetch/-/digest-fetch-1.3.0.tgz",
      "integrity": "sha512-CGJuv6iKNM7QyZlM2T3sPAdZWd/p9zQiRNS9G+9COUCwzWFTs0Xp8NF5iePx7wtvhDykReiRRrSeNb4oMmB8lA==",
      "license": "ISC",
      "optional": true,
      "dependencies": {
        "base-64": "^0.1.0",
        "md5": "^2.3.0"
      }
    },
    "node_modules/dunder-proto": {
      "version": "1.0.1",
      "resolved": "https://registry.npmjs.org/dunder-proto/-/dunder-proto-1.0.1.tgz",
      "integrity": "sha512-KIN/nDJBQRcXw0MLVhZE9iQHmG68qAVIBg9CqmUYjmQIhgij9U5MFvrqkUL5FbtyyzZuOeOt0zdeRe4UY7ct+A==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "call-bind-apply-helpers": "^1.0.1",
        "es-errors": "^1.3.0",
        "gopd": "^1.2.0"
      },
      "engines": {
        "node": ">= 0.4"
      }
    },
    "node_modules/es-define-property": {
      "version": "1.0.1",
      "resolved": "https://registry.npmjs.org/es-define-property/-/es-define-property-1.0.1.tgz",
      "integrity": "sha512-e3nRfgfUZ4rNGL232gUgX06QNyyez04KdjFrF+LTRoOXmrOgFKDg4BCdsjW8EnT69eqdYGmRpJwiPVYNrCaW3g==",
      "license": "MIT",
      "optional": true,
      "engines": {
        "node": ">= 0.4"
      }
    },
    "node_modules/es-errors": {
      "version": "1.3.0",
      "resolved": "https://registry.npmjs.org/es-errors/-/es-errors-1.3.0.tgz",
      "integrity": "sha512-Zf5H2Kxt2xjTvbJvP2ZWLEICxA6j+hAmMzIlypy4xcBg1vKVnx89Wy0GbS+kf5cwCVFFzdCFh2XSCFNULS6csw==",
      "license": "MIT",
      "optional": true,
      "engines": {
        "node": ">= 0.4"
      }
    },
    "node_modules/es-object-atoms": {
      "version": "1.1.2",
      "resolved": "https://registry.npmjs.org/es-object-atoms/-/es-object-atoms-1.1.2.tgz",
      "integrity": "sha512-HWcBoN6NileqtSydK2FqHbS/LoDd2pqrnQHLyJzBj4kOp/ky2MWMN694xOfkK8/SnUsW2DH7EfyVlydKCsm1Zw==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "es-errors": "^1.3.0"
      },
      "engines": {
        "node": ">= 0.4"
      }
    },
    "node_modules/es-set-tostringtag": {
      "version": "2.1.0",
      "resolved": "https://registry.npmjs.org/es-set-tostringtag/-/es-set-tostringtag-2.1.0.tgz",
      "integrity": "sha512-j6vWzfrGVfyXxge+O0x5sh6cvxAog0a/4Rdd2K36zCMV5eJ+/+tOAngRO8cODMNWbVRdVlmGZQL2YS3yR8bIUA==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "es-errors": "^1.3.0",
        "get-intrinsic": "^1.2.6",
        "has-tostringtag": "^1.0.2",
        "hasown": "^2.0.2"
      },
      "engines": {
        "node": ">= 0.4"
      }
    },
    "node_modules/event-target-shim": {
      "version": "5.0.1",
      "resolved": "https://registry.npmjs.org/event-target-shim/-/event-target-shim-5.0.1.tgz",
      "integrity": "sha512-i/2XbnSz/uxRCU6+NdVJgKWDTM427+MqYbkQzD321DuCQJUqOuJKIA0IM2+W2xtYHdKOmZ4dR6fExsd4SXL+WQ==",
      "license": "MIT",
      "optional": true,
      "engines": {
        "node": ">=6"
      }
    },
    "node_modules/flatbuffers": {
      "version": "25.9.23",
      "resolved": "https://registry.npmjs.org/flatbuffers/-/flatbuffers-25.9.23.tgz",
      "integrity": "sha512-MI1qs7Lo4Syw0EOzUl0xjs2lsoeqFku44KpngfIduHBYvzm8h2+7K8YMQh1JtVVVrUvhLpNwqVi4DERegUJhPQ==",
      "license": "Apache-2.0"
    },
    "node_modules/form-data": {
      "version": "4.0.7",
      "resolved": "https://registry.npmjs.org/form-data/-/form-data-4.0.7.tgz",
      "integrity": "sha512-ih1mhUKO67ZUiadFzRnVmvt++G5h/Cvz2+NBUrxB9ll8z89J3sTnvxRWFXPNttCUE0+XYUnWm8zrBx2xJ89J5g==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "asynckit": "^0.4.0",
        "combined-stream": "^1.0.8",
        "es-set-tostringtag": "^2.1.0",
        "hasown": "^2.0.4",
        "mime-types": "^2.1.35"
      },
      "engines": {
        "node": ">= 6"
      }
    },
    "node_modules/form-data-encoder": {
      "version": "1.7.2",
      "resolved": "https://registry.npmjs.org/form-data-encoder/-/form-data-encoder-1.7.2.tgz",
      "integrity": "sha512-qfqtYan3rxrnCk1VYaA4H+Ms9xdpPqvLZa6xmMgFvhO32x7/3J/ExcTd6qpxM0vH2GdMI+poehyBZvqfMTto8A==",
      "license": "MIT",
      "optional": true
    },
    "node_modules/formdata-node": {
      "version": "4.4.1",
      "resolved": "https://registry.npmjs.org/formdata-node/-/formdata-node-4.4.1.tgz",
      "integrity": "sha512-0iirZp3uVDjVGt9p49aTaqjk84TrglENEDuqfdlZQ1roC9CWlPk6Avf8EEnZNcAqPonwkG35x4n3ww/1THYAeQ==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "node-domexception": "1.0.0",
        "web-streams-polyfill": "4.0.0-beta.3"
      },
      "engines": {
        "node": ">= 12.20"
      }
    },
    "node_modules/formdata-node/node_modules/web-streams-polyfill": {
      "version": "4.0.0-beta.3",
      "resolved": "https://registry.npmjs.org/web-streams-polyfill/-/web-streams-polyfill-4.0.0-beta.3.tgz",
      "integrity": "sha512-QW95TCTaHmsYfHDybGMwO5IJIM93I/6vTRk+daHTWFPhwh+C8Cg7j7XyKrwrj8Ib6vYXe0ocYNrmzY4xAAN6ug==",
      "license": "MIT",
      "optional": true,
      "engines": {
        "node": ">= 14"
      }
    },
    "node_modules/function-bind": {
      "version": "1.1.2",
      "resolved": "https://registry.npmjs.org/function-bind/-/function-bind-1.1.2.tgz",
      "integrity": "sha512-7XHNxH7qX9xG5mIwxkhumTox/MIRNcOgDrxWsMt2pAr23WHp6MrRlN7FBSFpCpr+oVO0F744iUgR82nJMfG2SA==",
      "license": "MIT",
      "optional": true,
      "funding": {
        "url": "https://github.com/sponsors/ljharb"
      }
    },
    "node_modules/get-intrinsic": {
      "version": "1.3.0",
      "resolved": "https://registry.npmjs.org/get-intrinsic/-/get-intrinsic-1.3.0.tgz",
      "integrity": "sha512-9fSjSaos/fRIVIp+xSJlE6lfwhES7LNtKaCBIamHsjr2na1BiABJPo0mOjjz8GJDURarmCPGqaiVg5mfjb98CQ==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "call-bind-apply-helpers": "^1.0.2",
        "es-define-property": "^1.0.1",
        "es-errors": "^1.3.0",
        "es-object-atoms": "^1.1.1",
        "function-bind": "^1.1.2",
        "get-proto": "^1.0.1",
        "gopd": "^1.2.0",
        "has-symbols": "^1.1.0",
        "hasown": "^2.0.2",
        "math-intrinsics": "^1.1.0"
      },
      "engines": {
        "node": ">= 0.4"
      },
      "funding": {
        "url": "https://github.com/sponsors/ljharb"
      }
    },
    "node_modules/get-proto": {
      "version": "1.0.1",
      "resolved": "https://registry.npmjs.org/get-proto/-/get-proto-1.0.1.tgz",
      "integrity": "sha512-sTSfBjoXBp89JvIKIefqw7U2CCebsc74kiY6awiGogKtoSGbgjYE/G/+l9sF3MWFPNc9IcoOC4ODfKHfxFmp0g==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "dunder-proto": "^1.0.1",
        "es-object-atoms": "^1.0.0"
      },
      "engines": {
        "node": ">= 0.4"
      }
    },
    "node_modules/gopd": {
      "version": "1.2.0",
      "resolved": "https://registry.npmjs.org/gopd/-/gopd-1.2.0.tgz",
      "integrity": "sha512-ZUKRh6/kUFoAiTAtTYPZJ3hw9wNxx+BIBOijnlG9PnrJsCcSjs1wyyD6vJpaYtgnzDrKYRSqf3OO6Rfa93xsRg==",
      "license": "MIT",
      "optional": true,
      "engines": {
        "node": ">= 0.4"
      },
      "funding": {
        "url": "https://github.com/sponsors/ljharb"
      }
    },
    "node_modules/guid-typescript": {
      "version": "1.0.9",
      "resolved": "https://registry.npmjs.org/guid-typescript/-/guid-typescript-1.0.9.tgz",
      "integrity": "sha512-Y8T4vYhEfwJOTbouREvG+3XDsjr8E3kIr7uf+JZ0BYloFsttiHU0WfvANVsR7TxNUJa/WpCnw/Ino/p+DeBhBQ==",
      "license": "ISC",
      "optional": true
    },
    "node_modules/has-symbols": {
      "version": "1.1.0",
      "resolved": "https://registry.npmjs.org/has-symbols/-/has-symbols-1.1.0.tgz",
      "integrity": "sha512-1cDNdwJ2Jaohmb3sg4OmKaMBwuC48sYni5HUw2DvsC8LjGTLK9h+eb1X6RyuOHe4hT0ULCW68iomhjUoKUqlPQ==",
      "license": "MIT",
      "optional": true,
      "engines": {
        "node": ">= 0.4"
      },
      "funding": {
        "url": "https://github.com/sponsors/ljharb"
      }
    },
    "node_modules/has-tostringtag": {
      "version": "1.0.2",
      "resolved": "https://registry.npmjs.org/has-tostringtag/-/has-tostringtag-1.0.2.tgz",
      "integrity": "sha512-NqADB8VjPFLM2V0VvHUewwwsw0ZWBaIdgo+ieHtK3hasLz4qeCRjYcqfB6AQrBggRKppKF8L52/VqdVsO47Dlw==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "has-symbols": "^1.0.3"
      },
      "engines": {
        "node": ">= 0.4"
      },
      "funding": {
        "url": "https://github.com/sponsors/ljharb"
      }
    },
    "node_modules/hasown": {
      "version": "2.0.4",
      "resolved": "https://registry.npmjs.org/hasown/-/hasown-2.0.4.tgz",
      "integrity": "sha512-T2UbfbBEF32wiepXIsMlTW9+dDYC6wMh/t/vYA4tuOMKqWz/n3vr1NFSxQiyP+zk2mXsoMA/i/7qV6LKut1t1A==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "function-bind": "^1.1.2"
      },
      "engines": {
        "node": ">= 0.4"
      }
    },
    "node_modules/humanize-ms": {
      "version": "1.2.1",
      "resolved": "https://registry.npmjs.org/humanize-ms/-/humanize-ms-1.2.1.tgz",
      "integrity": "sha512-Fl70vYtsAFb/C06PTS9dZBo7ihau+Tu/DNCk/OyHhea07S+aeMWpFFkUaXRa8fI+ScZbEI8dfSxwY7gxZ9SAVQ==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "ms": "^2.0.0"
      }
    },
    "node_modules/is-arrayish": {
      "version": "0.3.4",
      "resolved": "https://registry.npmjs.org/is-arrayish/-/is-arrayish-0.3.4.tgz",
      "integrity": "sha512-m6UrgzFVUYawGBh1dUsWR5M2Clqic9RVXC/9f8ceNlv2IcO9j9J/z8UoCLPqtsPBFNzEpfR3xftohbfqDx8EQA==",
      "license": "MIT",
      "optional": true
    },
    "node_modules/is-buffer": {
      "version": "1.1.6",
      "resolved": "https://registry.npmjs.org/is-buffer/-/is-buffer-1.1.6.tgz",
      "integrity": "sha512-NcdALwpXkTm5Zvvbk7owOUSvVvBKDgKP5/ewfXEznmQFfs4ZRmanOeKBTjRVjka3QFoN6XJ+9F3USqfHqTaU5w==",
      "license": "MIT",
      "optional": true
    },
    "node_modules/json-with-bigint": {
      "version": "3.5.13",
      "resolved": "https://registry.npmjs.org/json-with-bigint/-/json-with-bigint-3.5.13.tgz",
      "integrity": "sha512-kNq8c0VHwiWTX8JjrEWtav+XbzVp4Du/Oiv5gYoz43fU9f42FNi8JXpNnqC+FHfu54VSxsfrJ+1ObKcQ2r5DGQ==",
      "license": "MIT"
    },
    "node_modules/long": {
      "version": "5.3.2",
      "resolved": "https://registry.npmjs.org/long/-/long-5.3.2.tgz",
      "integrity": "sha512-mNAgZ1GmyNhD7AuqnTG3/VQ26o760+ZYBPKjPvugO8+nLbYfX6TVpJPseBvopbdY+qpZ/lKUnmEc1LeZYS3QAA==",
      "license": "Apache-2.0",
      "optional": true
    },
    "node_modules/math-intrinsics": {
      "version": "1.1.0",
      "resolved": "https://registry.npmjs.org/math-intrinsics/-/math-intrinsics-1.1.0.tgz",
      "integrity": "sha512-/IXtbwEk5HTPyEwyKX6hGkYXxM9nbj64B+ilVJnC/R6B0pH5G4V3b0pVbL7DBj4tkhBAppbQUlf6F6Xl9LHu1g==",
      "license": "MIT",
      "optional": true,
      "engines": {
        "node": ">= 0.4"
      }
    },
    "node_modules/md5": {
      "version": "2.3.0",
      "resolved": "https://registry.npmjs.org/md5/-/md5-2.3.0.tgz",
      "integrity": "sha512-T1GITYmFaKuO91vxyoQMFETst+O71VUPEU3ze5GNzDm0OWdP8v1ziTaAEPUr/3kLsY3Sftgz242A1SetQiDL7g==",
      "license": "BSD-3-Clause",
      "optional": true,
      "dependencies": {
        "charenc": "0.0.2",
        "crypt": "0.0.2",
        "is-buffer": "~1.1.6"
      }
    },
    "node_modules/mime-db": {
      "version": "1.52.0",
      "resolved": "https://registry.npmjs.org/mime-db/-/mime-db-1.52.0.tgz",
      "integrity": "sha512-sPU4uV7dYlvtWJxwwxHD0PuihVNiE7TyAbQ5SWxDCB9mUYvOgroQOwYQQOKPJ8CIbE+1ETVlOoK1UC2nU3gYvg==",
      "license": "MIT",
      "optional": true,
      "engines": {
        "node": ">= 0.6"
      }
    },
    "node_modules/mime-types": {
      "version": "2.1.35",
      "resolved": "https://registry.npmjs.org/mime-types/-/mime-types-2.1.35.tgz",
      "integrity": "sha512-ZDY+bPm5zTTF+YpCrAU9nK0UgICYPT0QtT1NZWFv4s++TNkcgVaT0g6+4R2uI4MjQjzysHB1zxuWL50hzaeXiw==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "mime-db": "1.52.0"
      },
      "engines": {
        "node": ">= 0.6"
      }
    },
    "node_modules/minipass": {
      "version": "7.1.3",
      "resolved": "https://registry.npmjs.org/minipass/-/minipass-7.1.3.tgz",
      "integrity": "sha512-tEBHqDnIoM/1rXME1zgka9g6Q2lcoCkxHLuc7ODJ5BxbP5d4c2Z5cGgtXAku59200Cx7diuHTOYfSBD8n6mm8A==",
      "license": "BlueOak-1.0.0",
      "optional": true,
      "engines": {
        "node": ">=16 || 14 >=14.17"
      }
    },
    "node_modules/minizlib": {
      "version": "3.1.0",
      "resolved": "https://registry.npmjs.org/minizlib/-/minizlib-3.1.0.tgz",
      "integrity": "sha512-KZxYo1BUkWD2TVFLr0MQoM8vUUigWD3LlD83a/75BqC+4qE0Hb1Vo5v1FgcfaNXvfXzr+5EhQ6ing/CaBijTlw==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "minipass": "^7.1.2"
      },
      "engines": {
        "node": ">= 18"
      }
    },
    "node_modules/ms": {
      "version": "2.1.3",
      "resolved": "https://registry.npmjs.org/ms/-/ms-2.1.3.tgz",
      "integrity": "sha512-6FlzubTLZG3J2a/NVCAleEhjzq5oxgHyaCU9yYXvcLsvoVaHJq/s5xXI6/XXP6tz7R9xAOtHnSO/tXtF3WRTlA==",
      "license": "MIT",
      "optional": true
    },
    "node_modules/node-domexception": {
      "version": "1.0.0",
      "resolved": "https://registry.npmjs.org/node-domexception/-/node-domexception-1.0.0.tgz",
      "integrity": "sha512-/jKZoMpw0F8GRwl4/eLROPA3cfcXtLApP0QzLmUT/HuPCZWyB7IY9ZrMeKw2O/nFIqPQB3PVM9aYm0F312AXDQ==",
      "deprecated": "Use your platform's native DOMException instead",
      "funding": [
        {
          "type": "github",
          "url": "https://github.com/sponsors/jimmywarting"
        },
        {
          "type": "github",
          "url": "https://paypal.me/jimmywarting"
        }
      ],
      "license": "MIT",
      "optional": true,
      "engines": {
        "node": ">=10.5.0"
      }
    },
    "node_modules/node-fetch": {
      "version": "2.7.0",
      "resolved": "https://registry.npmjs.org/node-fetch/-/node-fetch-2.7.0.tgz",
      "integrity": "sha512-c4FRfUm/dbcWZ7U+1Wq0AwCyFL+3nt2bEw05wfxSz+DWpWsitgmSgYmy2dQdWyKC1694ELPqMs/YzUSNozLt8A==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "whatwg-url": "^5.0.0"
      },
      "engines": {
        "node": "4.x || >=6.0.0"
      },
      "peerDependencies": {
        "encoding": "^0.1.0"
      },
      "peerDependenciesMeta": {
        "encoding": {
          "optional": true
        }
      }
    },
    "node_modules/onnxruntime-common": {
      "version": "1.19.2",
      "resolved": "https://registry.npmjs.org/onnxruntime-common/-/onnxruntime-common-1.19.2.tgz",
      "integrity": "sha512-a4R7wYEVFbZBlp0BfhpbFWqe4opCor3KM+5Wm22Az3NGDcQMiU2hfG/0MfnBs+1ZrlSGmlgWeMcXQkDk1UFb8Q==",
      "license": "MIT",
      "optional": true
    },
    "node_modules/onnxruntime-node": {
      "version": "1.19.2",
      "resolved": "https://registry.npmjs.org/onnxruntime-node/-/onnxruntime-node-1.19.2.tgz",
      "integrity": "sha512-9eHMP/HKbbeUcqte1JYzaaRC8JPn7ojWeCeoyShO86TOR97OCyIyAIOGX3V95ErjslVhJRXY8Em/caIUc0hm1Q==",
      "hasInstallScript": true,
      "license": "MIT",
      "optional": true,
      "os": [
        "win32",
        "darwin",
        "linux"
      ],
      "dependencies": {
        "onnxruntime-common": "1.19.2",
        "tar": "^7.0.1"
      }
    },
    "node_modules/onnxruntime-web": {
      "version": "1.21.0-dev.20241024-d9ca84ef96",
      "resolved": "https://registry.npmjs.org/onnxruntime-web/-/onnxruntime-web-1.21.0-dev.20241024-d9ca84ef96.tgz",
      "integrity": "sha512-ANSQfMALvCviN3Y4tvTViKofKToV1WUb2r2VjZVCi3uUBPaK15oNJyIxhsNyEckBr/Num3JmSXlkHOD8HfVzSQ==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "flatbuffers": "^1.12.0",
        "guid-typescript": "^1.0.9",
        "long": "^5.2.3",
        "onnxruntime-common": "1.20.0-dev.20241016-2b8fc5529b",
        "platform": "^1.3.6",
        "protobufjs": "^7.2.4"
      }
    },
    "node_modules/onnxruntime-web/node_modules/flatbuffers": {
      "version": "1.12.0",
      "resolved": "https://registry.npmjs.org/flatbuffers/-/flatbuffers-1.12.0.tgz",
      "integrity": "sha512-c7CZADjRcl6j0PlvFy0ZqXQ67qSEZfrVPynmnL+2zPc+NtMvrF8Y0QceMo7QqnSPc7+uWjUIAbvCQ5WIKlMVdQ==",
      "license": "SEE LICENSE IN LICENSE.txt",
      "optional": true
    },
    "node_modules/onnxruntime-web/node_modules/onnxruntime-common": {
      "version": "1.20.0-dev.20241016-2b8fc5529b",
      "resolved": "https://registry.npmjs.org/onnxruntime-common/-/onnxruntime-common-1.20.0-dev.20241016-2b8fc5529b.tgz",
      "integrity": "sha512-KZK8b6zCYGZFjd4ANze0pqBnqnFTS3GIVeclQpa2qseDpXrCQJfkWBixRcrZShNhm3LpFOZ8qJYFC5/qsJK9WQ==",
      "license": "MIT",
      "optional": true
    },
    "node_modules/openai": {
      "version": "4.29.2",
      "resolved": "https://registry.npmjs.org/openai/-/openai-4.29.2.tgz",
      "integrity": "sha512-cPkT6zjEcE4qU5OW/SoDDuXEsdOLrXlAORhzmaguj5xZSPlgKvLhi27sFWhLKj07Y6WKNWxcwIbzm512FzTBNQ==",
      "license": "Apache-2.0",
      "optional": true,
      "dependencies": {
        "@types/node": "^18.11.18",
        "@types/node-fetch": "^2.6.4",
        "abort-controller": "^3.0.0",
        "agentkeepalive": "^4.2.1",
        "digest-fetch": "^1.3.0",
        "form-data-encoder": "1.7.2",
        "formdata-node": "^4.3.2",
        "node-fetch": "^2.6.7",
        "web-streams-polyfill": "^3.2.1"
      },
      "bin": {
        "openai": "bin/cli"
      }
    },
    "node_modules/openai/node_modules/@types/node": {
      "version": "18.19.130",
      "resolved": "https://registry.npmjs.org/@types/node/-/node-18.19.130.tgz",
      "integrity": "sha512-GRaXQx6jGfL8sKfaIDD6OupbIHBr9jv7Jnaml9tB7l4v068PAOXqfcujMMo5PhbIs6ggR1XODELqahT2R8v0fg==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "undici-types": "~5.26.4"
      }
    },
    "node_modules/openai/node_modules/undici-types": {
      "version": "5.26.5",
      "resolved": "https://registry.npmjs.org/undici-types/-/undici-types-5.26.5.tgz",
      "integrity": "sha512-JlCMO+ehdEIKqlFxk6IfVoAUVmgz7cU7zD/h9XZ0qzeosSHmUJVOzSQvvYSYWXkFXC+IfLKSIffhv0sVZup6pA==",
      "license": "MIT",
      "optional": true
    },
    "node_modules/platform": {
      "version": "1.3.6",
      "resolved": "https://registry.npmjs.org/platform/-/platform-1.3.6.tgz",
      "integrity": "sha512-fnWVljUchTro6RiCFvCXBbNhJc2NijN7oIQxbwsyL0buWJPG85v81ehlHI9fXrJsMNgTofEoWIQeClKpgxFLrg==",
      "license": "MIT",
      "optional": true
    },
    "node_modules/protobufjs": {
      "version": "7.6.6",
      "resolved": "https://registry.npmjs.org/protobufjs/-/protobufjs-7.6.6.tgz",
      "integrity": "sha512-dYDWdjSl5RNb7SgPxGQcRU+GtvP7s2fpkrY0r432PcOIaZ0/rBcxEZnQN67iJhFuQiVw754JDoPruPCNdGsbjg==",
      "hasInstallScript": true,
      "license": "BSD-3-Clause",
      "optional": true,
      "dependencies": {
        "@protobufjs/aspromise": "^1.1.2",
        "@protobufjs/base64": "^1.1.2",
        "@protobufjs/codegen": "^2.0.5",
        "@protobufjs/eventemitter": "^1.1.1",
        "@protobufjs/fetch": "^1.1.1",
        "@protobufjs/float": "^1.0.2",
        "@protobufjs/path": "^1.1.2",
        "@protobufjs/pool": "^1.1.0",
        "@protobufjs/utf8": "^1.1.1",
        "@types/node": ">=13.7.0",
        "long": "^5.3.2"
      },
      "engines": {
        "node": ">=12.0.0"
      }
    },
    "node_modules/reflect-metadata": {
      "version": "0.2.2",
      "resolved": "https://registry.npmjs.org/reflect-metadata/-/reflect-metadata-0.2.2.tgz",
      "integrity": "sha512-urBwgfrvVP/eAyXx4hluJivBKzuEbSQs9rKWCrCkbSxNv8mxPcUZKeuoF3Uy4mJl3Lwprp6yy5/39VWigZ4K6Q==",
      "license": "Apache-2.0"
    },
    "node_modules/semver": {
      "version": "7.8.6",
      "resolved": "https://registry.npmjs.org/semver/-/semver-7.8.6.tgz",
      "integrity": "sha512-9lpSSU4Mly3mrtruwLs1eLK6+gzbzqeBFwRNjIjE+9LuDpWdYctrQlQ3ej1Ilgi7gknpsTRnPoLP8DpCHqHIJw==",
      "license": "ISC",
      "optional": true,
      "bin": {
        "semver": "bin/semver.js"
      },
      "engines": {
        "node": ">=10"
      }
    },
    "node_modules/sharp": {
      "version": "0.33.5",
      "resolved": "https://registry.npmjs.org/sharp/-/sharp-0.33.5.tgz",
      "integrity": "sha512-haPVm1EkS9pgvHrQ/F3Xy+hgcuMV0Wm9vfIBSiwZ05k+xgb0PkBQpGsAA/oWdDobNaZTH5ppvHtzCFbnSEwHVw==",
      "hasInstallScript": true,
      "license": "Apache-2.0",
      "optional": true,
      "dependencies": {
        "color": "^4.2.3",
        "detect-libc": "^2.0.3",
        "semver": "^7.6.3"
      },
      "engines": {
        "node": "^18.17.0 || ^20.3.0 || >=21.0.0"
      },
      "funding": {
        "url": "https://opencollective.com/libvips"
      },
      "optionalDependencies": {
        "@img/sharp-darwin-arm64": "0.33.5",
        "@img/sharp-darwin-x64": "0.33.5",
        "@img/sharp-libvips-darwin-arm64": "1.0.4",
        "@img/sharp-libvips-darwin-x64": "1.0.4",
        "@img/sharp-libvips-linux-arm": "1.0.5",
        "@img/sharp-libvips-linux-arm64": "1.0.4",
        "@img/sharp-libvips-linux-s390x": "1.0.4",
        "@img/sharp-libvips-linux-x64": "1.0.4",
        "@img/sharp-libvips-linuxmusl-arm64": "1.0.4",
        "@img/sharp-libvips-linuxmusl-x64": "1.0.4",
        "@img/sharp-linux-arm": "0.33.5",
        "@img/sharp-linux-arm64": "0.33.5",
        "@img/sharp-linux-s390x": "0.33.5",
        "@img/sharp-linux-x64": "0.33.5",
        "@img/sharp-linuxmusl-arm64": "0.33.5",
        "@img/sharp-linuxmusl-x64": "0.33.5",
        "@img/sharp-wasm32": "0.33.5",
        "@img/sharp-win32-ia32": "0.33.5",
        "@img/sharp-win32-x64": "0.33.5"
      }
    },
    "node_modules/simple-swizzle": {
      "version": "0.2.4",
      "resolved": "https://registry.npmjs.org/simple-swizzle/-/simple-swizzle-0.2.4.tgz",
      "integrity": "sha512-nAu1WFPQSMNr2Zn9PGSZK9AGn4t/y97lEm+MXTtUDwfP0ksAIX4nO+6ruD9Jwut4C49SB1Ws+fbXsm/yScWOHw==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "is-arrayish": "^0.3.1"
      }
    },
    "node_modules/tar": {
      "version": "7.5.24",
      "resolved": "https://registry.npmjs.org/tar/-/tar-7.5.24.tgz",
      "integrity": "sha512-to/OxuCk5DeVONcjjODT7aeoRq5NIPPlfPc0tNML+wLlnf6u5BcJz97Uukv3pT3jzorkFhUevylkAiBr+ZmV2w==",
      "license": "BlueOak-1.0.0",
      "optional": true,
      "dependencies": {
        "@isaacs/fs-minipass": "^4.0.0",
        "chownr": "^3.0.0",
        "minipass": "^7.1.2",
        "minizlib": "^3.1.0",
        "yallist": "^5.0.0"
      },
      "engines": {
        "node": ">=18"
      }
    },
    "node_modules/tr46": {
      "version": "0.0.3",
      "resolved": "https://registry.npmjs.org/tr46/-/tr46-0.0.3.tgz",
      "integrity": "sha512-N3WMsuqV66lT30CrXNbEjx4GEwlow3v6rr4mCcv6prnfwhS01rkgyFdjPNBYd9br7LpXV1+Emh01fHnq2Gdgrw==",
      "license": "MIT",
      "optional": true
    },
    "node_modules/tslib": {
      "version": "2.9.1",
      "resolved": "https://registry.npmjs.org/tslib/-/tslib-2.9.1.tgz",
      "integrity": "sha512-a4Ux9VKuIMHsOS7ENbEq6hK2ZGYIT27Rtl0E4eD9KqwxhKiQeMZE/9xb3IdYwWaSOyIBQLExhQgXDTYoiCxnWA==",
      "license": "0BSD"
    },
    "node_modules/undici-types": {
      "version": "7.24.6",
      "resolved": "https://registry.npmjs.org/undici-types/-/undici-types-7.24.6.tgz",
      "integrity": "sha512-WRNW+sJgj5OBN4/0JpHFqtqzhpbnV0GuB+OozA9gCL7a993SmU+1JBZCzLNxYsbMfIeDL+lTsphD5jN5N+n0zg==",
      "license": "MIT"
    },
    "node_modules/web-streams-polyfill": {
      "version": "3.3.3",
      "resolved": "https://registry.npmjs.org/web-streams-polyfill/-/web-streams-polyfill-3.3.3.tgz",
      "integrity": "sha512-d2JWLCivmZYTSIoge9MsgFCZrt571BikcWGYkjC1khllbTeDlGqZ2D8vD8E/lJa8WGWbb7Plm8/XJYV7IJHZZw==",
      "license": "MIT",
      "optional": true,
      "engines": {
        "node": ">= 8"
      }
    },
    "node_modules/webidl-conversions": {
      "version": "3.0.1",
      "resolved": "https://registry.npmjs.org/webidl-conversions/-/webidl-conversions-3.0.1.tgz",
      "integrity": "sha512-2JAn3z8AR6rjK8Sm8orRC0h/bcl/DqL7tRPdGZ4I1CjdF+EaMLmYxBHyXuKL849eucPFhvBoxMsflfOb8kxaeQ==",
      "license": "BSD-2-Clause",
      "optional": true
    },
    "node_modules/whatwg-url": {
      "version": "5.0.0",
      "resolved": "https://registry.npmjs.org/whatwg-url/-/whatwg-url-5.0.0.tgz",
      "integrity": "sha512-saE57nupxk6v3HY35+jzBwYa0rKSy0XR8JSxZPwgLr7ys0IBzhGviA1/TUGJLmSVqs8pb9AnvICXEuOHLprYTw==",
      "license": "MIT",
      "optional": true,
      "dependencies": {
        "tr46": "~0.0.3",
        "webidl-conversions": "^3.0.0"
      }
    },
    "node_modules/yallist": {
      "version": "5.0.0",
      "resolved": "https://registry.npmjs.org/yallist/-/yallist-5.0.0.tgz",
      "integrity": "sha512-YgvUTfwqyc7UXVMrB+SImsVYSmTS8X/tSrtdNZMImM+n7+QTriRXyXim0mBrTXNeqzVF0KWGgHPeiyViFFrNDw==",
      "license": "BlueOak-1.0.0",
      "optional": true,
      "engines": {
        "node": ">=18"
      }
    }
  }
}
```

</details>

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
# The LanceDB example: LanceDB 0.41.0, from Node, keeps a table of vectors and its vector index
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
program      = "lancedb-node"
version_args = [
  "-e",
  "const path = require('node:path'); const main = require('node:module').createRequire(process.execPath).resolve('@lancedb/lancedb'); console.log('lancedb', require(path.join(path.dirname(main), '..', 'package.json')).version)",
]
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
  { argv = ["lancedb-node", "${example}/vectors.js", "generate", "s3://${bucket}/db"], stdout = "nearest.json" },
  { argv = ["lancedb-node", "${example}/vectors.js", "create", "s3://${bucket}/db"], stdout = "create.json" },
]

[[step]]
name     = "commit"
commands = [
  { argv = ["lancedb-node", "${example}/vectors.js", "commit", "s3://${bucket}/db"], stdout = "commit.json" },
]

[[step]]
name     = "query1"
commands = [
  { argv = ["lancedb-node", "${example}/vectors.js", "query", "s3://${bucket}/db"], stdout = "query1.json" },
]

[[step]]
name     = "query2"
commands = [
  { argv = ["lancedb-node", "${example}/vectors.js", "query", "s3://${bucket}/db"], stdout = "query2.json" },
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
tried by hand once from this client's LanceDB against tierstore 0.3.249: `optimize` with the
clean-up of old versions, a tag, and the drop of the table (a bulk delete).
