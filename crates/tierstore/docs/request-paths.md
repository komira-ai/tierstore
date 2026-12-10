# The path of a request

The functions an S3 request runs through on a storage node, from the connection to the tier that answers: a GET of an object the hot tier holds, a GET of an object only the cold tier holds, and a PUT of a new key. The hot tier is drawn as a directory on the node's disk and the cold tier as an S3 store; the server holds each tier as a backend, so another kind of store answers in their place where the configuration names one. Every function and file named here is held to the source by a test of the crate.

In the diagrams a solid arrow is a call the caller's body makes, and a dashed one is what carries the request where there is no call (the connection, a spawned task).

## The steps every request takes

1. `Server::connection()` in `crates/tierstore/src/server/mod.rs` serves one connection on a task of its own, which ends with the connection or after the drain has closed it; each request of it goes to `Server::handle_on()`.
2. `Server::handle_on()` in `crates/tierstore/src/server/mod.rs` holds the connection while a streamed answer's body is still being sent, so the drain does not cut it, and takes the request's body slots in the client's name.
3. `Server::respond()` in `crates/tierstore/src/server/mod.rs` answers a probe (`/healthz`, `/readyz`, `/usagez`, `/metricz`) on a host that is not a bucket's; for any other request it checks the signature or presigned grant, hands a `POST` of `/_tierstore/v1/flush` on that host to `Server::flush()` in `crates/tierstore/src/server/flush.rs` (the flush call of the levels of acknowledgement), checks the role's permission, resolves the bucket and the key from the host or the path, sets up the checks of the body's hashes and limits, and passes the request on through `answered()` in `crates/tierstore/src/server/ack.rs`, which refuses, before any body is read, a write that asks with `x-tierstore-ack` for a level of acknowledgement above the node's own, and names in that header the level a write reached when it asked for one or a policy sets one.
4. `Server::dispatch()` in `crates/tierstore/src/server/ops.rs` picks the operation from the method, the path and the query (see [the S3 front](s3-front.md)); on a node with an outbox, a `PUT` of an object that is not a part or a copy, and a `DELETE` of an object, first waits in `Server::ordered()` in `crates/tierstore/src/server/ops/behind.rs` for the writes of its order group that went behind before it (see [the levels of acknowledgement](configuration.md#the-levels-of-acknowledgement-of-a-write)).

## GET of an object the hot tier holds

```diagram
alt: An S3 client's GET reaches the Server over its connection; the Server reads through the Proxy, whose Inner opens the object in the hot tier, a DirBackend.
node client 0 0 "S3 client" "GET of a key"
node server 1 0 "Server" "the S3 front" main
node proxy 2 0 "Proxy" "the tiers"
node inner 2 1 "Inner" "of the Proxy"
node dir 1 1 "DirBackend" "hot tier" hot
edge client server "GET" dashed
edge server proxy "read"
edge proxy inner "read"
edge inner dir "hot read"
```

After the steps every request takes:

1. `Server::get_object()` in `crates/tierstore/src/server/ops.rs` makes one call to the backend, which gives the object's meta and its body as it arrives; the headers are made from the meta and the status from the window the body holds. A GET that finds no read permit free is answered 503 `SlowDown` before the object is opened.
2. `Server::read_object()` in `crates/tierstore/src/server/ops.rs` is that call, once the GET holds its permit; the permit is held until the body of the answer is over or dropped.
3. `Proxy::open_read()` in `crates/tierstore/src/tiered.rs` opens the read through the tiers.
4. `Inner::open_object()` in `crates/tierstore/src/tiered/read.rs` opens the read of the span the request asks for (the whole object without a range), from the hot tier first.
5. `Inner::hot_open()` in `crates/tierstore/src/tiered/read.rs` is the hot tier's read, in which a stub the eviction left in place of an object counts as a miss: an answer whose meta names a stub is one, and an empty answer whose meta does not say, or a ranged one the store refused, is followed by one HEAD where the hot tier may hold stubs.
6. `DirBackend::open_read()` in `crates/tierstore/src/dir.rs` opens the file once: the meta and the chunks of the body are those of that one file. On a hit the body of the answer is this stream.

## GET of an object only the cold tier holds

```diagram
alt: An S3 client's GET reaches the Server over its connection; the Server reads through the Proxy, whose Inner finds no object in the hot tier (a DirBackend) and reads it from the cold tier (an S3Backend).
node client 0 0 "S3 client" "GET of a key"
node server 1 0 "Server" "the S3 front" main
node proxy 2 0 "Proxy" "the tiers"
node inner 2 1 "Inner" "of the Proxy"
node dir 1 1 "DirBackend" "hot tier" hot
node s3 2 2 "S3Backend" "cold tier" remote
edge client server "GET" dashed
edge server proxy "read"
edge proxy inner "read"
edge inner dir "hot read"
edge inner s3 "cold read"
```

The first steps are those of a hit, up to `DirBackend::open_read()` in `crates/tierstore/src/dir.rs`, which finds no file, or finds a stub that `Inner::hot_open()` in `crates/tierstore/src/tiered/read.rs` counts as a miss. Then:

1. `Inner::miss_read()` in `crates/tierstore/src/tiered/mark_reads.rs` reads the key after the hot tier missed it: the cold read, in parallel with the key's marker where markers are read, and the hot read once more if the marker says the key is deleted.
2. `Inner::cold_open()` in `crates/tierstore/src/tiered/read.rs` is the cold tier's read of the span: an object the cold tier does not have either is counted as a cold miss, and any other failure of the call as a cold error.
3. `S3Backend::open_read()` in `crates/tierstore/src/s3.rs` sends one GET, whole or ranged, whose answer gives the object's size (its `Content-Length`, or the total of its `Content-Range`), its tag and its time of last write; the body is passed on as it arrives.
4. `Inner::ask_copy_back_of()` in `crates/tierstore/src/tiered/mark_reads.rs` asks for the copy of the object back into the hot tier, after the cold tier answered a whole read of it and while the hot tier's level is below `Critical`: by its entry where the entry protocol is active, or by its marker where markers are read and the object is small enough to copy back.

## PUT of a new key

```diagram
alt: An S3 client's PUT reaches the Server over its connection; the Server streams the body to the backend's put, which goes through the Proxy to its Inner, and then answers the put.
node client 0 0 "S3 client" "PUT of a key"
node server 1 0 "Server" "the S3 front" main
node backend 2 0 "Backend" "streamed put"
node proxy 2 1 "Proxy" "the tiers"
node inner 2 2 "Inner" "of the Proxy"
node landed 1 1 "landed" "the answer"
edge client server "PUT" dashed
edge server backend "put"
edge backend proxy "put"
edge proxy inner "put"
edge server landed "answer"
```

This is a plain PUT of the full key under the format `active-marks`, with a streamed body, of a key the hot tier does not hold. After the steps every request takes:

1. `Server::put_streamed()` in `crates/tierstore/src/server/ops.rs` stores the object from the body of the request as it arrives. The pieces are checked against the hashes of the request as they pass, and go on through a short queue to the backend's streamed put, which makes the object visible only after the last piece; a refused body ends the stream with an error and nothing is stored. The backend's call runs on a task of its own, so a client that goes away after handing over the whole body leaves the put to finish.
2. `Backend::put_stream_digested()` in `crates/tierstore/src/backend.rs` passes a plain put of the full key on as a put that replaces; a create-only put and a put that swaps on a tag take other calls of the backend.
3. `Proxy::put_stream_replacing()` in `crates/tierstore/src/tiered.rs` replaces a key that exists where the format says `active-marks`, and creates under every other format.
4. `Inner::put_replacing()` in `crates/tierstore/src/tiered/plain_put.rs` routes the put to `Inner::put_plain()` under `active-marks`, and to the create-only put of the backend under any other format.
5. `Inner::route_write()` in `crates/tierstore/src/tiered/pause.rs` checks that the write may go on and says how it is made: the key is not reserved, writes are not paused, and the format says either that writes are made on entries, or `active-marks` with the marks bucket this proxy has.
6. `Inner::put_plain()` in `crates/tierstore/src/tiered/plain_put.rs` is the put of the key under the marks protocol once it is admitted with its marker: the overwrite of an object the hot tier holds already, or, as here, the fast path of a new key.
7. `Inner::put_new_stream()` in `crates/tierstore/src/tiered/plain_put.rs` is the fast path for a streamed body: such bytes cannot be sent again, so a put that meets a race to create the same key is answered `Unavailable` and the client's retry overwrites.
8. `Inner::land_marked()` in `crates/tierstore/src/tiered/marked_put.rs` writes the object, create-only, together with its marker.
9. `answer_put()` in `crates/tierstore/src/server/ops/landed.rs` makes the 200 of the put with its `ETag` header; when the backend's answer gave no tag, the tag comes from a HEAD of the object.
