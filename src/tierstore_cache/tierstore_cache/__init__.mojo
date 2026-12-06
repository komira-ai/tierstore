"""`tierstore_cache`: the local cache of the Mojo tierstore.

Modules:
  - sidecar.mojo : `Sidecar` and `Origin`, the sidecar of an entry of the
                   cache's `obj/` directory; `parse_sidecar` reads its bytes
                   and `Sidecar.to_json` writes them, as the Rust release
                   reads and writes them (docs/stored-formats.md, "Cache
                   sidecar").

Every error raised by this package starts with `SidecarError:`. The public
API takes and returns owned values only (`String`, `UInt64`, the structs);
no pointers.
"""

from .sidecar import Origin, Sidecar, parse_sidecar
