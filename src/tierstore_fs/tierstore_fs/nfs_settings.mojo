# =============================================================================
# nfs_settings.mojo: what the NFS front is served and mounted with, from the
# node file's `fs` interface (the Rust release's crates/tierstore/src/server/
# treefs/nfs/config.rs). src/tierstore_config loads and checks the keys; this
# reads the values it put:
#
#   fs.mountpoint             where the export is mounted
#   fs.runtime_dir            where the address of the mount is noted
#   fs.nfs.listen             the loopback address the front serves on
#   fs.nfs.mount              whether the front mounts its export
#   fs.nfs.mount_user         the user the mount is made as (the process's
#                             own when it is not given)
#   fs.nfs.mount_wait         how long the mount is tried for
#   fs.nfs.mount_retry        the wait between two tries
#   fs.nfs.fd_cache_shards    the shards of the open files kept
#   fs.nfs.fd_cache_per_shard the open files each shard keeps
#   fs.nfs.jukebox_after      how long a READ waits for its fill before it is
#                             answered NFS3ERR_JUKEBOX (the client asks again)
#   fs.nfs.dead_timeout       when the kernel ends a mount that does not answer
#   fs.nfs.unmount_wait       the longest any command of the mount runs
# =============================================================================

from tierstore_config import Settings


@fieldwise_init
struct NfsSettings(Copyable, Movable):
    """The NFS front's settings (the module header); durations in
    milliseconds."""

    var mountpoint: String
    var runtime_dir: String
    var listen: String
    var mount: Bool
    var mount_user: Optional[String]
    var mount_wait_ms: Int
    var mount_retry_ms: Int
    var fd_cache_shards: Int
    var fd_cache_per_shard: Int
    var jukebox_after_ms: Int
    var dead_timeout_ms: Int
    var unmount_wait_ms: Int

    @staticmethod
    def of(settings: Settings) raises -> NfsSettings:
        """The settings of a node file src/tierstore_config loaded."""
        var user = Optional[String](None)
        if settings.has("fs.nfs.mount_user"):
            user = settings.text("fs.nfs.mount_user")
        return NfsSettings(
            settings.text("fs.mountpoint"),
            settings.text("fs.runtime_dir"),
            settings.text("fs.nfs.listen"),
            settings.flag("fs.nfs.mount"),
            user^,
            Int(settings.number("fs.nfs.mount_wait")),
            Int(settings.number("fs.nfs.mount_retry")),
            Int(settings.number("fs.nfs.fd_cache_shards")),
            Int(settings.number("fs.nfs.fd_cache_per_shard")),
            Int(settings.number("fs.nfs.jukebox_after")),
            Int(settings.number("fs.nfs.dead_timeout")),
            Int(settings.number("fs.nfs.unmount_wait")),
        )
