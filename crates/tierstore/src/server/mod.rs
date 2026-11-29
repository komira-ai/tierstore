//! The S3 API front of the proxy: an HTTP/1.1 server that answers the calls of S3 clients from
//! a [`Backend`], which is a [`Proxy`](crate::Proxy) in the `tierstore` binary, and the pieces
//! of that binary ([`cli`]).
//!
//! Path-style (`/<bucket>/<key>`) and, with `server.domains`, virtual-hosted-style
//! (`<bucket>.<domain>/<key>`) addressing of one bucket, and these calls, with the S3 error documents and status
//! codes (`NoSuchKey` 404, `PreconditionFailed` 412, `SlowDown` 503 where the backend has no
//! room, and so on):
//!
//! - GetObject (whole, `bytes=a-b`, `bytes=a-` or `bytes=-n`; the object is asked for its size
//!   first, so a ranged read costs a head) and HeadObject, with the `response-content-type`,
//!   `-disposition`, `-encoding`, `-language`, `-cache-control` and `-expires` parameters of a
//!   signed request or a presigned URL, which set the header of the answer (a request with one
//!   and no signature is 400 `InvalidRequest`), and with `If-Match` (another content tag
//!   is `PreconditionFailed`), `If-None-Match` (the content tag is a 304), `If-Unmodified-Since`
//!   (a time before the object's is `PreconditionFailed`) and `If-Modified-Since` (a time not
//!   before the object's is a 304), in the order of RFC 7232 and to the second; a date that is
//!   not an HTTP date is ignored, as S3 does;
//! - PutObject, which creates: `If-None-Match: *` is what a client sends, and a put without it is
//!   create-only too, because the proxy keeps objects immutable, except for the full key under the
//!   format phase `active-marks`: there a put without `If-None-Match` replaces a key that exists
//!   (200, the last writer wins), answers 200 with no write for the bytes the key holds when the
//!   request names their `Content-MD5` or `x-amz-checksum-sha256`, and, when the hot tier has no
//!   room, is 503 `SlowDown` or, with `hot_store.emergency_cold_landing`, lands in the cold tier
//!   (`docs/design/put-without-lock.md`, 5.3 to 5.5). A scoped key and a presigned URL only create
//!   under every format. A key that exists is `PreconditionFailed`, except that under the format phase `active-marks`
//!   (`docs/design/put-without-lock.md`, 5.1) a key that a delete is removing, or has just
//!   removed, is 409 `ConditionalRequestConflict`. `If-Match` on a put or a completion is a
//!   compare-and-swap where the backend does one and `NotImplemented` over two tiers (see
//!   `ops/conditional.rs`);
//! - DeleteObject, which succeeds for a key that is not there, and DeleteObjects (`POST
//!   /<bucket>?delete`, up to 1000 keys, `Quiet`, `Content-MD5` or an `x-amz-checksum-*` header
//!   needed), a result for each key (see [`delete_objects`]), for the full key only;
//! - ListObjectsV2 with `prefix`, `max-keys`, `continuation-token`, `start-after`, `delimiter`
//!   and `encoding-type=url`, and with `fetch-owner=true`, which adds an `Owner` to each
//!   object. Each object has its `ETag` (the tag, in quotes, that a HEAD or a GET of it through
//!   the same front gives; see `docs/limits.md`). An empty `delimiter` is no delimiter. With
//!   one, the keys that have it after the
//!   prefix are folded into `CommonPrefixes`, and a prefix counts against `max-keys` as an
//!   object does, so a page ends between whole prefixes and the token of a prefix starts the
//!   next page after every key under it (the walk reads the keys of a prefix a page at a time to
//!   pass them); a common prefix that does not sort after `start-after` is left out, as for S3.
//!   `encoding-type=url` percent-encodes the names in the answer (`Key`, `Prefix`, `Delimiter`,
//!   `StartAfter`, the `Prefix` of a common prefix), a space as `+`, `/` and `*` as they are
//!   and `~` as `%7E`; any other `encoding-type` is `InvalidArgument`;
//! - ListObjects, version 1 (a `GET` of the bucket with no `list-type=2`): `prefix`, `marker`,
//!   `max-keys`, `delimiter` and `encoding-type=url` as above, over the same walk, with an
//!   `Owner` for each object. The next page starts after `marker`, a key that need not exist
//!   (a marker inside a common prefix passes the prefix, as `start-after` does). A truncated
//!   page has `NextMarker` only when the request has a delimiter, as for S3: the last key of the
//!   page, or the common prefix that ends it;
//! - CreateMultipartUpload, UploadPart, CompleteMultipartUpload and AbortMultipartUpload, which
//!   the backend does (the [`Proxy`](crate::Proxy) passes them to the tier that holds the upload:
//!   its hot tier when that has room, else its cold tier, as the upload id says). The server
//!   holds no part: the body of an UploadPart is handed to the backend as a stream, piece by
//!   piece as it arrives, so a part of any size is stored without being held in memory, and
//!   the completion joins the parts into the object in the backend, create-only (the full key's
//!   completion with no `If-None-Match` replaces a key that exists under the format phase
//!   `active-marks`, as a put does). A part
//!   whose body is refused (a checksum that does not match, a body over the limit, a stalled
//!   one) is not stored. An upload is the backend's: it lives as long as the backend keeps it,
//!   and `NoSuchUpload` is the answer for an id the backend does not hold. The ETag of a part
//!   is the content tag the backend gives it, and that of the completion is the content tag of
//!   the object;
//! - ListMultipartUploads (`GET /<bucket>?uploads`) with `prefix`, `max-uploads`, `key-marker`
//!   and `upload-id-marker`, and with `delimiter` and `encoding-type=url` as ListObjectsV2 has
//!   them (a common prefix counts against `max-uploads`, and the markers of a page that ends
//!   with one are the prefix and no upload id): the open uploads of the backend (for the
//!   [`Proxy`](crate::Proxy), those of both its tiers), by key and then by id, paged by the two
//!   markers, so that a janitor can find the uploads a job left open and abort them. Uploads of
//!   a reserved key are not listed;
//! - ListParts (`GET /<key>?uploadId=`) with `max-parts` and `part-number-marker`: the parts
//!   stored in the open upload (for the [`Proxy`](crate::Proxy), those of the tier the upload id names), in ascending
//!   order of number, each with its `ETag` (the one its UploadPart answered), `Size` and
//!   `LastModified`, and the `Initiator`, `Owner` and `StorageClass` of the upload. A part sent
//!   again with a number is there once. A page that is cut says so and gives
//!   `NextPartNumberMarker`; `max-parts` is at most 1000 and `0` is an empty page; an upload
//!   that is not open (never given, of another key, aborted, completed) is `NoSuchUpload`. A
//!   full key, a read-only key and a scoped key with a write prefix over the key may list parts;
//! - ListObjectVersions (`GET /<bucket>?versions`) with `prefix`, `delimiter`, `max-keys`,
//!   `encoding-type=url`, `key-marker` and `version-id-marker`, for a bucket that is not
//!   versioned, as S3 answers it: every object is one `Version` whose `VersionId` is `null` and
//!   `IsLatest` is `true`, and there is no `DeleteMarker`. It walks the keys as a listing of
//!   objects does; the markers of a page are its last key and `null`, or a common prefix and no
//!   id. A `version-id-marker` needs a `key-marker` and can only be `null` (`InvalidArgument`
//!   otherwise). `versionId=null` on a GetObject, HeadObject or DeleteObject is the call without
//!   it; another id is `NoSuchVersion` (404); `versionId` on another call is `NotImplemented`;
//! - HeadBucket of the served bucket, with `x-amz-bucket-region`; CreateBucket of it, which
//!   exists, so it is answered as S3 answers a create of a bucket one owns (200 in `us-east-1`,
//!   409 `BucketAlreadyOwnedByYou` elsewhere; a `LocationConstraint` other than the server's
//!   region is `IllegalLocationConstraintException`); and DeleteBucket, `BucketNotEmpty` if it
//!   has an object and `AccessDenied` if not, since a call does not remove a bucket the
//!   configuration sets up. A bucket of another name is `NoSuchBucket` for each;
//! - GetBucketLocation (`GET /<bucket>?location`): the region of the server, empty for
//!   `us-east-1` as in S3, which `mc`, `s3cmd` and Hadoop send before their other calls;
//! - ListBuckets (`GET /`): the one bucket, with `prefix` and `bucket-region` as filters and
//!   `max-buckets` checked; its creation date is the time `_tiering/format` was last written (see
//!   [`ServerConfig::bucket_created`]) and its owner `tierstore`;
//! - the reads of the settings of the bucket (`?versioning`, `?object-lock`, `?acl`, `?policy`
//!   and the rest of the table in `bucket`), each as S3 answers a bucket with none set: an empty
//!   document, the owner's `FULL_CONTROL`, or S3's 404 code. Their writes are `NotImplemented`.
//!
//! A copy (`x-amz-copy-source`, CopyObject and UploadPartCopy) is a put whose body is another
//! object (`ops/copy.rs`). Every other call and an unknown query parameter is `NotImplemented`.
//! A request with a key under `_journal/`, `_tiering/` or `_entries/` is refused with `AccessDenied` by each supported call
//! before the operation's own processing, including the parsing of the XML body of an upload
//! completion; a request refused as unsupported (see above) is answered so first.
//!
//! A put, a delete or the completion of an upload is carried to its end on a task of its own
//! when the client goes away before the answer, so that no object is left without the entry that
//! has it copied. (A put whose body the client had not finished sending is not
//! carried on: its body is cut, and nothing is stored.)
//!
//! # Streamed puts
//!
//! The body of a put that only creates is not held. It is read a piece at a time, checked
//! against its hashes as the pieces pass, and handed through a queue of a few pieces to the
//! backend's streamed put ([`Backend::put_stream`](crate::Backend::put_stream)), so that the
//! memory of a put does not grow with the length of the object, and a slow backend slows the
//! client down instead of filling memory. The object becomes visible, and its entry
//! is made pending, only after the last piece was read and every hash came out right: a hash that
//! does not match at the last byte, a body over the limit, a stalled body and a connection cut
//! half way each leave no object and no entry. A put with `If-Match` alone streams the same way;
//! any other condition is refused without being stored. [`ServerConfig::max_request_bytes`] is
//! the most bytes a body may have, not a bound on memory.
//!
//! Before the first byte of a streamed body (a put, or a part of an upload) is read, the request
//! is refused if it gives no `Content-Length` and the backend needs the length to stream
//! ([`Backend::needs_length`](crate::Backend::needs_length): an S3 tier does, and would hold the
//! body whole otherwise) with 411 `MissingContentLength`; if its `Content-Length` is over
//! [`ServerConfig::max_request_bytes`], with 413 `EntityTooLarge`, so that nothing is stored and
//! no upload is begun; and if [`ServerConfig::max_concurrent_puts`] bodies (streamed, or read
//! whole: see `bounds`) are already being taken, the request waits for one of them to end, at most [`ServerConfig::put_permit_wait`],
//! without reading its body, and is answered 503 `SlowDown` and `Retry-After` only when no slot
//! was free in that time. A body that then comes in at an average rate
//! under [`ServerConfig::put_min_bytes_per_sec`], once [`ServerConfig::put_rate_grace`] has
//! passed, is cut with 400 `RequestTimeout`, which ends the stream with an error, so nothing is
//! stored and an upload at an S3 tier is aborted.
//!
//! Create-only on an S3 tier needs a store that honours conditional writes
//! (`If-None-Match: *` on a put and on the completion of a multipart upload, answering 412 for a
//! key that exists): on one that ignores them a put would replace.
//!
//! Requests are signed with SigV4 in the `Authorization` header (see `auth`) by one of the access
//! keys of [`ServerConfig`], over `host`, `x-amz-content-sha256` and `x-amz-date` at least, or are
//! presigned PUT URLs of a presigning key (see [`presign`]). A request without a good signature is
//! answered 403 before its body is read. A request names its key by the key id of its credential, and an id
//! that is no key's is `InvalidAccessKeyId`.
//!
//! # Access keys
//!
//! The server has one full key, which may do everything above, and any number of read-only
//! keys ([`ServerConfig::read_only_keys`], `--read-only-key-file` in the binary), which may do
//! GetObject, HeadObject, ListObjectsV2, ListMultipartUploads, HeadBucket, GetBucketLocation,
//! ListBuckets and the reads of the settings of the bucket, and nothing else.
//! Any other call signed by a read-only key (a put, a delete, CreateBucket, DeleteBucket, and
//! every call of a multipart upload but the listing, which reads) is
//! answered 403 `AccessDenied` with the S3 error document before its body is read, and changes
//! nothing. The roles of those keys are of the key and not of a prefix. A put by the full key
//! is create-only but, when the hot tier is full, can race another put of the same key into the
//! cold tier (see [`Proxy`](crate::Proxy)); a presigned PUT never goes to the cold tier of a
//! proxy, and on a cache with `write_through` it goes to the upstream like every other put.
//! A credential that may write one object under a prefix, and expires, is a presigned PUT URL: see [`presign`], and
//! [`ServerConfig::presign_keys`] for the keys that sign them (`--presign-key-file` in the binary).
//! A key that lists, heads and deletes under one prefix, and does nothing else (no get, no put), is a
//! GC key, which is a scoped key with a list, a delete and an abort right on its prefix: see [`gc`], and
//! [`ServerConfig::gc_keys`] (`--gc-key-file` in the binary). Its deletes are
//! not create-only: they are the only way an object leaves a prefix that presigned PUTs write.
//! A key that reads, lists, creates and deletes under the prefixes of the lists in its key file, and replaces and
//! copies nothing, is a scoped key: see [`scoped`], and [`ServerConfig::scoped_keys`] (`--scoped-key-file` in the
//! binary).
//! A client that holds no key and must read one object for a short time presents a presigned GET
//! URL, signed with the full key, a read-only key or a scoped key (for an object under one of its
//! read prefixes): see [`presign`], and [`ServerConfig::presign_max_expires`].
//!
//! # Checksums
//!
//! The body of a request is checked while it is read, against every hash the request carries,
//! and a body that does not match is refused with 400 and nothing is stored (a put stores
//! nothing; a part is not kept):
//!
//! - the hash the signature covers (`x-amz-content-sha256`, as hex): `XAmzContentSHA256Mismatch`
//!   for a body that is not that;
//! - `Content-MD5`, `x-amz-checksum-crc32`, `x-amz-checksum-crc32c`, `x-amz-checksum-sha1`,
//!   `x-amz-checksum-sha256` and `x-amz-checksum-crc64nvme` (the default of the AWS CLI and the
//!   SDKs), each the base64 of the hash (the CRCs as four or, for CRC-64/NVMe, eight big-endian
//!   bytes):
//!   `BadDigest` for a body that does not match, `InvalidDigest` for a value that is not the
//!   base64 of a hash of the right length;
//! - a body in `aws-chunked` framing (`STREAMING-AWS4-HMAC-SHA256-PAYLOAD`, `...-PAYLOAD-TRAILER`
//!   or `STREAMING-UNSIGNED-PAYLOAD-TRAILER`, which the AWS SDKs send by default for a streamed
//!   upload) is decoded as it arrives, on a put and on a part: see [`chunked`]. The signatures of
//!   its chunks are checked (`SignatureDoesNotMatch`), its trailing checksum is held to the
//!   decoded data like a header one (`BadDigest`), and the length of the object is
//!   `x-amz-decoded-content-length`. Any other `STREAMING-` payload is `NotImplemented`.
//!
//! The `x-amz-checksum-*` headers are read on the body of a put of an object or of a part, which
//! is the data they are the checksums of. On any other request they are not: those of a
//! CompleteMultipartUpload are the checksums of the whole object it makes (for CRC-64/NVMe, S3's
//! full-object checksum, not a checksum of the parts' checksums), not of its XML body, so they
//! are ignored there; the checksum of a part is checked when the part is sent. `Content-MD5` and the signed hash are held to every body.
//!
//! A body with no checksum header and the signed hash `UNSIGNED-PAYLOAD` is accepted unchecked.
//!
//! # Idle bodies
//!
//! Every wait for a piece of a request body, and every write of an answer, is bounded by
//! [`ServerConfig::body_idle_timeout`]; the head of a request has
//! [`ServerConfig::header_timeout`]. The bound is on the time with no progress, not the time of
//! the whole: a body that is slow and steady is not cut.
//! If no byte of a request body arrives for that long, the request is answered 400
//! `RequestTimeout` with `Connection: close` and a line is logged, and nothing is stored. If the
//! client takes no byte of an answer for that long (its receive buffer stays full), the
//! connection is closed and a line is logged. A drain therefore waits for a stalled client no
//! longer than that timeout.
//!
//! `GET /healthz` is 200 while the process runs. `GET /readyz` is 200 until the drain begins and
//! 503 after. Neither is signed, so a bucket cannot have either name. The body of the 200 is
//! `ready`, and for a build node `ready read-write` or `ready read-only`, the mode its cache is
//! in ([`local_cache::Mode`]); a read-only node serves, so the status does not change with it.
//! A Mac's node is 503 with the reason while its mount is gone (`treefs/nfs/watch.rs`, `ready.rs`).
//!
//! `GET /usagez`, for alerting and not for a load balancer, is 200 with the age of the usage
//! object that the reconciler publishes (`_tiering/usage`), and 503 with the reason once that
//! object has stood unchanged for longer than [`ServerConfig::usage_stale_after`] by the clock of
//! this process. The puts ignore a stale usage, as if the hot tier were not full, so a stopped
//! reconciler would otherwise show nowhere. A usage object that is missing is judged by the time
//! the server has run, so that a server that starts before the first pass of the reconciler is
//! 200 for that long. `/readyz` does not look at the usage (one stopped reconciler would make
//! every node unready), and the puts are not refused. Without [`ServerConfig::proxy`] it is 200
//! and says the usage is not watched. A bucket cannot be called `usagez` either.
//!
//! `GET /metricz` is 200 with the counters of every source the process has, one block after the
//! other, in the Prometheus text format: the proxy's reads ([`Proxy::metrics`]: hits, misses,
//! errors and bytes of each tier, the copies cold reads made into the hot tier), the OCI read
//! front ([`oci`]) and the local cache ([`local_cache`]). A line says so when the process has
//! none of them. It is not signed either, and a bucket cannot be called `metricz`. A cache node
//! and a storage node are different processes; the README of the crate lists every name and
//! label. A server that is the front of a local cache is a read cache: it answers GET and HEAD
//! and refuses every other method, copies and multipart calls included, with 403
//! `AccessDenied`, before the role of the key is looked at. With [`ServerConfig::cache_writes`]
//! it takes the writes its keys may do (see [`local_cache`]): the roles apply as on any front.
//!
//! # Drain
//!
//! [`Server::begin_drain`], which the binary calls on SIGTERM or SIGINT, starts a sequence that
//! [`Server::serve`] runs: `/readyz` answers 503 at once, and from then on every answer carries
//! `Connection: close`, so that a client does not send its next request on a connection that is
//! about to end. For [`ServerConfig::drain_lb_wait`], the settle, the server goes on accepting
//! and serving everything, so that a load balancer or a client that has not seen the 503 yet is
//! not refused. At the end of the settle it stops accepting connections, without resetting one
//! the kernel has set up for it (`door`), and closes each connection that has no request on the
//! wire (a new one once it has had a moment to send its first) with a lingering close: it shuts
//! its end for writing, so that the client reads a clean end of stream, and goes on reading, and
//! dropping what it reads, until the client closes its end or [`ServerConfig::header_timeout`] has
//! passed. A request that is on the wire (begun, and not answered in full) is served, with
//! `Connection: close`, and its connection is closed in the same way when the answer is out.
//! The bytes that arrive after the server shut its end, a request that came within one round trip
//! of the end of the stream, cannot be answered; they are counted once for each connection in
//! `tierstore_drain_late_requests_total`. The drain waits until every connection is closed, and
//! every lingering close is over, for [`ServerConfig::drain_deadline`] at most. `serve` returns,
//! with the number of requests that the deadline cut: those still running, or still being sent.
//!
//! The OCI read front drains the same way, with the same code (`drain` and `linger`) and a drain
//! of its own (`OciDrain`, which the binary begins with this one). Its late requests are counted in
//! `tierstore_oci_drain_late_requests_total`.

