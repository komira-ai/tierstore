//! The spans of the files of the store's trees, in an order the scrub walks a batch at a time
//! (`local_cache/spans.rs`): the trees in the order of their digests, and the files of each in
//! its own order (a tree of records by the files' digests, an image by its entries). A span is
//! named once for each tree that holds a file of it.

use std::sync::{Arc, Weak};

use super::super::{ScrubSpan, SpanCursor};
use super::TreeStore;
use super::state::{Content, Shared, TreeInfo};
use crate::TreeDigest;
use crate::tree_image_list::ImageKind;

impl TreeStore {
    /// Gives the cache the spans of this store's trees for its scrub to hash, for as long as the
    /// store is open.
    pub(super) fn give_spans(&self) {
        let open: Weak<Shared> = Arc::downgrade(&self.shared);
        self.shared
            .cache
            .set_span_source(Arc::new(move |after, most| {
                open.upgrade()
                    .map(|shared| shared.spans_after(after, most))
                    .unwrap_or_default()
            }));
    }
}

impl Shared {
    /// Up to `most` spans after the place `after` (from the first for none), each with its place.
    pub(super) fn spans_after(
        &self,
        after: Option<SpanCursor>,
        most: usize,
    ) -> Vec<(SpanCursor, ScrubSpan)> {
        let mut trees: Vec<(TreeDigest, Arc<TreeInfo>)> = {
            let state = self.lock();
            let from = after.map(|(tree, _)| tree);
            let later = |digest: &TreeDigest| from.is_none_or(|from| *digest.as_bytes() >= from);
            let trees = state.trees.iter().filter(|(digest, _)| later(digest));
            trees
                .map(|(digest, tree)| (*digest, Arc::clone(tree)))
                .collect()
        };
        trees.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        let mut spans = Vec::new();
        for (digest, tree) in trees {
            let tree_key = *digest.as_bytes();
            let first = match after {
                Some((at, place)) if at == tree_key => place + 1,
                _ => 0,
            };
            let left = most.saturating_sub(spans.len());
            spans.extend(
                files_of(&tree, first, left)
                    .into_iter()
                    .map(|(place, span)| ((tree_key, place), span)),
            );
            if spans.len() >= most {
                break;
            }
        }
        spans
    }
}

/// Up to `most` spans of the files of `tree` from the place `first`, each with its place. An
/// empty file has none.
fn files_of(tree: &TreeInfo, first: u64, most: usize) -> Vec<(u64, ScrubSpan)> {
    let mut spans = Vec::new();
    match &tree.content {
        Content::Records { sources, .. } => {
            let skip = usize::try_from(first).unwrap_or(usize::MAX);
            let records = sources.files.iter().enumerate().skip(skip);
            spans.extend(
                records
                    .filter_map(|(place, (sha256, source))| {
                        // A file of no bytes, or of a pack the tree does not list, has no span.
                        let pack = sources.packs.get(source.pack as usize);
                        let pack = pack.filter(|_| source.size > 0)?;
                        let span = ScrubSpan {
                            pack: Arc::from(pack.as_str()),
                            offset: source.offset,
                            len: source.size,
                            sha256: hex::encode(sha256),
                        };
                        Some((place as u64, span))
                    })
                    .take(most),
            );
        }
        Content::Image(image) => {
            let len = image.len() as u64;
            for place in first..len {
                if spans.len() == most {
                    break;
                }
                let entry = u32::try_from(place).ok().and_then(|at| image.entry(at));
                if let Some(ImageKind::File {
                    size,
                    sha256,
                    span: Some((pack, offset)),
                    ..
                }) = entry.map(|entry| entry.kind)
                {
                    let span = ScrubSpan {
                        pack,
                        offset,
                        len: size,
                        sha256: sha256.to_string(),
                    };
                    spans.push((place, span));
                }
            }
        }
    }
    spans
}
