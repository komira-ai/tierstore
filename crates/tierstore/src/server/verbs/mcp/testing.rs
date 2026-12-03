//! What the tests of `tierstore mcp` share: descriptors compiled from a proto's text, and a mount
//! provider on a Unix socket that answers every call as the test says and keeps what it was sent.

use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures::stream;
use http_body_util::{BodyExt as _, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper::{HeaderMap, Request, Response};
use hyper_util::rt::{TokioExecutor, TokioIo};
use protox::file::{File, FileResolver};
use tierstore_testkit::dir::TestDir;
use tokio::net::UnixListener;

/// The encoded `FileDescriptorSet` of the one file `t.proto` whose text is `source`, with its
/// comments when `comments`.
pub(super) fn compiled(source: &'static str, comments: bool) -> Vec<u8> {
    /// The one file a test compiles, whatever name it is opened by.
    struct One(&'static str);
    impl FileResolver for One {
        fn open_file(&self, name: &str) -> Result<File, protox::Error> {
            File::from_source(name, self.0)
        }
    }
    let mut compiler = protox::Compiler::with_file_resolver(One(source));
    let _ = compiler.include_source_info(comments);
    let _ = compiler
        .open_file("t.proto")
        .expect("the test's proto compiles");
    compiler.encode_file_descriptor_set()
}

/// How the fake provider answers a call.
#[derive(Clone)]
pub(in crate::server) enum Reply {
    /// Status OK in the trailers, after the data `body` (a whole gRPC answer, frame and all).
    Ok(Vec<u8>),
    /// The status `code` with `message`, in the trailers after no data.
    Status(i32, &'static str),
    /// The status `code` with `message` in the headers, as a gRPC server answers with no data.
    TrailersOnly(i32, &'static str),
    /// No `grpc-status` at all: HTTP 200 and no trailers.
    NoStatus,
}

/// What the fake provider was sent: the path of each call and the bytes of its body.
pub(in crate::server) type Calls = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// A fake provider listening on `provider.sock` in a new directory, answering every call with
/// `reply`: the directory (which removes the socket with it), the socket and the calls it gets.
pub(in crate::server) fn provider(reply: Reply) -> (TestDir, PathBuf, Calls) {
    let (dir, socket) = TestDir::for_socket(
        &[
            &std::env::temp_dir(),
            Path::new(tierstore_testkit::dir::SHORT_ROOT),
        ],
        "mcp-provider",
        "provider.sock",
    );
    let listener = UnixListener::bind(&socket).expect("the fake provider binds");
    let calls = Calls::default();
    let kept = Arc::clone(&calls);
    drop(tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.expect("a connection");
            let (reply, kept) = (reply.clone(), Arc::clone(&kept));
            let answer = service_fn(move |request: Request<Incoming>| {
                answered(request, reply.clone(), Arc::clone(&kept))
            });
            drop(tokio::spawn(
                http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream), answer),
            ));
        }
    }));
    (dir, socket, calls)
}

/// The frames of an answer of the fake provider.
type Frames = stream::Iter<std::vec::IntoIter<Result<Frame<Bytes>, Infallible>>>;

/// The answer to `request`, kept in `calls`.
async fn answered(
    request: Request<Incoming>,
    reply: Reply,
    calls: Calls,
) -> Result<Response<StreamBody<Frames>>, Infallible> {
    let path = request.uri().path().to_owned();
    let body = request
        .into_body()
        .collect()
        .await
        .expect("a body")
        .to_bytes();
    calls.lock().expect("calls").push((path, body.to_vec()));
    let status = |code: i32, message: &str| {
        let mut headers = HeaderMap::new();
        let _ = headers.insert("grpc-status", code.to_string().parse().expect("a header"));
        let _ = headers.insert("grpc-message", message.parse().expect("a header"));
        headers
    };
    let (headers, frames) = match reply {
        Reply::Ok(data) => (
            HeaderMap::new(),
            vec![
                Frame::data(Bytes::from(data)),
                Frame::trailers(status(0, "")),
            ],
        ),
        Reply::Status(code, message) => (
            HeaderMap::new(),
            vec![Frame::trailers(status(code, message))],
        ),
        Reply::TrailersOnly(code, message) => (status(code, message), Vec::new()),
        Reply::NoStatus => (HeaderMap::new(), Vec::new()),
    };
    let frames: Vec<Result<Frame<Bytes>, Infallible>> = frames.into_iter().map(Ok).collect();
    let mut response = Response::new(StreamBody::new(stream::iter(frames)));
    response.headers_mut().extend(headers);
    let _ = response.headers_mut().insert(
        "content-type",
        "application/grpc".parse().expect("a header"),
    );
    Ok(response)
}

/// `message` as one uncompressed gRPC frame.
pub(in crate::server) fn frame(message: &[u8]) -> Vec<u8> {
    let mut framed = vec![0];
    framed.extend_from_slice(&u32::try_from(message.len()).expect("small").to_be_bytes());
    framed.extend_from_slice(message);
    framed
}
