# =============================================================================
# flags.mojo: the command line of the shared-host measurement.
#
#   --out <dir>              where shared-host.json and shared-host.md go (required)
#   --scratch <dir>          where each arm's node files and tree store go (required)
#   --reads <n>              reads each client counts, per arm (default 2000)
#   --warmup <n>             reads each client makes first and does not count (default 200)
#   --clients <n>            clients of each path: S3 clients, and requests the mount's
#                            client keeps in flight (default 4, at most 8: the fake kernel's
#                            socket pair queues as few as 10 messages each way on some
#                            kernels, and a window past that would wait on itself)
#   --tree-readers <n>       readers of the mount's connection (default 4)
#   --reserve <n>            the CPUs the reserved arm keeps for tierstore (default 2)
#   --spinners-per-cpu <n>   spinners on each CPU of the jobs (default 1)
#   --nice <n>               the spinners' nice value, 1 to 19 (default 10)
#
# Every flag takes a value; a flag not listed, a flag with no value, a value
# that is not a whole number or is out of range is refused by name.
# =============================================================================

comptime _WHO = "shared-host: "


@fieldwise_init
struct MeasureFlags(Copyable, Movable):
    """The flags of one run (the module header)."""

    var out: String
    var scratch: String
    var reads: Int
    var warmup: Int
    var clients: Int
    var tree_readers: Int
    var reserve: Int
    var spinners_per_cpu: Int
    var nice: Int


def _number(flag: String, value: String, least: Int, most: Int) raises -> Int:
    var n: Int
    try:
        n = Int(value)
    except:
        raise Error(String(_WHO, "`", flag, "` takes a whole number, not `", value, "`"))
    if n < least or n > most:
        raise Error(String(_WHO, "`", flag, "` is ", n, "; it must be ", least, " to ", most))
    return n


comptime MOST_CLIENTS = 8
"""The most clients of each path (the module header)."""

comptime _MOST = 1 << 30
"""The largest count any flag takes."""


def parse_flags(args: List[String]) raises -> MeasureFlags:
    """The flags `args` give (the program's arguments, without its name)."""
    var flags = MeasureFlags(String(), String(), 2000, 200, 4, 4, 2, 1, 10)
    var i = 0
    while i < len(args):
        var flag = args[i]
        if i + 1 >= len(args):
            raise Error(String(_WHO, "`", flag, "` needs a value"))
        var value = args[i + 1]
        if flag == "--out":
            flags.out = value
        elif flag == "--scratch":
            flags.scratch = value
        elif flag == "--reads":
            flags.reads = _number(flag, value, 1, _MOST)
        elif flag == "--warmup":
            flags.warmup = _number(flag, value, 0, _MOST)
        elif flag == "--clients":
            flags.clients = _number(flag, value, 1, MOST_CLIENTS)
        elif flag == "--tree-readers":
            flags.tree_readers = _number(flag, value, 1, 1024)
        elif flag == "--reserve":
            flags.reserve = _number(flag, value, 1, 1024)
        elif flag == "--spinners-per-cpu":
            flags.spinners_per_cpu = _number(flag, value, 1, 64)
        elif flag == "--nice":
            flags.nice = _number(flag, value, 1, 19)
        else:
            raise Error(String(_WHO, "unknown flag `", flag, "`"))
        i += 2
    if flags.out.byte_length() == 0:
        raise Error(String(_WHO, "`--out` is required"))
    if flags.scratch.byte_length() == 0:
        raise Error(String(_WHO, "`--scratch` is required"))
    return flags^
