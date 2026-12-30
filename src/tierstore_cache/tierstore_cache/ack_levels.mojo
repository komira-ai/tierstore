# =============================================================================
# ack_levels.mojo: the levels of acknowledgement of a write and the decisions
# the S3 front takes from them (the Rust release's
# crates/tierstore/src/server/ack.rs; docs/design/ack-levels.md).
#
# A `PUT` or `DELETE` of an object may ask for a level with the header
# `x-tierstore-ack`, and on a node with a local cache a policy may set one for
# the keys under its prefix. A level is a floor: a write is answered at the
# level it asked for or a stronger one. The functions here are the decisions,
# on plain values: the request (`AckRequest`: its method, whether its target
# is an object and that object's key, its query string and the values of the
# header) and the node's cache (`AckCache`: the level its writes reach and
# the policies' levels). A request whose level is refused raises an
# `AckRefusal`, which holds the status, the S3 error code and the message the
# front answers with.
# =============================================================================

comptime ACK_HEADER: StaticString = "x-tierstore-ack"
"""The header that asks for a level, and that names the level a write
reached."""

comptime _NOT_A_LEVEL: StaticString = "x-tierstore-ack must be one of page, disk, hot and cold, given once"

comptime _PAGE: UInt8 = 0
comptime _DISK: UInt8 = 1
comptime _HOT: UInt8 = 2
comptime _COLD: UInt8 = 3

comptime _AMPERSAND: UInt8 = 38
comptime _EQUALS: UInt8 = 61


