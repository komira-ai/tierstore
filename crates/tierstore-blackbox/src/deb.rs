//! `deb-unzstd <in> <out>`: the Debian package `<in>` copied to `<out>` with its `data.tar.zst`
//! decompressed, as an uncompressed `data.tar`. buildrules' black-box runner unpacks a package's
//! `data.tar`, `data.tar.gz` or `data.tar.xz` and refuses a `data.tar.zst` by name, and Ubuntu
//! compresses the members of its packages with zstd; so an Ubuntu package a `blackbox_test`
//! unpacks (`ubuntu.bzl`) goes through this first (`unzstd_debs` in `blackbox.bzl`).
//!
//! A `.deb` is an `ar` archive: `!<arch>\n`, then each member as a 60-byte header (its name in
//! bytes 0..16, its size in decimal in bytes 48..58, and `` `\n `` at the end) followed by its
//! bytes and, when their count is odd, a `\n`. Every member other than `data.tar.zst` is copied as
//! it is, header and all, in its place (the control member keeps its own compression: the runner
//! does not read it). `data.tar.zst` becomes `data.tar` in the same place, its header's date,
//! owner, group and mode kept, its frames (one or more, one after another) decompressed into the
//! output as they are read, and its size written into its header after them (until then the
//! field holds the compressed size). Nothing is held in memory beyond a buffer. The input is the
//! pinned download of a `blackbox_test`, so its digest is already checked; the frames' own
//! checksums are not compared.
//!
//! A package with no `data.tar.zst` is refused: it needs no rewriting, and a rule that asks for one
//! has been given the wrong file.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// The first bytes of an `ar` archive.
const MAGIC: &[u8; 8] = b"!<arch>\n";

/// The length of a member's header.
const HEADER: usize = 60;

/// Where a member's size starts in its header, and how many digits it may have.
const SIZE_AT: usize = 48;
const SIZE_DIGITS: usize = 10;

/// The member this rewrites, and the name it takes.
const ZSTD: &str = "data.tar.zst";
const PLAIN: &str = "data.tar";

/// The program's name, in its messages.
const PROGRAM: &str = "deb-unzstd";

/// Why a package was not rewritten.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("it is not an ar archive (a .deb starts with `!<arch>`)")]
    NotAr,
    #[error("it ends inside a member's header")]
    CutHeader,
    #[error("a member's header does not end as an ar header ends")]
    HeaderEnd,
    #[error("the size of member `{0}` is not a number")]
    Size(String),
    #[error("it ends inside member `{0}`")]
    CutMember(String),
    #[error("its `data.tar.zst` cannot be decompressed: {0}")]
    Zstd(String),
    #[error("its `data.tar` would be {0} bytes, more than an ar header can say")]
    TooLarge(u64),
    #[error("it has no `data.tar.zst` (its members: {0})")]
    NoZstd(String),
}

/// The program: `deb-unzstd <in> <out>`, `<out>` a file that does not exist yet. Exits 0 when the
/// package was written, 1 when it was not (with why on `err`), 2 when the arguments are not two
/// paths.
pub fn main(args: impl IntoIterator<Item = OsString>, err: &mut impl Write) -> u8 {
    let args: Vec<OsString> = args.into_iter().skip(1).collect();
    let [input, output] = args.as_slice() else {
        let _ = writeln!(err, "usage: {PROGRAM} <in.deb> <out.deb>");
        return 2;
    };
    match rewrite_file(Path::new(input), Path::new(output)) {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(err, "{PROGRAM}: {}: {e}", Path::new(input).display());
            1
        }
    }
}

/// [`rewrite`] from the file `input` into the new file `output`.
fn rewrite_file(input: &Path, output: &Path) -> Result<(), Error> {
    let mut input = BufReader::new(File::open(input)?);
    let mut output = BufWriter::new(File::create_new(output)?);
    rewrite(&mut input, &mut output)?;
    output.flush()?;
    Ok(())
}

