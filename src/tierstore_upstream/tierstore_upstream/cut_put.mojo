# =============================================================================
# cut_put.mojo: the look at the key after a single PUT that got no answer,
# and before a create-only PUT of it.
#
# A port of the Rust release's crates/objstore-s3/src/s3/cut_put.rs. A PUT
# whose body failed, or whose transport did, ends with no answer, and the
# store may still have kept what it read of it: SeaweedFS keeps such a PUT as
# an object of the bytes that came, 0 of them for a body that failed before
# its first byte. That object breaks the contract of a write (a body that
# fails leaves nothing under the key), readers see the wrong length, and a
# create-only writer of the key is refused for ever.
#
# So every single PUT carries a token of its own, the user metadata
# `write-token` (`x-amz-meta-write-token` on S3, the name the Rust release
# writes): 32 hex digits no other PUT of the process carries (`write_token`).
# After a PUT that got no answer, one HEAD looks at the key (`judge`):
#
# - no object, or an object of the length the PUT declared: nothing is done;
# - an object of another length that carries this PUT's token: this PUT made
#   it. It is deleted on its entity tag, so an object written over it since
#   the HEAD stays; `removed`;
# - an object of another length without this PUT's token: another writer
#   made it, or it was there before. It is left; `left`;
# - a HEAD or a DELETE that fails, or the PUT's own object with no entity tag:
#   the object stays; `failed`.
#
# The upstream also keeps a record of the PUTs that got no answer (their key,
# length and token; the last `CUTS_KEPT`), and before a create-only single PUT
# of a key it has a record of, it looks at the key once more, so an object
# the store made after the look is removed before the create is refused on
# it. A record is used once.
#
# And so that the store does not keep a cut body in the first place, every
# single PUT names `Content-Type: application/octet-stream` (`OBJECT_TYPE`, the
# Rust release's): SeaweedFS sniffs the type only of a PUT that names none,
# and that sniff is what drops the error of a body cut before its first byte.
# =============================================================================

from objectstore import Path

from .health import mix

comptime TOKEN_META = "write-token"
"""The user metadata a single PUT names itself by."""
comptime OBJECT_TYPE = "application/octet-stream"
"""The `Content-Type` every single PUT names: the type S3 gives an object of
bytes."""
comptime CUTS_KEPT = 256
"""How many PUTs that got no answer the record keeps; past it the oldest is
dropped."""

comptime LOOK_ABSENT = UInt8(0)
"""No object under the key: the store may still make it, so the record of the
PUT is kept."""
comptime LOOK_NOTHING = UInt8(1)
"""Nothing to remove: an object of the declared length, or one gone or
replaced since the HEAD."""
comptime LOOK_REMOVED = UInt8(2)
"""The PUT's own object of the wrong length was deleted."""
comptime LOOK_LEFT = UInt8(3)
"""An object of the wrong length another writer made was left."""
comptime LOOK_FAILED = UInt8(4)
"""The look could not be made or finished."""


def write_token(seed: UInt64, n: UInt64) -> String:
    """The token of the `n`-th PUT of an upstream made with `seed`: two
    64-bit numbers in hex. `mix` is one-to-one, so two PUTs of one upstream
    never carry the same token; the seed tells upstreams apart."""
    return _hex16(mix(seed ^ (n << 1))) + _hex16(mix(seed ^ ((n << 1) | 1)))


def _hex16(v: UInt64) -> String:
    var digits = String("0123456789abcdef")
    var out = String()
    for i in range(16):
        var nibble = Int((v >> UInt64(60 - 4 * i)) & 15)
        out += String(digits[byte=nibble : nibble + 1])
    return out^


@fieldwise_init
struct CutPuts(Copyable, Movable):
    """What the looks after single PUTs that got no answer did, since the
    upstream was made."""

    var removed: UInt64
    """Objects of the wrong length a PUT that got no answer had made, deleted."""
    var left: UInt64
    """Objects of the wrong length that such a PUT found and had not made,
    left as they are."""
    var failed: UInt64
    """Looks that could not be made or finished, so an object of the wrong
    length may have stayed."""

    def __init__(out self):
        self.removed = 0
        self.left = 0
        self.failed = 0


@fieldwise_init
struct Cut(Copyable, Equatable, Movable):
    """A PUT that got no answer: its key, the length it declared, and its
    token."""

    var key: Path
    var length: Int64
    var token: String

    def __eq__(self, other: Self) -> Bool:
        return self.key == other.key and self.length == other.length and self.token == other.token

    def __ne__(self, other: Self) -> Bool:
        return not self == other


struct CutRecord(Movable, Sized):
    """The PUTs that got no answer, oldest first, at most `CUTS_KEPT`."""

    var _kept: List[Cut]

    def __init__(out self):
        self._kept = List[Cut](capacity=CUTS_KEPT)

    def __len__(self) -> Int:
        return len(self._kept)

    def remember(mut self, var cut: Cut):
        """Keeps the record of `cut`, dropping the oldest past `CUTS_KEPT`."""
        if len(self._kept) >= CUTS_KEPT:
            _ = self._kept.pop(0)
        self._kept.append(cut^)

    def forget(mut self, cut: Cut):
        """Drops the record of `cut`, if it is kept: its look settled the key."""
        var i = 0
        while i < len(self._kept):
            if self._kept[i] == cut:
                _ = self._kept.pop(i)
            else:
                i += 1

    def restore(mut self, var cuts: List[Cut]):
        """Keeps again the records `take` gave, for a repair that could not be
        made."""
        for i in range(len(cuts)):
            self.remember(cuts[i].copy())

    def take(mut self, key: Path) -> List[Cut]:
        """The records of `key`, oldest first, which are dropped: a record is
        used once."""
        var taken = List[Cut]()
        var rest = List[Cut](capacity=CUTS_KEPT)
        for i in range(len(self._kept)):
            if self._kept[i].key == key:
                taken.append(self._kept[i].copy())
            else:
                rest.append(self._kept[i].copy())
        self._kept = rest^
        return taken^


@fieldwise_init
struct Seen(Copyable, Movable):
    """What a HEAD of the key said: the object's length if the answer gave one,
    its entity tag, and the token it was written with."""

    var size: Optional[Int64]
    var etag: Optional[String]
    var token: Optional[String]


@fieldwise_init
struct Look(Copyable, Movable):
    """What to do about the object a HEAD found: nothing, the look coming to
    `outcome` (a `LOOK_*`), or, when `remove` is set, delete the PUT's own
    object on that entity tag."""

    var outcome: UInt8
    var remove: Optional[String]


def judge(seen: Optional[Seen], length: Int64, token: String) -> Look:
    """The judgement of the module header on the object `seen` under the key
    of a PUT of `length` bytes that carried `token` and got no answer."""
    if not seen:
        return Look(LOOK_ABSENT, Optional[String]())
    ref object = seen.value()
    if object.size and object.size.value() == length:
        return Look(LOOK_NOTHING, Optional[String]())
    if not object.token or object.token.value() != token:
        return Look(LOOK_LEFT, Optional[String]())
    if not object.etag:
        return Look(LOOK_FAILED, Optional[String]())
    return Look(LOOK_REMOVED, Optional[String](object.etag.value()))
