# =============================================================================
# tierstore_fetch: the fetch engine of the Mojo tierstore
# (docs/design/mojo-tierstore.md, section 2.3, step T10), a port of
# crates/tierstore-fetch and of the types of crates/tierstore-fetch-api.
#
# The engine fills a node's cache entries from the upstream: one fill per
# pack (single flight), cells claimed before they are fetched, parts queued
# by class with deficit round robin across clients, parts sized from the
# budget's `P` with a ramp, hedges of demand parts, retries on another copy,
# the generation pinned by LOCATE, the lost path, a bound on the bytes
# handed to publish, and a bound on the cells wanted. It does no I/O: it
# hands its caller actions and takes their results back as events, and
# reads time from an injected clock.
#
# Modules:
#   ids.mojo       Class, ClientId, Rank, NodeId, ByteRange, Id16
#                  (Generation, DriveId).
#   upstream.mojo  devices, sources and locations of an object, what LOCATE
#                  answers, drive signals, upstream errors, a part's
#                  request, a pack's digests and spec, a wait's outcome.
#   budget.mojo    the Budget trait and what it is asked and told.
#   entry.mojo     the Entry trait: a pack's entry as the engine sees it.
#   config.mojo    EngineConfig, the engine's settings.
#   plan.mojo      the part plan of a fill.
#   queue.mojo     the queue of one class.
#   route.mojo     which copy serves a part, a retry or a hedge.
#   baseline.mojo  the latency baselines of the timeouts.
#   gate.mojo      a class-ordered bound: the dirty-byte cap, the buffer
#                  slots.
#   wants.mojo     the bound on the cells wanted at once.
#   stats.mojo     the engine's counters.
#   action.mojo    what the engine asks its caller to do; a wait's ticket.
#   fill.mojo, resolve.mojo, op.mojo, attempt.mojo, settle.mojo,
#   engine_state.mojo, engine_waits.mojo, engine_pump.mojo,
#   engine.mojo    the engine (FetchEngine).
#   testing_budget.mojo, testing_entry.mojo, testing_upstream.mojo,
#   testing_rig.mojo,
#   testing.mojo   the doubles and the driver the tests run the engine with.
# =============================================================================

from .action import (
    ACTION_CANCEL,
    ACTION_GET,
    ACTION_LOCATE,
    ACTION_OPEN,
    ACTION_PUBLISH,
    ACTION_RECHECK,
    ACTION_REPORT,
    ACTION_VERIFY,
    Action,
    VERDICT_MATCH,
    VERDICT_MISMATCH,
    WaitId,
)
from .baseline import Baselines, SAMPLES, timeout
from .budget import (
    Budget,
    Charge,
    OBSERVATION_NETWORK,
    OBSERVATION_RESPONSE,
    OUTCOME_BUSY,
    OUTCOME_NOT_LOAD,
    OUTCOME_SERVED,
    OUTCOME_TRANSPORT,
    Observation,
    Permit,
)
from .config import (
    BUFFER_HEADROOM_BYTES,
    DEFAULT_CEILING_BYTES,
    DIRTY_CAP_MAX_BYTES,
    EngineConfig,
    buffer_bytes_for,
    dirty_cap_for,
)
from .engine import FetchEngine, JobReader
from .entry import (
    Entry,
    FILL_HOLDER,
    SETTLE_EXPIRE_BAD,
    SETTLE_RECHECK_FAILED,
    SETTLE_RECHECK_OK,
)
from .gate import Gate, Level
from .ids import ByteRange, Class, ClientId, DriveId, Generation, Id16, NodeId, Rank
from .plan import Piece, PlanInput, cell_count, piece_of, plan, size_class
from .queue import ClassQueue, ItemRef, Queued
from .route import (
    DeviceBook,
    DeviceInfo,
    alternative,
    covers,
    first_choice,
    hedge_target,
    tier,
)
from .stats import (
    GET_DEMAND_SUB,
    GET_GRID_PART,
    GET_HEDGE,
    GET_KINDS,
    GET_RETRY,
    Stats,
    TIMER_BACKOFF,
    TIMER_BAD_CELL,
    TIMER_EVICT_POLL,
    TIMER_FIRST_BYTE,
    TIMER_HEDGE,
    TIMER_KINDS,
    TIMER_LOCATE,
    TIMER_LOST_TTL,
    TIMER_STALL,
)
from .upstream import (
    DEVICE_DRIVE,
    DEVICE_HOT,
    DRIVE_DOWN,
    DRIVE_DRAIN,
    DRIVE_FAILED,
    DRIVE_INDEXING,
    DRIVE_OUT,
    DRIVE_STALLED,
    DRIVE_SUSPECT,
    DRIVE_UP,
    DeviceRef,
    Digest,
    DriveSignals,
    GetRequest,
    LOCATED_DEFINITIVE_MISS,
    LOCATED_FOUND,
    LOCATED_NOT_DEFINITIVE,
    Located,
    Location,
    NOT_DEFINITIVE_INDEXING,
    NOT_DEFINITIVE_TOO_FEW_ANSWERS,
    PackDigests,
    PackSpec,
    REPORT_BITROT,
    SOURCE_COLD,
    SOURCE_DEGRADED,
    SOURCE_HOT,
    SOURCE_HOT_CLEAN,
    Source,
    UPSTREAM_CORRUPT,
    UPSTREAM_NOT_FOUND,
    UPSTREAM_PRECONDITION_FAILED,
    UPSTREAM_TRANSPORT,
    UPSTREAM_UNAVAILABLE,
    UpstreamError,
    WAIT_EIO,
    WAIT_LOST,
    WAIT_READY,
    WaitOutcome,
    is_load_signal,
)
from .wants import MOST_WANTS, WantBook

# The doubles the tests run the engine with (their helpers, such as the
# sources and patterns of the tests, stay in their modules).
from .testing_budget import TestBudget
from .testing_entry import MemEntry, MemEntryStore, PublishGate
from .testing_upstream import TestGate, TestUpstream
