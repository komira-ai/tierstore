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
