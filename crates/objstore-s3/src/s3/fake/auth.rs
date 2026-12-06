//! What the service checks of a request's signature: the key pair a test requires
//! ([`FakeS3::require_credentials`]), and the sessions of a directory bucket of S3 Express One Zone
//! ([`FakeS3::require_sessions`]).
//!
//! As a directory bucket, the service answers CreateSession (`GET /<bucket>?session`) with a
//! session of its own, five minutes long by its clock ([`FakeS3::set_time`] or the system's): a key
//! pair and a token. The CreateSession must be signed for the service `s3express` (with the key
//! pair a test requires, if it requires one) and carry no session token. Every other request must
//! carry the token of a session it gave that has not expired, in `x-amz-s3session-token`, and be
//! signed for `s3express` with that session's key pair; it is refused otherwise, and does nothing.

use std::collections::BTreeMap;

use super::dates::{iso_date, system_seconds};
use super::escape::unescape;
use super::{FakeS3, Request, State, answer, error};
use crate::s3::sigv4::{Request as Signed, Signer};

/// How long a session the service gives lasts, as on S3 Express One Zone.
const SESSION_SECONDS: u64 = 300;

/// The sessions of a directory bucket.
#[derive(Debug, Default)]
pub(super) struct Sessions {
    /// Requests must be signed with a session ([`FakeS3::require_sessions`]).
    required: bool,
    /// Each session given, by its token.
    given: BTreeMap<String, Given>,
}

/// A session the service gave: its key pair, and the second it expires.
#[derive(Debug)]
struct Given {
    access_key_id: String,
    secret_access_key: String,
    expires: u64,
}

impl FakeS3 {
    /// From now on serves as a directory bucket of S3 Express One Zone (module docs of
    /// `fake/auth.rs`): it answers CreateSession, and refuses (403) every other request that is not
    /// signed for `s3express` with a session it gave, carrying that session's token.
    pub fn require_sessions(&self) {
        self.lock().sessions.required = true;
    }

    /// How many sessions the service has given (CreateSession answered 200).
    #[must_use]
    pub fn sessions_given(&self) -> usize {
        self.lock().sessions.given.len()
    }
}

/// The answer that ends `request` here, for the object `key`: the refusal of a request that is not
/// signed as the service requires, or the answer to a CreateSession; none for a request that goes
/// on to be handled.
pub(super) fn checked(state: &mut State, request: &Request, key: &str) -> Option<Vec<u8>> {
    if !state.sessions.required {
        let (id, secret) = state.credentials.clone()?;
        return (!signed_with(request, &id, &secret, "s3")).then(signature_refused);
    }
    let token = request.headers.get("x-amz-s3session-token");
    let creates =
        request.method == "GET" && key.is_empty() && request.query.contains_key("session");
    match (creates, token) {
        (true, None) => Some(create_session(state, request)),
        (true, Some(_)) | (false, None) => Some(error("403 Forbidden", "AccessDenied")),
        (false, Some(token)) => session_refusal(state, request, token),
    }
}

/// The answer to a CreateSession that carries no session token: a new session, if it is signed
/// for `s3express` (with the key pair a test requires, if any).
fn create_session(state: &mut State, request: &Request) -> Vec<u8> {
    let signed = match state.credentials.clone() {
        Some((id, secret)) => signed_with(request, &id, &secret, "s3express"),
        None => signed_service(request) == Some("s3express"),
    };
    if !signed {
        return signature_refused();
    }
    let n = state.sessions.given.len() + 1;
    let expires = state.time.unwrap_or_else(system_seconds) + SESSION_SECONDS;
    let session = Given {
        access_key_id: format!("fake-session-key-{n}"),
        secret_access_key: format!("fake-session-secret-{n}"),
        expires,
    };
    let body = format!(
        "<CreateSessionResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Credentials>\
         <SessionToken>fake-session-token-{n}</SessionToken>\
         <SecretAccessKey>{}</SecretAccessKey><AccessKeyId>{}</AccessKeyId>\
         <Expiration>{}</Expiration></Credentials></CreateSessionResult>",
        session.secret_access_key,
        session.access_key_id,
        iso_date(expires)
    );
    let token = format!("fake-session-token-{n}");
    state.sessions.given.insert(token, session);
    answer("200 OK", &[], body.as_bytes())
}

/// The refusal of a request that carries the session token `token`: 403 for a token the service
/// never gave or a signature that is not that session's for `s3express`, 400 `ExpiredToken` for a
/// session that has expired; none for a request signed with a live session.
fn session_refusal(state: &State, request: &Request, token: &str) -> Option<Vec<u8>> {
    let Some(session) = state.sessions.given.get(token) else {
        return Some(error("403 Forbidden", "AccessDenied"));
    };
    if state.time.unwrap_or_else(system_seconds) >= session.expires {
        return Some(error("400 Bad Request", "ExpiredToken"));
    }
    let (id, secret) = (&session.access_key_id, &session.secret_access_key);
    (!signed_with(request, id, secret, "s3express")).then(signature_refused)
}

fn signature_refused() -> Vec<u8> {
    error("403 Forbidden", "SignatureDoesNotMatch")
}

/// The region in `AWS4-HMAC-SHA256 Credential=<id>/<date>/<region>/<service>/aws4_request, ..`.
pub(super) fn credential_region(authorization: &str) -> Option<&str> {
    let scope = authorization.split("Credential=").nth(1)?;
    scope.split('/').nth(2)
}

/// The service the `Authorization` of `request` names in its scope, if it has one.
fn signed_service(request: &Request) -> Option<&str> {
    let authorization = request.headers.get("authorization")?;
    let scope = authorization.split("Credential=").nth(1)?;
    scope.split('/').nth(3)
}

/// Whether `request` carries the `Authorization` that `access_key_id` and
/// `secret_access_key` make for it, for `service`: the signature is computed again from the
/// request as received, with the signer the store signs with.
fn signed_with(
    request: &Request,
    access_key_id: &str,
    secret_access_key: &str,
    service: &str,
) -> bool {
    let header = |name: &str| request.headers.get(name).map(String::as_str);
    let Some(authorization) = header("authorization") else {
        return false;
    };
    let region = credential_region(authorization);
    let signed_names = authorization
        .split("SignedHeaders=")
        .nth(1)
        .and_then(|rest| rest.split(',').next());
    let (Some(region), Some(names), Some(host), Some(date), Some(payload)) = (
        region,
        signed_names,
        header("host"),
        header("x-amz-date"),
        header("x-amz-content-sha256"),
    ) else {
        return false;
    };
    let headers: Vec<(&str, String)> = names
        .split(';')
        .filter(|name| *name != "host")
        .filter_map(|name| Some((name, header(name)?.to_owned())))
        .collect();
    // The signer encodes; what arrived is encoded already.
    let query: Vec<(String, String)> = request
        .query
        .iter()
        .map(|(k, v)| (unescape(k), unescape(v)))
        .collect();
    let query: Vec<(&str, String)> = query.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    let expected = Signer {
        access_key_id,
        secret_access_key,
        region,
        service,
    }
    .authorization(
        &Signed {
            method: &request.method,
            host,
            path: &request.path,
            query: &query,
            headers: &headers,
            payload_sha256: payload,
        },
        date,
    );
    expected == authorization
}
