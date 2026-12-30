# =============================================================================
# put_error.mojo: why the put directory refuses a request, and the errno a
# frontend answers for it (the Rust release's
# crates/tierstore/src/server/treefs/put/error.rs).
#
# `PutError` writes the Rust release's message, word for word but for the
# system's own words in an `IO` refusal (komira's, not Rust's), and gives its
# errno (the Linux value) with `errno()`. A refusal of the stage itself (a
# file that could not be made, written or read) is `IO`, with the errno the
# system gave where komira's call surfaces one and `EIO` where it does not.
# `OpenError` is why a store did not open over its stage directory; it writes
# the Rust release's message too.
# =============================================================================

comptime EPERM: Int32 = 1
comptime ENOENT: Int32 = 2
comptime EIO: Int32 = 5
comptime EBADF: Int32 = 9
comptime EBUSY: Int32 = 16
comptime EEXIST: Int32 = 17
comptime EINVAL: Int32 = 22
comptime EFBIG: Int32 = 27
comptime ENOSPC: Int32 = 28
comptime ENAMETOOLONG: Int32 = 36
comptime EBADMSG: Int32 = 74
comptime EDQUOT: Int32 = 122


struct PutError(Copyable, Equatable, Movable, Writable):
    """A refusal of the put directory: its kind, the words that complete its
    message, and for `IO` the errno of the system."""

    var kind: Int
    var why: String
    var code: Int32

    comptime INVALID_NAME = 0
    comptime NAME_TOO_LONG = 1
    comptime NOT_UNDER_PREFIX = 2
    comptime NOT_PERMITTED = 3
    comptime NOT_FOUND = 4
    comptime EXISTS = 5
    comptime EXISTS_DIFFERENT = 6
    comptime BAD_HANDLE = 7
    comptime NO_SPACE = 8
    comptime QUOTA = 9
    comptime BUDGET = 10
    comptime TOO_LARGE = 11
    comptime BUSY = 12
    comptime DIGEST_MISMATCH = 13
    comptime CHECKSUM = 14
    comptime UPSTREAM = 15
    comptime IO = 16

    def __init__(out self, kind: Int, var why: String = String(), code: Int32 = 0):
        self.kind = kind
        self.why = why^
        self.code = code

    @staticmethod
    def invalid_name(why: String) -> PutError:
        """Not a name of the put directory, for the reason `why`."""
        return PutError(PutError.INVALID_NAME, why)

    @staticmethod
    def name_too_long() -> PutError:
        """A name of more than 255 bytes, or a key of more than 1024."""
        return PutError(PutError.NAME_TOO_LONG)

    @staticmethod
    def not_under_prefix() -> PutError:
        """A directory under none of the allowed prefixes."""
        return PutError(PutError.NOT_UNDER_PREFIX)

    @staticmethod
    def not_permitted(why: String) -> PutError:
        """A request the put directory does not take, for the reason `why`."""
        return PutError(PutError.NOT_PERMITTED, why)

    @staticmethod
    def not_found() -> PutError:
        """No such file."""
        return PutError(PutError.NOT_FOUND)

    @staticmethod
    def exists() -> PutError:
        """The name is taken."""
        return PutError(PutError.EXISTS)

    @staticmethod
    def exists_different() -> PutError:
        """The key holds other bytes upstream."""
        return PutError(PutError.EXISTS_DIFFERENT)

    @staticmethod
    def bad_handle() -> PutError:
        """The handle is not open."""
        return PutError(PutError.BAD_HANDLE)

    @staticmethod
    def no_space(free: UInt64, min: UInt64) -> PutError:
        """The stage has `free` bytes free, under the `min` it keeps."""
        return PutError(PutError.NO_SPACE, String("the stage has ", free, " bytes free, under the ", min, " it keeps"))

    @staticmethod
    def quota(what: String) -> PutError:
        """A directory at its limit of `what` (`files` or `bytes`)."""
        return PutError(PutError.QUOTA, what)

    @staticmethod
    def budget(refusal: String) -> PutError:
        """The store at its budget, which `refusal` says."""
        return PutError(PutError.BUDGET, refusal)

    @staticmethod
    def too_large() -> PutError:
        """An object over the largest the put directory takes."""
        return PutError(PutError.TOO_LARGE)

    @staticmethod
    def busy(why: String) -> PutError:
        """Busy, for the reason `why`."""
        return PutError(PutError.BUSY, why)

    @staticmethod
    def digest_mismatch(expected: String, actual: String) -> PutError:
        """The bytes hash to `actual`, not to the `expected` the name asks."""
        return PutError(
            PutError.DIGEST_MISMATCH,
            String("the bytes hash to ", actual, ", not to the ", expected, " the name expects"),
        )

    @staticmethod
    def checksum() -> PutError:
        """The upstream refused the bytes for their checksum."""
        return PutError(PutError.CHECKSUM)

    @staticmethod
    def upstream() -> PutError:
        """The upload did not finish."""
        return PutError(PutError.UPSTREAM)

    @staticmethod
    def io(code: Int32, why: String) -> PutError:
        """The stage failed with the errno `code` (`EIO` when the system gave
        none), as `why` says."""
        return PutError(PutError.IO, why, code if code > 0 else EIO)

    def errno(self) -> Int32:
        """The errno a frontend answers."""
        if self.kind == PutError.INVALID_NAME:
            return EINVAL
        if self.kind == PutError.NAME_TOO_LONG:
            return ENAMETOOLONG
        if self.kind == PutError.NOT_UNDER_PREFIX or self.kind == PutError.NOT_PERMITTED:
            return EPERM
        if self.kind == PutError.NOT_FOUND:
            return ENOENT
        if self.kind == PutError.EXISTS or self.kind == PutError.EXISTS_DIFFERENT:
            return EEXIST
        if self.kind == PutError.BAD_HANDLE:
            return EBADF
        if self.kind == PutError.NO_SPACE:
            return ENOSPC
        if self.kind == PutError.QUOTA or self.kind == PutError.BUDGET:
            return EDQUOT
        if self.kind == PutError.TOO_LARGE:
            return EFBIG
        if self.kind == PutError.BUSY:
            return EBUSY
        if self.kind == PutError.DIGEST_MISMATCH or self.kind == PutError.CHECKSUM:
            return EBADMSG
        if self.kind == PutError.UPSTREAM:
            return EIO
        return self.code

    def __eq__(self, other: PutError) -> Bool:
        return self.kind == other.kind and self.why == other.why and self.code == other.code

    def __ne__(self, other: PutError) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """The Rust release's message."""
        if self.kind == PutError.INVALID_NAME:
            writer.write("not a name of the put directory: ", self.why)
        elif self.kind == PutError.NAME_TOO_LONG:
            writer.write("a name of more than 255 bytes, or a key of more than 1024")
        elif self.kind == PutError.NOT_UNDER_PREFIX:
            writer.write("the directory is under none of the prefixes of the put directory")
        elif self.kind == PutError.NOT_PERMITTED:
            writer.write("not permitted in the put directory: ", self.why)
        elif self.kind == PutError.NOT_FOUND:
            writer.write("no such file")
        elif self.kind == PutError.EXISTS:
            writer.write("the name exists")
        elif self.kind == PutError.EXISTS_DIFFERENT:
            writer.write("the key exists upstream with other bytes")
        elif self.kind == PutError.BAD_HANDLE:
            writer.write("the handle is not open")
        elif self.kind == PutError.QUOTA:
            writer.write("the put directory is at its limit of ", self.why)
        elif self.kind == PutError.BUDGET:
            writer.write("the put directory is at its budget of ", self.why)
        elif self.kind == PutError.TOO_LARGE:
            writer.write("the object is over the largest one the put directory takes")
        elif self.kind == PutError.BUSY:
            writer.write("busy: ", self.why)
        elif self.kind == PutError.CHECKSUM:
            writer.write("the upstream refused the bytes for their checksum")
        elif self.kind == PutError.UPSTREAM:
            writer.write("the upload did not finish")
        elif self.kind == PutError.IO:
            writer.write("the stage: ", self.why)
        else:
            # NO_SPACE and DIGEST_MISMATCH carry their whole message.
            writer.write(self.why)


struct OpenError(Copyable, Movable, Writable):
    """Why a store did not open: a bad prefix of the settings, a stage on
    another volume than the cache's, or a stage that could not be made or
    read. It writes the Rust release's message."""

    var text: String

    def __init__(out self, var text: String):
        self.text = text^

    @staticmethod
    def prefix(prefix: String) -> OpenError:
        """A prefix of `fs.put.prefixes` that is not a key prefix."""
        return OpenError(String('fs.put.prefixes: "', prefix, '" is not a key prefix ending in `/`'))

    @staticmethod
    def other_volume(stage: String, cache: String) -> OpenError:
        """The stage directory is not on the cache's volume."""
        return OpenError(String("the stage directory ", stage, " is not on the volume of the cache ", cache))

    @staticmethod
    def io(path: String, why: String) -> OpenError:
        """The stage, the cache or the journal at `path` could not be had."""
        return OpenError(String("the stage directory ", path, ": ", why))

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self.text)
