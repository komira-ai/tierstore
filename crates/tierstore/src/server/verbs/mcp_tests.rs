//! The verb's flags, and the loop of `stdio` over streams the test holds: one answer per line, in
//! order, and the end of the input as the end of the server.

use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context, Poll};

use serde_json::{Value, json};
use tierstore_trees_api::provider::DESCRIPTORS;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use super::super::testing::{args, status};
use super::{Stdio, run, serve_stdio};

/// The flags of `stdio` with the socket `socket`.
fn stdio(socket: &str, allow_writes: bool) -> Stdio {
    Stdio {
        socket: PathBuf::from(socket),
        allow_writes,
    }
}

/// The answers, one JSON value per line, that `input` gets from a server of the provider's tools.
async fn served(input: &str) -> Vec<Value> {
    let mut output = Vec::new();
    serve_stdio(
        &stdio("provider.sock", false),
        DESCRIPTORS,
        input.as_bytes(),
        &mut output,
    )
    .await
    .unwrap();
    let text = String::from_utf8(output).unwrap();
    assert!(
        text.is_empty() || text.ends_with('\n'),
        "each answer ends its line"
    );
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Asserts the verb's help is status 0 on standard output and names `stdio`, and that a call
/// without a transport, with one the verb does not have, or `stdio` without `--socket`, is status
/// 2 with the usage on standard error (clap prints the help there for a missing transport, and an
/// `error:` line before the usage otherwise), before anything is read.
#[test]
fn the_flags_are_a_transport_and_a_socket() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let help = run(&args(&["mcp", "--help"]), &mut out, &mut err);
    assert_eq!(format!("{help:?}"), status(0));
    assert!(String::from_utf8(out).unwrap().contains("stdio"));
    for words in [&["mcp"][..], &["mcp", "stdio"], &["mcp", "http"]] {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let refused = run(&args(words), &mut out, &mut err);
        assert_eq!(format!("{refused:?}"), status(2), "{words:?}");
        assert!(out.is_empty());
        assert!(
            String::from_utf8(err)
                .unwrap()
                .contains("Usage: tierstore mcp"),
            "{words:?}"
        );
    }
}

/// Asserts each line is answered on a line of its own, in order, a notification with none, and
/// that the server ends when its input ends; a last line with no newline is still read. Catches
/// an answer written with a newline inside it, or not flushed, and a server that waits for more
/// after the input ended.
#[tokio::test]
async fn each_line_is_answered_in_order_until_the_input_ends() {
    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\r\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n",
        "not json\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#,
    );
    let answers = served(input).await;
    let ids: Vec<&Value> = answers.iter().map(|answer| &answer["id"]).collect();
    assert_eq!(ids, [&json!(1), &json!(2), &Value::Null, &json!(3)]);
    assert_eq!(answers[0]["result"]["protocolVersion"], json!("2025-11-25"));
    let names: Vec<&Value> = answers[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| &tool["name"])
        .collect();
    assert_eq!(
        names,
        [&json!("jobscheduler.provider.v1.MountProvider.Mount")]
    );
    assert_eq!(answers[2]["error"]["code"], json!(-32_700));
    assert_eq!(answers[3]["result"], json!({}));
    assert!(served("").await.is_empty());
}

/// Asserts the four tools are listed with `--allow-writes`.
#[tokio::test]
async fn allow_writes_lists_every_tool() {
    let mut output = Vec::new();
    let input = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}"#;
    serve_stdio(
        &stdio("p.sock", true),
        DESCRIPTORS,
        input.as_bytes(),
        &mut output,
    )
    .await
    .unwrap();
    let answer: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(answer["result"]["tools"].as_array().unwrap().len(), 4);
}

/// An input whose every read fails.
struct Broken;

impl AsyncRead for Broken {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(Err(io::Error::other("the pipe broke")))
    }
}

impl AsyncWrite for Broken {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(io::Error::other("the pipe broke")))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Asserts the server ends with the reason when its input cannot be read, when its output cannot
/// be written, and when the descriptors it is given make no tools; the verb prints that reason
/// as `tierstore mcp: <why>` and exits 1.
#[tokio::test]
async fn a_broken_stream_or_descriptor_set_ends_the_server_with_the_reason() {
    let unread = serve_stdio(&stdio("p.sock", false), DESCRIPTORS, Broken, Vec::new())
        .await
        .unwrap_err();
    assert_eq!(unread.to_string(), "reading the input: the pipe broke");
    let line = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let unwritten = serve_stdio(&stdio("p.sock", false), DESCRIPTORS, &line[..], Broken)
        .await
        .unwrap_err();
    assert_eq!(unwritten.to_string(), "writing the output: the pipe broke");
    let undecoded = serve_stdio(&stdio("p.sock", false), &[0xff, 0xff], &b""[..], Vec::new())
        .await
        .unwrap_err();
    assert!(
        undecoded
            .to_string()
            .starts_with("the provider's descriptors: "),
        "{undecoded}"
    );
}
