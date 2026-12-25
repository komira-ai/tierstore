"""`tierstore_cache`: the local cache of the Mojo tierstore.

Modules:
  - sidecar.mojo     : `Sidecar` and `Origin`, the sidecar of an entry of the
                       cache's `obj/` directory; `parse_sidecar` reads its
                       bytes and `Sidecar.to_json` writes them, as the Rust
                       release reads and writes them (docs/stored-formats.md,
                       "Cache sidecar").
  - pack_id.mojo     : `PackId` and `PackRoot`, what names an entry of the
                       cache's `packs-v2/` directory, and `HolderId`.
  - pack_layout.mojo : where an entry's files are
                       (`<cache>/packs-v2/<aa>/<bb>/<hash>.pack`, `.jnl`,
                       `.meta`): `entry_file_hash`, `entry_paths` and
                       `EntryPaths` (docs/stored-formats.md, "Cache entry").
  - cells.mojo       : the 1 MiB cells of a pack and `CellState`.
  - pack_entry.mojo  : `PackEntry`, one pack's cells in its locked, sparse
                       data file: claim, publish, read, holds, remove.
  - entry_store.mojo : `EntryStore`, the entries of one cache directory.
  - cell_set.mojo    : `CellSet` and `CellRun`, the cells of one pack, and
                       `runs_of`.
  - boot_id.mojo     : `BootId`, which kernel boot wrote a file, and
                       `same_boot`.
  - journal_format.mojo : the bytes of an entry's journal (`.jnl`) and
                       snapshot (`.meta`), as the Rust release writes them.
  - entry_files.mojo : `EntryFile` and the `EntryFiles` trait, the file
                       operations whose order the journal decides.
  - journal_replay.mojo : what an open restores (`Recovery`, `Trust`,
                       `DiscardReason`), the reports of a commit and a
                       punch, and the `CellStates` trait.
  - entry_journal.mojo : `EntryJournal`, the journal and snapshot of one
                       entry: commit, punch, fold, replay.
  - fake_fs.mojo     : `MemFs`, an entry's files in memory that can crash
                       (`Crash`, `Keep`, `Op`), for the crash tests.
  - fake_entry.mojo  : `FsEntry`, an entry over a `MemFs`, journaled.

Every error raised by this package starts with `SidecarError:` (the
sidecar), `EntryError:` (the entries of `packs-v2/` and their journal),
`FormatError:` (the bytes of a journal or a snapshot), `BootIdError:` or
`MemFs:` (the file system of the crash tests). The public API takes
and returns owned values only (`String`, the integers, the structs) and
borrowed spans of bytes; no pointers.
"""

from .boot_id import BootId, same_boot
from .cell_set import CellRun, CellSet, runs_of
from .cells import CELL_BYTES, CellByte, CellState, DURABLE_BIT, Transition, cell_count
from .entry_files import EntryFile, EntryFiles
from .entry_journal import EntryJournal, FOLD_EVERY
from .entry_store import EntryStore
from .fake_entry import FsEntry
from .fake_fs import Crash, Keep, MemFs, Op
from .journal_format import (
    FLAG_BOOT_KNOWN,
    FORMAT_VERSION,
    HEADER_LEN,
    JOURNAL_MAGIC,
    JournalHeader,
    JournalImage,
    RECORD_LEN,
    Record,
    RecordKind,
    SNAPSHOT_FIXED_LEN,
    SNAPSHOT_MAGIC,
    Slot,
    Snapshot,
    decode_record,
    journal_cells,
)
from .journal_replay import CellStates, CommitReport, DiscardReason, PunchReport, Recovery, Settle, Trust
from .pack_entry import PackEntry
from .pack_id import HolderId, PackId, PackRoot
from .pack_layout import (
    DATA_SUFFIX,
    EntryPaths,
    JOURNAL_SUFFIX,
    PACKS_DIR,
    SNAPSHOT_SUFFIX,
    SNAPSHOT_TEMP_SUFFIX,
    entry_file_hash,
    entry_paths,
)
from .sidecar import Origin, Sidecar, parse_sidecar
