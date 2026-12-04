//! The protocol, message by message: JSON-RPC's errors, the legacy handshake, the modern
//! per-request version, the listing and the calls of the tools.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use tierstore_trees_api::prost::Message as _;
use tierstore_trees_api::provider::DESCRIPTORS;
use tierstore_trees_api::provider::v1::MountResponse;

use super::super::testing::{Reply, frame, provider};
use super::super::tools::tools_of;
use super::{LEGACY, MODERN, Server};
use crate::server::build_info::VERSION;

/// The full name of a method of the provider.
fn method(name: &str) -> String {
    format!("tierstore.mount.v1.MountProvider.{name}")
}

/// A server of the provider's tools on `socket`, with the writes when `allow_writes`.
fn server(allow_writes: bool, socket: &Path) -> Server {
    let tools = tools_of(DESCRIPTORS).unwrap();
    Server::new(
        tools,
        allow_writes,
        socket.to_owned(),
        Duration::from_secs(60),
    )
}

/// The answer to `message`, which has one.
async fn ask(server: &mut Server, message: Value) -> Value {
    server.answer(message.to_string().as_bytes()).await.unwrap()
}

/// The modern `_meta` of a request.
fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": MODERN,
        "io.modelcontextprotocol/clientCapabilities": {},
    })
}

/// A modern request of `method` with `params` (which get the `_meta`).
fn modern(id: u64, method: &str, mut params: Value) -> Value {
    params["_meta"] = meta();
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

/// The error answer of `id` with `code` and `message`.
fn fault(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// The instructions of a server on `socket`, started without `--allow-writes` unless `writes`.
fn instructions(socket: &Path, writes: bool) -> String {
    let held = if writes {
        String::new()
    } else {
        format!(
            " The methods that change the provider's state ({}, {}, {}) are not offered: this \
             server was started without --allow-writes.",
            method("Prepare"),
            method("Release"),
            method("Sweep")
        )
    };
    format!(
        "The tools call the mount provider of a tierstore node, on its Unix socket {}: one tool \
         for each method of tierstore.mount.v1.MountProvider (mount.proto), with the \
         method's request as its arguments and its answer as its result, both in protobuf's JSON \
         form.{held}",
        socket.display()
    )
}

/// The server's `Implementation`.
fn server_info() -> Value {
    json!({ "name": "tierstore", "title": "tierstore mount provider", "version": VERSION })
}

/// Asserts each message that is not a request of the protocol gets JSON-RPC's error for it, with
/// the request's id where one could be read and null where not: a line that is not JSON, a batch,
/// JSON that is not an object, an id that is neither a string nor an integer, a request without
/// `"jsonrpc": "2.0"` or a method, and parameters that are not an object. Catches a malformed
/// line that ends the server or is answered with a result.
#[tokio::test]
async fn what_is_not_a_request_gets_json_rpcs_error() {
    let (_dir, socket, _) = provider(Reply::NoStatus);
    let mut server = server(false, &socket);
    let parsed = server.answer(b"{\"jsonrpc\":").await.unwrap();
    assert_eq!(
        (&parsed["id"], &parsed["error"]["code"]),
        (&Value::Null, &json!(-32_700))
    );
    assert!(
        parsed["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Parse error: ")
    );
    let invalid = |id: Value, why: &str| fault(id, -32_600, &format!("Invalid Request: {why}"));
    assert_eq!(
        ask(&mut server, json!([])).await,
        invalid(
            Value::Null,
            "a batch is not a message of this protocol; send one per line"
        )
    );
    assert_eq!(
        ask(&mut server, json!("ping")).await,
        invalid(Value::Null, "a message is a JSON object")
    );
    for id in [json!(null), json!(1.5), json!(true)] {
        assert_eq!(
            ask(
                &mut server,
                json!({ "jsonrpc": "2.0", "id": id, "method": "ping" })
            )
            .await,
            invalid(Value::Null, "an id is a string or an integer")
        );
    }
    let neither = "a request has \"jsonrpc\": \"2.0\" and a method";
    assert_eq!(
        ask(&mut server, json!({ "id": "a", "method": "ping" })).await,
        invalid(json!("a"), neither)
    );
    assert_eq!(
        ask(&mut server, json!({ "jsonrpc": "2.0", "id": 7 })).await,
        invalid(json!(7), neither)
    );
    assert_eq!(
        ask(&mut server, json!({ "jsonrpc": "2.0" })).await,
        invalid(Value::Null, neither)
    );
    assert_eq!(
        ask(
            &mut server,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "ping", "params": [] })
        )
        .await,
        fault(json!(1), -32_602, "params is an object")
    );
}

