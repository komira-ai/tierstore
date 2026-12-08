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
