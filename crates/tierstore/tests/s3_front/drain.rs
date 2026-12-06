//! The drain over a real listener: how it is wired to the socket that the server accepts on. The
//! sequence of the drain, and its deadline, are tested in the crate, on a paused clock over
//! in-memory pipes (`src/server/drain_tests.rs`).

use std::net::SocketAddr;
use std::time::Duration;

use tierstore::server::Drained;
use tierstore_testkit::port::is_taken;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::support::Harness;

/// How long the server goes on serving once the drain began. The test waits for the drain to
/// end and asserts nothing about how long it takes.
const LB_WAIT: Duration = Duration::from_millis(20);

/// The longest a test waits for the drain to end, or for a connection it is to take. It only
/// stops a test that hangs, and then the test fails.
const SAFETY: Duration = Duration::from_secs(60);

/// The server's listener, and a second descriptor of the same socket that the test keeps.
///
/// A connect to the port of a drained server tells nothing about the server once it has
/// dropped its listener: the port is free, and another socket of the test binary can be on it (a
/// listener given the number by a bind of port 0, or a connection given it as its source port,
/// which then connects to itself), so the connect succeeds with the server in the right. While
/// the test keeps its descriptor the socket stays open and listening after the server has
/// dropped its own: the port stays the test's, and a connection made to it waits in the
/// socket's queue until someone accepts it, which once drained can only be the test.
fn listener_kept_by_the_test() -> (TcpListener, std::net::TcpListener) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bound");
    let kept = listener.try_clone().expect("a second descriptor");
    listener.set_nonblocking(true).expect("non-blocking");
    let listener = TcpListener::from_std(listener).expect("registered");
    (listener, kept)
}

/// Takes the next connection of the test's descriptor of the listener.
async fn accept_on(kept: std::net::TcpListener) -> SocketAddr {
    kept.set_nonblocking(true).expect("non-blocking");
    let kept = TcpListener::from_std(kept).expect("registered");
    let accepted = tokio::time::timeout(SAFETY, kept.accept()).await;
    let (_, from) = accepted.expect("the test took the connection").unwrap();
    from
}

/// Asserts that a drain over a real listener ends with nothing cut when the only connection is a
/// kept-alive one that has had its answer and has nothing in flight, that the server has no
/// connection open once it has ended, and that it takes no new connection then: a connection
/// made after the drain stays in the listening socket's queue, which the test alone still holds,
/// until the test takes it (a server still accepting would take it first, and the test's accept
/// would wait until it fails). After the drain no other socket can bind the port.
#[tokio::test]
async fn a_drain_closes_the_idle_connections_and_ends_and_then_takes_no_connection() {
    let (listener, kept) = listener_kept_by_the_test();
    let started = Harness::start_fixed_on(listener, |config| config.drain_lb_wait = LB_WAIT);
    let h = started.await;
    let client = tierstore_testkit::http::client();
    let health = format!("http://{}/healthz", h.addr);
    let probe = client.get(&health).send().await.unwrap();
    assert_eq!(probe.status(), 200);
    assert_eq!(probe.text().await.unwrap(), "ok");
    h.server.begin_drain();
    let drained = tokio::time::timeout(SAFETY, h.served).await;
    assert_eq!(drained.unwrap().unwrap(), Drained { abandoned: 0 });
    assert_eq!(h.server.open_connections(), 0);

    assert!(is_taken(h.addr), "the port was free to bind");
    let late = TcpStream::connect(h.addr).await.expect("queued");
    assert_eq!(accept_on(kept).await, late.local_addr().unwrap());
}

/// Asserts that a connect to the port of a server whose drain has ended succeeds while anything
/// else keeps a listening socket on that port: the server has dropped its listener and holds no
/// connection, and the connection waits for the test. Here the socket is kept by the test's
/// descriptor of it; any other socket listening on the freed number, such as another test's
/// listener given it by a bind of port 0, would answer the same way. So the check this file
/// made, that such a connect fails, can fail with the server drained as it should be.
#[tokio::test]
async fn a_connect_to_the_port_of_a_drained_server_reaches_whatever_else_listens_there() {
    let (listener, kept) = listener_kept_by_the_test();
    let started = Harness::start_fixed_on(listener, |config| config.drain_lb_wait = LB_WAIT);
    let h = started.await;
    h.server.begin_drain();
    let drained = tokio::time::timeout(SAFETY, h.served).await;
    assert_eq!(drained.unwrap().unwrap(), Drained { abandoned: 0 });

    // `TcpStream::connect(h.addr).await.is_err()`, the check this file made, is false here.
    let late = TcpStream::connect(h.addr).await.expect("queued");
    assert_eq!(accept_on(kept).await, late.local_addr().unwrap());
    assert_eq!(h.server.open_connections(), 0);
}

/// What a client sends to ask `/healthz`, keeping the connection alive.
const HEALTHZ: &[u8] = b"GET /healthz HTTP/1.1\r\nhost: tier.test\r\n\r\n";

/// Asserts, over a real socket, that a connection that is idle when the settle ends gets a clean
/// end of stream, not a reset, that the server then holds it open while the drain waits, so that
/// a request the client writes after the end of stream is read and not answered with a reset, and
/// that the drain ends once the client has closed. It would catch a drain that closes an idle
/// connection with `close()` (a reset for a client that wrote meanwhile), and one that ends
/// without waiting for the client.
#[tokio::test]
async fn an_idle_connection_gets_a_clean_end_of_stream_and_is_held_until_it_closes() {
    let started = Harness::start_fixed(|config| config.drain_lb_wait = LB_WAIT);
    let h = started.await;
    let mut client = TcpStream::connect(h.addr).await.unwrap();
    client.write_all(HEALTHZ).await.unwrap();
    let mut answer = Vec::new();
    let mut piece = [0_u8; 1024];
    while !answer.ends_with(b"\r\n\r\nok") {
        let read = client.read(&mut piece).await.unwrap();
        assert!(read > 0, "the connection ended inside the answer");
        answer.extend_from_slice(&piece[..read]);
    }
    h.server.begin_drain();

    let first = client.read(&mut piece).await;
    assert_eq!(first.unwrap(), 0, "a clean end of stream");
    assert_eq!(h.server.lingering_connections(), 1);
    client.write_all(HEALTHZ).await.unwrap();
    let second = client.read(&mut piece).await;
    assert_eq!(second.unwrap(), 0, "still the end of stream");
    assert!(!h.served.is_finished());

    client.shutdown().await.unwrap();
    assert_eq!(h.served.await.unwrap(), Drained { abandoned: 0 });
}