mod auth;
#[cfg(test)]
mod auth_tests;
#[cfg(test)]
mod body_stall_tests;
mod bounds;
mod bucket;
#[cfg(test)]
mod bucket_config_tests;
#[cfg(test)]
mod bucket_life_tests;
#[cfg(test)]
mod bucket_tests;
pub mod build_info;
mod cache_cli;
#[cfg(test)]
mod cache_cli_tests;
#[cfg(test)]
mod cache_handoff_lock_tests;
#[cfg(test)]
mod cache_handoff_sockets_tests;
#[cfg(test)]
mod cache_handoff_tests;
#[cfg(test)]
mod cache_handoff_traffic_tests;
#[cfg(test)]
mod cache_lock_tests;
mod chunked;
#[cfg(test)]
mod chunked_tests;
pub mod cli;
mod cli_heartbeat;
#[cfg(test)]
mod cli_heartbeat_tests;
mod cli_oci;
mod cli_reconcile;
mod cli_serve;
mod cli_text;
mod combined_cli;
#[cfg(test)]
mod combined_cli_tests;
#[cfg(test)]
mod combined_handoff_tests;
#[cfg(test)]
mod combined_order_tests;
#[cfg(test)]
mod completion_tests;
#[cfg(test)]
mod conditional_date_tests;
#[cfg(test)]
mod conditional_delete_tests;
mod config;
mod config_cache;
#[cfg(test)]
mod config_cache_tests;
mod config_cache_tuning;
mod config_combined;
#[cfg(test)]
mod config_combined_tests;
mod config_entry;
mod config_fill;
mod config_handoff;
mod config_hot_only;
mod config_interface;
mod config_io;
mod config_load;
mod config_policy;
mod config_reconcile;
mod config_syntax;
#[cfg(test)]
mod config_testing;
mod config_tier;
mod config_tuning;
mod config_units;
mod config_unknown;
mod counted;
mod delete_objects;
#[cfg(test)]
mod delete_objects_marks_tests;
#[cfg(test)]
mod delete_objects_tests;
mod deprecated;
mod digests;
#[cfg(test)]
mod digests_tests;
#[cfg(test)]
mod docs_examples_tests;
#[cfg(test)]
mod docs_tests;
mod door;
mod drain;
#[cfg(test)]
mod drain_contract_tests;
#[cfg(test)]
mod drain_switch_tests;
#[cfg(test)]
mod drain_tests;
mod first_beat;
mod first_format;
mod front;
mod front_counts;
pub mod gc;
#[cfg(test)]
mod gc_server_tests;
#[cfg(test)]
mod gc_tests;
pub mod handoff;
mod handover;
#[cfg(test)]
mod header_timeout_tests;
mod hosted;
#[cfg(test)]
mod hosted_tests;
mod hydrate;
#[cfg(test)]
mod hydrate_pin_down_tests;
mod idle;
#[cfg(test)]
mod idle_tests;
#[cfg(test)]
mod key_rules_tests;
mod keys;
mod launch;
mod linger;
#[cfg(test)]
mod list_delimiter_tests;
#[cfg(test)]
mod list_marks_tests;
#[cfg(test)]
mod list_objects_v1_tests;
#[cfg(test)]
mod list_options_tests;
#[cfg(test)]
mod list_parts_tests;
mod list_token;
#[cfg(test)]
mod list_uploads_delimiter_tests;
#[cfg(test)]
mod list_versions_tests;
mod listen;
mod listing;
pub mod local_cache;
mod lock;
#[cfg(test)]
mod lock_tests;
mod memory_format;
#[cfg(test)]
mod metrics_page_tests;
#[cfg(test)]
mod metrics_tests;
pub mod oci;
mod oci_upstream_setup;
#[cfg(test)]
mod one_call_get_tests;
mod ops;
#[cfg(test)]
mod ops_detached_tests;
#[cfg(test)]
mod ops_tests;
#[cfg(test)]
mod pipes;
pub mod presign;
#[cfg(test)]
mod presign_get_tests;
#[cfg(test)]
mod presign_server_tests;
mod provider;
mod put_ingest;
mod ready;
#[cfg(test)]
mod ready_tests;
#[cfg(test)]
mod reconcile_lock_tests;
mod reply;
#[cfg(test)]
mod reply_tests;
mod request;
#[cfg(test)]
mod request_tests;
#[cfg(test)]
mod reserved_tests;
#[cfg(test)]
mod response_override_tests;
#[cfg(test)]
mod role_tests;
mod rounds;
mod s3_tls;
pub mod scoped;
#[cfg(test)]
mod scoped_rights_tests;
#[cfg(test)]
mod scoped_server_tests;
#[cfg(test)]
mod scoped_tests;
mod server_config;
#[cfg(test)]
mod server_tests;
#[cfg(test)]
mod slow_reader_tests;
mod stop_watcher;
#[cfg(test)]
mod stream_put_tests;
#[cfg(test)]
mod stream_wire_tests;
#[cfg(test)]
mod testing;
mod time;
#[cfg(test)]
mod time_tests;
mod treefs;
mod trees;
#[cfg(test)]
mod unlistable_key_tests;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod update_hook;
#[cfg(test)]
mod uploads_tests;
mod usage_probe;
mod verbs;
mod xml;
#[cfg(test)]
mod xml_tests;

