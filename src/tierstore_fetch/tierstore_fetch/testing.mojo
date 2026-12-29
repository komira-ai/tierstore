# =============================================================================
# testing.mojo: what the engine's tests import, in one place.
#
# A port of crates/tierstore-fetch/tests/support (mod.rs, gated.rs) and of
# the fakes of crates/tierstore-fetch-api/src/fake that the tests use. The
# doubles live in:
#
#   testing_budget.mojo    TestBudget, the test packs (Pack, pattern) and the
#                          copies of the tests' locations (hot, cold, ...).
#   testing_entry.mojo     MemEntry, MemEntryStore and PublishGate.
#   testing_upstream.mojo  TestUpstream, its scripts, send steps and gates.
#   testing_rig.mojo       Rig: the engine on the doubles, and its loop.
#
# A test writes `from tierstore_fetch.testing import Rig, Pack, hot, ...`.
# =============================================================================

from .testing_budget import (
    MIB,
    Pack,
    Response,
    TestBudget,
    cold,
    degraded,
    digests_of,
    drive,
    generation,
    hot,
    hot_clean,
    hot_dev,
    location,
    networks_of,
    pattern,
    responses_of,
    same_charge,
    same_digest,
)
from .testing_entry import MemEntry, MemEntryStore, PublishGate, Publishes, Started
from .testing_rig import Rig, TestEngine, all_cells, disjoint, sorted_ranges, total_len
from .testing_upstream import (
    LocateAnswer,
    LocatedAs,
    Part,
    Reported,
    SCRIPT_CORRUPT,
    SCRIPT_FAIL,
    SCRIPT_GATED,
    SCRIPT_HANG,
    SCRIPT_NO_ANSWER,
    SCRIPT_SERVE,
    SCRIPT_STALL_AFTER,
    SCRIPT_TRUNCATE,
    SEND_HOLD,
    SEND_OUT,
    SEND_WAITING,
    Script,
    SendStep,
    TestGate,
    TestUpstream,
)
