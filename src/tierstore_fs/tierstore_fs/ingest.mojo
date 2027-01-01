# =============================================================================
# ingest.mojo: the put ingest's names, its ledger and its scan (the Rust
# release's crates/tierstore/src/server/put_ingest/names.rs, ledger.rs and
# scan.rs).
#
# The put ingest serves a put directory that the jobs write straight to disk
# (a Mac's, which has no FUSE): under its root, a put directory is a key
# prefix's path (`cas/b/<build>/<nonce>`) at or under one of the allowed
# prefixes, as in the put directory of a FUSE mount. A job writes a file as a
# `.part` name, declares its digest with a marker, `<name>.sha256-<hex>.part`,
# and renames the file to `<name>`: the committed file, which the ingest puts
# with the declared digest. A committed file found with no declaration waits
# a grace of a minute for one, and is refused after it.
#
# `Layout` says which paths under the root are put directories and which
# directories the ingest watches (the root, each directory on the way to a
# prefix, and every put directory). `Ledger` is what the ingest knows of the
# names it found: the declarations, the committed files that wait for one,
# and the puts running. `scan` walks the root and lists each put directory's
# committed files and declarations, with the time the directory last
# changed. Links are never walked or listed; a directory that cannot be read
# (komira's listing refuses a name that is not UTF-8) is left out.
# =============================================================================

from std.collections import Dict, Optional

from libc.dir_walk import list_dir
from libc.path_calls import FileKind, lstat
from tstr_codec import TreeDigest

from .put_names import DIGEST_MARK, PART, PutDir, digest_of_hex, is_component

comptime GRACE_MS: UInt64 = 60_000
"""How long a committed file with no declaration waits for one."""


struct Layout(Copyable, Movable):
    """Which paths under the ingest's root are put directories."""

    var prefixes: List[String]

    def __init__(out self, var prefixes: List[String]):
        self.prefixes = prefixes^

    @staticmethod
    def text(rel: String) -> Optional[String]:
        """`rel` (a path under the root, components joined by `/`; the root
        is empty) if each of its components is a name."""
        if rel.byte_length() == 0:
            return Optional(String())
        for part in rel.split("/"):
            if not is_component(String(part)):
                return None
        return Optional(rel)

    def leads_to_prefix(self, text: String) -> Bool:
        """Whether a prefix lies strictly below the directory `text`."""
        var below = String(text, "/")
        for prefix in self.prefixes:
            if prefix.byte_length() > below.byte_length() and prefix.startswith(below):
                return True
        return False

    def dir(self, rel: String) -> Optional[PutDir]:
        """The put directory at `rel`, if it is one."""
        var text = Layout.text(rel)
        if not text:
            return None
        try:
            return Optional(PutDir.under(text.value(), self.prefixes))
        except:
            return None

    def watched(self, rel: String) -> Bool:
        """Whether the directory at `rel` is watched: the root, one on the
        way to a prefix, or a put directory."""
        var text = Layout.text(rel)
        if not text:
            return False
        if text.value().byte_length() == 0 or self.leads_to_prefix(text.value()):
            return True
        return Bool(self.dir(rel))

    def file(self, rel: String) -> Optional[String]:
        """The key of the file at `rel`, if it is a name in a put directory
        and the key is at most 1024 bytes."""
        var at = rel.rfind("/").or_else(-1)
        if at < 0:
            return None
        var dir = self.dir(String(rel[byte=0:at]))
        var name = String(rel[byte = at + 1 :])
        if not dir or not is_component(name):
            return None
        try:
            return Optional(dir.value().key(name))
        except:
            return None

    def holds_prefix(self, dir: String) -> Bool:
        """Whether the directory `dir` is a prefix's directory or above one
        (never removed)."""
        var below = String(dir, "/")
        for prefix in self.prefixes:
            if prefix.startswith(below):
                return True
        return False