use std::convert::Infallible;
use std::future::poll_fn;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use hyper::header::{CONNECTION, HeaderName, HeaderValue};
use hyper::http::request::Parts;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::{Notify, Semaphore};

use crate::Backend;

pub use gc::GcKey;
pub use keys::AccessKey;
use keys::Role;
pub use local_cache::LocalCache;
pub use presign::{Grant, PresignKey, PresignRequest, presign_get, presign_put};
pub(crate) use ready::ReadyCheck;
pub use scoped::{Prefixes, ScopedKey};
pub use server_config::ServerConfig;

use chunked::Decoder;
use counted::{Connected, Flight};
use drain::Drain;
#[cfg(test)]
use drain::SETTLED;
use hosted::{hosted_bucket, resolve_hosted};
use idle::Watched;
use linger::Lingering;
pub use listen::ListenTuning;
use listen::Listeners;
pub use reply::AnswerBody;
use reply::{Answer, S3Error, answer};
use request::{BoxError, Check, Query, Reader, Target, resolve};
use s3_tls::TlsListeners;

/// How a drain ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Drained {
    /// The requests that were still running when the drain deadline passed: zero for a drain
    /// that waited for every one.
    pub abandoned: usize,
}

/// The default of how long [`Server::serve`] waits after a failed accept before the next
/// ([`ListenTuning::accept_pause`]).
pub(crate) const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

