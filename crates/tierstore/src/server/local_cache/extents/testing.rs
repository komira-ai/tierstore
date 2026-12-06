//! What tests of the cache use to make an entry by extents that holds chosen ranges, as the fill
//! of the cells of a partial entry leaves one.

use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::sync::Arc;

use super::super::{LocalCache, locked};
use super::files::data_of;
use super::front::make_data;
use super::table::Object;

impl LocalCache {
    /// Makes the entry by extents of `key` hold `ranges` (each `[start, end)`) of the object
    /// `bytes`, whose tag is `tag`: its data file written at those ranges, the ranges recorded and
    /// the sidecar saved, as a fill of them would leave it.
    pub(in crate::server) async fn put_partial(
        &self,
        key: &str,
        (bytes, tag): (&[u8], &str),
        ranges: &[(u64, u64)],
    ) {
        let inner = Arc::clone(&self.inner);
        let name = inner.cacheable(key).expect("the key is kept");
        let object = Object {
            key: key.to_owned(),
            size: bytes.len() as u64,
            tag: tag.to_owned(),
            modified: 0,
        };
        let serial = {
            let mut index = locked(&inner.index);
            let fresh = index.partials.get(&name.hex).is_none();
            let serial = index.extent_hold(&name.hex, &object).expect("not whole");
            if fresh {
                make_data(&inner.config.path, &name.hex, object.size).expect("data file made");
            }
            serial
        };
        let path = data_of(&inner.config.path, &name.hex);
        let file = File::options()
            .write(true)
            .open(path)
            .expect("data file opened");
        for &(start, end) in ranges {
            let part = &bytes[usize::try_from(start).unwrap()..usize::try_from(end).unwrap()];
            file.write_all_at(part, start).expect("range written");
            let _ = locked(&inner.index).extent_add(&name.hex, serial, (start, end));
        }
        let _ = locked(&inner.index).extent_release(&name.hex, serial);
        inner
            .extent_save(&name.hex, inner.generation())
            .await
            .expect("sidecar saved");
    }

    /// The number of entries by extents and the bytes they hold.
    pub(in crate::server) fn extents_held(&self) -> (usize, u64) {
        let index = locked(&self.inner.index);
        (index.partials.len(), index.partials.bytes())
    }
}
