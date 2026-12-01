//! The Model Context Protocol of `tierstore mcp stdio`: one JSON-RPC 2.0 message per line in, at
//! most one answer per line out, served in both eras of the published specification
//! (modelcontextprotocol.io, its current revision [`MODERN`], "Backward Compatibility with
//! Initialization-Based Versions": a dual-era server). The protocol names its revisions by the
//! dates of their texts; those names appear only as the protocol's values, [`MODERN`] and
//! [`LEGACY`].
//!
//! - Modern ([`MODERN`]): a request names its protocol version and the client's capabilities in
//!   `params._meta` (`io.modelcontextprotocol/protocolVersion`, `.../clientCapabilities`) and is
//!   served alone. The methods are `server/discover`, `tools/list` and `tools/call`; every result
//!   has `resultType: "complete"` and the server's name in `_meta`, and the results of
//!   `server/discover` and `tools/list` say how long they may be cached (`ttlMs`, `cacheScope`).
//!   A version this server does not serve is error -32022 with the versions it does.
//! - Legacy ([`LEGACY`], the two revisions before it): `initialize` negotiates a version for the
//!   rest of the process (the client's if it is one of the two, else the later), after which a
//!   request without the modern `_meta` is served in that version: `ping`, `tools/list`,
//!   `tools/call`. Earlier revisions are not served: the one before them allowed batches and had
//!   no structured results.
//!
//! A request with neither (no modern version and no `initialize` before it) is -32602; so is a
//! tool this server does not offer, as the specification says of an unknown tool. A failure of
//! the call itself (arguments that are not the request, no provider, a refusal) is a result with
//! `isError: true` and the reason as text, which a model can act on. Notifications, and answers
//! a client sends, get no answer. The tool list is fixed for the life of the process, so the
//! server never sends `notifications/tools/list_changed`.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::call::call;
use super::tools::Tool;
use crate::server::build_info::VERSION;

/// The version of the modern era this server serves, which is also the latest.
pub(super) const MODERN: &str = "2026-07-28";
/// The versions of the legacy era it serves, latest first.
pub(super) const LEGACY: [&str; 2] = ["2025-11-25", "2025-06-18"];

/// The `_meta` key of a request's protocol version.
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
/// The `_meta` key of a request's client capabilities.
const META_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
/// The `_meta` key of the server's name in a result.
const META_SERVER: &str = "io.modelcontextprotocol/serverInfo";

/// How long a client may keep the answer of `server/discover` or `tools/list`: the tools do not
/// change while the process runs.
const TTL_MS: u64 = 3_600_000;

/// JSON-RPC's code of a line that is not JSON.
const PARSE_ERROR: i64 = -32_700;
/// JSON-RPC's code of JSON that is not a request.
const INVALID_REQUEST: i64 = -32_600;
/// JSON-RPC's code of a method the server does not have.
const METHOD_NOT_FOUND: i64 = -32_601;
/// JSON-RPC's code of parameters the method cannot take.
const INVALID_PARAMS: i64 = -32_602;
/// MCP's `UnsupportedProtocolVersionError`.
const UNSUPPORTED_VERSION: i64 = -32_022;

/// The server of one stdio connection.
pub(super) struct Server {
    /// The tools it offers: the read-only ones, and the others with `--allow-writes`.
    tools: Vec<Tool>,
    /// The tools of the proto it does not offer, which a call names with the reason.
    held: Vec<String>,
    /// The mount provider's socket.
    socket: PathBuf,
    /// The bound of a call of a tool.
    bound: Duration,
    /// The legacy version `initialize` negotiated, if a client sent one.
    legacy: Option<&'static str>,
}

/// An error of a request: its code, its message and its data.
struct Fault {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl Fault {
    /// A fault with no data.
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

/// The era a request is served in.
#[derive(Clone, Copy)]
enum Era {
    /// Per-request `_meta`, revision 2026-07-28.
    Modern,
    /// After `initialize`, at the version it negotiated.
    Legacy,
}

impl Server {
    /// A server of `tools`, of which those that write are offered only when `allow_writes`, each
    /// call made on the provider at `socket` within `bound`.
    pub(super) fn new(
        tools: Vec<Tool>,
        allow_writes: bool,
        socket: PathBuf,
        bound: Duration,
    ) -> Self {
        let (offered, held): (Vec<Tool>, Vec<Tool>) = tools
            .into_iter()
            .partition(|tool| tool.read_only || allow_writes);
        Self {
            tools: offered,
            held: held.iter().map(|tool| tool.name().to_owned()).collect(),
            socket,
            bound,
            legacy: None,
        }
    }

