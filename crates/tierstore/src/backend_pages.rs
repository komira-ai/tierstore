//! The pages of the listings of objects, of uploads and of their parts, for a backend that holds
//! them all and cuts the page itself.

use super::{OpenUpload, UploadedPart, UploadsAfter};

/// Whether `key` sorts after the key a listing is to start after, if there is one.
pub(super) fn is_after(key: &str, start_after: Option<&str>) -> bool {
    start_after.is_none_or(|after| key > after)
}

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