@fieldwise_init
struct Name(Copyable, Equatable, Movable, Writable):
    """What a name in a put directory is: a `.part` file (`PART`), the marker
    that declares the digest of `name` (`DECLARES`), or a committed file
    (`COMMITTED`)."""

    var kind: Int
    var name: String
    var sha256: Optional[TreeDigest]

    comptime PART = 0
    comptime DECLARES = 1
    comptime COMMITTED = 2

    def __eq__(self, other: Name) -> Bool:
        if self.kind != other.kind or self.name != other.name or Bool(self.sha256) != Bool(other.sha256):
            return False
        return not self.sha256 or self.sha256.value() == other.sha256.value()

    def __ne__(self, other: Name) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        if self.kind == Name.PART:
            writer.write("Part")
        elif self.kind == Name.COMMITTED:
            writer.write("Committed")
        else:
            writer.write("Declares(", self.name, ", ", self.sha256.value().hex(), ")")


def name_of(name: String) -> Name:
    """What `name` is: not a `.part` name is committed; a `.part` name whose
    stem ends in `.sha256-<64 lower-case hex>` after a name that is not
    itself a `.part` name declares that name's digest; any other is a part."""
    if not name.endswith(PART):
        return Name(Name.COMMITTED, String(), None)
    var stem = String(name[byte = 0 : name.byte_length() - 5])
    var at = stem.rfind(DIGEST_MARK).or_else(-1)
    if at >= 0:
        var base = String(stem[byte=0:at])
        var digest = digest_of_hex(String(stem[byte = at + 8 :]))
        if digest and is_component(base) and not base.endswith(PART):
            return Name(Name.DECLARES, base, digest)
    return Name(Name.PART, String(), None)


def marker_of(name: String, sha256: TreeDigest) -> String:
    """The marker that declares `sha256` the digest of `name`."""
    return String(name, DIGEST_MARK, sha256.hex(), PART)


def _dir_of(key: String) -> String:
    return String(key[byte = 0 : key.rfind("/").or_else(-1)])


@fieldwise_init
struct Verdict(Copyable, Equatable, Movable, Writable):
    """What to do with a committed file: put it with its declared digest
    (`STORE`), nothing while its put runs (`RUNNING`), wait for its
    declaration (`WAIT`), or refuse it (`REFUSE`)."""

    var kind: Int
    var sha256: Optional[TreeDigest]

    comptime STORE = 0
    comptime RUNNING = 1
    comptime WAIT = 2
    comptime REFUSE = 3

    def __eq__(self, other: Verdict) -> Bool:
        if self.kind != other.kind or Bool(self.sha256) != Bool(other.sha256):
            return False
        return not self.sha256 or self.sha256.value() == other.sha256.value()

    def __ne__(self, other: Verdict) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        if self.kind == Verdict.STORE:
            writer.write("Store(", self.sha256.value().hex(), ")")
        elif self.kind == Verdict.RUNNING:
            writer.write("Running")
        elif self.kind == Verdict.WAIT:
            writer.write("Wait")
        else:
            writer.write("Refuse")