    /// The answer to the message `line`, if it has one.
    pub(super) async fn answer(&mut self, line: &[u8]) -> Option<Value> {
        let message: Value = match serde_json::from_slice(line) {
            Ok(message) => message,
            Err(why) => {
                let fault = Fault::new(PARSE_ERROR, format!("Parse error: {why}"));
                return Some(error(&Value::Null, fault));
            }
        };
        let Value::Object(message) = message else {
            let why = if message.is_array() {
                "Invalid Request: a batch is not a message of this protocol; send one per line"
            } else {
                "Invalid Request: a message is a JSON object"
            };
            return Some(error(&Value::Null, Fault::new(INVALID_REQUEST, why)));
        };
        let id = match message.get("id") {
            None => None,
            Some(id @ Value::String(_)) => Some(id.clone()),
            Some(id @ Value::Number(n)) if n.is_i64() || n.is_u64() => Some(id.clone()),
            Some(_) => {
                let why = "Invalid Request: an id is a string or an integer";
                return Some(error(&Value::Null, Fault::new(INVALID_REQUEST, why)));
            }
        };
        let (Some(method), Some("2.0")) = (
            message.get("method").and_then(Value::as_str),
            message.get("jsonrpc").and_then(Value::as_str),
        ) else {
            // A client's answer (no method, a result or an error) is not one this server asked for.
            if message.contains_key("result") || message.contains_key("error") {
                return None;
            }
            let why = "Invalid Request: a request has \"jsonrpc\": \"2.0\" and a method";
            return Some(error(
                &id.unwrap_or(Value::Null),
                Fault::new(INVALID_REQUEST, why),
            ));
        };
        // A notification (`notifications/initialized`, `notifications/cancelled`, ...) has no
        // answer: calls are answered in order, so none is in flight when one is read.
        let id = id?;
        Some(match self.request(method, message.get("params")).await {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(fault) => error(&id, fault),
        })
    }

    /// The result of the request of `method` with `params`.
    async fn request(&mut self, method: &str, params: Option<&Value>) -> Result<Value, Fault> {
        let empty = Map::new();
        let params = match params {
            None => &empty,
            Some(Value::Object(params)) => params,
            Some(_) => return Err(Fault::new(INVALID_PARAMS, "params is an object")),
        };
        if method == "initialize" {
            return Ok(self.initialize(params));
        }
        let meta = params.get("_meta").and_then(Value::as_object);
        let era = match meta.and_then(|meta| meta.get(META_VERSION)) {
            Some(version) => modern(version, meta.and_then(|meta| meta.get(META_CAPABILITIES)))?,
            None if self.legacy.is_some() || method == "ping" => Era::Legacy,
            None => {
                return Err(Fault::new(
                    INVALID_PARAMS,
                    format!(
                        "the request names no protocol version: give \
                         params._meta[\"{META_VERSION}\"] ({MODERN}) and \
                         params._meta[\"{META_CAPABILITIES}\"], or send initialize first \
                         ({})",
                        LEGACY.join(", ")
                    ),
                ));
            }
        };
        let result = match (era, method) {
            (Era::Modern, "server/discover") => Ok(self.discover()),
            (Era::Legacy, "ping") => return Ok(json!({})),
            (_, "tools/list") => self.list(params, era),
            (_, "tools/call") => self.call(params).await,
            _ => Err(Fault::new(
                METHOD_NOT_FOUND,
                format!("Method not found: {method}"),
            )),
        }?;
        Ok(match era {
            Era::Modern => modern_result(result),
            Era::Legacy => result,
        })
    }

    /// The result of `initialize`: the version it settles for the process, and what this server
    /// is and offers.
    fn initialize(&mut self, params: &Map<String, Value>) -> Value {
        let asked = params.get("protocolVersion").and_then(Value::as_str);
        let version = LEGACY
            .into_iter()
            .find(|version| Some(*version) == asked)
            .unwrap_or(LEGACY[0]);
        self.legacy = Some(version);
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": server_info(),
            "instructions": self.instructions(),
        })
    }

