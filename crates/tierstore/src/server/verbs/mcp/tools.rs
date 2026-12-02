//! The tools of `tierstore mcp stdio`, made from the descriptors of the mount provider's proto
//! (`tierstore_trees_api::provider::DESCRIPTORS`): one tool for each method of each service, so a
//! method added to `provider.proto` is a tool with no change here.
//!
//! - The name is the method's full name, `jobscheduler.provider.v1.MountProvider.Mount`: unique,
//!   and only letters, digits and dots, as MCP asks of a tool's name.
//! - The description is the method's comment in the proto, the input schema is the request
//!   message and the output schema the answer message, each field described by its own comment.
//! - The schemas are JSON Schema 2020-12 (MCP's default dialect) of protobuf's JSON form of the
//!   message: a field by its JSON name (`keepAttempts`), an enum by the names of its values, a
//!   64-bit number as a JSON integer (the answers are written that way), `bytes` as base64. A
//!   message is a closed object (`additionalProperties: false`), as the arguments are read with
//!   unknown fields refused. A message that contains itself is described once and then as an
//!   object of any fields, so the schema ends. The JSON form of protobuf's well-known types (a
//!   `Timestamp` as text) is not described specially; the provider's proto uses none.
//! - A method that streams its request or its answer is no tool: a tool's call is one request and
//!   one answer, a unary call. The provider's methods are all unary.
//! - A method whose `idempotency_level` is `NO_SIDE_EFFECTS` is read-only; any other writes, and
//!   is offered only when the verb is given `--allow-writes`. `IDEMPOTENT` is the idempotent hint.

use std::collections::BTreeMap;

use prost_reflect::prost_types::method_options::IdempotencyLevel;
use prost_reflect::prost_types::{FileDescriptorProto, SourceCodeInfo};
use prost_reflect::{
    DescriptorError, DescriptorPool, FieldDescriptor, Kind, MessageDescriptor, MethodDescriptor,
};
use serde_json::{Map, Value, json};

/// One tool: a method of a service of the proto.
#[derive(Clone, Debug)]
pub(super) struct Tool {
    /// The method it calls.
    pub(super) method: MethodDescriptor,
    /// What a client lists: name, title, description, schemas and hints.
    pub(super) listed: Value,
    /// Whether a call changes nothing (`NO_SIDE_EFFECTS`).
    pub(super) read_only: bool,
}

impl Tool {
    /// The tool's name: the method's full name.
    pub(super) fn name(&self) -> &str {
        self.method.full_name()
    }

    /// The path of the call on the wire: `/<package>.<Service>/<Method>`.
    pub(super) fn path(&self) -> String {
        format!(
            "/{}/{}",
            self.method.parent_service().full_name(),
            self.method.name()
        )
    }
}

/// The tools of every unary method of every service of the encoded `FileDescriptorSet`
/// `descriptors`, in the order of the files, services and methods.
///
/// # Errors
/// The descriptors do not decode, or do not make a pool (a type they name is missing).
pub(super) fn tools_of(descriptors: &[u8]) -> Result<Vec<Tool>, DescriptorError> {
    let pool = DescriptorPool::decode(descriptors)?;
    Ok(pool
        .services()
        .flat_map(|service| service.methods().collect::<Vec<_>>())
        .filter(|method| !method.is_client_streaming() && !method.is_server_streaming())
        .map(tool)
        .collect())
}

/// The tool of `method`.
fn tool(method: MethodDescriptor) -> Tool {
    let level = method
        .method_descriptor_proto()
        .options
        .as_ref()
        .map_or(IdempotencyLevel::IdempotencyUnknown, |options| {
            options.idempotency_level()
        });
    let read_only = level == IdempotencyLevel::NoSideEffects;
    let file = method.parent_file();
    let said = comment(file.file_descriptor_proto(), method.path()).unwrap_or_default();
    let service = method.parent_service();
    let description = format!(
        "{said}{}Calls {}/{} on the mount provider's socket and answers with its reply.",
        if said.is_empty() { "" } else { "\n\n" },
        service.full_name(),
        method.name()
    );
    let mut annotations = Map::new();
    annotations.insert("title".into(), json!(title(&method)));
    annotations.insert("readOnlyHint".into(), json!(read_only));
    if !read_only {
        annotations.insert(
            "idempotentHint".into(),
            json!(level == IdempotencyLevel::Idempotent),
        );
    }
    // The tool reaches the one provider on the host's socket, no open world.
    annotations.insert("openWorldHint".into(), json!(false));
    let listed = json!({
        "name": method.full_name(),
        "title": title(&method),
        "description": description,
        "inputSchema": message_schema(&method.input(), &mut Vec::new()),
        "outputSchema": message_schema(&method.output(), &mut Vec::new()),
        "annotations": Value::Object(annotations),
    });
    Tool {
        method,
        listed,
        read_only,
    }
}

