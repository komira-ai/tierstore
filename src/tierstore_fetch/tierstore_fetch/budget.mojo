# =============================================================================
# budget.mojo: the flow control a part asks before it is sent.
#
# A port of crates/tierstore-fetch-api/src/budget.rs. A part takes a permit
# (`Charge`: its class, how many parts it counts as, the devices it loads)
# before its GET, and gives it back when the part ends; what each response
# showed is told to the budget (`Observation`), and the budget names the
# part size of a pack. The Rust `acquire` waits, each asker on its own; here
# it never waits: it gives a permit or none, and the engine keeps its askers
# in order (first come, first) and asks again for each of them, in that
# order, until it is given one; an asker keeps its number (`asker`) until
# then. Which asker goes first is the budget's choice, as it is in Rust.
# =============================================================================

from .ids import Class, NodeId
from .upstream import DeviceRef, DriveSignals


@fieldwise_init
struct Charge(Copyable, Movable):
    """What a part asks of the budget: its class, the parts it counts as
    (one, or one per source drive of a degraded read), the devices it loads
    and their node."""

    var class_: Class
    var parts: UInt32
    var devices: List[DeviceRef]
    var node: Optional[NodeId]


@fieldwise_init
struct Permit(Copyable, ImplicitlyCopyable, Movable):
    """A permit the budget gave: given back with `Budget.release` when its
    part ends. `id` is the budget's own number for it, `count` what it
    holds."""

    var id: UInt64
    var count: UInt32


comptime OUTCOME_SERVED = UInt8(0)
"""The part was served."""
comptime OUTCOME_BUSY = UInt8(1)
"""The device answered `503`: a load signal."""
comptime OUTCOME_NOT_LOAD = UInt8(2)
"""A failure that says nothing of the load."""
comptime OUTCOME_TRANSPORT = UInt8(3)
"""No answer in time, or the transport failed."""

comptime OBSERVATION_RESPONSE = UInt8(0)
"""A response of a device (or none in time)."""
comptime OBSERVATION_NETWORK = UInt8(1)
"""The network time of a finished part."""


struct Observation(Copyable, Movable):
    """What one part showed the budget: a response (`OBSERVATION_RESPONSE`:
    `device`, `size_class`, `first_byte_ms`, `signals`, `outcome`), or the
    network time of a finished part (`OBSERVATION_NETWORK`: `node`,
    `ms_per_mib`)."""

    var kind: UInt8
    var device: DeviceRef
    var size_class: UInt8
    var first_byte_ms: Optional[UInt32]
    var signals: DriveSignals
    var outcome: UInt8
    var node: Optional[NodeId]
    var ms_per_mib: UInt32

    def __init__(
        out self,
        kind: UInt8,
        device: DeviceRef,
        size_class: UInt8,
        first_byte_ms: Optional[UInt32],
        signals: DriveSignals,
        outcome: UInt8,
        node: Optional[NodeId],
        ms_per_mib: UInt32,
    ):
        self.kind = kind
        self.device = device
        self.size_class = size_class
        self.first_byte_ms = first_byte_ms
        self.signals = signals
        self.outcome = outcome
        self.node = node
        self.ms_per_mib = ms_per_mib

    @staticmethod
    def response(
        device: DeviceRef,
        size_class: UInt8,
        first_byte_ms: Optional[UInt32],
        signals: DriveSignals,
        outcome: UInt8,
    ) -> Observation:
        """A response of `device` (`first_byte_ms` none when no byte came)."""
        return Observation(
            OBSERVATION_RESPONSE, device, size_class, first_byte_ms, signals, outcome, Optional[NodeId](), 0
        )

    @staticmethod
    def network(node: Optional[NodeId], ms_per_mib: UInt32) -> Observation:
        """The network time per MiB of a part served from `node`."""
        return Observation(
            OBSERVATION_NETWORK,
            DeviceRef.hot(0),
            0,
            Optional[UInt32](),
            DriveSignals.none(),
            OUTCOME_SERVED,
            node,
            ms_per_mib,
        )


trait Budget(Movable, Deinitable):
    """The flow control of a node's fetches (crates/tierstore-budget is the
    Rust one; tests use their own)."""

    def acquire(mut self, asker: UInt64, charge: Charge) -> Optional[Permit]:
        """A permit for a part of `charge`, or none when there is no room
        now. Never waits. `asker` is the engine's number for the request,
        the same each time it asks again."""
        ...

    def release(mut self, permit: Permit):
        """Gives back `permit`."""
        ...

    def observe(mut self, observation: Observation):
        """Takes in what a part showed."""
        ...

    def part_size(self, pack_size: UInt64) -> UInt64:
        """The part size of a pack of `pack_size` bytes (`UInt64.MAX`: the
        largest, the quantum of the class queues)."""
        ...
