# =============================================================================
# memory.mojo: the memory a node file asks for, and its limit.
#
# The memory of the process is fixed at start (docs/design/mojo-tierstore.md,
# sections 3.4 and 3.5): the pools of buffers, the state of each connection,
# and the tree lists of the fs interface. `--check-config` adds them up from
# the settings and refuses a sum above `server.memory_limit`, when the file
# gives one, or above the memory of the host (none is known when the host
# reports 0). The pools:
#
# - reads: two 1 MiB pieces for each of `server.max_concurrent_reads`;
# - the cache's read buffers: `local_cache.read_buffers` cells of 1 MiB;
# - connections: 64 KiB of state for each of `server.max_connections`;
# - the fs interface, when the file has one: `fs.read_buffers` of 1 MiB, one
#   FUSE request buffer for each of `fs.threads` (the negotiated `max_write`,
#   1 MiB with the put directory and 4096 bytes without, and 80 bytes of
#   header), and `fs.tree_list_ram_bytes`.
#
# The sum saturates at the largest u64, so a budget near it is refused, not
# wrapped round to a small number.
# =============================================================================

from .errors import refusal
from .host import HostFacts
from .settings import Settings
from .units import KIB, MIB, U64_MAX

comptime READ_BYTES: UInt64 = 2 * MIB
comptime CELL_BYTES: UInt64 = MIB
comptime CONNECTION_BYTES: UInt64 = 64 * KIB
comptime FUSE_HEADER_BYTES: UInt64 = 80
comptime PUT_MAX_WRITE: UInt64 = MIB
comptime TREE_MAX_WRITE: UInt64 = 4096


def _times(count: UInt64, each: UInt64) -> UInt64:
    if count != 0 and each > U64_MAX // count:
        return U64_MAX
    return count * each


def _plus(a: UInt64, b: UInt64) -> UInt64:
    return U64_MAX if a > U64_MAX - b else a + b


def pools_bytes(settings: Settings) raises -> UInt64:
    """The bytes the pools of `settings` hold (see the header)."""
    var sum = _times(settings.number("server.max_concurrent_reads"), READ_BYTES)
    sum = _plus(sum, _times(settings.number("local_cache.read_buffers"), CELL_BYTES))
    sum = _plus(sum, _times(settings.number("server.max_connections"), CONNECTION_BYTES))
    if settings.has("fs.mountpoint"):
        var max_write = PUT_MAX_WRITE if settings.flag("fs.put") else TREE_MAX_WRITE
        sum = _plus(sum, _times(settings.number("fs.read_buffers"), CELL_BYTES))
        sum = _plus(sum, _times(settings.number("fs.threads"), max_write + FUSE_HEADER_BYTES))
        sum = _plus(sum, settings.number("fs.tree_list_ram_bytes"))
    return sum


def check_memory(settings: Settings, host: HostFacts) raises:
    """Refuses pools that add up past the limit of the file, or past the
    memory of the host."""
    var sum = pools_bytes(settings)
    var key = String("server.memory_limit")
    if settings.has(key) and sum > settings.number(key):
        raise refusal(
            key,
            String("the memory pools add up to ", sum, " bytes, more than the limit of ", settings.number(key), " bytes"),
        )
    if host.memory_bytes != 0 and sum > host.memory_bytes:
        raise refusal(
            key,
            String("the memory pools add up to ", sum, " bytes, more than the ", host.memory_bytes, " bytes of memory this host has"),
        )
