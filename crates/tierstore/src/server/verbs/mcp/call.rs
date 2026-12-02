//! The call of a tool: its arguments read as protobuf's JSON form of the method's request, sent as
//! one gRPC call on a new connection to the mount provider's Unix socket (framed by hand, as the
//! update hook asks the provider), and the answer written in the same JSON form.
//!
//! The answer writes every field, those at their default too, a 64-bit number as a JSON integer
//! and an enum by its name, so an answer has the shape its tool's output schema says. A call is
//! bounded by [`CALL_BOUND`], longer than the provider takes to answer any of its methods
//! (`provider.proto`: `Mount` within 30 s).

use std::path::Path;
use std::time::Duration;

use prost_reflect::{DynamicMessage, SerializeOptions};
use serde_json::{Map, Value};
use tonic::Code;

use super::tools::Tool;
use crate::server::update_hook::machine::provider::{ask, body_of, framed};

/// The longest a call may take, its connection included.
pub(super) const CALL_BOUND: Duration = Duration::from_secs(60);

/// The answer of `tool` called with `arguments` on the provider at `socket`, within `bound`.
///
/// # Errors
/// What a model can act on: arguments that are not the request, no answer, a status other than
/// OK with the provider's reason, or an answer that is not the method's.
pub(super) async fn call(
    tool: &Tool,
    arguments: Map<String, Value>,
    socket: &Path,
    bound: Duration,
) -> Result<Value, String> {
    let input = tool.method.input();
    let request = DynamicMessage::deserialize(input.clone(), Value::Object(arguments))
        .map_err(|why| format!("the arguments are not a {}: {why}", input.full_name()))?;
    let frame = framed(&request)?;
    let provider = socket.display();
    let answered = tokio::time::timeout(bound, ask(socket, &tool.path(), frame))
        .await
        .map_err(|_| {
            format!(
                "the mount provider at {provider} gave no answer within {} ms",
                bound.as_millis()
            )
        })?;
    let (status, data) =
        answered.map_err(|why| format!("the mount provider at {provider}: {why}"))?;
    if status.code() != Code::Ok {
        return Err(format!(
            "the mount provider refused {}: {:?}: {}",
            tool.method.name(),
            status.code(),
            status.message()
        ));
    }
    let output = tool.method.output();
    let answer = DynamicMessage::decode(output.clone(), body_of(&data)?)
        .map_err(|why| format!("an answer that is not a {}: {why}", output.full_name()))?;
    let options = SerializeOptions::new()
        .stringify_64_bit_integers(false)
        .skip_default_fields(false);
    answer
        .serialize_with_options(serde_json::value::Serializer, &options)
        .map_err(|why| format!("writing the answer: {why}"))
}

#[cfg(test)]
#[path = "call_tests.rs"]
mod tests;
