# =============================================================================
# copier_failure.mojo: why an attempt to copy a record failed.
#
# A port of crates/tierstore/src/outbox_copier/failure.rs (docs/design/
# ack-levels.md 7.2: the `reason` of `tierstore_outbox_copy_failures_total`).
# =============================================================================

from .copier_error import (
    COPY_ERR_CONFLICT,
    COPY_ERR_FULL,
    COPY_ERR_NOT_FOUND,
    COPY_ERR_SLOW_DOWN,
    CopyError,
)
from .copier_values import COPY_FAILURES, KeptWhy


struct CopyFailure(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Why an attempt failed: counted once for each attempt that does not
    end with the record passed, whether the record is tried again or kept."""

    var _v: UInt8

    def __init__(out self, *, v: UInt8):
        self._v = v

    @staticmethod
    def unavailable() -> CopyFailure:
        """The upstream did not answer, or answered with a failure that can
        pass (a 5xx, a timeout, a dropped connection); also a HEAD or a read
        of an existing key that failed for any other reason."""
        return CopyFailure(v=UInt8(0))

    @staticmethod
    def slow_down() -> CopyFailure:
        """The upstream is busy (a 429, a 503 `SlowDown`)."""
        return CopyFailure(v=UInt8(1))

    @staticmethod
    def upstream_conflict() -> CopyFailure:
        """The upstream answered 409: the key is being deleted or was while
        the put was decided."""
        return CopyFailure(v=UInt8(2))

    @staticmethod
    def full() -> CopyFailure:
        """The upstream has no room."""
        return CopyFailure(v=UInt8(3))

    @staticmethod
    def not_found() -> CopyFailure:
        """The upstream answered 404 where the copy needs the key or its
        bucket to be there."""
        return CopyFailure(v=UInt8(4))

    @staticmethod
    def refused() -> CopyFailure:
        """The upstream refused the copy with an answer that will not
        change: the record is kept."""
        return CopyFailure(v=UInt8(5))

    @staticmethod
    def read_back() -> CopyFailure:
        """The body read back from the lane files is not the record's: the
        record is kept."""
        return CopyFailure(v=UInt8(6))

    @staticmethod
    def exists() -> CopyFailure:
        """A create-only copy found other bytes under the key: the record is
        kept as a conflict."""
        return CopyFailure(v=UInt8(7))

    @staticmethod
    def all() -> List[CopyFailure]:
        """Every reason, in the order of `index()`."""
        var out = List[CopyFailure]()
        for i in range(COPY_FAILURES):
            out.append(CopyFailure(v=UInt8(i)))
        return out^

    def index(self) -> Int:
        """The place of the reason in `CopierCounts.failures`."""
        return Int(self._v)

    def label(self) -> String:
        """The word of the reason, as the metric's `reason` label spells
        it."""
        var labels: List[String] = [
            "unavailable",
            "slow_down",
            "upstream_conflict",
            "full",
            "not_found",
            "refused",
            "read_back",
            "exists",
        ]
        return labels[Int(self._v)]

    @staticmethod
    def of_retry(error: CopyError) -> CopyFailure:
        """The reason an attempt that failed with `error` is tried again."""
        if error.kind == COPY_ERR_SLOW_DOWN:
            return CopyFailure.slow_down()
        if error.kind == COPY_ERR_CONFLICT:
            return CopyFailure.upstream_conflict()
        if error.kind == COPY_ERR_FULL:
            return CopyFailure.full()
        if error.kind == COPY_ERR_NOT_FOUND:
            return CopyFailure.not_found()
        return CopyFailure.unavailable()

    @staticmethod
    def of_kept(why: KeptWhy) -> CopyFailure:
        """The reason an attempt that kept its record for `why` failed."""
        if why.is_conflict():
            return CopyFailure.exists()
        if why.is_read_back():
            return CopyFailure.read_back()
        return CopyFailure.refused()

    def __eq__(self, other: CopyFailure) -> Bool:
        return self._v == other._v

    def __ne__(self, other: CopyFailure) -> Bool:
        return self._v != other._v

    def write_to[W: Writer](self, mut writer: W):
        """The label."""
        writer.write(self.label())