/// Asserts that an integer id above the signed range is an id: the answer carries it back as it
/// came, not an `Invalid Request`.
#[tokio::test]
async fn an_integer_id_above_the_signed_range_is_answered_as_it_came() {
    let (_dir, socket, _) = provider(Reply::NoStatus);
    let mut server = server(false, &socket);
    let line = r#"{"jsonrpc":"2.0","id":18446744073709551615,"method":"ping"}"#;
    let answer = server.answer(line.as_bytes()).await.unwrap();
    assert_eq!(answer["id"].as_u64(), Some(u64::MAX));
    assert_eq!(answer["result"], json!({}));
    assert!(answer.get("error").is_none());
}

/// Asserts notifications and a client's answers get no answer at all, before and after
/// `initialize`.
#[tokio::test]
async fn notifications_and_answers_get_no_answer() {
    let (_dir, socket, _) = provider(Reply::NoStatus);
    let mut server = server(false, &socket);
    for message in [
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 1 } }),
        json!({ "jsonrpc": "2.0", "id": 1, "result": {} }),
        json!({ "jsonrpc": "2.0", "id": 2, "error": { "code": 1, "message": "no" } }),
    ] {
        assert_eq!(server.answer(message.to_string().as_bytes()).await, None);
    }
}

/// Asserts the legacy handshake: `initialize` settles the client's version when it is one this
/// server serves and its latest legacy version when not (an older one, a later one, none), and
/// answers what the server is and offers; `ping` answers before it; and after it a request with
/// no `_meta` is served in that version, without the modern fields. Before it, such a request is
/// refused, naming both ways to name a version. Catches a server that serves a request of no era,
/// or answers an unsupported version with itself.
#[tokio::test]
async fn initialize_settles_a_legacy_version_for_the_process() {
    let (_dir, socket, _) = provider(Reply::NoStatus);
    let mut server = server(false, &socket);
    let request = |id: u64, method: &str, params: Value| json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    assert_eq!(
        ask(&mut server, request(1, "tools/list", json!({}))).await,
        fault(
            json!(1),
            -32_602,
            "the request names no protocol version: give \
             params._meta[\"io.modelcontextprotocol/protocolVersion\"] (2026-07-28) and \
             params._meta[\"io.modelcontextprotocol/clientCapabilities\"], or send initialize \
             first (2025-11-25, 2025-06-18)"
        )
    );
    assert_eq!(
        ask(
            &mut server,
            json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" })
        )
        .await,
        json!({ "jsonrpc": "2.0", "id": 2, "result": {} })
    );
    let initialize = |id: u64, version: Option<&str>| {
        let params = version.map_or_else(|| json!({}), |v| json!({ "protocolVersion": v }));
        request(id, "initialize", params)
    };
    assert_eq!(
        ask(&mut server, initialize(3, Some("2025-06-18"))).await,
        json!({ "jsonrpc": "2.0", "id": 3, "result": {
            "protocolVersion": "2025-06-18",
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": server_info(),
            "instructions": instructions(&socket, false),
        }})
    );
    for (id, asked) in [(4, Some("2024-11-05")), (5, Some(MODERN)), (6, None)] {
        let answer = ask(&mut server, initialize(id, asked)).await;
        assert_eq!(
            answer["result"]["protocolVersion"],
            json!(LEGACY[0]),
            "{asked:?}"
        );
    }
    let mount = tools_of(DESCRIPTORS).unwrap().remove(1).listed;
    assert_eq!(
        ask(&mut server, request(7, "tools/list", json!({}))).await,
        json!({ "jsonrpc": "2.0", "id": 7, "result": { "tools": [mount] } })
    );
    assert_eq!(
        ask(&mut server, request(8, "server/discover", json!({}))).await,
        fault(json!(8), -32_601, "Method not found: server/discover")
    );
}

