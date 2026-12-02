//! The tools made from descriptors: those of the mount provider's proto, and those of a test proto
//! with every kind of field, a message inside itself, maps, streams and methods without comments.

use serde_json::{Value, json};
use tierstore_trees_api::provider::{DESCRIPTORS, path};

use super::super::testing::compiled;
use super::tools_of;

/// A proto with a field of each kind, a message that contains itself (directly and as a map's
/// value), a comment of two paragraphs, one without the space after `//`, one that is empty, a
/// method of each `idempotency_level` and the two kinds of stream.
const THINGS: &str = r#"
syntax = "proto3";
package t.v1;

// A thing.
//
// Of two paragraphs.
message Thing {
  // Its name.
  string name = 1;
  double d = 2;
  float f = 3;
  int32 i32 = 4;
  sint32 s32 = 5;
  sfixed32 sf32 = 6;
  int64 i64 = 7;
  sint64 s64 = 8;
  sfixed64 sf64 = 9;
  uint32 u32 = 10;
  fixed32 f32 = 11;
  uint64 u64 = 12;
  fixed64 f64 = 13;
  bool b = 14; //no space
  bytes raw = 15;
  Color color = 16;
  repeated string tags = 17;
  map<string, int32> counts = 18;
  map<string, Thing> children = 19;
  Thing parent = 20;
}

// A color.
enum Color {
  COLOR_UNSPECIFIED = 0;
  COLOR_RED = 1;
}

//
message Empty {}

service Things {
  // Reads a thing.
  rpc Get(Thing) returns (Thing) {
    option idempotency_level = NO_SIDE_EFFECTS;
  }
  rpc Put(Thing) returns (Empty);
  // Sets a thing.
  rpc Set(Thing) returns (Empty) {
    option idempotency_level = IDEMPOTENT;
  }
  // Watches a thing.
  rpc Watch(Thing) returns (stream Thing);
  // Feeds things.
  rpc Feed(stream Thing) returns (Empty);
}
"#;

/// The schema of a `Thing`, with its comments when `comments`.
fn thing(comments: bool) -> Value {
    let int32 = || json!({ "type": "integer", "minimum": i32::MIN, "maximum": i32::MAX });
    let uint32 = || json!({ "type": "integer", "minimum": 0, "maximum": u32::MAX });
    let uint64 = || json!({ "type": "integer", "minimum": 0 });
    let int64 = || json!({ "type": "integer" });
    let again = || json!({ "type": "object", "description": "A t.v1.Thing (described above)." });
    let mut schema = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "name": { "type": "string" },
            "d": { "type": "number" },
            "f": { "type": "number" },
            "i32": int32(),
            "s32": int32(),
            "sf32": int32(),
            "i64": int64(),
            "s64": int64(),
            "sf64": int64(),
            "u32": uint32(),
            "f32": uint32(),
            "u64": uint64(),
            "f64": uint64(),
            "b": { "type": "boolean" },
            "raw": { "type": "string", "contentEncoding": "base64" },
            "color": { "type": "string", "enum": ["COLOR_UNSPECIFIED", "COLOR_RED"] },
            "tags": { "type": "array", "items": { "type": "string" } },
            "counts": { "type": "object", "additionalProperties": int32() },
            "children": { "type": "object", "additionalProperties": again() },
            "parent": again(),
        },
    });
    if comments {
        schema["description"] = json!("A thing.\n\nOf two paragraphs.");
        schema["properties"]["name"]["description"] = json!("Its name.");
        schema["properties"]["b"]["description"] = json!("no space");
    }
    schema
}

/// The schema of an `Empty`: no fields, and its empty comment is none.
fn empty() -> Value {
    json!({ "type": "object", "properties": {}, "additionalProperties": false })
}

/// Asserts each unary method is a tool, in the proto's order, with the whole listing a client
/// gets: its full name, the method's comment then what it calls (the comment left out when the
/// method has none), the schemas of its request and answer, and its hints (read-only for
/// `NO_SIDE_EFFECTS`, idempotent for `IDEMPOTENT`, neither for a method that says nothing). The
/// streaming methods are no tools. Catches a field kind given the wrong JSON type or range, a
/// message inside itself described without end, a map described as its entry message, a comment
/// lost or kept with its `//` space, and a write offered as read-only.
#[test]
fn each_unary_method_is_a_tool_with_its_schemas_comments_and_hints() {
    let tools = tools_of(&compiled(THINGS, true)).unwrap();
    let names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
    assert_eq!(
        names,
        ["t.v1.Things.Get", "t.v1.Things.Put", "t.v1.Things.Set"]
    );
    let read_only: Vec<bool> = tools.iter().map(|tool| tool.read_only).collect();
    assert_eq!(read_only, [true, false, false]);
    let calls = |method: &str| {
        format!(
            "Calls t.v1.Things/{method} on the mount provider's socket and answers with its reply."
        )
    };
    assert_eq!(
        tools[0].listed,
        json!({
            "name": "t.v1.Things.Get",
            "title": "Things Get",
            "description": format!("Reads a thing.\n\n{}", calls("Get")),
            "inputSchema": thing(true),
            "outputSchema": thing(true),
            "annotations": { "title": "Things Get", "readOnlyHint": true, "openWorldHint": false },
        })
    );
    assert_eq!(
        tools[1].listed,
        json!({
            "name": "t.v1.Things.Put",
            "title": "Things Put",
            "description": calls("Put"),
            "inputSchema": thing(true),
            "outputSchema": empty(),
            "annotations": {
                "title": "Things Put",
                "readOnlyHint": false,
                "idempotentHint": false,
                "openWorldHint": false,
            },
        })
    );
    assert_eq!(
        tools[2].listed["annotations"]["idempotentHint"],
        json!(true)
    );
    assert_eq!(tools[2].path(), "/t.v1.Things/Set");
}

