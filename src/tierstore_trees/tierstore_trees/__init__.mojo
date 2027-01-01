"""`tierstore tree put <dir>` of the Mojo tierstore (docs/design/
mojo-tierstore.md, step T1; docs/design/trees-for-users.md, section 3).

`tree_from_folder` makes the tree of a folder: its version 2 list, its id
(the list's SHA-256), its manifest and the objects that hold its files'
bytes, the same bytes as the Rust release makes. `Put` sends a tree to a
`TreeStore` under the put lock; `S3TreeStore` is the node's S3 front through
komira's `objectstore_s3`, and `MemoryStore` a store in memory for tests.
`tree_main` is the whole command on this system, `tree_main_with` the same
on the seams a test gives.

The mount provider (step T11): `MountProvider` answers Prepare, Mount,
Release and Sweep over a store it reads tree lists from (`ObjectReader`)
and the node's tree store (src/tierstore_cache); `ProviderFront` is it as
the gRPC calls of `tierstore.mount.v1` and `jobscheduler.provider.v1`;
`ProviderServer` serves them on the provider's Unix socket from a thread of
its own, runs the preparations in the background, and `ProviderGauges` is its
live counts for `/metricz`.

The tree core of `tierstore fs` (step T12): `TreeCore` answers lookup,
getattr, readlink, opendir, readdir, open, read and release on inode numbers
(and, for the NFS front of step T15, `parent` and `readdir_after`),
over the node's tree store, the trees of its placements numbered in the
table of tree numbers (`TreeTable`) and read through `PackSpans`, with the
Rust release's answers and errnos (`FsErrno`).

`tierstore mount <id> <path>` and `tierstore unmount <path>` (step T23):
`mount` shows a tree of the node's store at a path, read-only, through the
node's mount service (`MountCalls`: gRPC over the provider's Unix socket,
`UnixCalls`) and a bind mount or a link (`Mounter`: `BindMounter`,
`LinkMounter`), renews its lease and stays in the foreground until a stop
(`Waits`: SIGTERM, SIGINT); `unmount` removes the mount and releases the
tree. `mount_main` and `unmount_main` are the commands on this system,
`mount_main_with` and `unmount_main_with` the same on the seams a test gives
(`mount_testing`: the real provider called in process, a scripted service, a
fake mounter, waits that never sleep).
"""

from .folder_tree import FolderTree, ObjectKind, PlannedFile, PlannedObject, tree_from_folder, tree_within
from .fs_core import (
    Attr,
    CoreSettings,
    DirItem,
    DirSink,
    Entry,
    FileSpan,
    FsErrno,
    HeldSpan,
    Looked,
    NAMESPACE_MODE,
    PackSpans,
    TREE_TTL_S,
    TreeCore,
)
from .fs_ino import ROOT, TREES
from .fs_table import TableError, TableErrorKind, TreeTable
from .fs_tree import FsEntry, FsTree
from .memory_store import MemoryStore
from .mount_args import mount_help, parse_mount, parse_unmount, unmount_help
from .mount_grpc import UnixCalls
from .mount_node import MountNode, absolute, source_of
from .mount_service import Fault, MountCalls
from .mount_system import BindMounter, LinkMounter, Mounter, SystemMounter, Way, mounter_of, system_mounter
from .mount_verb import mount, mount_main, mount_main_with, unmount, unmount_main, unmount_main_with
from .mount_waits import SystemWaits, Waits
from .provider import MountProvider, ProviderSettings
from .provider_error import ProviderError
from .provider_front import ProviderFront
from .provider_names import SourceId
from .provider_serve import ProviderGauges, ProviderServer
from .provider_wire import (
    KeptAttempt,
    MountResponse,
    PrepareRequest,
    PrepareStep,
    Source,
    SourceRequest,
    SweepRequest,
)
from .s3_store import S3TreeStore
from .seams import (
    CountingDice,
    Dice,
    LinesSpeaker,
    Speaker,
    SystemDice,
    SystemSpeaker,
    SystemTicks,
    Ticks,
    VirtualTicks,
)
from .store import Body, Fetched, KeyPage, ObjectReader, TreeStore
from .tree_lock import LockKind
from .tree_put import Done, Expiry, Put
from .tree_verb import Limits, Node, finish_put, parse_ttl, read_node, tree_main, tree_main_with