/// Asserts the modern era: `server/discover` answers every version served, the capabilities and
/// the caching hints; `tools/list` answers the read-only tool with the hints; both are complete
/// and name the server in `_meta`; `ping`, gone from the revision, is not found. Catches a modern
/// result without `resultType` or caching hints, which the revision requires.
#[tokio::test]
async fn a_modern_request_is_served_alone() {
    let (_dir, socket, _) = provider(Reply::NoStatus);
    let mut server = server(false, &socket);
    let complete = json!({ "io.modelcontextprotocol/serverInfo": server_info() });
    assert_eq!(
        ask(&mut server, modern(1, "server/discover", json!({}))).await,
        json!({ "jsonrpc": "2.0", "id": 1, "result": {
            "resultType": "complete",
            "supportedVersions": [MODERN, LEGACY[0], LEGACY[1]],
            "capabilities": { "tools": { "listChanged": false } },
            "instructions": instructions(&socket, false),
            "ttlMs": 3_600_000,
            "cacheScope": "public",
            "_meta": complete,
        }})
    );
    let mount = tools_of(DESCRIPTORS).unwrap().remove(1).listed;
    assert_eq!(
        ask(&mut server, modern(2, "tools/list", json!({}))).await,
        json!({ "jsonrpc": "2.0", "id": 2, "result": {
            "resultType": "complete",
            "tools": [mount],
            "ttlMs": 3_600_000,
            "cacheScope": "public",
            "_meta": complete,
        }})
    );
    assert_eq!(
        ask(&mut server, modern(3, "ping", json!({}))).await,
        fault(json!(3), -32_601, "Method not found: ping")
    );
    assert_eq!(
        ask(
            &mut server,
            modern(4, "tools/list", json!({ "cursor": "2" }))
        )
        .await,
        fault(
            json!(4),
            -32_602,
            "the cursor is not one this server gave: the list has one page"
        )
    );
}

/// Asserts a modern request whose version this server does not serve is error -32022 with the
/// versions it does and the one asked; a version that is not text, and a request without the
/// client's capabilities (or with capabilities that are not an object), are malformed (-32602).
#[tokio::test]
async fn a_modern_request_names_a_served_version_and_capabilities() {
    let (_dir, socket, _) = provider(Reply::NoStatus);
    let mut server = server(false, &socket);
    let with_meta = |meta: Value| json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": meta } });
    let version = "io.modelcontextprotocol/protocolVersion";
    let capabilities = "io.modelcontextprotocol/clientCapabilities";
    assert_eq!(
        ask(
            &mut server,
            with_meta(json!({ (version): "2025-11-25", (capabilities): {} }))
        )
        .await,
        json!({ "jsonrpc": "2.0", "id": 1, "error": {
            "code": -32_022,
            "message": "Unsupported protocol version",
            "data": { "supported": [MODERN, LEGACY[0], LEGACY[1]], "requested": "2025-11-25" },
        }})
    );
    assert_eq!(
        ask(
            &mut server,
            with_meta(json!({ (version): 5, (capabilities): {} }))
        )
        .await,
        fault(json!(1), -32_602, &format!("{version} is a string"))
    );
    let missing = format!("the request names no client capabilities: {capabilities}");
    for meta in [
        json!({ (version): MODERN }),
        json!({ (version): MODERN, (capabilities): "all" }),
    ] {
        assert_eq!(
            ask(&mut server, with_meta(meta)).await,
            fault(json!(1), -32_602, &missing)
        );
    }
}

