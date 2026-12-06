//! [`open_by_head`]: a read opened as a HEAD and a streamed read.

use futures::StreamExt;

use super::{Backend, Opened, Span, Window};
use crate::Error;

/// [`Backend::open_read`] as a HEAD and a streamed read of the range the size resolves the span
/// to: the provided implementation, and what a backend that cannot ask for the span uses.
pub(crate) async fn open_by_head<B: Backend + ?Sized>(
    backend: &B,
    key: &str,
    span: Option<Span>,
) -> Result<Opened, Error> {
    let meta = backend.head(key).await?;
    let window = Window::of(span, meta.size);
    let body = match window {
        Window::Whole => backend.get_stream(key, None).await?,
        Window::Part(range) => backend.get_stream(key, Some(range)).await?,
        Window::Unsatisfiable => futures::stream::empty().boxed(),
    };
    Ok(Opened { meta, window, body })
}
