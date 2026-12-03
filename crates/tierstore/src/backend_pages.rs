//! The listings of multipart uploads and of their parts: what each entry holds, and the pages of
//! them for a backend that holds them all and cuts the page itself.

#[cfg(doc)]
use super::{Backend, Meta};

/// A multipart upload that was started and is neither completed nor aborted, as
/// [`Backend::list_uploads`] lists it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct OpenUpload {
    /// The key of the object the upload is for.
    pub key: String,
    /// The id of the upload, which names it in the calls of [`Backend::upload_part`],
    /// [`Backend::complete_upload`] and [`Backend::abort_upload`].
    pub id: String,
    /// When the upload was started, in milliseconds since the Unix epoch, as the backend's
    /// clock counts them (as for [`Meta::modified`]).
    pub initiated: u64,
}

/// A part stored in an open upload, as [`Backend::list_parts`] lists it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct UploadedPart {
    /// The number of the part, from 1.
    pub number: u32,
    /// The content tag of the part, as [`Backend::upload_part`] gave it (the tag a completion
    /// names).
    pub tag: String,
    /// The size of the part in bytes.
    pub size: u64,
    /// When the part was stored, in milliseconds since the Unix epoch, as the backend's clock
    /// counts them (as for [`Meta::modified`]).
    pub modified: u64,
}

/// Where a page of [`Backend::list_uploads`] starts: after this key and, if there is one, this
/// upload id, which is the last upload of the page before.
pub type UploadsAfter<'a> = (&'a str, Option<&'a str>);

/// The parts of `parts` that a page of [`Backend::list_parts`] holds: those numbered above
/// `after`, in ascending order of number, at most `max_parts`.
pub(crate) fn part_page(
    parts: impl IntoIterator<Item = UploadedPart>,
    after: Option<u32>,
    max_parts: usize,
) -> Vec<UploadedPart> {
    let mut page: Vec<UploadedPart> = parts
        .into_iter()
        .filter(|part| after.is_none_or(|number| part.number > number))
        .collect();
    page.sort_by_key(|part| part.number);
    page.truncate(max_parts);
    page
}

/// The uploads of `uploads` that a page of [`Backend::list_uploads`] holds, for a backend that
/// orders the uploads of a key by id: those of a key under `prefix` that come after `after`, in
/// ascending order of key and id, at most `max_uploads`.
pub(crate) fn upload_page(
    uploads: impl IntoIterator<Item = OpenUpload>,
    prefix: &str,
    after: Option<UploadsAfter<'_>>,
    max_uploads: usize,
) -> Vec<OpenUpload> {
    let is_after = |upload: &OpenUpload| match after {
        None => true,
        Some((key, None)) => upload.key.as_str() > key,
        Some((key, Some(id))) => (upload.key.as_str(), upload.id.as_str()) > (key, id),
    };
    let mut page: Vec<OpenUpload> = uploads
        .into_iter()
        .filter(|upload| upload.key.starts_with(prefix) && is_after(upload))
        .collect();
    page.sort_by(|a, b| (&a.key, &a.id).cmp(&(&b.key, &b.id)));
    page.truncate(max_uploads);
    page
}
