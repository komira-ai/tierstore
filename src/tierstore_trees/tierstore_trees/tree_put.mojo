# =============================================================================
# tree_put.mojo: the put of a tree to a store, under the put lock
# (crates/tierstore/src/server/verbs/tree_put.rs and tree_lock.rs; docs/
# design/trees-for-users.md, sections 3.3 to 3.5 and 5.4).
#
# `Put.put` takes the lock (`acquire`), sends the tree (`send`) and deletes
# its locks (`stop_holding`), the last even when the put failed. `send`:
#
#   1. On its first pass only: when the manifest `<folder>l2/<id>` is there
#      and the tree has not expired (no root under `<folder>roots/<id>/`, a
#      root `never`, or one not yet past), the tree is whole: go to 3.
#   2. Each object, a pack or a whole file, in the order of the tree: a HEAD;
#      the right length is kept; another length is deleted and written once
#      more; none is written create-only, its files read again and checked.
#      Then the list `<folder>l/<id>`, then the manifest, create-only.
#   3. The root `<folder>roots/<id>/<never or the time to live's end>`.
#
# Before the list, before the manifest and before the root, a hold that has
# lapsed is taken again and the pass starts over, looking at every object.
#
# Each request that fails with a 409, a 500 or more, or no answer is tried
# again after a wait of 100 ms, doubling to 5 s, until 60 s after its key
# first failed; any other refusal fails the put naming the key. A create
# answered 412 is looked at again: the right length was written by another.
#
# Where this put differs from the Rust release's, which keeps the same keys,
# bytes and answers:
#
#   - it sends one object at a time, where the Rust release sends 16 at once;
#   - it renews its lock at the start of a request, when five minutes have
#     passed since its last lock, where the Rust release renews from a task
#     beside the put; a request that takes over fifteen minutes lets the hold
#     lapse, and the put takes it again before its list, its manifest or its
#     root, as the Rust release does when its renewals fail;
#   - a renewal that fails and a lock it cannot delete are passed over
#     silently, where the Rust release logs a warning.
# =============================================================================

from std.collections import Optional

from tstr_codec import TreeDigest

from .folder_tree import FolderTree, PlannedObject
from .seams import Dice, Speaker, Ticks
from .store import Body, TreeStore, already_there, answer_text, tried_again
from .tree_lock import (
    AHEAD_MS,
    LAPSE_MS,
    LockKind,
    RENEW_MS,
    _decimal,
    _twenty_digits,
    counts,
    lock_name,
    parse_lock,
)

comptime BUDGET_MS: UInt64 = 60_000
"""How long a key is tried for after its first failure."""
comptime FIRST_WAIT_MS: UInt64 = 100
"""The first wait before a request is tried again."""
comptime LONGEST_WAIT_MS: UInt64 = 5_000
"""The longest wait before a request is tried again."""


def _saturating_add(a: UInt64, b: UInt64) -> UInt64:
    """`a + b`, or the largest number when that is past 64 bits."""
    if a > UInt64.MAX - b:
        return UInt64.MAX
    return a + b


def _saturating_sub(a: UInt64, b: UInt64) -> UInt64:
    """`a - b`, or 0 when `b` is larger."""
    if b > a:
        return 0
    return a - b


@fieldwise_init
struct Expiry(Copyable, Movable):
    """When a root of a put lapses: never, or at `at`, milliseconds since
    1970."""

    var never: Bool
    var at: UInt64

    def name(self) -> String:
        """The root's name: `never`, or twenty digits."""
        if self.never:
            return String("never")
        return _twenty_digits(self.at)


def root_expiry(name: String) -> Optional[UInt64]:
    """When the root named `name` lapses: the largest number for `never`, or
    its twenty digits; none for a name in any other form."""
    if name == "never":
        return UInt64.MAX
    if name.byte_length() != 20:
        return None
    for b in name.as_bytes():
        if b < 48 or b > 57:
            return None
    return _decimal(name)


@fieldwise_init
struct Done(Copyable, Movable):
    """What a put wrote: the bytes and the number of the objects it wrote
    itself (the root and locks, empty, are not counted), and its root's
    expiry."""

    var bytes: UInt64
    var objects: UInt64
    var expiry: Expiry


