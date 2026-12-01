//! `tierstore mcp stdio` as an MCP client starts it: a child process spoken to over its standard
//! input and output, one JSON-RPC message per line, and ended by closing its input.
//!
//! The client opens as a legacy client does, with `initialize`, then lists and calls the tools,
//! and asks as a modern client (a version in each request) does in the same process. There is no
//! provider on the socket: a call is a tool error naming it, which is what the binary adds to the
//! calls the unit tests make of a fake provider (`src/server/verbs/mcp/`).

#![cfg(any(target_os = "linux", target_os = "macos"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::io::Write as _;
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use tierstore_testkit::dir::TestDir;

const BIN: &str = env!("CARGO_BIN_EXE_tierstore");

/// The answers of `tierstore mcp stdio <flags>` to `messages`, one line each, after its input is
/// closed: they and its standard error, once it has exited with status 0.
fn session(flags: &[&str], messages: &[Value]) -> (Vec<Value>, String) {
    let mut child = Command::new(BIN)
        .args(["mcp", "stdio"])
        .args(flags)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for message in messages {
        writeln!(input, "{message}").unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "the server ends with its input"
    );
    let answers = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).expect("every line of stdout is one message"))
        .collect();
    (answers, String::from_utf8(output.stderr).unwrap())
}

/// The full name of a method of the provider.
fn method(name: &str) -> String {
    format!("jobscheduler.provider.v1.MountProvider.{name}")
}

/// The modern `_meta` of a request.
fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    })
}

/// Asserts a client's session from start to end through the binary: `initialize` settles the
/// version the client asks for, the notification gets no answer, the list has the read-only
/// `Mount` alone, its call with no provider on the socket is a tool error naming the socket, a
/// write is refused as an unknown tool, a modern `server/discover` in the same process answers
/// the versions served, and the process exits 0 when its input closes, having written nothing on
/// stderr. Catches a binary that writes anything but messages on stdout, does not flush an
/// answer, or waits after its input ends.
#[test]
fn a_client_lists_and_calls_the_tools_over_stdio() {
    let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "mcp-stdio");
    let socket = dir.path().join("provider.sock");
    let messages = [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" },
        }}),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
            "name": method("Mount"),
            "arguments": { "source": { "agent": "a", "run": "js.1" } },
        }}),
        json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
            "name": method("Prepare"),
        }}),
        json!({ "jsonrpc": "2.0", "id": "five", "method": "server/discover", "params": {
            "_meta": meta(),
        }}),
    ];
    let (answers, stderr) = session(&["--socket", socket.to_str().unwrap()], &messages);
    assert_eq!(stderr, "");
    let ids: Vec<&Value> = answers.iter().map(|answer| &answer["id"]).collect();
    assert_eq!(
        ids,
        [&json!(1), &json!(2), &json!(3), &json!(4), &json!("five")]
    );
    assert_eq!(answers[0]["result"]["protocolVersion"], json!("2025-11-25"));
    assert_eq!(
        answers[0]["result"]["serverInfo"]["name"],
        json!("tierstore")
    );
    let tools = answers[1]["result"]["tools"].as_array().unwrap();
    let names: Vec<&Value> = tools.iter().map(|tool| &tool["name"]).collect();
    assert_eq!(names, [&json!(method("Mount"))]);
    assert_eq!(tools[0]["annotations"]["readOnlyHint"], json!(true));
    let at = socket.display();
    assert_eq!(
        answers[2]["result"],
        json!({
            "content": [{
                "type": "text",
                "text": format!(
                    "the mount provider at {at}: {at}: No such file or directory (os error 2)"
                ),
            }],
            "isError": true,
        })
    );
    assert_eq!(answers[3]["error"]["code"], json!(-32_602));
    assert_eq!(
        answers[4]["result"]["supportedVersions"],
        json!(["2026-07-28", "2025-11-25", "2025-06-18"])
    );
    assert_eq!(answers[4]["result"]["resultType"], json!("complete"));
}

/// Asserts `--allow-writes` lists the four methods of the proto, in its order.
#[test]
fn allow_writes_lists_every_method_of_the_proto() {
    let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "mcp-stdio-writes");
    let socket = dir.path().join("provider.sock");
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {
        "_meta": meta(),
    }});
    let (answers, _) = session(
        &["--socket", socket.to_str().unwrap(), "--allow-writes"],
        &[list],
    );
    let names: Vec<&Value> = answers[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| &tool["name"])
        .collect();
    assert_eq!(
        names,
        [
            &json!(method("Prepare")),
            &json!(method("Mount")),
            &json!(method("Release")),
            &json!(method("Sweep")),
        ]
    );
}
