# =============================================================================
# memory_store.mojo: a `TreeStore` in memory for the tests of the put
# (crates/tierstore/src/server/verbs/tree_testing.rs, `Store`).
#
# It holds objects by key, logs every request as `<VERB> <key> <status>`
# (HEAD, CREATE, DELETE, LIST, GET, the key of a listing its prefix), and answers
# from a script: `answer_once` answers the next request of a verb on a key
# with a status, `refuse` answers every request of a verb (any verb for "")
# on a key under a prefix (any key for "") with a status. A refusal is raised
# in the form komira's S3 store raises it, `StoreError[<KIND>] ... status=<n>`.
# A create of a key that holds an object is answered 412, ALREADY_EXISTS; a
# body that ends with an error or is not its size and SHA-256 stores nothing.
# =============================================================================

from std.collections import Dict, Optional

from tstr_codec import TreeDigest

from .folder_tree import _bytes_before, _stable_order
from .store import Body, Fetched, KeyPage, ObjectReader, TreeStore


@fieldwise_init
struct _Answer(Copyable, Movable):
    var verb: String
    var key: String
    var status: Int


def _kind_of(status: Int) -> String:
    if status == 403:
        return String("PERMISSION_DENIED")
    if status == 409:
        return String("CONFLICT")
    if status == 412:
        return String("ALREADY_EXISTS")
    if status >= 500:
        return String("TRANSPORT")
    return String("MALFORMED")


struct MemoryStore(Movable, ObjectReader, TreeStore):
    """Objects in memory, a log of the requests, and scripted answers."""

    var _objects: Dict[String, List[UInt8]]
    var _once: List[_Answer]
    var _always: List[_Answer]
    var _keep_deleted: Bool
    var log: List[String]
    """Every request, `<VERB> <key> <status>`, in order."""
    var page_size: Int
    """The most keys of a page of a listing."""

    def __init__(out self):
        self._objects = Dict[String, List[UInt8]]()
        self._once = List[_Answer]()
        self._always = List[_Answer]()
        self._keep_deleted = False
        self.log = List[String]()
        self.page_size = 1000

    # ---- the script ----------------------------------------------------------

    def answer_once(mut self, verb: String, key: String, status: Int):
        """Answers the next `verb` request on `key` with `status`."""
        self._once.append(_Answer(verb, key, status))

    def refuse(mut self, verb: String, prefix: String, status: Int):
        """Answers every `verb` request (any, for "") on a key under `prefix`
        with `status`."""
        self._always.append(_Answer(verb, prefix, status))

    def clear_answers(mut self):
        """Forgets every scripted answer."""
        self._once = List[_Answer]()
        self._always = List[_Answer]()

    def keep_deleted(mut self):
        """Answers each delete 204 and keeps the object."""
        self._keep_deleted = True

    def plant(mut self, key: String, var bytes: List[UInt8]):
        """Puts `bytes` at `key` with no request logged."""
        self._objects[key] = bytes^

    def forget(mut self, key: String):
        """Takes the object at `key` away with no request logged."""
        _ = self._objects.pop(key, List[UInt8]())

    # ---- what it holds -------------------------------------------------------

    def holds(self, key: String) -> Bool:
        """Whether an object is at `key`."""
        return key in self._objects

    def bytes_of(self, key: String) raises -> List[UInt8]:
        """The bytes at `key`; raises when there is none."""
        var found = self._objects.get(key)
        if not found:
            raise Error(String("the store holds nothing at ", key))
        return found.value().copy()

    def keys(self) -> List[String]:
        """Every key, bytewise in order."""
        return self.keys_under("")

    def keys_under(self, prefix: String) -> List[String]:
        """The keys under `prefix`, bytewise in order."""
        var found = List[String]()
        for entry in self._objects.items():
            if entry.key.startswith(prefix):
                found.append(entry.key.copy())
        var order = _stable_order(found)
        var out = List[String](capacity=len(found))
        for i in range(len(order)):
            out.append(found[order[i]].copy())
        return out^

    # ---- the requests --------------------------------------------------------

    def _scripted(mut self, verb: String, key: String) -> Int:
        """The status the script answers `verb` on `key` with, 0 for none."""
        for i in range(len(self._once)):
            if self._once[i].verb == verb and self._once[i].key == key:
                var status = self._once[i].status
                _ = self._once.pop(i)
                return status
        for rule in self._always:
            if (rule.verb.byte_length() == 0 or rule.verb == verb) and key.startswith(rule.key):
                return rule.status
        return 0

    def _answer(mut self, verb: String, key: String, status: Int) -> Error:
        """Logs a refusal and gives the error it raises."""
        self.log.append(String(verb, " ", key, " ", status))
        return Error(String("StoreError[", _kind_of(status), "] ", verb, " mem://", key, " status=", status))

    def length(mut self, key: String) raises -> Optional[UInt64]:
        var status = self._scripted("HEAD", key)
        if status != 0:
            raise self._answer("HEAD", key, status)
        var found = self._objects.get(key)
        if not found:
            self.log.append(String("HEAD ", key, " 404"))
            return None
        self.log.append(String("HEAD ", key, " 200"))
        return UInt64(len(found.value()))

    def read(mut self, key: String, most: UInt64) raises -> Fetched:
        var status = self._scripted("GET", key)
        if status != 0:
            raise self._answer("GET", key, status)
        var found = self._objects.get(key)
        if not found:
            self.log.append(String("GET ", key, " 404"))
            return Fetched.missing()
        if UInt64(len(found.value())) > most:
            # As the S3 store: a HEAD that finds it too large, and no GET.
            self.log.append(String("HEAD ", key, " 200"))
            return Fetched.too_large()
        self.log.append(String("GET ", key, " 200"))
        return Fetched(True, False, found.value().copy())

    def create(mut self, key: String, size: UInt64, mut body: Body, sha256: TreeDigest) raises:
        var status = self._scripted("CREATE", key)
        if status != 0:
            raise self._answer("CREATE", key, status)
        if key in self._objects:
            raise self._answer("CREATE", key, 412)
        var bytes = List[UInt8]()
        var chunk = List[UInt8](length=1 << 16, fill=0)
        while True:
            var n: Int
            try:
                n = body.read_chunk(Span(chunk))
            except e:
                self.log.append(String("CREATE ", key, " 400"))
                raise e^
            if n == 0:
                break
            bytes.extend(Span(chunk)[0:n])
        if UInt64(len(bytes)) != size or not (TreeDigest.of(Span(bytes)) == sha256):
            self.log.append(String("CREATE ", key, " 400"))
            raise Error(String("StoreError[BAD_DIGEST] CREATE mem://", key, " status=400"))
        self._objects[key] = bytes^
        self.log.append(String("CREATE ", key, " 200"))

    def remove(mut self, key: String) raises:
        var status = self._scripted("DELETE", key)
        if status != 0:
            raise self._answer("DELETE", key, status)
        if not self._keep_deleted:
            self.forget(key)
        self.log.append(String("DELETE ", key, " 204"))

    def page(mut self, prefix: String, after: Optional[String]) raises -> KeyPage:
        var status = self._scripted("LIST", prefix)
        if status != 0:
            raise self._answer("LIST", prefix, status)
        self.log.append(String("LIST ", prefix, " 200"))
        var all = self.keys_under(prefix)
        var keys = List[String]()
        var more = False
        for key in all:
            if after and not _bytes_before(after.value(), key):
                continue
            if len(keys) == self.page_size:
                more = True
                break
            keys.append(key.copy())
        var next = Optional[String](None)
        if more:
            next = keys[len(keys) - 1].copy()
        return KeyPage(keys^, next^)
