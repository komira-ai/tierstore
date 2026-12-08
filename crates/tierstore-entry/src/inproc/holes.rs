//! The holes of an entry's data file, the cells they fall in, and the order an entry's files are
//! unlinked in.
//!
//! A cell the journal state says is `present` over a hole reads as zeros. An open looks for the
//! holes of the data file once (`SEEK_HOLE` and `SEEK_DATA`: two calls per hole, and one more
//! when there is none) and brings each such cell back `recheck`, re-hashed before it is served.
//! The evictor's punches are the holes a healthy entry has, under cells the journal names
//! `absent`.

use std::fs::File;
use std::io;
use std::ops::Range;

use rustix::fs::{SeekFrom, seek};
use tierstore_fetch_api::page::CELL_SHIFT;
use tierstore_journal::FileKind;

/// The order a removal unlinks an entry's files in: the journal state first and the data file
/// last, so a removal cut short (a failed unlink, a crash) never leaves a journal or a snapshot
/// beside a missing data file, whose next one an open would make at the pack's size, a hole.
pub(super) const REMOVAL_ORDER: [FileKind; 4] = [
    FileKind::SnapshotTemp,
    FileKind::Snapshot,
    FileKind::Journal,
    FileKind::Data,
];

/// The ranges of the first `len` bytes of `file` that are holes. The file is at least `len`
/// bytes long (an open sizes it first). Moves the file's offset, which no read or write of an
/// entry uses (they are `pread` and `pwrite`).
pub(super) fn holes(file: &File, len: u64) -> io::Result<Vec<Range<u64>>> {
    let mut holes = Vec::new();
    let mut at = 0;
    while at < len {
        let hole = seek(file, SeekFrom::Hole(at)).map_err(io::Error::from)?;
        if hole >= len {
            break;
        }
        // No data after the hole (`ENXIO`), or no answer: the hole runs to the end of the file,
        // which at worst rechecks cells whose bytes are there.
        let data = seek(file, SeekFrom::Data(hole)).map_or(len, |d| d.min(len));
        holes.push(hole..data);
        at = data;
    }
    Ok(holes)
}

/// The cells that `holes` (non-empty byte ranges) fall in, in order, each once.
pub(super) fn cells_in(holes: &[Range<u64>]) -> Vec<u32> {
    let mut cells: Vec<u32> = Vec::new();
    for hole in holes {
        let first = hole.start >> CELL_SHIFT;
        let last = (hole.end - 1) >> CELL_SHIFT;
        // A pack has at most u32::MAX cells (`StatePageLayout::for_pack`).
        for c in first..=last {
            let c = c as u32;
            if cells.last() != Some(&c) {
                cells.push(c);
            }
        }
    }
    cells
}

#[cfg(test)]
mod tests {
    use super::cells_in;

    const MIB: u64 = 1 << 20;

    /// Asserts which cells a hole falls in: one block inside a cell, a hole across a cell's
    /// edge, and two holes in one cell, which names it once.
    #[test]
    fn a_hole_names_every_cell_it_touches_once() {
        let inside = MIB + 4096..MIB + 8192;
        assert_eq!(cells_in(std::slice::from_ref(&inside)), vec![1]);
        let across = MIB - 1..MIB + 1;
        assert_eq!(cells_in(std::slice::from_ref(&across)), vec![0, 1]);
        assert_eq!(
            cells_in(&[0..4096, 8192..12288, 3 * MIB..3 * MIB + 1]),
            vec![0, 3]
        );
        assert_eq!(cells_in(&[]), Vec::<u32>::new());
    }
}
