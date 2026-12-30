# =============================================================================
# provider_testing.mojo: the rig the tests of the mount provider run on (the
# Rust release's crates/tierstore/src/server/provider/testing.rs, `Rig`).
#
# A rig is a provider over a `MemoryStore` that holds the tree of a small
# folder as its put leaves it: its version 2 list at `cas/l/<id>` (the ref)
# and its L2 sidecar at `cas/l2/<id>`; a tree store over a folder of the
# test's scratch folder; and a clock at a fixed time that a test moves on.
# Its folder is the Rust fixture's tree: `bin/tool` (1000 bytes, mode 0755),
# `bin/other` (2000 bytes), `lib/deep/data` (3000 bytes), the empty folder
# `empty`, the link `link` to `bin/tool` and the empty file `zero`.
#
# Nothing but the tests and the README examples calls it.
# =============================================================================

from std.collections import Optional
from std.os import makedirs

from libc.at_calls import at_cwd, symlinkat
from tierstore_cache import TreeStore as NodeTrees, TreesConfig
from tierstore_cache.tree_store_testing import AllHeld
from tstr_codec import TreeDigest

from .folder_tree import FolderTree, tree_from_folder
from .memory_store import MemoryStore
from .provider import MountProvider, ProviderSettings
from .provider_error import ProviderError
from .provider_names import SourceId
from .provider_wire import Source
from .seams import VirtualTicks
from .testing import fixture_bytes, scratch, write_file

comptime AGENT = "agent-1"
"""The agent of the sources of a rig."""

comptime MOUNT = "/run/tierstore/fs"
"""The mount of a rig's provider."""

comptime START_MS: UInt64 = 1_000_000_000
"""The time a rig's clock starts at, in Unix milliseconds."""

comptime HOUR_MS: UInt64 = 3_600_000

comptime RigProvider = MountProvider[MemoryStore, VirtualTicks]
"""The provider of a rig."""


def source(run: String, index: UInt32, attempt: UInt64 = 0) -> Optional[Source]:
    """The source `index` of the run `run` of the agent `AGENT`, of the
    attempt `attempt` (0: none)."""
    return Source(String(AGENT), run, index, attempt)


def place_of(run: String, index: UInt32, attempt: UInt64 = 0) -> String:
    """The path under the mount of a source of `AGENT`."""
    return SourceId(String(AGENT), run, index, attempt).path()


def path_of(run: String, index: UInt32, attempt: UInt64 = 0) -> String:
    """The directory a Mount of a source of `AGENT` answers."""
    return String(MOUNT, "/", place_of(run, index, attempt))


def make_folder(root: String) raises:
    """The rig's folder at `root`."""
    write_file(String(root, "/bin/tool"), fixture_bytes(1, 1000), 0o755)
    write_file(String(root, "/bin/other"), fixture_bytes(2, 2000), 0o644)
    write_file(String(root, "/lib/deep/data"), fixture_bytes(3, 3000), 0o644)
    makedirs(String(root, "/empty"), exist_ok=True)
    symlinkat("bin/tool", at_cwd(), String(root, "/link"))
    write_file(String(root, "/zero"), List[UInt8](), 0o644)


def refusal_of(code: UInt8, reason: String) -> String:
    """How the tests write a refusal: `<status> <reason>`."""
    return String(code, " ", reason)


def said(error: ProviderError) -> String:
    """A refusal of the provider as the tests write it."""
    return refusal_of(error.code, error.reason)


struct Rig(Movable):
    """A provider over the tree of the rig's folder."""

    var root: String
    var tree: FolderTree
    var key: String
    var sidecar: String
    var provider: RigProvider

    def __init__(
        out self,
        name: String,
        config: TreesConfig = TreesConfig(),
        settings: ProviderSettings = ProviderSettings.defaults(),
        owned: Bool = True,
    ) raises:
        """A rig in the scratch folder `name`, whose tree store has `config`
        and is opened as its owner when `owned`."""
        self.root = scratch(name)
        var folder = String(self.root, "/folder")
        make_folder(folder)
        self.tree = tree_from_folder(folder, "cas/")
        self.key = String("cas/l/", self.tree.id.hex())
        self.sidecar = String("cas/l2/", self.tree.id.hex())
        var store = MemoryStore()
        store.plant(self.key, self.tree.list.copy())
        store.plant(self.sidecar, self.tree.manifest.copy())
        var trees = NodeTrees.open(String(self.root, "/cache"), config, owned, START_MS, AllHeld())
        self.provider = RigProvider(store^, trees^, VirtualTicks(START_MS), settings.copy())

    def restarted(mut self, owned: Bool = True) raises:
        """The rig as a restart leaves it: a new provider, which holds no
        source, over the tree store read again from its folder and a store
        with the same objects, at the same time."""
        var now = self.provider.ticks().now
        var config = self.provider.trees().config()
        var store = MemoryStore()
        for key in self.provider.reader().keys():
            store.plant(key, self.provider.reader().bytes_of(key))
        var trees = NodeTrees.open(String(self.root, "/cache"), config, owned, now, AllHeld())
        self.provider = RigProvider(store^, trees^, VirtualTicks(now), ProviderSettings.defaults())

    def later(mut self, ms: UInt64):
        """Moves the clock on by `ms`."""
        self.provider.ticks().now += ms

    def gets(mut self, key: String) -> Int:
        """How many reads of `key` the store was asked."""
        var count = 0
        var wanted = String("GET ", key, " ")
        for line in self.provider.reader().log:
            if line.startswith(wanted):
                count += 1
        return count

    def mounted(mut self, run: String, index: UInt32, attempt: UInt64 = 0) raises -> String:
        """Prepares the source with the rig's ref and mounts it."""
        self.provider.prepare(source(run, index, attempt), self.key, 1)
        return self.provider.mount(source(run, index, attempt))

    def mount_said(mut self, src: Optional[Source]) -> String:
        """What a Mount of `src` answers: its directory, or its refusal."""
        try:
            return self.provider.mount(src)
        except e:
            return said(e)

    def prepare_said(mut self, src: Optional[Source], tree_ref: String, mode: Int32 = 1) -> String:
        """What a Prepare answers: `ok`, or its refusal."""
        try:
            self.provider.prepare(src, tree_ref, mode)
        except e:
            return said(e)
        return String("ok")

    def release_said(mut self, src: Optional[Source]) -> String:
        """What a Release answers: `ok`, or its refusal."""
        try:
            self.provider.release(src)
        except e:
            return said(e)
        return String("ok")

    def paths(mut self) -> List[String]:
        """The paths under the mount the tree store holds placements at."""
        return self.provider.trees().fs_paths(self.provider.ticks().now)
