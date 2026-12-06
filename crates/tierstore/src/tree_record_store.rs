//! The tree records of a tree as objects of a store: each record is one object, named
//! `trees/<digest>` by the SHA-256 of its bytes ([`tree_record_key`]), written create-only by the
//! client that built the tree ([`write_tree_records`]) and read one directory at a time
//! ([`read_folder_record`]).
//!
//! The store is a [`ContentStore`]: a create-only put that names the SHA-256 of its body, and a
//! get of a whole object. Every [`Backend`] is one, through [`Backend::put_stream_sha256`]: on an
//! `S3Backend` a put is a PUT with `If-None-Match: *` and the digest as its
//! `x-amz-checksum-sha256`, which tierstore's S3 front checks the body against (`BadDigest`). A
//! client with an S3 client of its own implements the two calls over it the same way.

use std::collections::HashMap;
use std::future::Future;

use bytes::Bytes;
use futures::StreamExt as _;

use crate::{Backend, BuiltTree, Error, RecordChild, RecordError, TreeDigest, TreeRecord};

/// The prefix of the key of every tree record.
pub const TREE_RECORD_PREFIX: &str = "trees/";

/// The key of the tree record whose digest is `digest`: `trees/<64 lowercase hex>`.
#[must_use]
pub fn tree_record_key(digest: &TreeDigest) -> String {
    format!("{TREE_RECORD_PREFIX}{digest}")
}

/// A store of objects named by their content: the two calls the tree records are written and
/// read with.
pub trait ContentStore: Send + Sync {
    /// Writes `body` under `key` only if no object has the key (`If-None-Match: *`). `sha256` is
    /// the SHA-256 of `body`, which the store checks the body against. A store that can tell an
    /// object under the key is exactly `body` may answer `Ok` for it.
    ///
    /// # Errors
    /// [`Error::AlreadyExists`] if an object has the key (an S3 412); the stored object is left as
    /// it was. [`Error::BadDigest`] if the body does not hash to `sha256`; nothing is stored. Any
    /// other error of the store.
    fn put_content(
        &self,
        key: &str,
        sha256: &TreeDigest,
        body: Bytes,
    ) -> impl Future<Output = Result<(), Error>> + Send;

    /// The whole object under `key`.
    ///
    /// # Errors
    /// [`Error::NotFound`] if no object has the key (an S3 404). Any other error of the store.
    fn get_content(&self, key: &str) -> impl Future<Output = Result<Bytes, Error>> + Send;
}

/// A [`Backend`] as a [`ContentStore`]: a put is [`Backend::put_stream_sha256`] of the body in one
/// chunk (create-only, checked against the digest, and an object that is already those bytes is
/// a success); a get is [`Backend::get`] of the whole object.
impl<B: Backend + ?Sized> ContentStore for B {
    async fn put_content(&self, key: &str, sha256: &TreeDigest, body: Bytes) -> Result<(), Error> {
        let len = body.len() as u64;
        let chunks = futures::stream::once(async move { Ok(body) }).boxed();
        self.put_stream_sha256(key, len, chunks, *sha256)
            .await
            .map(|_| ())
    }

    async fn get_content(&self, key: &str) -> Result<Bytes, Error> {
        self.get(key, None).await
    }
}

/// Why tree records were not written, or a record was not read.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum TreeStoreError {
    /// No object has the record's key.
    #[error("tree record {key} is not in the store")]
    Missing {
        /// The key read.
        key: String,
    },
    /// The bytes of a record do not hash to the digest they are named by: an object under the
    /// key read, or a record of a [`BuiltTree`] under its digest.
    #[error("tree record {key} hashes to {actual}, not to {named}, the digest it is named by")]
    WrongDigest {
        /// The key of the record.
        key: String,
        /// The digest the key names.
        named: TreeDigest,
        /// The SHA-256 of the bytes.
        actual: TreeDigest,
    },
    /// The object hashes to its digest but is not a tree record.
    #[error("tree record {key} does not read: {source}")]
    Unreadable {
        /// The key read.
        key: String,
        /// Why the record was refused.
        #[source]
        source: RecordError,
    },
    /// A record of a [`BuiltTree`] comes before the record of one of its children, so it would be
    /// stored while its child is not. Nothing was written.
    #[error("tree record {parent} comes before the record of its child {child}")]
    ParentFirst {
        /// The digest of the directory's record.
        parent: TreeDigest,
        /// The digest of the child's record, later in the list.
        child: TreeDigest,
    },
    /// A call on the store failed.
    #[error("tree record {key}: {source}")]
    Store {
        /// The key of the call.
        key: String,
        /// The store's error.
        #[source]
        source: Error,
    },
}

