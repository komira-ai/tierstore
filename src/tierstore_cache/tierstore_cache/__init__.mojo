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
  - open_entries.mojo : `OpenEntries` and `EntryInfo`, the open entries of
                       a cache directory, shared with their readers.
  - evictor_lock.mojo : `EvictorLock`, the `packs-v2/.lock` that makes one
                       process the evictor of a cache directory.
  - evictor.mojo     : `Evictor`, `EvictConfig`, `EvictReport`: whole unheld
                       entries removed least recently used first, after the
                       grace window; a held entry is never removed.
  - admission.mojo   : `Admission`, `Reservation`, the `CacheDevice` trait
                       and `Statvfs`: a job's bytes reserved within 900
                       thousandths of the budget and what the device can give.
  - obj_index.mojo   : `ObjIndex` and `ObjEntry`, the objects of `obj/` in
                       the order of use, within a byte and a count budget.
  - saved_index.mojo : the saved index `index` of `obj/`, read and loaded
                       as the Rust release writes it.
  - hash_plan.mojo   : `hash_threads`, how many hash threads a node runs
                       for its cache write ceiling, and
                       `measure_core_sha_rate`.
  - hash_lane.mojo   : `HashLane`, the fixed lane of hash threads on
                       async_rt's I/O lane that judges each 1 MiB cell
                       against its SHA-256, at most `QUEUE_CELLS` held.
  - tree_location.mojo : `Location`, `PlacementId` and the table that finds
                       the placement a key or a path falls under.
  - tree_files.mojo  : the files of the tree store (`trees/<T>/records`,
                       `sources`, `image`, `ready`, `placements/<id>`), as the
                       Rust release writes and reads them.
  - tree_state.mojo  : `TreesConfig`, `SpanCheck`, `Dropped` and what the
                       tree store holds in memory.
  - tree_start.mojo  : reading the tree store's directory back at a start.
  - tree_store.mojo  : `TreeStore`: create a tree and its placement, read
                       them back, locate a key or a path.
  - tree_mount.mojo  : what the store answers the mount: `MountPlace` (where
                       a path under the mount is) and `MountTree` (a
                       placement's tree, an image or a `FlatTree`), with
                       `MountError` and the Rust release's words.
  - tree_store_testing.mojo : scratch directories, fake `SpanCheck`s and
                       small trees for the tree store's tests.

Every error raised by this package starts with `SidecarError:` (the
sidecar), `EntryError:` (the entries of `packs-v2/` and their journal),
`FormatError:` (the bytes of a journal or a snapshot), `BootIdError:`,
`MemFs:` (the file system of the crash tests), `LockError:` (the evictor
lock), `EvictError:`, `AdmissionError:`, `ObjIndexError:`,
`SavedIndexError:`, `HashLaneError:`, `TreeFilesError:`,
`PlacementFileError:` or `TreeStoreError:`; `LocationError`, `Corrupt` and
`MountError` carry the Rust release's words. The public API takes
and returns owned values (`String`, the integers, the structs) and borrowed
spans of bytes; no raw pointers. Two values are shared on purpose, as
`ArcPointer`: an open entry of `OpenEntries` (between the set, its readers
and the evictor) and the account of an `Admission` (between it and its live
reservations).
"""

from .admission import ADMIT_PERMILLE, Admission, CacheDevice, Reservation, Statvfs
from .boot_id import BootId, same_boot
from .cell_set import CellRun, CellSet, runs_of
from .cells import CELL_BYTES, CellByte, CellState, DURABLE_BIT, Transition, cell_count
from .entry_files import EntryFile, EntryFiles
from .entry_journal import EntryJournal, FOLD_EVERY
from .entry_store import EntryStore
from .evictor import EvictConfig, EvictFailure, EvictReport, Evictor, GRACE_MS, pack_less
from .evictor_lock import EVICTOR_LOCK, EvictorLock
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
from .obj_index import MOST_CACHE_OBJECTS, ObjEntry, ObjIndex, ObjPass, PassNeed
from .open_entries import EntryInfo, OpenEntries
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
from .saved_index import (
    DirStamp,
    INDEX_FORMAT,
    INDEX_VERSION,
    SAVED_INDEX,
    SavedIndex,
    decode_saved_index,
    index_of,
    load_held,
    read_saved_index,
    stage_stamp,
)
from .sidecar import Origin, Sidecar, parse_sidecar
from .hash_lane import (
    ByPriority,
    CellHasher,
    CellJob,
    HashLane,
    HashSubmission,
    HashTicket,
    HashedCell,
    LaneStats,
    PARKING_BACKEND,
    Sha256Cells,
    Verdict,
    VerifyPriority,
    start_measured_lane,
)
from .hash_plan import (
    BytesPerSec,
    DEFAULT_TARGET_RATE,
    QUEUE_CELLS,
    RECHECK_CELLS,
    hash_threads,
    measure_core_sha_rate,
)
from .tree_files import (
    Corrupt,
    image_path,
    PlacementFile,
    Sources,
    decode_placement,
    encode_placement,
    encode_records,
    parse_records,
    sources_of,
)
from .tree_location import Located, Location, LocationError, PlacementId
from .tree_mount import FlatEntry, FlatKind, FlatTree, MAX_FLAT_ENTRIES, MountError, MountErrorKind, MountPlace, MountTree
from .tree_state import Dropped, SpanCheck, TreesConfig
from .tree_store import Created, PlacementInfo, TreeStore, TreeStoreError