/// Asserts `tools/call` of the read-only tool calls the provider and answers its reply as text
/// and as structured content, and that a call that fails at the provider is a result with
/// `isError` and the reason (a model can act on it), not a protocol error.
#[tokio::test]
async fn a_call_answers_the_reply_or_the_reason_as_a_tool_error() {
    let reply = MountResponse {
        path: "/run/tierstore/fs/t".into(),
        prepare_ms: 0,
        prepare_steps: Vec::new(),
    };
    let (_dir, socket, calls) = provider(Reply::Ok(frame(&reply.encode_to_vec())));
    let mut server = server(false, &socket);
    let arguments = json!({ "source": { "agent": "a", "run": "js.1" } });
    let answer = ask(
        &mut server,
        modern(
            1,
            "tools/call",
            json!({ "name": method("Mount"), "arguments": arguments }),
        ),
    )
    .await;
    let reply = json!({ "path": "/run/tierstore/fs/t", "prepareMs": 0, "prepareSteps": [] });
    assert_eq!(
        answer["result"],
        json!({
            "resultType": "complete",
            "content": [{ "type": "text", "text": reply.to_string() }],
            "structuredContent": reply,
            "isError": false,
            "_meta": { "io.modelcontextprotocol/serverInfo": server_info() },
        })
    );
    assert_eq!(calls.lock().unwrap().len(), 1);
    let (dir, _, _) = provider(Reply::NoStatus);
    let absent = dir.path().join("absent.sock");
    let mut server = self::server(false, &absent);
    let answer = ask(
        &mut server,
        modern(2, "tools/call", json!({ "name": method("Mount") })),
    )
    .await;
    let at = absent.display();
    assert_eq!(
        (&answer["result"]["isError"], &answer["result"]["content"]),
        (
            &json!(true),
            &json!([{
                "type": "text",
                "text": format!(
                    "the mount provider at {at}: {at}: No such file or directory (os error 2)"
                ),
            }])
        )
    );
}

/// Asserts what `tools/call` refuses as a protocol error: no tool name, a tool the proto does not
/// have, arguments that are not an object, and a write while writes are not allowed, whose
/// refusal says how to allow them; the provider is not called for any of them.
#[tokio::test]
async fn a_call_of_no_offered_tool_is_refused() {
    let (_dir, socket, calls) = provider(Reply::NoStatus);
    let mut server = server(false, &socket);
    let refusals = [
        (json!({}), "tools/call names its tool: name".to_owned()),
        (json!({ "name": "nope" }), "Unknown tool: nope".to_owned()),
        (
            json!({ "name": method("Mount"), "arguments": [] }),
            "the arguments are an object".to_owned(),
        ),
        (
            json!({ "name": method("Sweep") }),
            format!(
                "Unknown tool: {} (it changes the provider's state; start the server with \
                 --allow-writes to offer it)",
                method("Sweep")
            ),
        ),
    ];
    for (id, (params, why)) in (1..).zip(refusals) {
        assert_eq!(
            ask(&mut server, modern(id, "tools/call", params)).await,
            fault(json!(id), -32_602, &why)
        );
    }
    assert!(calls.lock().unwrap().is_empty());
}

/// Asserts `--allow-writes` offers every method: the list has all four tools, the instructions
/// hold none back, and a write's call reaches the provider on its path.
#[tokio::test]
async fn allowing_writes_offers_every_method() {
    let (_dir, socket, calls) = provider(Reply::Ok(frame(&[])));
    let mut server = server(true, &socket);
    let listed = ask(&mut server, modern(1, "tools/list", json!({}))).await;
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            method("Prepare"),
            method("Mount"),
            method("Release"),
            method("Sweep")
        ]
    );
    let discovered = ask(&mut server, modern(2, "server/discover", json!({}))).await;
    assert_eq!(
        discovered["result"]["instructions"],
        json!(instructions(&socket, true))
    );
    let called = ask(
        &mut server,
        modern(
            3,
            "tools/call",
            json!({ "name": method("Sweep"), "arguments": { "agent": "a" } }),
        ),
    )
    .await;
    assert_eq!(
        called["result"]["structuredContent"],
        json!({ "released": 0 })
    );
    let paths: Vec<String> = calls
        .lock()
        .unwrap()
        .iter()
        .map(|(path, _)| path.clone())
        .collect();
    assert_eq!(paths, ["/tierstore.mount.v1.MountProvider/Sweep"]);
}
