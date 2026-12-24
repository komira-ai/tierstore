"""`tierstore_cache`: the local cache of the Mojo tierstore.

Modules:
  - sidecar.mojo     : `Sidecar` and `Origin`, the sidecar of an entry of the
                       cache's `obj/` directory; `parse_sidecar` reads its
                       bytes and `Sidecar.to_json` writes them, as the Rust
                       release reads and writes them (docs/stored-formats.md,
                       "Cache sidecar").
  - pack_id.mojo     : `PackId` and `PackRoot`, what names an entry of the
                       cache's `packs-v2/` directory, and `HolderId`.
  - pack_layout.mojo : where an entry's files are
                       (`<cache>/packs-v2/<aa>/<bb>/<hash>.pack`, `.jnl`,
                       `.meta`): `entry_file_hash`, `entry_paths` and
                       `EntryPaths` (docs/stored-formats.md, "Cache entry").
  - cells.mojo       : the 1 MiB cells of a pack and `CellState`.
  - pack_entry.mojo  : `PackEntry`, one pack's cells in its locked, sparse
                       data file: claim, publish, read, holds, remove.
  - entry_store.mojo : `EntryStore`, the entries of one cache directory.

Every error raised by this package starts with `SidecarError:` (the
sidecar) or `EntryError:` (the entries of `packs-v2/`). The public API takes
and returns owned values only (`String`, the integers, the structs) and
borrowed spans of bytes; no pointers.
"""

from .cells import CELL_BYTES, CellState, cell_count
from .entry_store import EntryStore
from .pack_entry import PackEntry
from .pack_id import HolderId, PackId, PackRoot
from .pack_layout import (
    DATA_SUFFIX,
    EntryPaths,
    JOURNAL_SUFFIX,
    PACKS_DIR,
    SNAPSHOT_SUFFIX,
    SNAPSHOT_TEMP_SUFFIX,
    entry_file_hash,
    entry_paths,
)
from .sidecar import Origin, Sidecar, parse_sidecar