struct AckLevel(Comparable, Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """A level of acknowledgement, weakest first: `page` < `disk` < `hot` <
    `cold`."""

    var _rank: UInt8

    comptime PAGE = AckLevel(_rank=_PAGE)
    """The write is in the node's own disk file, in the page cache, not yet
    synced."""

    comptime DISK = AckLevel(_rank=_DISK)
    """The node's disk file that holds the write has been synced."""

    comptime HOT = AckLevel(_rank=_HOT)
    """The node's upstream acknowledged the write: a storage node's hot tier,
    or an upstream that is not known to be the final store."""

    comptime COLD = AckLevel(_rank=_COLD)
    """The cold tier, the final store, has the write."""

    def __init__(out self, *, _rank: UInt8):
        """Private (`AckLevel.PAGE`, `DISK`, `HOT` and `COLD` are the only
        levels): it does not check the rank."""
        self._rank = _rank

    def name(self) -> StaticString:
        """The name of the level, as the file and the header spell it."""
        if self._rank == _PAGE:
            return "page"
        if self._rank == _DISK:
            return "disk"
        if self._rank == _HOT:
            return "hot"
        return "cold"

    @staticmethod
    def named(name: String) -> Optional[AckLevel]:
        """The level whose name is `name` exactly, or none."""
        if name == "page":
            return Optional[AckLevel](AckLevel.PAGE)
        if name == "disk":
            return Optional[AckLevel](AckLevel.DISK)
        if name == "hot":
            return Optional[AckLevel](AckLevel.HOT)
        if name == "cold":
            return Optional[AckLevel](AckLevel.COLD)
        return None

    def __eq__(self, other: AckLevel) -> Bool:
        return self._rank == other._rank

    def __ne__(self, other: AckLevel) -> Bool:
        return self._rank != other._rank

    def __lt__(self, other: AckLevel) -> Bool:
        return self._rank < other._rank

    def __le__(self, other: AckLevel) -> Bool:
        return self._rank <= other._rank

    def __gt__(self, other: AckLevel) -> Bool:
        return self._rank > other._rank

    def __ge__(self, other: AckLevel) -> Bool:
        return self._rank >= other._rank

    def write_to[W: Writer](self, mut writer: W):
        """The name of the level."""
        writer.write(self.name())


struct AckRefusal(Copyable, Equatable, Movable, Writable):
    """A request refused for its level: the status, the S3 error code and the
    message the front answers with. It writes `AckError: ` and the message."""

    var status: Int
    var code: String
    var message: String

    def __init__(out self, status: Int, var code: String, var message: String):
        self.status = status
        self.code = code^
        self.message = message^

    @staticmethod
    def not_a_level() -> AckRefusal:
        """400 `InvalidArgument`: the header names no level, or is given
        twice."""
        return AckRefusal(400, String("InvalidArgument"), String(_NOT_A_LEVEL))

    @staticmethod
    def not_confirmed(asked: AckLevel, reached: AckLevel) -> AckRefusal:
        """501 `NotImplemented`: the level `asked` is above `reached`, the one
        the node's writes are answered at."""
        return AckRefusal(
            501,
            String("NotImplemented"),
            String(
                "x-tierstore-ack: ",
                asked.name(),
                " is more than this node confirms; its writes are answered at ",
                reached.name(),
            ),
        )

    def __eq__(self, other: AckRefusal) -> Bool:
        return self.status == other.status and self.code == other.code and self.message == other.message

    def __ne__(self, other: AckRefusal) -> Bool:
        return not (self == other)

    def write_to[W: Writer](self, mut writer: W):
        writer.write("AckError: ", self.message)


@fieldwise_init
struct AckPolicy(Copyable, Movable):
    """A policy's prefix and the level its `ack` sets for the keys under it
    (none: it sets none)."""

    var prefix: String
    var level: Optional[AckLevel]


@fieldwise_init
struct AckCache(Copyable, Movable):
    """What a node with a local cache says of its writes: the level they
    reach (`upstream_level`: `cold` when the upstream is the final store,
    else `hot`) and the policies' levels, in the file's order."""

    var upstream_level: AckLevel
    var policies: List[AckPolicy]


@fieldwise_init
struct AckRequest(Copyable, Movable):
    """The parts of a request the level depends on."""

    # The method, upper case.
    var method: String
    # Whether the target is an object (not the bucket or the service).
    var is_object: Bool
    # The key of the object; empty for another target.
    var key: String
    # The query string, without the `?`; empty for none.
    var query: String
    # The values of the header `x-tierstore-ack`, one for each time it is given.
    var header_values: List[String]


def asked_level(values: List[String]) raises AckRefusal -> Optional[AckLevel]:
    """The level the header asks for, given the list of its `values`: none for
    no value, the level for one value that names one. Raises the 400
    `AckRefusal` for a value that is not a level (in any case or spacing) and
    for a header given more than once, even with the same level."""
    if len(values) == 0:
        return None
    var level = AckLevel.named(values[0])
    if level and len(values) == 1:
        return level.copy()
    raise AckRefusal.not_a_level()


def ack_set_for(policies: List[AckPolicy], key: String) -> Optional[AckLevel]:
    """The level the policy that holds `key` sets: the longest prefix that
    holds it decides, and the last of two policies of the same prefix. None
    when that policy sets none, or no policy holds the key."""
    var found = Optional[AckLevel]()
    var longest = -1
    for i in range(len(policies)):
        var length = policies[i].prefix.byte_length()
        if key.startswith(policies[i].prefix) and length >= longest:
            longest = length
            found = policies[i].level.copy()
    return found


def ack_level_of(request: AckRequest, cache: Optional[AckCache]) raises AckRefusal -> Optional[AckLevel]:
    """The level to name in the answer to `request` on a node whose local
    cache is `cache` (none for a node without one: its writes reach `hot`).

    None for a request that is not a `PUT` or `DELETE` of an object (the
    header is read on no other), or one that neither asks for a level nor
    falls under a policy that sets one; else the level the node's writes
    reach. Raises the 400 `AckRefusal` of `asked_level`, or the 501 one for a
    level above the one the node's writes reach."""
    if not request.is_object:
        return None
    if request.method != "PUT" and request.method != "DELETE":
        return None
    var asked = asked_level(request.header_values)
    var reached = AckLevel.HOT
    var policy_level = Optional[AckLevel]()
    if cache:
        reached = cache.value().upstream_level
        policy_level = ack_set_for(cache.value().policies, request.key)
    if asked and asked.value() > reached:
        raise AckRefusal.not_confirmed(asked.value(), reached)
    if asked or policy_level:
        return Optional[AckLevel](reached)
    return None


def is_object_write(request: AckRequest) -> Bool:
    """Whether `request` is a `PUT` or `DELETE` of an object that writes it
    whole: not a part of an upload (nor the abort of one), which writes the
    key only when the upload is completed. Its query names none of
    `partNumber`, `uploadId` and `uploads`."""
    if not request.is_object:
        return False
    if request.method != "PUT" and request.method != "DELETE":
        return False
    var bytes = request.query.as_bytes()
    var end = len(bytes)
    var start = 0
    var at = 0
    while at <= end:
        if at == end or bytes[at] == _AMPERSAND:
            var name_end = start
            while name_end < at and bytes[name_end] != _EQUALS:
                name_end += 1
            var name = String(request.query[byte=start:name_end])
            if name == "partNumber" or name == "uploadId" or name == "uploads":
                return False
            start = at + 1
        at += 1
    return True


def stamped_level(named: Optional[AckLevel], level: Optional[AckLevel]) -> Optional[AckLevel]:
    """The level an answer names in its header once it is stamped with
    `level`: the level the answer `named` already (a write that went behind
    names its own), else `level`."""
    if named:
        return named.copy()
    return level.copy()