/// Copies the package `input` to `output` with its `data.tar.zst` decompressed into a `data.tar`.
pub(crate) fn rewrite(
    input: &mut impl Read,
    output: &mut (impl Write + Seek),
) -> Result<(), Error> {
    let mut magic = [0u8; MAGIC.len()];
    if read_full(input, &mut magic)? != magic.len() || &magic != MAGIC {
        return Err(Error::NotAr);
    }
    output.write_all(MAGIC)?;
    let mut names = Vec::new();
    let mut found = false;
    let mut header = [0u8; HEADER];
    loop {
        match read_full(input, &mut header)? {
            0 => break,
            HEADER => {}
            _ => return Err(Error::CutHeader),
        }
        if &header[HEADER - 2..] != b"`\n" {
            return Err(Error::HeaderEnd);
        }
        let name = String::from_utf8_lossy(&header[..16])
            .trim_end_matches(' ')
            .trim_end_matches('/')
            .to_owned();
        let size = std::str::from_utf8(&header[SIZE_AT..SIZE_AT + SIZE_DIGITS])
            .ok()
            .and_then(|s| s.trim_end_matches(' ').parse::<u64>().ok())
            .ok_or_else(|| Error::Size(name.clone()))?;
        let mut member = (&mut *input).take(size);
        let written = if name == ZSTD {
            found = true;
            decompress(&header, &mut member, output)?
        } else {
            output.write_all(&header)?;
            let copied = io::copy(&mut member, output)?;
            if copied != size {
                return Err(Error::CutMember(name));
            }
            copied
        };
        // A member starts at an even offset: an odd one is followed by a newline, in the input
        // (which the next header's read would otherwise take) and in the output.
        if size % 2 == 1 && read_full(input, &mut [0u8])? != 1 {
            return Err(Error::CutMember(name));
        }
        if written % 2 == 1 {
            output.write_all(b"\n")?;
        }
        names.push(name);
    }
    if found {
        Ok(())
    } else {
        Err(Error::NoZstd(names.join(", ")))
    }
}

/// Writes `data.tar`'s header (from `header`, the zstd member's) and the frames of `member`,
/// decompressed, to `output`, then its size into that header; the count of bytes written. Each
/// frame's decoder reads its frame and no further, so what is left of `member` after one is the
/// next; an input that ends inside a frame fails that frame's decoding.
fn decompress<R: Read>(
    header: &[u8; HEADER],
    member: &mut io::Take<R>,
    output: &mut (impl Write + Seek),
) -> Result<u64, Error> {
    let start = output.stream_position()?;
    let mut plain = *header;
    plain[..16].copy_from_slice(format!("{PLAIN:<16}").as_bytes());
    output.write_all(&plain)?;
    let mut written = 0;
    while member.limit() > 0 {
        let mut decoder = ruzstd::decoding::StreamingDecoder::new(&mut *member)
            .map_err(|e| Error::Zstd(e.to_string()))?;
        // Read and written apart, so that a failed write is named as one and not as zstd's.
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = decoder
                .read(&mut buf)
                .map_err(|e| Error::Zstd(e.to_string()))?;
            if n == 0 {
                break;
            }
            output.write_all(&buf[..n])?;
            written += n as u64;
        }
    }
    let end = output.stream_position()?;
    output.seek(SeekFrom::Start(start + SIZE_AT as u64))?;
    output.write_all(&size_field(written)?)?;
    output.seek(SeekFrom::Start(end))?;
    Ok(written)
}

/// `size` as an ar header's size field: decimal, padded with spaces to its ten bytes.
pub(crate) fn size_field(size: u64) -> Result<[u8; SIZE_DIGITS], Error> {
    let text = format!("{size:<SIZE_DIGITS$}");
    text.as_bytes()
        .try_into()
        .map_err(|_| Error::TooLarge(size))
}

/// Reads into `buf` until it is full or `input` ends; the count read.
fn read_full(input: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        let k = input.read(&mut buf[n..])?;
        if k == 0 {
            break;
        }
        n += k;
    }
    Ok(n)
}

#[cfg(test)]
#[path = "deb_tests.rs"]
mod tests;
