# =============================================================================
# node_settings.mojo: what each part of a serving node is given, read from the
# settings of its node file (tierstore_config's `Settings`, as `load_checked`
# made them; the keys are those of crates/tierstore/docs/configuration.md).
#
#   - `cold_store_of`: the S3 upstream of `[cold_store]`: its endpoints and
#     bucket, its region (`us-east-1` when the file gives none, as the Rust
#     release signs), the id and secret of its `credentials_file` (read as the
#     key files of the front are, with their checks of owner and mode), and
#     `server.s3_request_timeout`. Only `credential_source = "file"` is
#     served: the other sources need a credentials chain this release does
#     not have, and are refused by name.
#   - `trees_config_of`: the tree store's settings (`[trees]` and the folder
#     of `[content_addressed]`).
#   - `provider_settings_of`: the mount provider's: the mount point it answers
#     directories under (the fs interface's), and `trees.max_sources`.
#   - `cache_dir_of`: `local_cache.path`.
#   - `start_line`: the line a start writes to standard output once it
#     serves, the Rust release's (crates/tierstore/src/server/cache_cli.rs):
#     `tierstore <version> listen=<addresses> mode=<mode> commit=<commit>`,
#     the addresses of the S3 front joined by `,`, and the mode
#     `write-through-cache` or `read-cache` by `local_cache.write_through`.
#     The black-box driver, and an operator, read it.
# =============================================================================

from tierstore_cache import TreesConfig
from tierstore_config import HostFacts, Settings
from tierstore_config.keys import read_access_key
from tierstore_trees import ProviderSettings
from tierstore_upstream import S3Store
from tstree_codec import MAX_TREE_LIST_BYTES

comptime DEFAULT_REGION = "us-east-1"
"""The region of an upstream whose `[cold_store]` names none."""


def cache_dir_of(settings: Settings) raises -> String:
    """The cache directory, `local_cache.path`."""
    return settings.text("local_cache.path")


def cold_store_of(settings: Settings, host: HostFacts) raises -> S3Store:
    """The S3 upstream `[cold_store]` names (the module header). Raises the
    refusal of a credential source this release does not serve and of a
    credentials file that cannot be read or is not a key file."""
    var source = settings.text("cold_store.credential_source")
    if source != "file":
        raise Error(
            String(
                "cold_store.credential_source: ",
                source,
                " is not served by this release of the Mojo tierstore: give credentials_file",
            )
        )
    var key = read_access_key(
        String("cold_store.credentials_file"), settings.text("cold_store.credentials_file"), host
    )
    var region = String(DEFAULT_REGION)
    if settings.has("cold_store.region"):
        region = settings.text("cold_store.region")
    return S3Store(
        settings.list("cold_store.endpoints"),
        settings.text("cold_store.bucket"),
        region^,
        key.id.copy(),
        key.secret.copy(),
        Int(settings.number("server.s3_request_timeout")),
    )


def trees_config_of(settings: Settings) raises -> TreesConfig:
    """The tree store's settings: `trees.enabled`, `trees.ttl`,
    `trees.ttl_max`, `trees.max_bytes`, `trees.max_placements`, and the whole
    objects of the content-addressed folder, `<content_addressed.prefix>l/`."""
    return TreesConfig(
        enabled=settings.flag("trees.enabled"),
        ttl_ms=settings.number("trees.ttl"),
        ttl_max_ms=settings.number("trees.ttl_max"),
        max_bytes=settings.number("trees.max_bytes"),
        max_placements=Int(settings.number("trees.max_placements")),
        objects_prefix=String(settings.text("content_addressed.prefix"), "l/"),
    )


def provider_settings_of(settings: Settings) raises -> ProviderSettings:
    """The mount provider's settings: the fs interface's mount point, which a
    Mount answers directories under, and `trees.max_sources`."""
    return ProviderSettings(
        settings.text("fs.mountpoint"),
        Int(settings.number("trees.max_sources")),
        UInt64(MAX_TREE_LIST_BYTES),
    )


def has_mount(settings: Settings) -> Bool:
    """Whether the node file has an `fs` interface (and so the mount and its
    provider: the file is refused with a provider and no `fs` interface)."""
    return settings.has("fs.mountpoint")


def mode_of(settings: Settings) raises -> String:
    """`write-through-cache` or `read-cache`, by `local_cache.write_through`."""
    return String("write-through-cache") if settings.flag("local_cache.write_through") else String("read-cache")


def start_line(version: String, commit: String, addresses: List[String], mode: String) -> String:
    """The start line (the module header), with its newline."""
    return String("tierstore ", version, " listen=", ",".join(addresses), " mode=", mode, " commit=", commit, "\n")
