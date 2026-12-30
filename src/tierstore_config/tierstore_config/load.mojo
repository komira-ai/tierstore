# =============================================================================
# load.mojo: a node file, from its path to its settings.
#
# In the Rust release's order (`load_noting`, `settings_with_host`,
# `settings`, `CacheSettings::new`):
#
# 1. the text is read and parsed as TOML; a syntax error names its line and
#    column;
# 2. the host id is read from hostkeeper's facts file, when the file names
#    the node by `proxy_id_from_facts`;
# 3. a key that looks like a secret is refused (scan.mojo), and then a part
#    of the Rust release this release does not serve;
# 4. `[content_addressed]` and `[trees]`; the note that
#    `local_cache.fill_socket` is ignored; the interfaces;
# 5. the shape: a cache node, `[local_cache]` over an s3 `[cold_store]`;
# 6. its tables: the policies, `[server]`, the cold tier, the cache, the
#    sockets against the cache, the fs interface;
# 7. the memory the pools ask for (memory.mojo);
# 8. on success alone, a warning for each key no release knows.
#
# A refusal is `config file {path}: {key}: {why}`; a note found before it
# (the fill_socket note) is printed before it.
# =============================================================================

from std.collections import Optional
from std.os.path import exists, isdir

from toml import TomlKind, TomlValue, parse_toml

from .cache import (
    check_outside_cache,
    read_cold_store,
    read_content_addressed,
    read_local_cache,
    read_policies,
    read_trees,
)
from .errors import refusal
from .fs import check_provider_socket, read_fs
from .host import HostFacts
from .interfaces import read_interfaces
from .memory import check_memory
from .reader import Section, doc_table
from .scan import find_secret, refuse_parts_not_served, unknown_key_line, unknown_keys
from .server import RunFlags, facts_path, read_host_id, read_server
from .settings import Settings

comptime FILL_SOCKET_NOTE = "tierstore: local_cache.fill_socket is ignored: no fill socket is served, the file system of an fs interface calls the cache in this process"
comptime NO_COLD = "the file needs [cold_store]: with [hot_store] (the storage-node shape), with [local_cache] (the cache-node shape), with both, or alone (a node over the cold tier)"


struct Loaded(Copyable, Movable):
    """A node file that loaded: its settings, and the lines to print on
    standard error (notes, then a warning for each key no release knows);
    for a start (`load_checked`), the text of the file it read."""

    var settings: Settings
    var notes: List[String]
    var text: String
    """The text `load_checked` read, whose digest `/metricz` carries;
    empty from `load_config`."""

    def __init__(out self):
        self.settings = Settings()
        self.notes = List[String]()
        self.text = String()


def read_text(path: String) raises -> String:
    """The text of the file at `path`; a refusal says why it cannot be read,
    as `reading the config file {path}: {why}`."""
    if isdir(path):
        raise Error(String("reading the config file ", path, ": Is a directory (os error 21)"))
    try:
        with open(path, "r") as f:
            return f.read()
    except e:
        var why = String(e) if exists(path) else String("No such file or directory (os error 2)")
        raise Error(String("reading the config file ", path, ": ", why))


def _settings(doc: TomlValue, host: HostFacts, host_id: Optional[String], flags: RunFlags, mut loaded: Loaded) raises:
    ref settings = loaded.settings
    read_content_addressed(doc, settings)
    var server = doc_table(doc, "server")
    if not server:
        raise refusal("server", "missing field `server`")
    read_trees(doc, settings)
    var cache = doc_table(doc, "local_cache")
    if cache and cache.value().has("fill_socket"):
        loaded.notes.append(FILL_SOCKET_NOTE)
    var found = read_interfaces(doc, server.value(), settings)
    var cold = doc_table(doc, "cold_store")
    if not cold:
        raise refusal("hot_store, cold_store, local_cache", NO_COLD)
    if not cache:
        raise refusal(
            "cold_store",
            "is not served by this release (a node over the cold tier, with no [local_cache]); a node whose file has it stays on a release that serves it",
        )
    var acks = read_policies(doc, settings)
    read_server(server.value(), host_id, host.state_dir, flags, settings)
    read_cold_store(cold.value(), settings)
    read_local_cache(cache.value(), acks, settings)
    check_outside_cache(settings, "server.handoff_socket")
    check_provider_socket(settings)
    if found.fs:
        read_fs(found.fs_at, found.fs.value(), host, settings)
    check_memory(settings, host)


def load_text(text: String, host: HostFacts, flags: RunFlags, mut loaded: Loaded) raises:
    """Loads the text of a node file into `loaded` (see the header); raises
    the refusal `{key}: {why}`, with the notes found before it in
    `loaded`."""
    var doc: TomlValue
    try:
        doc = parse_toml(text.as_bytes())
    except e:
        raise Error(String(e))
    var host_id = Optional[String](None)
    if doc.has("server") and doc.get("server").kind() == TomlKind.TABLE:
        var facts = facts_path(Section("server", doc.get("server")))
        if facts:
            host_id = read_host_id(facts.value())
    find_secret("", doc)
    refuse_parts_not_served(doc)
    _settings(doc, host, host_id, flags, loaded)
    for key in unknown_keys(doc):
        loaded.notes.append(unknown_key_line(key))


def load_config(path: String, host: HostFacts, flags: RunFlags) raises -> Loaded:
    """The node file at `path`, loaded for `host` with the run's `flags`.
    Raises the refusal `tierstore` prints after its name: `config file
    {path}: {key}: {why}`, or `reading the config file {path}: {why}`."""
    var loaded = Loaded()
    var text = read_text(path)
    try:
        load_text(text, host, flags, loaded)
    except e:
        raise Error(String("config file ", path, ": ", e))
    return loaded^