struct Ledger(Movable):
    """What the ingest knows of the names it found, by key."""

    var _declared: Dict[String, TreeDigest]
    var _undeclared: Dict[String, UInt64]
    var _running: Dict[String, Bool]

    def __init__(out self):
        self._declared = Dict[String, TreeDigest]()
        self._undeclared = Dict[String, UInt64]()
        self._running = Dict[String, Bool]()

    def declare(mut self, key: String, sha256: TreeDigest) -> Bool:
        """Takes `sha256` as the digest of `key` (the last declaration wins);
        true if its committed file waited for it."""
        var waiting = key in self._undeclared
        if waiting:
            _ = self._undeclared.pop(key, 0)
        self._declared[key] = sha256
        return waiting

    def verdict(mut self, key: String, now_ms: UInt64) -> Verdict:
        """What to do with the committed file `key` at `now_ms`: a put to
        store is marked running; a file with no declaration waits from when
        it was first found, and is refused (and forgotten) at the grace."""
        if key in self._running:
            return Verdict(Verdict.RUNNING, None)
        var declared = self._declared.get(key)
        if declared:
            self._running[key] = True
            return Verdict(Verdict.STORE, declared)
        var first = self._undeclared.get(key)
        if not first:
            self._undeclared[key] = now_ms
            first = Optional(now_ms)
        if now_ms > first.value() and now_ms - first.value() >= GRACE_MS:
            _ = self._undeclared.pop(key, 0)
            return Verdict(Verdict.REFUSE, None)
        return Verdict(Verdict.WAIT, None)

    def done(mut self, key: String, forget: Bool):
        """The put of `key` ended; its declaration is forgotten with
        `forget`, and kept (to try again) without."""
        _ = self._running.pop(key, False)
        if forget:
            _ = self._declared.pop(key, TreeDigest.of(Span(List[UInt8]())))

    def drop_running(mut self):
        """No put runs (the ingest let go of the cache)."""
        self._running = Dict[String, Bool]()

    def busy(self, dir: String) -> Bool:
        """Whether a put of a file of `dir` runs."""
        for item in self._running.items():
            if _dir_of(item.key) == dir:
                return True
        return False

    def keep_only(mut self, live: List[String]):
        """Forgets what it knows of the directories not in `live`, but for
        the puts running."""
        var alive = Dict[String, Bool]()
        for dir in live:
            alive[dir] = True
        var gone = List[String]()
        for item in self._declared.items():
            if _dir_of(item.key) not in alive and item.key not in self._running:
                gone.append(item.key)
        for key in gone:
            _ = self._declared.pop(key, TreeDigest.of(Span(List[UInt8]())))
        gone = List[String]()
        for item in self._undeclared.items():
            if _dir_of(item.key) not in alive and item.key not in self._running:
                gone.append(item.key)
        for key in gone:
            _ = self._undeclared.pop(key, 0)

    def sizes(self) -> Tuple[Int, Int, Int]:
        """The declarations, the files waiting for one, and the puts
        running."""
        return (len(self._declared), len(self._undeclared), len(self._running))


@fieldwise_init
struct Listed(Copyable, Movable):
    """A put directory found by a scan: when it last changed (milliseconds
    since 1970, taken before its listing), its committed files and its
    declarations, each by name."""

    var changed_ms: UInt64
    var committed: List[String]
    var declared: List[Tuple[String, TreeDigest]]


struct Found(Movable):
    """The put directories a scan found, by path."""

    var dirs: Dict[String, Listed]

    def __init__(out self):
        self.dirs = Dict[String, Listed]()

    def paths(self) -> List[String]:
        """The put directories found, in byte order (a directory before the
        ones under it)."""
        var paths = List[String]()
        for item in self.dirs.items():
            paths.append(item.key)
        sort(paths)
        return paths^


def _walk(root: String, rel: String, layout: Layout, mut found: Found):
    var path = root if rel.byte_length() == 0 else String(root, "/", rel)
    var changed_ms: UInt64
    var files = List[String]()
    var dirs = List[String]()
    try:
        var stat = lstat(path)
        if not stat:
            return
        changed_ms = UInt64(max(stat.value().mtime_ns, 0)) // 1_000_000
        for entry in list_dir(path):
            if not is_component(entry.path):
                continue
            if entry.stat.kind == FileKind.DIRECTORY:
                dirs.append(entry.path)
            elif entry.stat.kind == FileKind.REGULAR:
                files.append(entry.path)
    except:
        return
    var dir = layout.dir(rel)
    if dir:
        var committed = List[String]()
        var declared = List[Tuple[String, TreeDigest]]()
        for file in files:
            var name = name_of(file)
            if name.kind == Name.COMMITTED:
                committed.append(file)
            elif name.kind == Name.DECLARES:
                # In order of the declared name, stably: the markers come in
                # the order of their whole names.
                var at = len(declared)
                while at > 0 and declared[at - 1][0] > name.name:
                    at -= 1
                declared.insert(at, (name.name, name.sha256.value()))
        found.dirs[dir.value().path] = Listed(changed_ms, committed^, declared^)
    for name in dirs:
        var child = name if rel.byte_length() == 0 else String(rel, "/", name)
        if layout.watched(child):
            _walk(root, child, layout, found)


def scan(root: String, layout: Layout) -> Found:
    """The put directories under `root`, each with the time it last changed,
    its committed files and its declarations (by name; parts are left out),
    walking only the directories the ingest watches."""
    var found = Found()
    _walk(root, String(), layout, found)
    return found^
