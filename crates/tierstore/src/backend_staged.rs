//! A create-only streamed put written ahead and not yet visible
//! ([`Backend::stage_stream`](crate::Backend::stage_stream)).

use futures::future::BoxFuture;

use super::PutAnswer;
use crate::Error;

/// A create-only streamed put that [`Backend::stage_stream`](crate::Backend::stage_stream) has
/// begun and not yet made visible: [`Staged::publish`] makes the object, and dropping it instead
/// makes nothing.
#[must_use = "a staged put makes nothing until it is published"]
pub struct Staged<'a> {
    publish: BoxFuture<'a, Result<Option<PutAnswer>, Error>>,
}

impl<'a> Staged<'a> {
    /// A staged put that `publish` makes visible when it is awaited.
    pub fn new(
        publish: impl std::future::Future<Output = Result<Option<PutAnswer>, Error>> + Send + 'a,
    ) -> Self {
        Self {
            publish: Box::pin(publish),
        }
    }

    /// Makes the object, create-only, and gives the answer that
    /// [`Backend::put_stream_answered`](crate::Backend::put_stream_answered) would have given.
    ///
    /// # Errors
    /// As [`Backend::put_stream_answered`](crate::Backend::put_stream_answered).
    pub async fn publish(self) -> Result<Option<PutAnswer>, Error> {
        self.publish.await
    }
}