/// The default of how long a client has to finish the TLS handshake with the OCI front.
pub(crate) const OCI_HANDSHAKE: Duration = Duration::from_secs(10);

/// Where [`Server::serve`] takes its connections from: the listener of a socket, and in the
/// tests a channel of pipes, which a test runs on a paused clock.
trait Incoming {
    /// The byte stream of a connection.
    type Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    /// Takes the next connection, once there is one, with the address of its peer.
    fn poll_incoming(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<(Self::Stream, SocketAddr)>>;

    /// The handshakes in flight: begun, and not yet ready to be taken. A source without
    /// handshakes has none.
    fn handshakes(&self) -> io::Result<usize> {
        Ok(0)
    }
}

/// Waits a moment when an accept failed, so that a listener that keeps failing is not asked
/// again at once.
async fn pause_after(failed: bool, pause: Duration) {
    if failed {
        tokio::time::sleep(pause).await;
    }
}

/// The S3 front of a [`Backend`].
pub struct Server {
    backend: Arc<dyn Backend>,
    config: ServerConfig,
    /// When the server was made, by the clock of the config.
    started: u64,
    /// The phase of the drain, the connections it waits for, and its count of late requests;
    /// its `idle` is notified too whenever a request begins or ends or a connection opens or
    /// closes.
    drain: Arc<Drain>,
    /// Notified once, when the drain begins.
    drain_requested: Notify,
    /// The requests that have begun and not ended.
    inflight: AtomicUsize,
    /// The connections that are open.
    open: AtomicUsize,
    next_request: AtomicU64,
    /// One permit for each body, streamed or held whole, that may be taken at once.
    puts: Arc<Semaphore>,
    /// One permit for each GET of an object that may be read at once (`bounds`).
    reads: Arc<Semaphore>,
    /// The front's own counts (`front_counts.rs`).
    counts: front_counts::FrontCounts,
    /// What else `/readyz` asks before it says 200: why the node is not ready, or none.
    ready_check: Option<ReadyCheck>,
}

impl Server {
    /// A server over `backend`.
    #[must_use]
    pub fn new(backend: Arc<dyn Backend>, config: ServerConfig) -> Arc<Self> {
        Arc::new(Self::made(backend, config, None))
    }

