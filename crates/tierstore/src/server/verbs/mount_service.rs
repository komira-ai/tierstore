//! The node's mount service as `tierstore mount` and `tierstore unmount` ask it: the calls
//! `Prepare`, `Mount` and `Release` of `tierstore.mount.v1` on the provider's Unix socket, one
//! connection per call, framed as the update hook frames them
//! ([`ask_over`](crate::server::update_hook::machine::ask_over)), each within the bound
//! jobscheduler's agent gives it (`Prepare` 10 s, `Mount` 30 s, `Release` 5 s).
//!
//! A socket that cannot be connected to is [`Fault::Closed`] with the system's error, so the verb
//! can tell a socket that is not there from one it may not open; a call that passes its bound or
//! an answer that is not one of the protocol is [`Fault::Silent`]; a gRPC status other than OK is
//! [`Fault::Answered`].

use std::path::PathBuf;
use std::time::Duration;

use tierstore_trees_api::prost::Message;
use tierstore_trees_api::provider::v1::{
    MountMode, MountRequest, MountResponse, PrepareRequest, PrepareResponse, ReleaseRequest,
    ReleaseResponse, Source,
};
use tokio::net::UnixStream;
use tonic::Code;

use crate::server::update_hook::machine::{
    MOUNT_TIMEOUT, PREPARE_TIMEOUT, RELEASE_TIMEOUT, ask_over, framed, unframed,
};

/// Why a call of the service did not succeed.
#[derive(Debug)]
pub(super) enum Fault {
    /// The socket could not be connected to.
    Closed(std::io::Error),
    /// The call passed its bound, or its answer is not one of the protocol.
    Silent(String),
    /// The service answered a status other than OK, with its reason.
    Answered(Code, String),
}

/// A client of the mount service on the socket `socket`.
#[derive(Clone, Debug)]
pub(super) struct Service {
    /// The provider's socket.
    pub socket: PathBuf,
}

impl Service {
    /// The answer to `method` called with `message`, within `bound`.
    async fn call<A: Message + Default>(
        &self,
        method: &str,
        message: &impl Message,
        bound: Duration,
    ) -> Result<A, Fault> {
        let silent = |why: String| Fault::Silent(format!("{method}: {why}"));
        let frame = framed(message).map_err(silent)?;
        let path = tierstore_trees_api::provider::path(method);
        let asked = async {
            let stream = UnixStream::connect(&self.socket)
                .await
                .map_err(Fault::Closed)?;
            ask_over(stream, &path, frame).await.map_err(silent)
        };
        let (status, data) = tokio::time::timeout(bound, asked)
            .await
            .unwrap_or_else(|_| {
                Err(silent(format!("no answer within {} ms", bound.as_millis())))
            })?;
        if status.code() != Code::Ok {
            return Err(Fault::Answered(status.code(), status.message().to_owned()));
        }
        unframed(&data).map_err(silent)
    }

    /// `Prepare` of `source` with the ref `reference`, read-only.
    pub(super) async fn prepare(&self, source: &Source, reference: &str) -> Result<(), Fault> {
        let request = PrepareRequest {
            source: Some(source.clone()),
            r#ref: reference.to_owned(),
            mode: MountMode::ReadOnly as i32,
            host: String::new(),
        };
        let _: PrepareResponse = self.call("Prepare", &request, PREPARE_TIMEOUT).await?;
        Ok(())
    }

    /// `Mount` of `source`: the directory of its tree under the node's mount.
    pub(super) async fn mount(&self, source: &Source) -> Result<PathBuf, Fault> {
        let request = MountRequest {
            source: Some(source.clone()),
        };
        let mounted: MountResponse = self.call("Mount", &request, MOUNT_TIMEOUT).await?;
        Ok(PathBuf::from(mounted.path))
    }

    /// `Release` of `source`.
    pub(super) async fn release(&self, source: &Source) -> Result<(), Fault> {
        let request = ReleaseRequest {
            source: Some(source.clone()),
        };
        let _: ReleaseResponse = self.call("Release", &request, RELEASE_TIMEOUT).await?;
        Ok(())
    }

    /// What a person is told of `fault`, a failed call of this service.
    pub(super) fn said(&self, fault: &Fault) -> String {
        let socket = self.socket.display();
        match fault {
            Fault::Closed(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                format!(
                    "cannot open {socket}: permission denied; ask to be added to the mount service's group"
                )
            }
            Fault::Closed(error) => format!("no mount service at {socket}: {error}"),
            Fault::Silent(why) => format!("the mount service at {socket}: {why}"),
            Fault::Answered(code, why) => {
                format!("the mount service at {socket} answered {code:?}: {why}")
            }
        }
    }
}
