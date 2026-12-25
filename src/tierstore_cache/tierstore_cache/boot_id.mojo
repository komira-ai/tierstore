# =============================================================================
# boot_id.mojo: which kernel boot wrote a snapshot or a journal (the Rust
# release's `BootId`, crates/tierstore-journal/src/boot.rs).
#
# A process crash keeps the kernel and its page cache, so what the journal
# says was committed is on the device or in the page cache. A power loss or a
# kernel crash may not have kept what a device acknowledged, so after one
# every restored cell is re-hashed. The boot id tells the two apart: the
# snapshot and the journal carry the id of the boot that wrote them, and a
# restart compares it with its own (`same_boot`).
#
# Every error raised here starts with `BootIdError:`. Neither is fatal to the
# cache: a caller that gets one runs with no boot id, which makes every
# restored cell `recheck`.
# =============================================================================

comptime BOOT_ID_BYTES = 16


struct BootId(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The kernel's boot id: the 128-bit UUID of
    `/proc/sys/kernel/random/boot_id`, new at every boot. Held as two
    integers: bytes 0 to 7 and bytes 8 to 15, big-endian."""

    var _high: UInt64
    var _low: UInt64

    # Where Linux publishes the boot id.
    comptime LINUX_PATH = "/proc/sys/kernel/random/boot_id"

    def __init__(out self, *, high: UInt64, low: UInt64):
        self._high = high
        self._low = low

    @staticmethod
    def of(bytes: List[UInt8]) raises -> BootId:
        """The id of its 16 bytes; any other length is refused."""
        if len(bytes) != BOOT_ID_BYTES:
            raise Error(String("BootIdError: a boot id is 16 bytes, ", len(bytes), " given"))
        var high = UInt64(0)
        var low = UInt64(0)
        for i in range(8):
            high = (high << 8) | UInt64(bytes[i])
            low = (low << 8) | UInt64(bytes[8 + i])
        return BootId(high=high, low=low)

    @staticmethod
    def filled(byte: UInt8) -> BootId:
        """The id whose 16 bytes are all `byte`."""
        var half = UInt64(0)
        for _ in range(8):
            half = (half << 8) | UInt64(byte)
        return BootId(high=half, low=half)

    @staticmethod
    def parse(text: String) raises -> BootId:
        """The id of the text the kernel writes: a UUID in the 8-4-4-4-12
        form, lowercase or uppercase hex, with or without one trailing
        newline."""
        var trimmed = text.copy()
        if trimmed.endswith("\n"):
            var cut = String(trimmed[byte = 0 : trimmed.byte_length() - 1])
            trimmed = cut^
        var raw = trimmed.as_bytes()
        var digits = List[UInt8]()
        var group = 0
        var in_group = 0
        var ok = True
        var dash = UInt8(ord("-"))
        for i in range(len(raw)):
            if raw[i] == dash:
                if in_group != _group_len(group):
                    ok = False
                    break
                group += 1
                in_group = 0
                continue
            var d = _hex_digit(raw[i])
            if d < 0 or group > 4:
                ok = False
                break
            digits.append(UInt8(d))
            in_group += 1
        if ok and (group != 4 or in_group != 12):
            ok = False
        if not ok:
            raise Error(String('BootIdError: boot id "', trimmed, '" is not a UUID'))
        var bytes = List[UInt8]()
        for i in range(BOOT_ID_BYTES):
            bytes.append((digits[2 * i] << 4) | digits[2 * i + 1])
        return BootId.of(bytes)

    @staticmethod
    def read(path: String) raises -> BootId:
        """The id in the file at `path` (`LINUX_PATH` in production; a test
        passes a file of its scratch directory)."""
        var text = String()
        try:
            with open(path, "r") as f:
                text = f.read()
        except e:
            raise Error(String("BootIdError: read ", path, ": ", String(e)))
        return BootId.parse(text)

    def bytes(self) -> List[UInt8]:
        """The 16 bytes."""
        var out = List[UInt8]()
        for i in range(8):
            out.append(UInt8((self._high >> UInt64(56 - 8 * i)) & 0xFF))
        for i in range(8):
            out.append(UInt8((self._low >> UInt64(56 - 8 * i)) & 0xFF))
        return out^

    def __eq__(self, other: BootId) -> Bool:
        return self._high == other._high and self._low == other._low

    def __ne__(self, other: BootId) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """The 8-4-4-4-12 lowercase form the kernel writes."""
        var digits = String("0123456789abcdef")
        var b = self.bytes()
        for i in range(BOOT_ID_BYTES):
            if i == 4 or i == 6 or i == 8 or i == 10:
                writer.write("-")
            var hi = Int(b[i] >> 4)
            var lo = Int(b[i] & 0x0F)
            writer.write(digits[byte=hi : hi + 1], digits[byte=lo : lo + 1])


def _group_len(group: Int) -> Int:
    """The hex digits of group `group` of the 8-4-4-4-12 form."""
    if group == 0:
        return 8
    if group == 4:
        return 12
    return 4


def _hex_digit(c: UInt8) -> Int:
    """The value of the hex digit `c`, or -1."""
    if c >= UInt8(ord("0")) and c <= UInt8(ord("9")):
        return Int(c) - ord("0")
    if c >= UInt8(ord("a")) and c <= UInt8(ord("f")):
        return Int(c) - ord("a") + 10
    if c >= UInt8(ord("A")) and c <= UInt8(ord("F")):
        return Int(c) - ord("A") + 10
    return -1


def same_boot(written: Optional[BootId], now: Optional[BootId]) -> Bool:
    """Whether what was written in boot `written` may be trusted without a
    re-hash in boot `now`: only when both are known and equal. No boot id on
    either side is another boot."""
    if not written or not now:
        return False
    return written.value() == now.value()
