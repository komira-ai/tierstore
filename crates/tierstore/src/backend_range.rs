//! The byte ranges of a read: the [`ByteRange`] a backend is asked for, the [`Span`] an HTTP
//! `Range` header names, and the [`Window`] a span comes to of an object of a known size.

use bytes::Bytes;

use crate::Error;

/// A byte range to read: `len` bytes from `offset`.
///
/// A read returns the bytes of `[offset, offset + len)` that exist, so a range running past
/// the end of the object is cut at the end, and a range of length zero gives no bytes. An
/// `offset` beyond the end of the object is an [`Error::Other`]; an `offset` at the end
/// gives no bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ByteRange {
    offset: u64,
    len: u64,
}

impl ByteRange {
    /// The range `[offset, offset + len)`.
    #[must_use]
    pub fn new(offset: u64, len: u64) -> Self {
        Self { offset, len }
    }

    /// The first byte.
    #[must_use]
    pub fn offset(self) -> u64 {
        self.offset
    }

    /// The number of bytes asked for.
    #[must_use]
    pub fn size(self) -> u64 {
        self.len
    }

    /// Whether the range starts within an object of `size` bytes (at its end is within, and gives
    /// no bytes).
    ///
    /// # Errors
    /// [`Error::Other`] if `offset` is beyond the end of the object.
    pub(crate) fn within(self, size: u64) -> Result<(), Error> {
        if self.offset > size {
            return Err(Error::Other(format!(
                "range starting at {} is past the end of the {size}-byte object",
                self.offset
            )));
        }
        Ok(())
    }

    /// The bytes of `body` this range covers.
    ///
    /// # Errors
    /// [`Error::Other`] if `offset` is beyond the end of `body`.
    pub fn slice(self, body: &Bytes) -> Result<Bytes, Error> {
        let size = body.len() as u64;
        self.within(size)?;
        let end = size.min(self.offset.saturating_add(self.len));
        // Both bounds are at most `size`, which came from a `usize`.
        Ok(body.slice(self.offset as usize..end as usize))
    }
}

/// A range as an HTTP `Range` header names it, which depends on the size of the object and so
/// is resolved against the size the read itself sees ([`Span::resolve`]): a read that must be
/// one call cannot be given the bytes to ask for by a HEAD before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Span {
    /// From byte `first` to byte `last`, the last of the range (it may be past the end of the
    /// object), or to the end of the object if there is none.
    From {
        /// The first byte.
        first: u64,
        /// The last byte asked for, if the range has an end.
        last: Option<u64>,
    },
    /// The last bytes of the object: this many, or all of it if it is shorter.
    Suffix(u64),
}

/// What a read of an optional [`Span`] came to, of an object of a known size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Window {
    /// All of the object: no span was asked for.
    Whole,
    /// These bytes of it, cut at the end of the object.
    Part(ByteRange),
    /// A span that starts at or past the end of the object, or that asks for the last
    /// none of it: no bytes are read.
    Unsatisfiable,
}

impl Span {
    /// The bytes of an object of `size` bytes that this span covers.
    #[must_use]
    pub fn resolve(self, size: u64) -> Window {
        let (start, last) = match self {
            Span::Suffix(count) => (size.saturating_sub(count), u64::MAX),
            Span::From { first, last } => (first, last.unwrap_or(u64::MAX)),
        };
        if start >= size {
            return Window::Unsatisfiable;
        }
        let end = last.min(size - 1) + 1;
        Window::Part(ByteRange::new(start, end.saturating_sub(start)))
    }
}

impl Window {
    /// What `span`, if there is one, covers of an object of `size` bytes.
    #[must_use]
    pub fn of(span: Option<Span>, size: u64) -> Self {
        span.map_or(Window::Whole, |span| span.resolve(size))
    }

    /// The bytes of `object`, the whole of it, that this window covers.
    #[must_use]
    pub fn slice(self, object: &Bytes) -> Bytes {
        match self {
            Window::Whole => object.clone(),
            Window::Part(range) => {
                let len = object.len() as u64;
                let start = range.offset().min(len);
                let end = range.offset().saturating_add(range.size()).min(len);
                object.slice(start as usize..end as usize)
            }
            Window::Unsatisfiable => Bytes::new(),
        }
    }

    /// The number of bytes the read gives, of an object of `size` bytes.
    #[must_use]
    pub fn bytes(self, size: u64) -> u64 {
        match self {
            Window::Whole => size,
            Window::Part(range) => range.size(),
            Window::Unsatisfiable => 0,
        }
    }
}