    /// The result of `server/discover`.
    fn discover(&self) -> Value {
        let mut supported = vec![MODERN];
        supported.extend(LEGACY);
        json!({
            "supportedVersions": supported,
            "capabilities": { "tools": { "listChanged": false } },
            "instructions": self.instructions(),
            "ttlMs": TTL_MS,
            "cacheScope": "public",
        })
    }

    /// What a model is told of the server.
    fn instructions(&self) -> String {
        let held = if self.held.is_empty() {
            String::new()
        } else {
            format!(
                " The methods that change the provider's state ({}) are not offered: this server \
                 was started without --allow-writes.",
                self.held.join(", ")
            )
        };
        format!(
            "The tools call the mount provider of a tierstore node, on its Unix socket {}: one \
             tool for each method of jobscheduler.provider.v1.MountProvider (provider.proto), \
             with the method's request as its arguments and its answer as its result, both in \
             protobuf's JSON form.{held}",
            self.socket.display()
        )
    }

    /// The result of `tools/list`: every tool offered, on one page.
    fn list(&self, params: &Map<String, Value>, era: Era) -> Result<Value, Fault> {
        if params.get("cursor").is_some() {
            return Err(Fault::new(
                INVALID_PARAMS,
                "the cursor is not one this server gave: the list has one page",
            ));
        }
        let tools: Vec<&Value> = self.tools.iter().map(|tool| &tool.listed).collect();
        let mut result = json!({ "tools": tools });
        if let Era::Modern = era {
            result["ttlMs"] = json!(TTL_MS);
            result["cacheScope"] = json!("public");
        }
        Ok(result)
    }

    /// The result of `tools/call`: the provider's answer, or the reason there is none.
    async fn call(&self, params: &Map<String, Value>) -> Result<Value, Fault> {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Err(Fault::new(
                INVALID_PARAMS,
                "tools/call names its tool: name",
            ));
        };
        let Some(tool) = self.tools.iter().find(|tool| tool.name() == name) else {
            let why = if self.held.iter().any(|held| held == name) {
                " (it changes the provider's state; start the server with --allow-writes to \
                 offer it)"
            } else {
                ""
            };
            return Err(Fault::new(
                INVALID_PARAMS,
                format!("Unknown tool: {name}{why}"),
            ));
        };
        let arguments = match params.get("arguments") {
            None => Map::new(),
            Some(Value::Object(arguments)) => arguments.clone(),
            Some(_) => {
                return Err(Fault::new(INVALID_PARAMS, "the arguments are an object"));
            }
        };
        Ok(
            match call(tool, arguments, &self.socket, self.bound).await {
                Ok(answer) => json!({
                    "content": [{ "type": "text", "text": answer.to_string() }],
                    "structuredContent": answer,
                    "isError": false,
                }),
                Err(why) => json!({
                    "content": [{ "type": "text", "text": why }],
                    "isError": true,
                }),
            },
        )
    }
}

/// The era of a request whose `_meta` names `version`, with the client's `capabilities`.
fn modern(version: &Value, capabilities: Option<&Value>) -> Result<Era, Fault> {
    let Some(version) = version.as_str() else {
        return Err(Fault::new(
            INVALID_PARAMS,
            format!("{META_VERSION} is a string"),
        ));
    };
    if version != MODERN {
        let mut supported = vec![MODERN];
        supported.extend(LEGACY);
        return Err(Fault {
            code: UNSUPPORTED_VERSION,
            message: "Unsupported protocol version".to_owned(),
            data: Some(json!({ "supported": supported, "requested": version })),
        });
    }
    if !capabilities.is_some_and(Value::is_object) {
        return Err(Fault::new(
            INVALID_PARAMS,
            format!("the request names no client capabilities: {META_CAPABILITIES}"),
        ));
    }
    Ok(Era::Modern)
}

/// `result` as the modern era writes it: complete, with the server's name.
fn modern_result(mut result: Value) -> Value {
    result["resultType"] = json!("complete");
    result["_meta"] = json!({ (META_SERVER): server_info() });
    result
}

/// The server's `Implementation`.
fn server_info() -> Value {
    json!({ "name": "tierstore", "title": "tierstore mount provider", "version": VERSION })
}

/// The error answer of the request `id`.
fn error(id: &Value, fault: Fault) -> Value {
    let mut error = json!({ "code": fault.code, "message": fault.message });
    if let Some(data) = fault.data {
        error["data"] = data;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

#[cfg(test)]
#[path = "protocol_tests.rs"]
mod tests;
