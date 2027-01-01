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
  - tree_shared.mojo : `SharedTrees`: one tree store that the threads of a
                       serving node share (the mount provider and the tree
                       core of the mount), each call under its lock.
  - tree_mount.mojo  : what the store answers the mount: `MountPlace` (where
                       a path under the mount is) and `MountTree` (a
                       placement's tree, an image or a `FlatTree`), with
                       `MountError` and the Rust release's words.
  - gc_legacy_args.mojo : the arguments of `tierstore gc legacy` as clap
                       parses them, and the two help pages.
  - gc_legacy_lock.mojo : `CacheLock` and `try_take`, the lock file
                       `<cache>/.lock` that `gc legacy --apply` holds.
  - gc_legacy.mojo   : `gc_main` and `gc_main_with`, the verb `tierstore gc
                       legacy --config <file> [--apply]`, with its seams
                       (`GcOut`, `Nicer`).
  - tree_store_testing.mojo : scratch directories, fake `SpanCheck`s and
                       small trees for the tree store's tests.

The write-behind outbox (docs/design/ack-levels.md), driven by one owner:
  - outbox_seq.mojo  : `OutboxSeq`, the sequence number of a record, and
                       `OrderGroup`, the name of an order group.
  - outbox_format.mojo, outbox_floor.mojo : the bytes of a lane file's
                       records and of the floor file (docs/stored-formats.md,
                       "Outbox lane file" and "Outbox floor file").
  - lane_files.mojo  : the `LaneFiles` trait and `DirLaneFiles`, the lane
                       files of a directory; `lane_fake_fs.mojo` holds
                       `MemLaneFs`, the same files in memory that can crash.
  - lane_error.mojo, outbox_record.mojo, lane_core.mojo, group_commit.mojo,
    record_writer.mojo, body_reader.mojo, outbox_lanes.mojo : `Lanes`, the
                       lanes a writer takes one at a time (`open_lanes`,
                       `RecordWriter`, `BodyReader`), committed in rounds of
                       syncs (`GroupCommit`).
  - outbox_replay.mojo : `replay_lanes`, the records a start finds.
  - lane_bytes.mojo, lane_testing.mojo : byte helpers and what the lanes'
                       tests share.
  - outbox_index.mojo, outbox_index_types.mojo, outbox_index_lanes.mojo,
    outbox_index_error.mojo : `OutboxIndex`, the records that have not
                       passed, by sequence number, key and lane, with the
                       fence and the lanes to free or compact;
                       `outbox_index_testing.mojo` serves its tests.
  - copier_*.mojo, outbox_copier.mojo : `Copier`, the sans-IO copier: it
                       asks its owner for calls (`CopyCall`) and takes their
                       answers (`CopyAnswer`), with its retries on a clock;
                       `copier_testing.mojo` and
                       `copier_testing_upstream.mojo` serve its tests.
  - ack_levels.mojo  : `AckLevel` and the header `x-tierstore-ack`: the level
                       a write asks for and the level its answer names.
  - write_behind_route.mojo : `route_of`, where a `PUT` or `DELETE` goes:
                       behind under an open prefix, or through (a prefix no
                       node owns is refused for write-behind).

Every error raised by this package starts with `SidecarError:` (the
sidecar), `EntryError:` (the entries of `packs-v2/` and their journal),
`FormatError:` (the bytes of a journal or a snapshot), `BootIdError:`,
`MemFs:` (the file system of the crash tests), `LockError:` (the evictor
lock), `EvictError:`, `AdmissionError:`, `ObjIndexError:`,
`SavedIndexError:`, `HashLaneError:`, `TreeFilesError:`,
`PlacementFileError:`, `TreeStoreError:`, `LaneError:` (the outbox's
lanes), `CopierError:` or `AckError:`; the verb `gc legacy` prints
`tierstore gc legacy: <why>`; `LocationError`, `Corrupt`,
`MountError`, and the outbox's `OutboxIndexError`, `FloorError`,
`LaneIoError` (raised by a `LaneFiles`; the lanes raise it on as a
`LaneError:`), `CopierCommitError`, `CopierDropError` and `CopyError`
(written `NAME("text")`) carry the Rust release's words. The public API
takes and returns owned values (`String`, the integers, the structs) and
borrowed spans of bytes; no raw pointers. These values are shared on
purpose, as `ArcPointer` held in a private field: an open entry of
`OpenEntries` (between the set, its readers and the evictor), the account of
an `Admission` (between it and its live reservations), the state of the
outbox's `Lanes` (between them, their `RecordWriter`s and `BodyReader`s), and
in the test doubles the files of a `MemLaneFs` and the objects of a
`CopierStore` (between copies of the double).
"""

from .ack_levels import (
    ACK_HEADER,
    AckCache,
    AckLevel,
    AckPolicy,
    AckRefusal,
    AckRequest,
    ack_level_of,
    ack_set_for,
    asked_level,
    is_object_write,
    stamped_level,
)
from .admission import ADMIT_PERMILLE, Admission, CacheDevice, Reservation, Statvfs
from .body_reader import BodyReader
from .boot_id import BootId, same_boot
from .cell_set import CellRun, CellSet, runs_of
from .cells import CELL_BYTES, CellByte, CellState, DURABLE_BIT, Transition, cell_count
from .copier_actions import (
    ANSWER_BODY_FAILED,
    ANSWER_COMPARED,
    ANSWER_COMPARE_FAILED,
    ANSWER_DELETE_FAILED,
    ANSWER_DELETE_MADE,
    ANSWER_HEAD_FAILED,
    ANSWER_HEAD_FOUND,
    ANSWER_NOTICED,
    ANSWER_PUT_FAILED,
    ANSWER_PUT_MADE,
    CALL_DELETE,
    CALL_DELETE_IF_MATCH,
    CALL_HEAD,
    CALL_NOTICE,
    CALL_PUT,
    CALL_READ_COMPARE,
    COND_ABSENT,
    COND_NONE,
    COND_TAG,
    CopyAnswer,
    CopyCall,
    CopyHeadMeta,
)
from .copier_check import BodyCheck, CompareCheck
from .copier_copy import AttemptEnd, COPIER_ROUNDS, CopyAttempt, copier_refused_or_retried
from .copier_error import (
    COPY_ERR_ALREADY_EXISTS,
    COPY_ERR_BAD_DIGEST,
    COPY_ERR_CONFLICT,
    COPY_ERR_DENIED,
    COPY_ERR_FULL,
    COPY_ERR_INVALID_KEY,
    COPY_ERR_INVALID_PART,
    COPY_ERR_INVALID_SEGMENT,
    COPY_ERR_KINDS,
    COPY_ERR_NOT_FOUND,
    COPY_ERR_OTHER,
    COPY_ERR_PRECONDITION_FAILED,
    COPY_ERR_RESERVED,
    COPY_ERR_SLOW_DOWN,
    COPY_ERR_TOO_LARGE,
    COPY_ERR_UNAVAILABLE,
    COPY_ERR_UNSUPPORTED,
    CopyError,
)
from .copier_failure import CopyFailure
from .copier_index import CopyDue, CopyDueHeap, CopyRun
from .copier_queue import CopyQueue, copier_retry_delay_ms
from .copier_values import (
    BarrierHold,
    BarrierScope,
    BarrierWaits,
    COPY_FAILURES,
    CopierCommitError,
    CopierConfig,
    CopierCounts,
    CopierDropError,
    CopyAction,
    CopyRecord,
    CopyWriteMode,
    KeptRecord,
    KeptWhy,
    Passed,
    PassedRecord,
    PutRecord,
)
from .entry_files import EntryFile, EntryFiles
from .entry_journal import EntryJournal, FOLD_EVERY
from .entry_store import EntryStore
from .evictor import EvictConfig, EvictFailure, EvictReport, Evictor, GRACE_MS, pack_less
from .evictor_lock import EVICTOR_LOCK, EvictorLock
from .fake_entry import FsEntry
from .fake_fs import Crash, Keep, MemFs, Op
from .gc_legacy import GcLines, GcOut, Nicer, gc_main, gc_main_with
from .gc_legacy_lock import CacheLock, try_take
from .group_commit import CommitRound, CommitRoundFailure, GroupCommit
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
from .lane_core import LaneConfig, LaneSlot, LeftLane
from .lane_error import BodyFault, LaneError, LaneErrorKind
from .lane_fake_fs import LaneCrash, LaneFsOp, LaneKeep, MemLaneFs
from .lane_files import (
    DirLaneFiles,
    LANE_NAME_DIGITS,
    LANE_NAME_SUFFIX,
    LaneFiles,
    LaneIoError,
    LaneIoKind,
    LaneName,
)
from .obj_index import MOST_CACHE_OBJECTS, ObjEntry, ObjIndex, ObjPass, PassNeed
from .open_entries import EntryInfo, OpenEntries
from .outbox_copier import Copier
from .outbox_floor import FloorError, LANE_FLOOR_V1_BYTES, LANE_FLOOR_VERSION, decode_floor, encode_floor
from .outbox_format import (
    BehindLevel,
    HeaderDecoded,
    LANE_CHUNK_BYTES,
    LANE_FRAME_BYTES,
    LANE_HEADER_PREFIX_BYTES,
    LANE_MAX_HEADER_BYTES,
    LANE_MAX_NAME_BYTES,
    LANE_MAX_TRAILER_BYTES,
    LANE_TRAILER_PREFIX_BYTES,
    LANE_TRAILER_V1_BYTES,
    OUTBOX_VERSION,
    OutboxKind,
    OutboxWriteMode,
    RecordHeader,
    RecordOutcome,
    RecordTrailer,
    TrailerRead,
    chunk_frame,
    decode_frame,
    decode_header,
    decode_trailer,
    record_magic,
    trailer_magic,
)
from .outbox_index import COMPACT_LIVE_DIVISOR, IndexCompaction, IndexSlot, OutboxIndex
from .outbox_index_error import OutboxIndexError
from .outbox_index_lanes import (
    IndexKeyed,
    IndexLane,
    IndexLaned,
    IndexSeqs,
    index_keyed_bound,
    index_laned_bound,
    index_lower_bound,
)
from .outbox_index_types import (
    IndexKind,
    IndexListed,
    IndexLocation,
    IndexLookup,
    IndexPlaced,
    IndexRecord,
    IndexRecordView,
    IndexState,
    LaneId,
)
from .outbox_lanes import Lanes, OpenedLanes, open_lanes
from .outbox_record import RecordAt, StoredRecord
from .outbox_replay import LaneReplay, ReplayCut, ReplayKept, ReplayedRecord, check_record, replay_lanes
from .outbox_seq import OrderGroup, OutboxSeq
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
from .record_writer import RecordEnded, RecordWriter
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
from .tree_shared import SharedTrees
from .tree_store import Created, PlacementInfo, TreeStore, TreeStoreError
from .write_behind_route import (
    AckNode,
    ClaimGate,
    OpenPrefix,
    OrderedPolicy,
    OutboxRouting,
    RouteGoes,
    WriteBehind,
    WriteRoute,
    barrier_of,
    behind_of,
    claimable_prefix,
    copy_group,
    group_of,
    group_under,
    named_group,
    open_prefix_for,
    order_group,
    route_of,
)