/// The title of `method`'s tool: `MountProvider Mount`.
fn title(method: &MethodDescriptor) -> String {
    format!("{} {}", method.parent_service().name(), method.name())
}

/// The schema of the JSON form of `message`. `open` holds the messages being described, outermost
/// first: one met again inside itself is an object of any fields.
fn message_schema(message: &MessageDescriptor, open: &mut Vec<String>) -> Value {
    if open.iter().any(|name| name == message.full_name()) {
        return json!({
            "type": "object",
            "description": format!("A {} (described above).", message.full_name()),
        });
    }
    open.push(message.full_name().to_owned());
    let properties: Map<String, Value> = message
        .fields()
        .map(|field| (field.json_name().to_owned(), field_schema(&field, open)))
        .collect();
    let _ = open.pop();
    let mut schema = json!({
        "type": "object",
        "properties": properties,
        "additionalProperties": false,
    });
    let file = message.parent_file();
    if let Some(said) = comment(file.file_descriptor_proto(), message.path()) {
        schema["description"] = json!(said);
    }
    schema
}

/// The schema of `field`: its kind, in a list or a map when it is one, with its comment.
fn field_schema(field: &FieldDescriptor, open: &mut Vec<String>) -> Value {
    let mut schema = match field.kind() {
        // A map's kind is its entry message; its values are the entry's `value` field.
        Kind::Message(entry) if field.is_map() => {
            let value = entry.map_entry_value_field().kind();
            json!({ "type": "object", "additionalProperties": kind_schema(&value, open) })
        }
        kind if field.is_list() => json!({ "type": "array", "items": kind_schema(&kind, open) }),
        kind => kind_schema(&kind, open),
    };
    let file = field.parent_file();
    if let Some(said) = comment(file.file_descriptor_proto(), field.path()) {
        schema["description"] = json!(said);
    }
    schema
}

/// The schema of one value of `kind`.
fn kind_schema(kind: &Kind, open: &mut Vec<String>) -> Value {
    match kind {
        Kind::Double | Kind::Float => json!({ "type": "number" }),
        Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 => {
            json!({ "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX })
        }
        Kind::Uint32 | Kind::Fixed32 => {
            json!({ "type": "integer", "minimum": 0, "maximum": u32::MAX })
        }
        Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => json!({ "type": "integer" }),
        Kind::Uint64 | Kind::Fixed64 => json!({ "type": "integer", "minimum": 0 }),
        Kind::Bool => json!({ "type": "boolean" }),
        Kind::String => json!({ "type": "string" }),
        Kind::Bytes => json!({ "type": "string", "contentEncoding": "base64" }),
        Kind::Message(message) => message_schema(message, open),
        Kind::Enum(values) => {
            let names: Vec<String> = values
                .values()
                .map(|value| value.name().to_owned())
                .collect();
            json!({ "type": "string", "enum": names })
        }
    }
}

/// The comment in front of the element at `path` of `file` (its leading comment, else the one
/// after it on its line), each line without the one space after `//`, and trimmed.
fn comment(file: &FileDescriptorProto, path: &[i32]) -> Option<String> {
    let locations = comments(file.source_code_info.as_ref()?);
    let text = locations.get(path)?;
    let lines: Vec<&str> = text
        .lines()
        .map(|line| line.strip_prefix(' ').unwrap_or(line))
        .collect();
    let joined = lines.join("\n").trim().to_owned();
    (!joined.is_empty()).then_some(joined)
}

/// The comment of each path of `info` that has one.
fn comments(info: &SourceCodeInfo) -> BTreeMap<Vec<i32>, String> {
    info.location
        .iter()
        .filter_map(|location| {
            let text = location
                .leading_comments
                .as_deref()
                .or(location.trailing_comments.as_deref())?;
            Some((location.path.clone(), text.to_owned()))
        })
        .collect()
}

#[cfg(test)]
#[path = "tools_tests.rs"]
mod tests;