/// Writes every record of `tree` to `store`, each once, in the order of `tree.records`: the
/// children before the directories that hold them and the root's last. A put refused because the
/// key exists ([`Error::AlreadyExists`], an S3 412) counts as written: the key is named by its
/// content, so a write that is retried after one that failed part of the way succeeds. The object
/// there is not read; if it is not the record, [`read_folder_record`] refuses it. The records of a `tree` child, which are not in
/// `tree.records`, are neither written nor read.
///
/// Before the first put every record is encoded and checked against its digest and its place, so a
/// record is never stored under another digest, nor before a child of it; the puts are made one
/// after another, so a failure leaves behind only records whose children of the tree are stored.
///
/// # Errors
/// [`TreeStoreError::WrongDigest`] or [`TreeStoreError::ParentFirst`] for a record of `tree`
/// that does not hash to its digest or comes before a child of it: nothing is written.
/// [`TreeStoreError::Store`] for a put that failed other than for an existing key: the records
/// before it are stored, none after it.
pub async fn write_tree_records<S: ContentStore + ?Sized>(
    store: &S,
    tree: &BuiltTree,
) -> Result<(), TreeStoreError> {
    let place: HashMap<TreeDigest, usize> = tree
        .records
        .iter()
        .enumerate()
        .map(|(index, (digest, _))| (*digest, index))
        .collect();
    let mut bodies = Vec::with_capacity(tree.records.len());
    for (index, (digest, record)) in tree.records.iter().enumerate() {
        let body = record.encode();
        let actual = TreeDigest::of(&body);
        if actual != *digest {
            return Err(TreeStoreError::WrongDigest {
                key: tree_record_key(digest),
                named: *digest,
                actual,
            });
        }
        if let Some(child) = later_child(record, index, &place) {
            return Err(TreeStoreError::ParentFirst {
                parent: *digest,
                child,
            });
        }
        bodies.push((digest, Bytes::from(body)));
    }
    for (digest, body) in bodies {
        let key = tree_record_key(digest);
        match store.put_content(&key, digest, body).await {
            Ok(()) | Err(Error::AlreadyExists(_)) => {}
            Err(source) => return Err(TreeStoreError::Store { key, source }),
        }
    }
    Ok(())
}

/// The digest of a directory child of `record` whose record is in the list after `index`, the
/// record's own place.
fn later_child(
    record: &TreeRecord,
    index: usize,
    place: &HashMap<TreeDigest, usize>,
) -> Option<TreeDigest> {
    record.children().iter().find_map(|child| match child {
        RecordChild::Dir { digest, .. } if place.get(digest).is_some_and(|at| *at >= index) => {
            Some(*digest)
        }
        _ => None,
    })
}

/// Reads the record of one directory, the object `trees/<digest>`, and nothing else: its bytes
/// must hash to `digest` and be a tree record.
///
/// # Errors
/// [`TreeStoreError::Missing`] if no object has the key. [`TreeStoreError::WrongDigest`] if the
/// object's bytes hash to another digest (both are named). [`TreeStoreError::Unreadable`] if they
/// hash to it and are not a record. [`TreeStoreError::Store`] for another failure of the get.
pub async fn read_folder_record<S: ContentStore + ?Sized>(
    store: &S,
    digest: &TreeDigest,
) -> Result<TreeRecord, TreeStoreError> {
    let key = tree_record_key(digest);
    let got = store.get_content(&key).await;
    folder_record(key, digest, got)
}

/// The record of the directory `digest` from what the get of its key `key` gave: the checks of
/// [`read_folder_record`], shared with the lazy tree, whose source gives the bytes.
pub(crate) fn folder_record(
    key: String,
    digest: &TreeDigest,
    got: Result<Bytes, Error>,
) -> Result<TreeRecord, TreeStoreError> {
    let bytes = match got {
        Ok(bytes) => bytes,
        Err(Error::NotFound(_)) => return Err(TreeStoreError::Missing { key }),
        Err(source) => return Err(TreeStoreError::Store { key, source }),
    };
    let actual = TreeDigest::of(&bytes);
    if actual != *digest {
        return Err(TreeStoreError::WrongDigest {
            key,
            named: *digest,
            actual,
        });
    }
    TreeRecord::parse(&bytes).map_err(|source| TreeStoreError::Unreadable { key, source })
}
