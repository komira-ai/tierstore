//! One plain HTTP/1.1 request on a connection of its own: the PUTs that write a tree into the
//! upstream, the GET of a node's `/metricz`, and the calls of the cases of write-behind ownership
//! ([`request`]), which carry headers and are signed.

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::Method;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

#[cfg(target_os = "linux")]
use crate::rig::{Call, Reply};
#[cfg(target_os = "linux")]
use crate::sigv4::{self, Signed};

/// Sends `method` of `path` with `body` to the loopback address `address`: the answer's status
/// and body.
///
/// # Errors
/// The connection, the request or the answer failed, as text naming the request.
pub(crate) async fn call(
    address: &str,
    method: Method,
    path: &str,
    body: Vec<u8>,
) -> Result<(u16, Vec<u8>), String> {
    let what = format!("{method} http://{address}{path}");
    let request = hyper::Request::builder()
        .method(method)
        .uri(path)
        .header(hyper::header::HOST, address)
        .body(Full::new(Bytes::from(body)))
        .map_err(|why| format!("{what}: {why}"))?;
    let answer = async {
        let stream = TcpStream::connect(address).await?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(connection);
        let response = sender.send_request(request).await?;
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await?.to_bytes();
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>((status, bytes.to_vec()))
    };
    answer.await.map_err(|why| format!("{what}: {why}"))
}

/// Sends `call` to the loopback address `address`, signed with `key` at `unix` seconds unless
/// the call is left unsigned or there is no key: the answer, whatever its status.
///
/// # Errors
/// The connection, the request or the answer failed, as text naming the request.
#[cfg(target_os = "linux")]
pub(crate) async fn request(
    address: &str,
    call: &Call,
    key: Option<(&str, &str)>,
    unix: u64,
) -> Result<Reply, String> {
    let query = sigv4::canonical_query(&call.query);
    let target = if query.is_empty() {
        call.path.clone()
    } else {
        format!("{}?{query}", call.path)
    };
    let what = format!("{} http://{address}{target}", call.method);
    let mut builder = hyper::Request::builder()
        .method(call.method.as_str())
        .uri(&target)
        .header(hyper::header::HOST, address);
    let signing = key.filter(|_| !call.unsigned).map(|key| {
        let signed = Signed {
            method: &call.method,
            host: address,
            path: &call.path,
            query: &call.query,
            headers: &call.headers,
            body: &call.body,
        };
        sigv4::sign(key, &signed, unix)
    });
    for (name, value) in call.headers.iter().chain(signing.iter().flatten()) {
        builder = builder.header(name.as_str(), value.as_str());
    }
    let request = builder
        .body(Full::new(Bytes::from(call.body.clone())))
        .map_err(|why| format!("{what}: {why}"))?;
    let answer = async {
        let stream = TcpStream::connect(address).await?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(connection);
        let response = sender.send_request(request).await?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_owned(),
                    String::from_utf8_lossy(value.as_bytes()).into_owned(),
                )
            })
            .collect();
        let body = response.into_body().collect().await?.to_bytes().to_vec();
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(Reply {
            status,
            headers,
            body,
        })
    };
    answer.await.map_err(|why| format!("{what}: {why}"))
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod tests;