/// Asserts descriptors without their comments still make every tool, with no description but the
/// call's on the tool and none on any schema. Catches a tool lost, or a panic, when a set has no
/// source info.
#[test]
fn descriptors_without_comments_make_tools_without_descriptions() {
    let tools = tools_of(&compiled(THINGS, false)).unwrap();
    assert_eq!(tools.len(), 3);
    assert_eq!(
        tools[0].listed["description"],
        json!("Calls t.v1.Things/Get on the mount provider's socket and answers with its reply.")
    );
    assert_eq!(tools[0].listed["inputSchema"], thing(false));
}

/// Asserts bytes that are not a descriptor set are refused with the decoder's reason, not taken
/// for a set with no tools.
#[test]
fn bytes_that_are_no_descriptor_set_are_refused() {
    let refused = tools_of(&[0xff, 0xff]).unwrap_err();
    assert!(!refused.to_string().is_empty());
}

/// Asserts the tools of the mount provider's own proto: its four methods by their full names, in
/// the proto's order; only `Mount` read-only, the others idempotent; each tool's path the one
/// `tierstore_trees_api` names; the description the method's comment; and the schemas in
/// protobuf's JSON form, with the fields' comments (the source's `attempt` an unsigned integer,
/// `keepAttempts` by its JSON name, the mode an enum of names). Catches a proto whose options
/// are lost, a path built from the wrong names, and the proto's field names used for JSON ones.
#[test]
fn the_providers_proto_is_four_tools_and_only_mount_reads() {
    let tools = tools_of(DESCRIPTORS).unwrap();
    let names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
    assert_eq!(
        names,
        [
            "jobscheduler.provider.v1.MountProvider.Prepare",
            "jobscheduler.provider.v1.MountProvider.Mount",
            "jobscheduler.provider.v1.MountProvider.Release",
            "jobscheduler.provider.v1.MountProvider.Sweep",
        ]
    );
    let read_only: Vec<bool> = tools.iter().map(|tool| tool.read_only).collect();
    assert_eq!(read_only, [false, true, false, false]);
    let paths: Vec<String> = tools.iter().map(|tool| tool.path()).collect();
    let named: Vec<String> = ["Prepare", "Mount", "Release", "Sweep"]
        .into_iter()
        .map(path)
        .collect();
    assert_eq!(paths, named);
    let mount = &tools[1].listed;
    assert_eq!(
        mount["annotations"],
        json!({ "title": "MountProvider Mount", "readOnlyHint": true, "openWorldHint": false })
    );
    assert_eq!(
        mount["description"],
        json!(
            "Answers the directory of a prepared source once it can be opened.\n\nCalls \
             jobscheduler.provider.v1.MountProvider/Mount on the mount provider's socket and \
             answers with its reply."
        )
    );
    let source = &mount["inputSchema"]["properties"]["source"];
    assert_eq!(source["additionalProperties"], json!(false));
    let attempt = &source["properties"]["attempt"];
    assert_eq!(
        (&attempt["type"], &attempt["minimum"]),
        (&json!("integer"), &json!(0))
    );
    let said = attempt["description"].as_str().unwrap();
    assert!(said.starts_with("The attempt of the run on this agent: 1 the first time"));
    assert_eq!(
        source["properties"]["index"]["maximum"],
        json!(u32::MAX),
        "a uint32 is bounded"
    );
    let prepare = &tools[0].listed;
    assert_eq!(prepare["annotations"]["idempotentHint"], json!(true));
    assert_eq!(
        prepare["inputSchema"]["properties"]["mode"]["enum"],
        json!([
            "MOUNT_MODE_UNSPECIFIED",
            "MOUNT_MODE_READ_ONLY",
            "MOUNT_MODE_READ_WRITE",
            "MOUNT_MODE_COPY_ON_WRITE"
        ])
    );
    let sweep = &tools[3].listed["inputSchema"]["properties"];
    assert_eq!(sweep["keepAttempts"]["type"], json!("array"));
    assert_eq!(
        tools[1].listed["outputSchema"]["properties"]["prepareSteps"]["items"]["properties"]["ms"]
            ["type"],
        json!("integer")
    );
}