struct Tries(Movable):
    """The tries of one key: when it first failed, and the next wait."""

    var key: String
    var first: Optional[UInt64]
    var wait: UInt64

    def __init__(out self, key: String):
        self.key = key.copy()
        self.first = None
        self.wait = FIRST_WAIT_MS

    def failed[T: Ticks](mut self, said: String, mut ticks: T) raises:
        """After the refusal `said`: waits to try again, or raises the failure
        of the key, at once for a refusal not tried again and after 60 s of
        tries for one that is."""
        if not tried_again(said):
            raise Error(String(self.key, ": ", answer_text(said)))
        var now = ticks.now_ms()
        if not self.first:
            self.first = now
        var left = _saturating_sub(BUDGET_MS, _saturating_sub(now, self.first.value()))
        if left == 0:
            raise Error(String(self.key, ": ", answer_text(said), ", and so for ", BUDGET_MS // 1000, " s of tries"))
        ticks.sleep_ms(min(self.wait, left))
        self.wait = min(self.wait * 2, LONGEST_WAIT_MS)


struct Put[S: TreeStore, T: Ticks, D: Dice, P: Speaker](Movable):
    """A put to the store `store` of trees whose keys are under the folder
    `prefix`, holding locks of the kind `kind`, on the clock `ticks`, the dice
    `dice`, saying its notices on `speaker`."""

    var store: Self.S
    var ticks: Self.T
    var dice: Self.D
    var speaker: Self.P
    var prefix: String
    var kind: LockKind
    var _keys: List[String]
    var _last: UInt64
    var _lapsed: Bool
    var _holding: Bool
    var _may_not_delete: Bool
    var _renewing: Bool

    def __init__(
        out self, var store: Self.S, var ticks: Self.T, var dice: Self.D, var speaker: Self.P, prefix: String, kind: LockKind
    ):
        self.store = store^
        self.ticks = ticks^
        self.dice = dice^
        self.speaker = speaker^
        self.prefix = prefix.copy()
        self.kind = kind
        self._keys = List[String]()
        self._last = 0
        self._lapsed = False
        self._holding = False
        self._may_not_delete = False
        self._renewing = False

    # ---- the whole put -------------------------------------------------------

    def put(mut self, root: String, tree: FolderTree, ttl_s: Optional[UInt64]) raises -> Done:
        """Takes the lock, sends `tree`, made of the folder `root`, with a root
        that lapses `ttl_s` seconds from now (never for none), and deletes
        its locks, whether the put succeeded or not."""
        try:
            _ = self.acquire()
            var done = self.send(root, tree, ttl_s)
            self.stop_holding()
            return done^
        except e:
            self.stop_holding()
            raise e^

    def send(mut self, root: String, tree: FolderTree, ttl_s: Optional[UInt64]) raises -> Done:
        """Sends `tree` (see the header); its lock, if it holds one, is taken
        again when it lapsed."""
        var id = tree.id.hex()
        var manifest = String(self.prefix, "l2/", id)
        var list = String(self.prefix, "l/", id)
        var bytes = UInt64(0)
        var objects = UInt64(0)
        var trust = True
        while True:
            var whole = trust and self._whole(manifest, id)
            trust = False
            var again = False
            if not whole:
                for i in range(len(tree.objects)):
                    ref planned = tree.objects[i]
                    if self._write(planned.key, planned.size, planned.sha256, True, root, planned.copy(), List[UInt8]()):
                        bytes += planned.size
                        objects += 1
                for step in range(2):
                    if self._lapsed_taken():
                        again = True
                        break
                    var key = list.copy() if step == 0 else manifest.copy()
                    var held = tree.list.copy() if step == 0 else tree.manifest.copy()
                    var size = UInt64(len(held))
                    var sha = TreeDigest.of(Span(held))
                    if self._write(key, size, sha, False, String(), None, held^):
                        bytes += size
                        objects += 1
            if again or self._lapsed_taken():
                continue
            var expiry = Expiry(True, 0)
            if ttl_s:
                var ms = ttl_s.value() * 1000 if ttl_s.value() <= UInt64.MAX // 1000 else UInt64.MAX
                expiry = Expiry(False, _saturating_add(self.ticks.now_ms(), ms))
            self._create_empty(String(self.prefix, "roots/", id, "/", expiry.name()))
            return Done(bytes, objects, expiry^)

    def _whole(mut self, manifest: String, id: String) raises -> Bool:
        """Whether the tree `id` is whole: its manifest is there and it has not
        expired."""
        if not self._look(manifest):
            return False
        var under = String(self.prefix, "roots/", id, "/")
        var names = self._names(under)
        var now = self.ticks.now_ms()
        var roots = 0
        for i in range(len(names)):
            var expiry = root_expiry(String(names[i][byte = under.byte_length() :]))
            if not expiry:
                continue
            roots += 1
            if expiry.value() >= now:
                return True
        return roots == 0

    # ---- requests, tried again ----------------------------------------------

    def _look(mut self, key: String) raises -> Optional[UInt64]:
        """The length of the object at `key`, none for none."""
        var tries = Tries(key)
        while True:
            self._poll()
            try:
                return self.store.length(key)
            except e:
                tries.failed(String(e), self.ticks)

    def _remove(mut self, key: String) raises:
        """Deletes the object at `key`."""
        var tries = Tries(key)
        while True:
            self._poll()
            try:
                self.store.remove(key)
                return
            except e:
                tries.failed(String(e), self.ticks)

    def _names(mut self, prefix: String) raises -> List[String]:
        """Every key under `prefix`, every page read."""
        var names = List[String]()
        var after = Optional[String](None)
        var tries = Tries(prefix)
        while True:
            self._poll()
            try:
                var page = self.store.page(prefix, after)
                for i in range(len(page.keys)):
                    names.append(page.keys[i].copy())
                if not page.next:
                    return names^
                after = page.next.copy()
            except e:
                tries.failed(String(e), self.ticks)

    def _create_empty(mut self, key: String) raises:
        """Writes the empty object `key` create-only: written, or there
        already."""
        var none = List[UInt8]()
        _ = self._write(key, 0, TreeDigest.of(Span(none)), False, String(), None, none^)

    def _write(
        mut self,
        key: String,
        size: UInt64,
        sha256: TreeDigest,
        look_first: Bool,
        root: String,
        planned: Optional[PlannedObject],
        held: List[UInt8],
    ) raises -> Bool:
        """Writes `size` bytes of SHA-256 `sha256` at `key`, the files of
        `planned` under `root` or else `held`: whether this put wrote them
        (false when the right length was there)."""
        var tries = Tries(key)
        var look = look_first
        var deleted = False
        while True:
            if look:
                self._poll()
                var found: Optional[UInt64]
                try:
                    found = self.store.length(key)
                except e:
                    tries.failed(String(e), self.ticks)
                    continue
                if found and found.value() == size:
                    return False
                if found and deleted:
                    raise Error(
                        String(key, ": the object there is ", found.value(), " bytes after it was deleted, not ", size)
                    )
                if found:
                    self._poll()
                    try:
                        self.store.remove(key)
                        deleted = True
                    except e:
                        tries.failed(String(e), self.ticks)
                        continue
            look = True
            var body = Body(root, planned.value()) if planned else Body(held.copy())
            self._poll()
            try:
                self.store.create(key, size, body, sha256)
                return True
            except e:
                if body.fault:
                    raise Error(body.fault.value())
                var said = String(e)
                if not already_there(said):
                    tries.failed(said, self.ticks)

    # ---- the lock -----------------------------------------------------------

    def acquire(mut self) raises -> List[String]:
        """Takes the lock: writes a lock, lists the locks, and holds it if no
        lock of the other kind counts; else deletes its own, says so, waits a
        random while and tries again. The keys of the listing that found
        none."""
        while True:
            self.stop_holding()
            self._write_lock(self.ticks.now_ms())
            var under = String(self.prefix, "locks/")
            var keys = self._names(under)
            var now = self.ticks.now_ms()
            var busy = False
            for i in range(len(keys)):
                var lock = parse_lock(String(keys[i][byte = under.byte_length() :]))
                if lock and lock.value().kind == self.kind.other() and counts(lock.value().expiry, now):
                    busy = True
            if not busy:
                self._holding = True
                return keys^
            self.stop_holding()
            self.speaker.print_err(String(self.kind.verb(), ": ", self.kind.waiting()))
            var shortest = self.kind.shortest_wait_ms()
            var span = self.kind.longest_wait_ms() - shortest + 1
            self.ticks.sleep_ms(shortest + self.dice.draw() % span)

    def stop_holding(mut self):
        """Lets the lock go: deletes every lock of its own."""
        self._holding = False
        self._let_go(0)

    def _write_lock(mut self, now: UInt64) raises:
        """Writes a new lock of its own, lapsing half an hour from `now`."""
        var key = String(self.prefix, "locks/", lock_name(self.kind, _saturating_add(now, AHEAD_MS), self.dice.draw()))
        self._create_empty(key)
        self._keys.append(key^)
        self._last = now
        self._lapsed = False

    def _let_go(mut self, keep: Int):
        """Deletes its locks but the newest `keep`; after a 403 to a delete it
        deletes none again, and lets them lapse."""
        var going = List[String]()
        while len(self._keys) > keep:
            going.append(self._keys.pop(0))
        for i in range(len(going)):
            if self._may_not_delete:
                return
            try:
                self._remove(going[i])
            except e:
                if String(e).endswith(": store answered 403"):
                    self._may_not_delete = True

    def _poll(mut self):
        """At the start of a request: marks the hold lapsed after fifteen
        minutes with no new lock, and writes a new lock after five."""
        if not self._holding or self._lapsed or self._renewing:
            return
        var now = self.ticks.now_ms()
        var since = _saturating_sub(now, self._last)
        if since > LAPSE_MS:
            self._lapsed = True
            return
        if since < RENEW_MS:
            return
        self._renewing = True
        try:
            self._write_lock(now)
            self._let_go(1)
        except:
            pass
        self._renewing = False

    def _lapsed_taken(mut self) raises -> Bool:
        """Whether the hold had lapsed; then the lock is taken again."""
        if not self._holding:
            return False
        if _saturating_sub(self.ticks.now_ms(), self._last) > LAPSE_MS:
            self._lapsed = True
        if not self._lapsed:
            return False
        _ = self.acquire()
        return True
