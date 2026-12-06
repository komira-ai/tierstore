//! A request signed for the store: [`Conn::signed_payload`], as the store's requests are signed
//! ([`Conn::scheme`]), and [`Conn::signed_as`], as a [`Scheme`] says.

use std::time::SystemTime;

use reqwest::Method;
use reqwest::header::AUTHORIZATION;

use super::Conn;
use super::credentials::Keys;
use super::endpoint::Target;
use super::express::Scheme;
use super::sigv4::{self, Request, Signer, Utc};
use crate::ObjectKey;

impl Conn {
    /// How this store's requests are signed: with a session for a directory bucket of S3 Express
    /// One Zone (`express.rs`), plainly for any other.
    pub(super) fn scheme(&self) -> Scheme {
        if self.express.is_some() {
            Scheme::Session
        } else {
            Scheme::Plain
        }
    }

    /// The request signed with `keys` for a body whose hex SHA-256 is `payload` (or
    /// `UNSIGNED-PAYLOAD`), with no limit set and no body attached, to `target`, as this store's
    /// requests are signed ([`Conn::scheme`]).
    #[expect(
        clippy::too_many_arguments,
        reason = "the parts of one signed request, each used once; a struct of them would be built for this call alone"
    )]
    pub(super) fn signed_payload(
        &self,
        keys: &Keys,
        target: &Target,
        method: Method,
        key: Option<&ObjectKey>,
        query: &[(&str, String)],
        headers: Vec<(&'static str, String)>,
        payload: &str,
    ) -> reqwest::RequestBuilder {
        let scheme = self.scheme();
        self.signed_as(scheme, keys, target, method, key, query, headers, payload)
    }

    /// [`Conn::signed_payload`] signed as `scheme` says: for its service, the token of the keys,
    /// if they have one, sent and signed in its header (`x-amz-security-token` for the store's
    /// own credentials, `x-amz-s3session-token` for a session).
    #[expect(
        clippy::too_many_arguments,
        reason = "the parts of one signed request and how to sign it, each used once"
    )]
    pub(super) fn signed_as(
        &self,
        scheme: Scheme,
        keys: &Keys,
        target: &Target,
        method: Method,
        key: Option<&ObjectKey>,
        query: &[(&str, String)],
        mut headers: Vec<(&'static str, String)>,
        payload: &str,
    ) -> reqwest::RequestBuilder {
        // The key is percent-encoded here, once, and that text is both signed and sent: `Url`
        // keeps an escape it is given as it is (it would leave a bare `%` or `+` alone). In
        // virtual-hosted style the bucket is in the host, and a request for the bucket is `/`.
        let path = match key {
            Some(k) => format!(
                "{}/{}",
                target.bucket_path,
                sigv4::encode_key_path(k.as_str())
            ),
            None if target.bucket_path.is_empty() => "/".to_owned(),
            None => target.bucket_path.clone(),
        };
        #[expect(
            clippy::disallowed_methods,
            reason = "a request is signed with the machine's time, which the service checks; a clock for the store is a follow-up"
        )]
        let now = SystemTime::now();
        let amz_date = Utc::of(now, false).amz();
        headers.push(("x-amz-content-sha256", payload.to_owned()));
        headers.push(("x-amz-date", amz_date.clone()));
        if let Some(token) = &keys.session_token {
            headers.push((scheme.token_header(), token.clone()));
        }
        let authorization = Signer {
            access_key_id: &keys.access_key_id,
            secret_access_key: &keys.secret_access_key,
            region: &self.region,
            service: scheme.service(),
        }
        .authorization(
            &Request {
                method: method.as_str(),
                host: &target.host,
                path: &path,
                query,
                headers: &headers,
                payload_sha256: payload,
            },
            &amz_date,
        );

        let mut url = target.base.clone();
        url.set_path(&path);
        let q = sigv4::canonical_query(query);
        url.set_query((!q.is_empty()).then_some(q.as_str()));
        let mut req = self
            .client
            .request(method, url)
            .header(AUTHORIZATION, authorization);
        for (name, value) in headers {
            req = req.header(name, value);
        }
        req
    }
}
