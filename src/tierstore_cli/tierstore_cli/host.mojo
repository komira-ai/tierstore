# =============================================================================
# host.mojo: the host a check of a node file is made on.
#
# `host_from` reads it from the files it is given: the memory of the host is
# the `MemTotal` of a meminfo file (0, unknown, when there is no such file or
# line, as on macOS: the check then skips the host's memory), the accounts are
# those of a passwd and a group file, and the state directory is the first of
# the list the service manager gives (systemd's STATE_DIRECTORY separates
# several with `:`), when it is an absolute path, and none otherwise, as the
# Rust release takes it. `HostFiles.system` are this host's files; the
# program (bin/tierstore.mojo) reads them with the STATE_DIRECTORY the
# service manager sets for the unit.
# =============================================================================

from tierstore_config import HostFacts


@fieldwise_init
struct HostFiles(Copyable, Movable):
    """The files the host is read from."""

    var meminfo: String
    var passwd: String
    var group: String

    @staticmethod
    def system() -> HostFiles:
        """This host's files."""
        return HostFiles("/proc/meminfo", "/etc/passwd", "/etc/group")


def mem_total_bytes(meminfo: String) -> UInt64:
    """The bytes of `MemTotal` in the meminfo text `meminfo` (a whole number
    of kB), or 0 when it has no such line or the line is not that."""
    for line in meminfo.split("\n"):
        var text = String(line)
        if not text.startswith("MemTotal:"):
            continue
        var words = List[String]()
        for word in String(text[byte=9:]).split(" "):
            if String(word).byte_length() > 0:
                words.append(String(word))
        if len(words) != 2 or words[1] != "kB" or words[0].byte_length() > 15:
            return 0
        var kb: UInt64 = 0
        for b in words[0].as_bytes():
            if b < 48 or b > 57:
                return 0
            kb = kb * 10 + UInt64(b - 48)
        return kb * 1024
    return 0


def _read_or_empty(path: String) -> String:
    try:
        with open(path, "r") as f:
            return f.read()
    except:
        return String()


def host_from(files: HostFiles, state_directory: String) -> HostFacts:
    """The host of `files`, with the state directory list
    `state_directory` (the module header)."""
    var first = String(state_directory.split(":")[0])
    var state_dir = first if first.startswith("/") else String()
    return HostFacts.read(mem_total_bytes(_read_or_empty(files.meminfo)), state_dir, files.passwd, files.group)
