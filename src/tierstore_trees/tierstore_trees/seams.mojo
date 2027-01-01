# =============================================================================
# seams.mojo: what a put runs on besides the store: a clock that can wait
# (`Ticks`), random numbers (`Dice`), and where its lines go (`Speaker`).
# Each has the system's and the tests'.
#
#   - `SystemTicks` reads the Unix time in milliseconds and sleeps the thread;
#     `VirtualTicks` is a clock that a wait moves on, and that logs each wait,
#     so tests assert waits as numbers and never time anything. Its `step`,
#     added at each reading, stands for a put that takes long.
#   - `SystemDice` draws 8 bytes of the system's entropy, read little-endian
#     as the Rust release reads them; `CountingDice` counts up from a start.
#   - `SystemSpeaker` writes to stdout and stderr (or two descriptors it is
#     given) as it goes, one write a line; `LinesSpeaker`
#     keeps the lines, shared by its copies, so a test keeps one copy and
#     hands the other to the put.
# =============================================================================

from std.io import RawFileDescriptor
from std.memory import ArcPointer
from std.time import sleep

from clock import now_unix_ms
from crypto import system_entropy


trait Ticks(Deinitable, Movable):
    """The clock of a put."""

    def now_ms(mut self) -> UInt64:
        """Milliseconds since 1970 (UTC)."""
        ...

    def sleep_ms(mut self, ms: UInt64):
        """Waits `ms` milliseconds."""
        ...


trait Dice(Deinitable, Movable):
    """The random numbers of a put: the random part of a lock's name and the
    wait while another's lock counts."""

    def draw(mut self) raises -> UInt64:
        """A random number; raises when the source fails."""
        ...


trait Speaker(Copyable, Deinitable, Movable):
    """Where the lines of the command go."""

    def print_out(mut self, line: String):
        """A line of stdout (without its newline)."""
        ...

    def print_err(mut self, line: String):
        """A line of stderr (without its newline)."""
        ...


struct SystemTicks(Ticks):
    """The system's clock."""

    def __init__(out self):
        pass

    def now_ms(mut self) -> UInt64:
        return UInt64(now_unix_ms())

    def sleep_ms(mut self, ms: UInt64):
        sleep(Float64(ms) / 1000.0)


struct VirtualTicks(Ticks):
    """A clock at `now` that a wait moves on, logging the wait in `sleeps`,
    and that each reading moves on by `step`."""

    var now: UInt64
    var step: UInt64
    var sleeps: List[UInt64]

    def __init__(out self, now: UInt64):
        self.now = now
        self.step = 0
        self.sleeps = List[UInt64]()

    def now_ms(mut self) -> UInt64:
        self.now += self.step
        return self.now

    def sleep_ms(mut self, ms: UInt64):
        self.sleeps.append(ms)
        self.now += ms


struct SystemDice(Dice):
    """The system's entropy."""

    def __init__(out self):
        pass

    def draw(mut self) raises -> UInt64:
        var bytes = List[UInt8](length=8, fill=0)
        system_entropy(Span(bytes))
        return little_endian(Span(bytes))


def little_endian(bytes: Span[UInt8, _]) -> UInt64:
    """The first 8 bytes of `bytes` (at least 8) as a number, the first byte
    the least significant, as the Rust release reads its random bytes."""
    var value = UInt64(0)
    for i in range(8):
        value |= UInt64(bytes[i]) << UInt64(8 * i)
    return value


struct CountingDice(Dice):
    """Draws `start`, then `start + 1`, and so on."""

    var next: UInt64

    def __init__(out self, start: UInt64):
        self.next = start

    def draw(mut self) raises -> UInt64:
        var value = self.next
        self.next += 1
        return value


struct SystemSpeaker(Speaker):
    """Writes each line as it comes, with its newline in one write, to the
    process's stdout and stderr, or to the two descriptors it is given."""

    var stdout: RawFileDescriptor
    var stderr: RawFileDescriptor

    def __init__(out self):
        self.stdout = RawFileDescriptor(1)
        self.stderr = RawFileDescriptor(2)

    def __init__(out self, stdout: RawFileDescriptor, stderr: RawFileDescriptor):
        self.stdout = stdout
        self.stderr = stderr

    def print_out(mut self, line: String):
        self.stdout.write_string(String(line, "\n"))

    def print_err(mut self, line: String):
        self.stderr.write_string(String(line, "\n"))


struct _Lines(Movable):
    var out: List[String]
    var err: List[String]

    def __init__(out self):
        self.out = List[String]()
        self.err = List[String]()


struct LinesSpeaker(Speaker):
    """Keeps the lines; every copy keeps them in the same place."""

    var _lines: ArcPointer[_Lines]

    def __init__(out self):
        self._lines = ArcPointer(_Lines())

    def __init__(out self, *, copy: Self):
        self._lines = copy._lines

    def print_out(mut self, line: String):
        self._lines[].out.append(line)

    def print_err(mut self, line: String):
        self._lines[].err.append(line)

    def out_lines(self) -> List[String]:
        """The lines of stdout so far."""
        return self._lines[].out.copy()

    def err_lines(self) -> List[String]:
        """The lines of stderr so far."""
        return self._lines[].err.copy()
