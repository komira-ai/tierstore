# =============================================================================
# host.mojo: what the checks read of the host they run on.
#
# The loader reads the host through `HostFacts`, never directly, so a test
# gives it a host of its own and no test reads the account files of the
# machine it runs on. The binary makes the facts of its host with
# `HostFacts.read`, from the paths and values it passes:
#
# - `euid`: the user the process runs as (geteuid). A key file must be that
#   user's.
# - `memory_bytes`: the memory the host has for the process (the binary
#   passes what komira's `host_probe` reports; 0 when it cannot tell). The
#   pools of the file must fit in it.
# - `state_dir`: the first entry of STATE_DIRECTORY, which systemd sets for
#   the unit's StateDirectory= (a platform marker, not a setting): the default
#   place of server.handoff_socket.
# - `users` and `groups`: the names of the account files (/etc/passwd and
#   /etc/group) with their ids, which `client_group` and `owner` may name.
#   The Rust release asks getent, which also sees accounts of a network
#   directory; a cache node's accounts are local, and a name these files do
#   not hold is refused by name.
# - `subuid_file`, `subgid_file`: where an `owner = { subids_of, id }` reads
#   the subordinate ids.
# - `linux`: whether the host is Linux, where alone the put directory is
#   served.
# =============================================================================

from std.collections import Dict, Optional
from std.ffi import external_call
from std.pathlib import Path
from std.sys.info import CompilationTarget


def effective_uid() -> UInt32:
    """The user this process runs as.

    FFI-BOUNDARY: geteuid(2) takes no argument and returns the id by value;
    no pointer crosses the call.
    """
    return external_call["geteuid", UInt32]()


struct AccountTable(Copyable, Movable):
    """Names of users or of groups and their ids, as /etc/passwd and
    /etc/group give them (`name:x:id:...`)."""

    var _ids: Dict[String, UInt32]

    def __init__(out self):
        self._ids = Dict[String, UInt32]()

    @staticmethod
    def parse(text: String) -> AccountTable:
        """The names of an account file; a line that is not
        `name:password:id...` is skipped, and a name given twice keeps its
        first id, as the C library's lookup finds the first."""
        var table = AccountTable()
        for line in text.split("\n"):
            var fields = String(line).split(":")
            if len(fields) < 3:
                continue
            var id = _decimal_u32(String(fields[2]))
            var name = String(fields[0])
            if not id or name.byte_length() == 0 or name in table._ids:
                continue
            table._ids[name] = id.value()
        return table^

    def add(mut self, name: String, id: UInt32):
        self._ids[name] = id

    def id_of(self, name: String) -> Optional[UInt32]:
        return self._ids.get(name)


def _decimal_u32(text: String) -> Optional[UInt32]:
    """A u32 written in decimal digits only, or none."""
    if text.byte_length() == 0 or text.byte_length() > 10:
        return None
    var value: UInt64 = 0
    for b in text.as_bytes():
        if b < 48 or b > 57:
            return None
        value = value * 10 + UInt64(b - 48)
    if value > 4_294_967_295:
        return None
    return UInt32(value)


struct HostFacts(Copyable, Movable):
    """What the loader reads of the host (see the header)."""

    var euid: UInt32
    var memory_bytes: UInt64
    var state_dir: String
    var users: AccountTable
    var groups: AccountTable
    var subuid_file: String
    var subgid_file: String
    var linux: Bool

    def __init__(out self, euid: UInt32, memory_bytes: UInt64):
        """A host with no accounts and no state directory, whose subordinate
        ids are in /etc/subuid and /etc/subgid."""
        self.euid = euid
        self.memory_bytes = memory_bytes
        self.state_dir = String()
        self.users = AccountTable()
        self.groups = AccountTable()
        self.subuid_file = String("/etc/subuid")
        self.subgid_file = String("/etc/subgid")
        self.linux = CompilationTarget.is_linux()

    @staticmethod
    def read(
        memory_bytes: UInt64, state_directory: String, passwd_file: String, group_file: String
    ) -> HostFacts:
        """The facts of the host this process runs on: its user, the memory
        and STATE_DIRECTORY the caller gives, and the accounts of the two
        files (none when a file cannot be read)."""
        var host = HostFacts(effective_uid(), memory_bytes)
        host.state_dir = String(state_directory.split(":")[0])
        host.users = AccountTable.parse(_read_or_empty(passwd_file))
        host.groups = AccountTable.parse(_read_or_empty(group_file))
        return host^


def _read_or_empty(path: String) -> String:
    try:
        return Path(path).read_text()
    except:
        return String()