    /// The server over `backend` whose `/readyz` also asks `ready_check` (`ready.rs`).
    fn made(
        backend: Arc<dyn Backend>,
        config: ServerConfig,
        ready_check: Option<ReadyCheck>,
    ) -> Self {
        Self {
            puts: Arc::new(Semaphore::new(config.max_concurrent_puts)),
            reads: Arc::new(Semaphore::new(config.max_concurrent_reads)),
            drain: Arc::new(Drain::new(config.header_timeout, Arc::default())),
            backend,
            started: config.clock.now(),
            config,
            drain_requested: Notify::new(),
            inflight: AtomicUsize::new(0),
            open: AtomicUsize::new(0),
            next_request: AtomicU64::new(1),
            counts: front_counts::FrontCounts::default(),
            ready_check,
        }
    }

    #[cfg(test)]
    fn phase(&self) -> u8 {
        self.drain.phase()
    }

    /// Whether the server is serving: the drain has not begun. `/readyz` says 200 then, unless
    /// the server's ready check gives a reason not to (`Server::with_ready_check`).
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.drain.is_ready()
    }

    /// The requests being answered now.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.inflight.load(Ordering::SeqCst)
    }

    /// The streamed bodies that may still be taken at once. For tests and probes; not a stable API.
    #[doc(hidden)]
    #[must_use]
    pub fn put_permits_free(&self) -> usize {
        self.puts.available_permits()
    }

    /// The connections that are open now, those that wait for a request included.
    #[must_use]
    pub fn open_connections(&self) -> usize {
        self.open.load(Ordering::SeqCst)
    }

    /// The connections the drain closed that still wait for their peer to close its end: the
    /// server has shut its end for writing and is reading what the peer still sends.
    #[must_use]
    pub fn lingering_connections(&self) -> usize {
        self.drain.lingering()
    }

    /// Begins the drain: `/readyz` says 503 from now on, and [`Server::serve`] runs the rest of
    /// the sequence. Calling it again does nothing more.
    pub fn begin_drain(&self) {
        self.drain.begin();
        self.drain_requested.notify_one();
    }

    /// Serves the connections of `listener` until the drain has run its course (see the module
    /// docs): the drain begins when [`Server::begin_drain`] is called.
    pub async fn serve(self: &Arc<Self>, listener: TcpListener) -> Drained {
        self.serve_all(vec![listener]).await
    }

    /// [`Server::serve`] over several listeners: the one server, so one drain and one count of
    /// the connections open, takes the connections of all of them, and the drain closes every
    /// one of them.
    pub async fn serve_all(self: &Arc<Self>, listeners: Vec<TcpListener>) -> Drained {
        let incoming = Listeners::new(listeners);
        match self.config.tls.clone() {
            Some(acceptor) => self.serve_from(TlsListeners::new(incoming, acceptor)).await,
            None => self.serve_from(incoming).await,
        }
    }

    /// [`Server::serve`] over any source of connections: the tests serve pipes.
    async fn serve_from<I>(self: &Arc<Self>, mut incoming: I) -> Drained
    where
        I: Incoming + Send,
    {
        loop {
            tokio::select! {
                () = self.accept_one(&mut incoming) => {}
                () = self.drain_requested.notified() => break,
            }
        }
        let wait = tokio::time::sleep(self.config.drain_lb_wait);
        tokio::pin!(wait);
        loop {
            tokio::select! {
                () = self.accept_one(&mut incoming) => {}
                () = &mut wait => break,
            }
        }
        // The idle connections close as the door does, so that a client that waits for the end
        // of its stream frees what it holds.
        self.drain.settle();
        let mut door = door::Closing::begin(incoming, self.config.listen);
        while let Some(accepted) = door.next().await {
            self.take(accepted).await;
        }
        drop(door);
        self.finish_by_deadline().await
    }

    /// Takes the next connection `incoming` gives, once there is room (`bounds`), and serves it.
    async fn accept_one<I: Incoming>(self: &Arc<Self>, incoming: &mut I) {
        self.room_for_a_connection().await;
        let accepted = poll_fn(|cx| incoming.poll_incoming(cx)).await;
        self.take(accepted).await;
    }

    /// Serves a connection that was `accepted`; after an accept that failed, waits a moment.
    async fn take<S>(self: &Arc<Self>, accepted: io::Result<(S, SocketAddr)>)
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let failed = accepted
            .map(|(stream, peer)| self.connection(stream, peer))
            .is_err();
        pause_after(failed, self.config.listen.accept_pause).await;
    }

    /// Waits as [`Server::finish`] does, for [`ServerConfig::drain_deadline`] at most, and says
    /// how many requests that deadline cut.
    async fn finish_by_deadline(&self) -> Drained {
        let finished = tokio::time::timeout(self.config.drain_deadline, self.finish());
        match finished.await {
            Ok(()) => Drained { abandoned: 0 },
            Err(_) => Drained {
                abandoned: self.in_flight().max(self.unsent()),
            },
        }
    }

    /// Waits until no request is in flight, then until every connection has closed after the
    /// answer it was sending, and until every lingering close has ended. A process that ends
    /// before that cuts the answers that were not sent in full, and resets a connection whose
    /// client has not yet read the end of the stream.
    async fn finish(&self) {
        self.wait_idle().await;
        self.drain.wait_for_zero(&self.open).await;
        self.drain.wait_for_zero(&self.drain.lingering).await;
    }

    /// The requests that were read and whose answer was not written in full.
    fn unsent(&self) -> usize {
        self.drain.unsent()
    }

    /// Resolves when no request is in flight.
    async fn wait_idle(&self) {
        self.drain.wait_for_zero(&self.inflight).await;
    }

    /// Serves one connection on a task of its own, which ends with the connection, or after the
    /// drain has closed it.
    fn connection<S>(self: &Arc<Self>, stream: S, peer: SocketAddr)
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let server = Arc::clone(self);
        let watched = Watched::new(stream, self.config.body_idle_timeout, peer);
        let (stream, wire) = Lingering::new(watched, &self.drain);
        let on_wire = Arc::clone(&wire);
        let service = service_fn(move |request| {
            let (server, wire) = (Arc::clone(&server), Arc::clone(&on_wire));
            async move { Ok::<_, Infallible>(server.handle_on(request, Some(&wire)).await) }
        });
        let grace = self.config.listen.door_grace;
        let serving = http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(self.config.header_timeout)
            .serve_connection(TokioIo::new(stream), service);
        let connected = Connected::enter(self);
        let settled = self.drain.settled.subscribe();
        drop(tokio::spawn(async move {
            let _connected = connected;
            tokio::pin!(serving);
            tokio::select! {
                // A connection that ends badly has nothing to tell the other side.
                _ = serving.as_mut() => return,
                // The settle is over. A connection with a request on the wire is closed once
                // that request is answered in full; one without is closed now, and the stream
                // lingers.
                () = drain::time_to_close(&wire, settled, grace) => {}
            }
            serving.as_mut().graceful_shutdown();
            let _ = serving.await;
        }));
    }

    /// Answers one request.
    pub async fn handle<B>(&self, request: Request<B>) -> Response<AnswerBody>
    where
        B: hyper::body::Body + Send,
        B::Data: Send,
        B::Error: Into<BoxError>,
    {
        self.handle_on(request, None).await
    }

    /// [`Server::handle`] for a request that came on a connection with this `wire`: a streamed
    /// answer holds the wire until its body is over, so that the drain does not close the
    /// connection in the middle of it.
    #[expect(
        clippy::expect_used,
        reason = "a request id is hex digits, which a header value holds"
    )]
    async fn handle_on<B>(
        &self,
        request: Request<B>,
        wire: Option<&Arc<linger::Wire>>,
    ) -> Response<AnswerBody>
    where
        B: hyper::body::Body + Send,
        B::Data: Send,
        B::Error: Into<BoxError>,
    {
        let _flight = Flight::enter(self);
        let number = self.next_request.fetch_add(1, Ordering::SeqCst);
        let id = format!("{number:016X}");
        let (parts, body) = request.into_parts();
        let outcome = self.respond(&parts, body).await;
        let path = parts.uri.path();
        let mut response = outcome.unwrap_or_else(|error| {
            if error.is_timeout() {
                self.log_stalled(&parts, &id, error.message());
            }
            let detail = error.detail();
            detail
                .into_iter()
                .for_each(|why| self.log_failed(&parts, &id, why));
            error.into_answer(path, &id)
        });
        let name = HeaderName::from_static("x-amz-request-id");
        response
            .headers_mut()
            .insert(name, HeaderValue::from_str(&id).expect("hex digits"));
        if self.drain.closes_answers() {
            let close = HeaderValue::from_static("close");
            response.headers_mut().insert(CONNECTION, close);
        }
        if let Some(wire) = wire {
            response.body_mut().hold_wire(wire);
        }
        response
    }

    /// Logs what the store said about a request it failed: the client got a fixed text.
    fn log_failed(&self, parts: &Parts, id: &str, detail: &str) {
        let (method, path) = (&parts.method, parts.uri.path());
        tracing::warn!("tierstore: request {id} ({method} {path}) failed: {detail}");
    }

    /// Logs a request that was ended because its body stalled.
    fn log_stalled(&self, parts: &Parts, id: &str, why: &str) {
        let (method, path) = (&parts.method, parts.uri.path());
        tracing::warn!("tierstore: request {id} ({method} {path}): {why} Closed.");
    }

    async fn respond<B>(&self, parts: &Parts, body: B) -> Result<Answer, S3Error>
    where
        B: hyper::body::Body + Send,
        B::Data: Send,
        B::Error: Into<BoxError>,
    {
        // The probes are on the paths of the host that is not a bucket's: on a bucket's host a key
        // may be called `healthz`.
        let hosted = hosted_bucket(parts, &self.config.domains);
        if hosted.is_none()
            && let Some(answer) = self.probe(parts).await
        {
            return Ok(answer);
        }
        if matches!(parts.method, Method::GET | Method::HEAD) {
            ops::refuse_unsigned_overrides(parts)?;
        }
        let signed = auth::verify(&self.config, parts)?;
        let call = hydrate::asked(&parts.method, parts.uri.path());
        if let Some(call) = call.filter(|_| hosted.is_none()) {
            return self.hydrate(parts, call, &signed, body).await;
        }
        let reads = matches!(parts.method, Method::GET | Method::HEAD);
        if self.config.cache.is_some() && !self.config.cache_writes && !reads {
            return Err(S3Error::read_cache());
        }
        signed.role.permit(&parts.method)?;
        let target = match &hosted {
            Some(label) => resolve_hosted(&self.config.bucket, label, parts.uri.path())?,
            None => resolve(&self.config.bucket, parts.uri.path())?,
        };
        let query = Query::parse(parts.uri.query())?;
        if let Some(grant) = &signed.presign {
            grant.permit(parts, &target, &query)?;
        } else if !parts.headers.contains_key("authorization") {
            // No header: a presigned URL of a key that reads.
            presign::permit_read(&target, &query)?;
        }
        // After the presigning grant, which refuses a listing: a presigned request may only PUT.
        if parts.method == Method::GET && query.has("uploads") && target == Target::Bucket {
            signed
                .role
                .permit_list_uploads(query.get("prefix").unwrap_or_default())?;
        }
        let deleting = ops::deletes_many(&parts.method, &target, &query);
        let puts = matches!((&parts.method, &target), (&Method::PUT, Target::Object(_)));
        // The checksum headers of a put, and of DeleteObjects, are those of the body.
        let data = puts || deleting;
        let check = Check::new(&signed.payload, &parts.headers, data)?;
        if let Role::Scoped(scopes) = &signed.role {
            scoped::permit(scopes, parts, &target, &query)?;
        }
        let limit = ops::body_limit(self.config.max_request_bytes, deleting, parts, &target);
        let limit = signed.presign.as_ref().map_or(limit, |grant| {
            limit.min(usize::try_from(grant.max_object_bytes).unwrap_or(usize::MAX))
        });
        let config = &self.config;
        let floor = (config.put_min_bytes_per_sec, config.put_rate_grace);
        let stream = check
            .framing()
            .filter(|framing| framing.signed())
            .and_then(|_| auth::stream(config, parts));
        let decoder = check
            .framing()
            .map(|framing| Decoder::new(framing, stream, config.aws_chunked_max_line_bytes));
        let reader = Reader::new(body, limit, config.body_idle_timeout)
            .with_decoder(decoder)
            .with_floor(floor.0, floor.1, Arc::clone(&config.rate_clock));
        let writes = match (&signed.presign, &signed.role) {
            (Some(grant), _) => ops::Writes::Presigned(grant),
            (None, Role::Full) => ops::Writes::Full,
            (None, _) => ops::Writes::Creates,
        };
        self.dispatch(parts, target, &query, reader, check, writes)
            .await
    }

    /// The answer to a health or readiness probe, which are not signed.
    async fn probe(&self, parts: &Parts) -> Option<Answer> {
        let read = matches!(parts.method, Method::GET | Method::HEAD);
        let (status, text) = match (read, parts.uri.path(), self.is_ready()) {
            (true, "/healthz", _) => (StatusCode::OK, "ok".to_owned()),
            (true, "/readyz", true) => self.ready_answer(),
            (true, "/readyz", false) => (StatusCode::SERVICE_UNAVAILABLE, "draining".to_owned()),
            (true, "/usagez", _) => self.usage_probe().await,
            (true, "/metricz", _) => (StatusCode::OK, self.metrics_probe()),
            _ => return None,
        };
        let headers = [("content-type", "text/plain".to_owned())];
        Some(answer(status, &headers, Bytes::from(text)))
    }

    /// The body of a 200 from `/readyz`: `ready`, and for a build node the mode of its cache,
    /// `ready read-only` or `ready read-write` (see [`local_cache::Mode`]). The status does not
    /// depend on the mode: a read-only node serves.
    fn ready_text(&self) -> String {
        match &self.config.cache {
            Some(cache) => format!("ready {}", cache.mode().as_str()),
            None => "ready".to_owned(),
        }
    }

    /// The text of `/metricz`: the block of every source of counters the process has (the proxy's,
    /// the OCI front's, the local cache's; every one that exists), each ending in a newline, or one
    /// line that names them all when there is none; then, always, `tierstore_build_info`
    /// ([`build_info::gauge`]), and `tierstore_config_info` for a process started from a file.
    fn metrics_probe(&self) -> String {
        let blocks = [
            self.config.proxy.as_ref().map(|proxy| proxy.metrics()),
            self.config.oci_metrics.as_ref().map(|oci| oci.render()),
            self.config.cache.as_ref().map(|cache| cache.metrics()),
        ];
        let mut text = String::new();
        for block in blocks.into_iter().flatten() {
            text.push_str(&block);
            if !block.ends_with('\n') {
                text.push('\n');
            }
        }
        if text.is_empty() {
            text = "# this server has no proxy, no OCI read front and no local cache\n".to_owned();
        }
        let late = self.late_requests();
        text.push_str("# TYPE tierstore_drain_late_requests_total counter\n");
        text.push_str(&format!("tierstore_drain_late_requests_total {late}\n"));
        text.push_str(&self.front_families());
        let (version, commit) = (build_info::VERSION, build_info::COMMIT);
        text.push_str(&build_info::gauge(version, commit, self.config.slot));
        let file = self.config.config_sha256.as_deref();
        text.push_str(&file.map_or_else(String::new, build_info::config_gauge));
        text
    }
}
