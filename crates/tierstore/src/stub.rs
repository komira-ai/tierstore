//! The stub an eviction leaves at the key of the object it takes out of the hot tier
//! (`docs/design/hot-tier-at-store-speed.md`, section 5): a zero-byte object whose metadata names
//! the object it stands for, so that the hot store's own create-only write of the key is refused
//! while the key lives only in the cold tier, and a create-only put needs no cold request.
//!
//! A stub is written by [`Backend::put_stub`] and read back in [`Meta::stub`](crate::Meta::stub)
//! (on S3, the metadata `x-amz-meta-tierstore-stub`). Every reader of the hot tier takes a stub
//! for a hot miss: the proxy's reads and listings, the copier, the copy-back (which replaces it
//! by `If-Match` on its tag), the client delete (which removes it by the same), the stray sweep and
//! the usage books.

use crate::Backend;

/// What a stub says of the object it stands for: the content tag and the write token that object
/// had in the hot tier when it was evicted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stub {
    /// The content tag of the evicted object, as [`Meta::tag`](crate::Meta::tag) gave it (for a
    /// stub `tierstore stub-backfill` wrote, the tag of the cold object).
    pub tag: String,
    /// The write token of the evicted object, if it was written with one.
    pub write_token: Option<String>,
}

impl Stub {
    /// The stub of the evicted object whose HEAD gave `tag` and `write_token`.
    #[must_use]
    pub fn of(tag: &str, write_token: Option<&str>) -> Self {
        Self {
            tag: tag.to_owned(),
            write_token: write_token.map(str::to_owned),
        }
    }

    /// The value of the stub's metadata: `tag=<tag>`, then `;token=<token>` if the object had a
    /// write token.
    #[must_use]
    pub fn encode(&self) -> String {
        match &self.write_token {
            Some(token) => format!("tag={};token={token}", self.tag),
            None => format!("tag={}", self.tag),
        }
    }

    /// The stub a metadata value names. A value is a stub whatever it holds: a part this release
    /// does not read is left out, and a value with no tag gives an empty one.
    #[must_use]
    pub fn decode(value: &str) -> Self {
        let mut stub = Self {
            tag: String::new(),
            write_token: None,
        };
        for part in value.split(';') {
            if let Some(tag) = part.strip_prefix("tag=") {
                tag.clone_into(&mut stub.tag);
            } else if let Some(token) = part.strip_prefix("token=") {
                stub.write_token = Some(token.to_owned());
            }
        }
        stub
    }
}

/// Whether the leader evicts to stubs over `hot`, and the proxy puts create-only in one wave and
/// reads a zero-byte hot object as a possible stub: over a hot tier that judges `If-Match` on a
/// DELETE itself and keeps write tokens, the hot tier of the one-wave plain put
/// (`docs/design/hot-tier-at-store-speed.md`, 4.1 and 5).
pub(crate) fn writes_stubs(hot: &dyn Backend) -> bool {
    hot.deletes_conditionally() && hot.keeps_write_tokens()
}

#[cfg(test)]
mod tests {
    use super::Stub;

    /// Asserts that a stub's metadata value names its tag and its token, that it reads back as the
    /// same stub with and without a token, and that a value with parts this release does not know,
    /// or with no tag, is still a stub.
    #[test]
    fn a_stub_reads_back_what_it_was_written_with() {
        let named = Stub::of("abc", Some("0123"));
        assert_eq!(named.encode(), "tag=abc;token=0123");
        assert_eq!(Stub::decode(&named.encode()), named);
        let bare = Stub::of("abc", None);
        assert_eq!(bare.encode(), "tag=abc");
        assert_eq!(Stub::decode(&bare.encode()), bare);
        assert_eq!(
            Stub::decode("later=1;token=9;tag=t"),
            Stub::of("t", Some("9"))
        );
        assert_eq!(Stub::decode(""), Stub::of("", None));
    }
}
