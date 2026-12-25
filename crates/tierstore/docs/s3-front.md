# The S3 front

The S3 operations a storage node answers, the function of the server that answers each, and the query parameters it understands. Every function, file and parameter named here is held to the source by a test of the crate. What each operation does for a client, and its limits, is in [limits](limits.md) and [clients](clients.md); the path a GET and a PUT take through the tiers is in [the path of a request](request-paths.md).

## How a request is answered

Once a request is signed, `Server::dispatch()` in `crates/tierstore/src/server/ops.rs` picks the operation from the method, the path and the query. On the way, `refuse_unsupported()` in `crates/tierstore/src/server/ops.rs` refuses a request with a query parameter this front does not understand (see [the list below](s3-front.md#query-parameters)), and `Server::refuse_placed_write()` in `crates/tierstore/src/server/ops/placed.rs` refuses a write under a placement: a put, a part, the start or the completion of an upload, a delete.

The body of a part, and that of a put whose conditions are served, is streamed to the backend as it arrives; a put whose conditions are not served is refused unread. Every other call reads its body first, whole and within its limit, with `Server::whole_body()` in `crates/tierstore/src/server/bounds.rs`. The answer to a streamed put goes through `Server::counted_put()` in `crates/tierstore/src/server/front_counts.rs`, which counts it when it fails.

## Operations

| Operation | Request | Answered by |
|---|---|---|
| ListBuckets | `GET /` | `Server::list_buckets()` in `crates/tierstore/src/server/bucket.rs` |
| CreateBucket | `PUT /{bucket}` | `Server::create_bucket()` in `crates/tierstore/src/server/bucket.rs` |
| HeadBucket | `HEAD /{bucket}` | `Server::head_bucket()` in `crates/tierstore/src/server/bucket.rs` |
| DeleteBucket | `DELETE /{bucket}` | `Server::delete_bucket()` in `crates/tierstore/src/server/bucket.rs` |
| GetBucketLocation, and the reads of settings no bucket here has (GetBucketVersioning and others) | `GET /{bucket}?{setting}` | `Server::setting()` in `crates/tierstore/src/server/bucket.rs` |
| ListObjects and ListObjectsV2 | `GET /{bucket}` | `Server::list_objects()` in `crates/tierstore/src/server/ops.rs` |
| ListObjectVersions | `GET /{bucket}?versions` | `Server::list_versions()` in `crates/tierstore/src/server/ops.rs` |
| ListMultipartUploads | `GET /{bucket}?uploads` | `Server::list_uploads()` in `crates/tierstore/src/server/ops.rs` |
| GetObject | `GET /{bucket}/{key}` | `Server::get_object()` in `crates/tierstore/src/server/ops.rs` |
| HeadObject | `HEAD /{bucket}/{key}` | `Server::head_object()` in `crates/tierstore/src/server/ops.rs` |
| PutObject | `PUT /{bucket}/{key}` | `Server::put_streamed()` in `crates/tierstore/src/server/ops.rs` |
| CopyObject and UploadPartCopy | `PUT /{bucket}/{key}` with `x-amz-copy-source` | `Server::copy()` in `crates/tierstore/src/server/ops/copy.rs` |
| DeleteObject | `DELETE /{bucket}/{key}` | `Server::delete_object()` in `crates/tierstore/src/server/ops.rs` |
| DeleteObjects | `POST /{bucket}?delete` | `Server::delete_objects()` in `crates/tierstore/src/server/delete_objects.rs` |
| CreateMultipartUpload | `POST /{bucket}/{key}?uploads` | `Server::start_upload()` in `crates/tierstore/src/server/ops.rs` |
| UploadPart | `PUT /{bucket}/{key}?partNumber={n}&uploadId={id}` | `Server::upload_part()` in `crates/tierstore/src/server/ops.rs` |
| ListParts | `GET /{bucket}/{key}?uploadId={id}` | `Server::list_parts()` in `crates/tierstore/src/server/ops.rs` |
| CompleteMultipartUpload | `POST /{bucket}/{key}?uploadId={id}` | `Server::complete_upload()` in `crates/tierstore/src/server/ops/conditional.rs` |
| AbortMultipartUpload | `DELETE /{bucket}/{key}?uploadId={id}` | `Server::abort_upload()` in `crates/tierstore/src/server/ops.rs` |

What differs from S3:

- The server serves one bucket, set up by its configuration. ListBuckets lists it, CreateBucket of it answers as S3 does for a bucket one owns, and DeleteBucket never removes it: an empty bucket is 403 `AccessDenied` and stays.
- ListObjectVersions is that of a bucket that is not versioned: each object is its one version, `null`.
- The uploads of a key under the proxy's reserved prefixes are never listed, and DeleteObjects answers `AccessDenied` for a key of the proxy (`_journal/`, `_tiering/`, `_entries/`) and `NotImplemented` for a key with a version id, without passing either to the backend.
- DeleteObjects deletes at most `server.delete_concurrency` keys of one call at a time, and needs `Content-MD5` or an `x-amz-checksum-*` header, as S3 does.
- A GET that finds no read permit free is answered 503 `SlowDown` before the object is opened.
- A put, a delete, and the completion of an upload are carried to their end on a task of their own, so a client that goes away does not leave them half done.
- A put or a part whose body is refused (no byte of it within `server.body_idle_timeout`, slower than `server.put_min_bytes_per_sec`, cut short by the client, over the limit, or not the digest it names) is aborted: the store keeps nothing of it, and the node logs a warning that names the key (`a write was aborted, and nothing of it is stored`). Over an S3 store that keeps a PUT cut short as an object of the bytes that came, the look at the key after that PUT, or before a later create-only put of the key, removes such an object ([metrics](metrics.md#failed-puts-and-the-short-objects-they-leave)).
- A create-only put (`If-None-Match: *`) of a key that holds an object is 412 `PreconditionFailed` whatever the length of that object, as S3 answers: the front never replaces another writer's object on a create-only put. The one exception is the object of the wrong length a failed PUT of the same node left (above), which is removed first. To replace any other object, a client puts without the condition where the node replaces, or deletes the key and puts it again.

Beside the S3 operations, the front answers the flush call of the levels of acknowledgement, a signed `POST /_tierstore/v1/flush` on a host that is not a bucket's: `Server::flush()` in `crates/tierstore/src/server/flush.rs` answers it before the path is read as a bucket's. On a node with an outbox, a `PUT` of an object that is not a part or a copy, and a `DELETE` of an object, first wait at the barrier of their order group in `Server::ordered()` in `crates/tierstore/src/server/ops/behind.rs`. Both are described in [the levels of acknowledgement](configuration.md#the-levels-of-acknowledgement-of-a-write).

## Query parameters

The query parameters of the operations above. Besides these, a GET or HEAD of an object takes the `response-*` overrides of its headers, a presigned request takes the `X-Amz-*` parameters of its signature, ListBuckets takes its own few, and a read of a bucket's setting is named by its parameter; a request with any other parameter is refused. `x-id` names the operation and is ignored, as S3 ignores it: the AWS SDKs add it to the calls of an object.

- `continuation-token`
- `delete`
- `delimiter`
- `encoding-type`
- `fetch-owner`
- `key-marker`
- `list-type`
- `marker`
- `max-keys`
- `max-parts`
- `max-uploads`
- `part-number-marker`
- `partNumber`
- `prefix`
- `start-after`
- `upload-id-marker`
- `uploadId`
- `uploads`
- `version-id-marker`
- `versionId`
- `versions`
- `x-id`
