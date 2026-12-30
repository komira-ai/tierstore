# =============================================================================
# outbox_seq.mojo: `OutboxSeq`, the sequence number of an outbox record (the
# order records were committed in, from 1), and `OrderGroup`, the name of an
# order group (docs/design/ack-levels.md 5.2), shared by the outbox's index
# and its copier (the Rust release's `tierstore_outbox_index::Seq` and
# `outbox_copier::{Seq, Group}`).
# =============================================================================


struct OutboxSeq(Comparable, Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The sequence number of an outbox record: the order records were
    committed in. Numbers start at 1; `OutboxSeq.ZERO` is before every
    record."""

    var value: UInt64

    comptime ZERO = OutboxSeq(UInt64(0))
    """Before every record: the watermark of a copier that passed nothing."""

    def __init__(out self, value: UInt64):
        self.value = value

    def next(self) -> OutboxSeq:
        """The number after this one."""
        return OutboxSeq(self.value + 1)

    def __eq__(self, other: OutboxSeq) -> Bool:
        return self.value == other.value

    def __ne__(self, other: OutboxSeq) -> Bool:
        return self.value != other.value

    def __lt__(self, other: OutboxSeq) -> Bool:
        return self.value < other.value

    def __le__(self, other: OutboxSeq) -> Bool:
        return self.value <= other.value

    def __gt__(self, other: OutboxSeq) -> Bool:
        return self.value > other.value

    def __ge__(self, other: OutboxSeq) -> Bool:
        return self.value >= other.value

    def write_to[W: Writer](self, mut writer: W):
        """`Seq(<n>)`, as the Rust release's `Debug` writes it."""
        writer.write("Seq(", self.value, ")")


struct OrderGroup(Comparable, Copyable, Equatable, Movable, Writable):
    """The name of an order group (docs/design/ack-levels.md 5.2): a
    policy's own (`prefix:<prefix>`), or the one its `order` key names
    (`order:<name>`). Ordered by its name."""

    var name: String

    def __init__(out self, name: String):
        self.name = name

    def __eq__(self, other: OrderGroup) -> Bool:
        return self.name == other.name

    def __ne__(self, other: OrderGroup) -> Bool:
        return self.name != other.name

    def __lt__(self, other: OrderGroup) -> Bool:
        return self.name < other.name

    def __le__(self, other: OrderGroup) -> Bool:
        return self.name <= other.name

    def __gt__(self, other: OrderGroup) -> Bool:
        return self.name > other.name

    def __ge__(self, other: OrderGroup) -> Bool:
        return self.name >= other.name

    def write_to[W: Writer](self, mut writer: W):
        """The group's name."""
        writer.write(self.name)
