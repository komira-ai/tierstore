//! The call of a tool against a fake mount provider: the request it sends, the answer it reads,
//! and each way a call fails.

use std::time::Duration;

use serde_json::{Map, Value, json};
use tierstore_trees_api::prost::Message as _;
use tierstore_trees_api::provider::DESCRIPTORS;
use tierstore_trees_api::provider::v1::{MountRequest, MountResponse, PrepareStep, Source};
use tokio::net::UnixListener;

use super::super::testing::{Reply, frame, provider};
use super::super::tools::{Tool, tools_of};
use super::call;

/// The tool of the provider's `Mount`.
fn mount() -> Tool {
    let tools = tools_of(DESCRIPTORS).unwrap();
    tools
        .into_iter()
        .find(|tool| tool.method.name() == "Mount")
        .unwrap()
}

/// The arguments `value`, an object.
fn arguments(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

/// The arguments of a `Mount` of source 2 of run `js.1`, attempt 5.
fn source() -> Map<String, Value> {
    arguments(json!({ "source": { "agent": "a", "run": "js.1", "index": 2, "attempt": 5 } }))
}

/// The bound of the calls of the tests that get an answer: one no test reaches.
const BOUND: Duration = Duration::from_secs(60);

/// Asserts a call sends the arguments as the method's request, framed, on the method's path, and
/// answers with the provider's reply in protobuf's JSON form: every field, a 64-bit number as a
/// JSON integer. Catches arguments read by the proto's field names or dropped, a call on the
/// wrong path, and an answer with 64-bit numbers as text or default fields left out.
#[tokio::test]
async fn a_call_sends_the_request_and_answers_with_the_reply() {
    let reply = MountResponse {
        path: "/run/tierstore/fs/t".into(),
        prepare_ms: 18,
        prepare_steps: vec![PrepareStep {
            name: "fetch".into(),
            ms: 0,
        }],
    };
    let (_dir, socket, calls) = provider(Reply::Ok(frame(&reply.encode_to_vec())));
    let answer = call(&mount(), source(), &socket, BOUND).await.unwrap();
    assert_eq!(
        answer,
        json!({
            "path": "/run/tierstore/fs/t",
            "prepareMs": 18,
            "prepareSteps": [{ "name": "fetch", "ms": 0 }],
        })
    );
    let request = MountRequest {
        source: Some(Source {
            agent: "a".into(),
            run: "js.1".into(),
            index: 2,
            attempt: 5,
        }),
    };
    let sent = calls.lock().unwrap().clone();
    assert_eq!(
        sent,
        [(
            "/jobscheduler.provider.v1.MountProvider/Mount".to_owned(),
            frame(&request.encode_to_vec())
        )]
    );
}

/// Asserts arguments that are not the request (a field the message has not) are refused before
/// anything is sent, naming the message, so a model can correct them.
#[tokio::test]
async fn arguments_that_are_not_the_request_are_refused_before_a_call() {
    let (_dir, socket, calls) = provider(Reply::NoStatus);
    let refused = call(&mount(), arguments(json!({ "sauce": {} })), &socket, BOUND)
        .await
        .unwrap_err();
    assert!(
        refused.starts_with("the arguments are not a jobscheduler.provider.v1.MountRequest: "),
        "{refused}"
    );
    assert!(calls.lock().unwrap().is_empty());
}

/// Asserts a status other than OK is the provider's refusal with its code and reason, whether it
/// comes in the trailers after the answer or in the headers of an answer with no data.
#[tokio::test]
async fn a_refusal_is_the_status_and_the_reason() {
    let (_dir, socket, _) = provider(Reply::Status(9, "the tree will never be ready"));
    let refused = call(&mount(), source(), &socket, BOUND).await.unwrap_err();
    assert_eq!(
        refused,
        "the mount provider refused Mount: FailedPrecondition: the tree will never be ready"
    );
    let (_dir, socket, _) = provider(Reply::TrailersOnly(3, "no such ref"));
    let refused = call(&mount(), source(), &socket, BOUND).await.unwrap_err();
    assert_eq!(
        refused,
        "the mount provider refused Mount: InvalidArgument: no such ref"
    );
}

/// Asserts an answer that is not one of the protocol is named as such: no status at all, data
/// that is not a frame, and a frame that is not the method's answer.
#[tokio::test]
async fn an_answer_that_is_not_the_protocols_is_named() {
    let (_dir, socket, _) = provider(Reply::NoStatus);
    let refused = call(&mount(), source(), &socket, BOUND).await.unwrap_err();
    assert_eq!(
        refused,
        format!(
            "the mount provider at {}: an answer with no grpc-status (HTTP 200 OK)",
            socket.display()
        )
    );
    let (_dir, socket, _) = provider(Reply::Ok(vec![0, 0]));
    let refused = call(&mount(), source(), &socket, BOUND).await.unwrap_err();
    assert_eq!(refused, "an answer of 2 bytes, not a frame");
    let (_dir, socket, _) = provider(Reply::Ok(frame(&[0xff])));
    let refused = call(&mount(), source(), &socket, BOUND).await.unwrap_err();
    assert!(
        refused.starts_with("an answer that is not a jobscheduler.provider.v1.MountResponse: "),
        "{refused}"
    );
}

/// Asserts a socket with no provider is named in the reason, with the system's.
#[tokio::test]
async fn no_provider_on_the_socket_is_named() {
    let (dir, _, _) = provider(Reply::NoStatus);
    let absent = dir.path().join("absent.sock");
    let refused = call(&mount(), source(), &absent, BOUND).await.unwrap_err();
    let at = absent.display();
    assert_eq!(
        refused,
        format!("the mount provider at {at}: {at}: No such file or directory (os error 2)")
    );
}

/// Asserts a provider that takes the connection and never answers ends the call at its bound,
/// with the bound named. The test's clock is paused, so the bound passes without a wait.
#[tokio::test(start_paused = true)]
async fn a_provider_that_never_answers_ends_the_call_at_its_bound() {
    let (dir, _, _) = provider(Reply::NoStatus);
    let silent = dir.path().join("silent.sock");
    let _listener = UnixListener::bind(&silent).unwrap();
    let refused = call(&mount(), source(), &silent, Duration::from_secs(60))
        .await
        .unwrap_err();
    assert_eq!(
        refused,
        format!(
            "the mount provider at {} gave no answer within 60000 ms",
            silent.display()
        )
    );
}
