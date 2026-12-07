//! The listings of the proxy: the objects of the hot and the cold tier as one, each key once.
//!
//! Where the hot tier may hold stubs (`crate::stub`: the proxy has a marks bucket), a zero-byte hot
//! entry whose key the cold page also lists is resolved by one hot HEAD: a stub leaves the key to the cold entry, and a real empty
//! object (rare) is listed from hot as any other.

use std::collections::{BTreeMap, BTreeSet};

use futures::future::try_join_all;

use super::{Inner, is_data};
use crate::{Backend, Error, Listed};

impl Inner {
    pub(super) async fn list_objects(&self, prefix: &str) -> Result<Vec<Listed>, Error> {
        if let Some(markers) = self.markers_for_listing().await {
            // One page as long as the listing: each tier reads on until its listing ends.
            return self.list_marked(markers, prefix, None, usize::MAX).await;
        }
        let mut in_hot = self.hot.list(prefix).await?;
        in_hot.retain(is_data);
        let mut in_cold = self.cold.list(prefix).await?;
        in_cold.retain(is_data);
        let in_hot = self.drop_stubs(in_hot, &in_cold).await?;
        Ok(merge(in_hot, in_cold, usize::MAX))
    }

    pub(super) async fn list_objects_page(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
    ) -> Result<Vec<Listed>, Error> {
        if let Some(markers) = self.markers_for_listing().await {
            return self
                .list_marked(markers, prefix, start_after, max_keys)
                .await;
        }
        let in_hot = data_page(self.hot.as_ref(), prefix, start_after, max_keys).await?;
        let in_cold = data_page(self.cold.as_ref(), prefix, start_after, max_keys).await?;
        let in_hot = self.drop_stubs(in_hot, &in_cold).await?;
        Ok(merge(in_hot, in_cold, max_keys))
    }

    /// `hot` without the stubs of keys `cold` lists. Only a zero-byte hot entry whose key `cold`
    /// lists costs a HEAD, and only where the hot tier may hold stubs; an entry that is gone by its HEAD is
    /// left out too, so that the cold entry is listed as the key's.
    pub(super) async fn drop_stubs(
        &self,
        hot: Vec<Listed>,
        cold: &[Listed],
    ) -> Result<Vec<Listed>, Error> {
        if !self.may_hold_stubs() {
            return Ok(hot);
        }
        let in_cold: BTreeSet<&str> = cold.iter().map(|object| object.key.as_str()).collect();
        let in_cold = &in_cold;
        let kept = hot.into_iter().map(|object| async move {
            if object.size != 0 || !in_cold.contains(object.key.as_str()) {
                return Ok(Some(object));
            }
            match self.hot.head(&object.key).await {
                Ok(meta) if meta.stub.is_none() => Ok(Some(object)),
                Ok(_) | Err(Error::NotFound(_)) => Ok(None),
                Err(error) => Err(error),
            }
        });
        Ok(try_join_all(kept).await?.into_iter().flatten().collect())
    }
}

/// The first `max_keys` objects of the listing of `tier` after `start_after`, without the
/// objects under the reserved prefixes: pages of the tier are read until enough objects
/// are left or the listing ends.
pub(super) async fn data_page(
    tier: &dyn Backend,
    prefix: &str,
    start_after: Option<&str>,
    max_keys: usize,
) -> Result<Vec<Listed>, Error> {
    let mut found: Vec<Listed> = Vec::new();
    let mut after = start_after.map(str::to_owned);
    loop {
        let page = tier.list_page(prefix, after.as_deref(), max_keys).await?;
        let full_page = page.len() >= max_keys;
        after = page.last().map(|object| object.key.clone());
        found.extend(page.into_iter().filter(is_data));
        if !full_page || found.len() >= max_keys {
            break;
        }
    }
    found.truncate(max_keys);
    Ok(found)
}

/// The objects of both listings, each key once (the hot tier's entry where both have it), in
/// key order, at most `max_keys` of them.
fn merge(in_hot: Vec<Listed>, in_cold: Vec<Listed>, max_keys: usize) -> Vec<Listed> {
    let mut merged: BTreeMap<String, Listed> = BTreeMap::new();
    for object in in_hot.into_iter().chain(in_cold) {
        merged.entry(object.key.clone()).or_insert(object);
    }
    merged.into_values().take(max_keys).collect()
}

#[cfg(test)]
#[path = "listing_stub_tests.rs"]
mod stub_tests;
