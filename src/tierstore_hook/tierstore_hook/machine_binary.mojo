# =============================================================================
# machine_binary.mojo: a release's binary and the copy of it the units run (the
# Rust release's crates/tierstore/src/server/update_hook/machine/host.rs, its
# binary and account parts, and service_binary.rs).
#
# The binary of a release is looked for in the release's directory, under a root
# (`/` on a host): an archive release has it at `bin/tierstore`, a release of the
# Debian or RPM package at `tree/usr/libexec/tierstore/tierstore`. The archive's
# path is taken when anything is at it or at its `bin` (so a link, a directory or
# a missing file there is refused, never passed over), the package's when nothing
# is at either and something is at the package's path, and neither is an error
# naming both. The binary that is run must be the verified staged tree the
# updater names, and so the binary and its directory are refused unless they are
# not links, are owned by the release owner (root on a host) and no group or
# others can write them.
#
# The copy of an archive release's binary at `SERVICE_BINARY` is what the units
# of the archive package run: hostkeeper keeps every package closed to every user
# but root, so the service account cannot run the binary inside the release, and
# the hook, which runs as root, puts a copy where the account can. Every
# directory from the root down to the copy's is made when it is absent (mode
# 0755) and must be a directory, not a link, owned by the owner and not writable
# by others; the copy's own directory not by its group either. A directory above
# it may be writable by its group, as `/usr/local` is (root:staff, mode 2775) on
# a host that gives the group `staff` the right to install there. The copy is
# written to a temporary file beside it (`.tierstore.new`: one a crash left, or
# a link put there, is removed first, and the new one is made exclusively and
# without following a link), given mode 0755, synced and renamed over the copy,
# and the directory is synced. A process that runs the old copy keeps it: the
# rename gives the path a new file, and the old one lives on until its last user
# is gone. An install holds an exclusive `flock` on the copy's directory until
# the rename and the sync are done, so that two installs at once (the
# `ExecStartPre` of both instances of the unit template) take turns.
#
# A function that fails raises an `Error` whose text is the fault.
# =============================================================================

from std.collections import Optional
from std.time import sleep

from libc.at_calls import MkdirAnswer, OpenFlags, at_cwd, fchmodat, mkdirat, openat, renameat, unlinkat
from libc.fd_calls import FlockAnswer, FlockMode, fdatasync, flock_try
from libc.fd_write_all import write_all_fd
from libc.file_calls import fchmod, fstat
from libc.owned_fd import OwnedFd
from libc.path_calls import FileKind, lstat, readlink
from libc.sys_error import Errno
from supervisor.proc_ffi import proc_read_avail, proc_wait_readable

from .machine_files import read_all, under
from .plain import join_path
from .ports import PACKAGE_RELEASE_BINARY, RELEASE_BINARY, SERVICE_ACCOUNT, SERVICE_BINARY
from .runner import Ids

comptime _MODE = 0o755
comptime _COPY_CHUNK = 65536
comptime _LOCK_TRIES = 6000
"""How many looks, 10 ms apart, an install waits for another install of the
same directory to finish: a minute."""
comptime _LOCK_PAUSE_SECS = 0.01
comptime _PASSWD_MAX = 1048576


def _facts_error(path: String, kind: FileKind, uid: UInt32, mode: Int, want_dir: Bool, owner: UInt32, noun: String) -> Optional[String]:
    """The words that refuse `path`, when it is not of the kind wanted (not a
    link), owned by `owner`, and without write access for a group or others;
    none when it is."""
    var is_kind = kind == FileKind.DIRECTORY if want_dir else kind == FileKind.REGULAR
    if not is_kind:
        return Optional(String(path, " is not a ", noun))
    if uid != owner:
        return Optional(String(path, " is owned by user ", Int(uid), ", not ", Int(owner)))
    if (mode & 0o022) != 0:
        return Optional(String(path, " can be written by a group or others"))
    return None


def _check(path: String, want_dir: Bool, owner: UInt32, noun: String) raises:
    """Raises unless `path` is what may be run or run from: of the kind wanted
    (not a link), owned by `owner` and not writable by a group or others."""
    var found = lstat(path)
    if not found:
        raise Error(String(path, ": no such file or directory"))
    var facts = found.value()
    var refusal = _facts_error(path, facts.kind, facts.uid, facts.mode, want_dir, owner, noun)
    if refusal:
        raise Error(refusal.take())


def _exists(path: String) raises -> Bool:
    return Bool(lstat(path))


def _archive_of(root: String, release: String) raises -> Tuple[String, Bool]:
    """The path of the archive binary of `release` under `root`, and whether
    anything is at it or at its `bin`."""
    var archive = under(root, join_path(release, RELEASE_BINARY))
    var bin = under(root, join_path(release, "bin"))
    return (archive^, _exists(archive) or _exists(bin))


def release_binary(root: String, owner: UInt32, release: String) raises -> String:
    """The binary of `release` under `root`, checked, and the directory it is
    in, checked too: neither a link, both the owner's, neither writable by a
    group or others. Raises, naming what is wrong."""
    var found = _archive_of(root, release)
    var archive = found[0].copy()
    var package = under(root, join_path(release, PACKAGE_RELEASE_BINARY))
    var path = archive.copy()
    if not found[1]:
        if not _exists(package):
            raise Error(String(archive, " is not there, nor ", package))
        path = package^
    var bytes = path.as_bytes()
    var slash = 0
    for i in range(len(bytes)):
        if bytes[i] == 47:
            slash = i
    _check(String(path[byte=0:slash]), True, owner, "directory")
    _check(path, False, owner, "regular file")
    return path^


def open_binary(path: String, owner: UInt32) raises -> OwnedFd:
    """Opens the binary at `path` for reading, without following a link, and
    holds what was opened to the checks of `release_binary`: a regular file,
    owned by `owner` and not writable by a group or others. The descriptor is
    close-on-exec."""
    var fd: OwnedFd
    try:
        fd = openat(at_cwd(), path, OpenFlags.READ_ONLY | OpenFlags.NO_FOLLOW)
    except e:
        raise Error(String(path, ": ", e))
    var facts = fstat(fd.raw())
    var refusal = _facts_error(path, facts.kind, facts.uid, facts.mode, False, owner, "regular file")
    if refusal:
        raise Error(refusal.take())
    return fd^


def account_ids(root: String, name: String) raises -> Ids:
    """The user and group ids of the account `name`, read from `etc/passwd`
    under `root`: the third and fourth fields of its line. An account that is
    not there is an error naming it and the file."""
    var path = join_path(root, "etc/passwd")
    var text = String()
    var fd: OwnedFd
    try:
        fd = openat(at_cwd(), path, OpenFlags.READ_ONLY)
    except e:
        raise Error(String(path, ": ", e))
    try:
        var bytes = read_all(fd.raw(), _PASSWD_MAX)
        text = String(unsafe_from_utf8=Span(bytes))
    except e:
        raise Error(String(path, ": ", e))
    _ = fd^
    for line in text.split("\n"):
        var fields = line.split(":")
        if len(fields) < 4 or String(fields[0]) != name:
            continue
        var uid = _number(String(fields[2]))
        var gid = _number(String(fields[3]))
        if uid and gid:
            return Ids(UInt32(uid.value()), UInt32(gid.value()))
    raise Error(String(path, " has no account ", name))


def version_dir(root: String, release: String) raises -> String:
    """The version directory the release path `release` (an absolute path on
    the host) names: the directory a link at it points to, as hostkeeper's
    `current` points to the release it has switched to (a relative target is
    read from the link's own directory), or `release` itself when it is not a
    link. A path that is not there, or a link that cannot be read, is an error
    naming it."""
    var at = under(root, release)
    var found = lstat(at)
    if not found:
        raise Error(String("the release ", release, " cannot be read: no such file or directory"))
    if found.value().kind != FileKind.SYMLINK:
        return release
    var target = String()
    try:
        target = readlink(at)
    except e:
        raise Error(String("the release ", release, " cannot be read: ", e))
    var bytes = target.as_bytes()
    if len(bytes) > 0 and bytes[0] == 47:
        return target^
    var rb = release.as_bytes()
    var slash = -1
    for i in range(len(rb)):
        if rb[i] == 47:
            slash = i
    if slash < 0:
        return target^
    return join_path(String(release[byte=0:slash]) if slash > 0 else String("/"), target)


def service_account_ids(root: String) raises -> Ids:
    """The ids of the service account, `SERVICE_ACCOUNT`."""
    return account_ids(root, SERVICE_ACCOUNT)


def _number(word: String) -> Optional[Int]:
    """The number `word` is, when it is only decimal digits and fits in 32
    bits; none otherwise."""
    var bytes = word.as_bytes()
    if len(bytes) == 0 or len(bytes) > 10:
        return None
    var n = 0
    for b in bytes:
        if b < 48 or b > 57:
            return None
        n = n * 10 + Int(b - 48)
    if n > 4294967295:
        return None
    return Optional(n)


# -------------------------------------------------------------- the service binary


def _service_parts() -> Tuple[List[String], String]:
    """The parts of `SERVICE_BINARY`: its directory's components below `/`, and
    its file name."""
    var parts = List[String]()
    for part in SERVICE_BINARY.split("/"):
        if part.byte_length() > 0:
            parts.append(String(part))
    var name = parts.pop()
    return (parts^, name^)


def service_binary_path(root: String) -> String:
    """The path of the copy under `root`."""
    return under(root, SERVICE_BINARY)


def _temp_name(name: String) -> String:
    return String(".", name, ".new")


def _check_dir(path: String, own: Bool, owner: UInt32) raises:
    """Raises unless `path` is a directory, not a link, owned by the owner and
    not writable by others, nor by its group when `own` (the copy's own
    directory)."""
    var found = lstat(path)
    if not found:
        raise Error(String(path, ": no such file or directory"))
    var facts = found.value()
    if facts.kind != FileKind.DIRECTORY:
        raise Error(String(path, " is not a directory"))
    if facts.uid != owner:
        raise Error(String(path, " is owned by user ", Int(facts.uid), ", not ", Int(owner)))
    if (facts.mode & 0o002) != 0:
        raise Error(String(path, " can be written by others"))
    if own and (facts.mode & 0o020) != 0:
        raise Error(String(path, " can be written by its group"))


def _make_dir(path: String) raises:
    """Makes `path`, a directory with mode 0755 whatever the umask; one that is
    there is left as it is."""
    var made = mkdirat(at_cwd(), path, _MODE)
    if made == MkdirAnswer.MADE:
        fchmodat(at_cwd(), path, _MODE)


def _open_dir(root: String, owner: UInt32, make: Bool) raises -> OwnedFd:
    """The directory of the copy, opened without following a link, every
    directory from `root` down to it checked, and made first when `make` and it
    is absent."""
    var parts = _service_parts()
    var dirs = parts[0].copy()
    var path = root.copy()
    for n in range(len(dirs)):
        path = join_path(path, dirs[n])
        if make:
            _make_dir(path)
        _check_dir(path, n + 1 == len(dirs), owner)
    return openat(at_cwd(), path, OpenFlags.READ_ONLY | OpenFlags.DIRECTORY | OpenFlags.NO_FOLLOW)


def _lock_dir(dir: Int32) raises:
    """Takes the exclusive lock of the directory `dir`, waiting for another
    install to give it up (for up to a minute)."""
    for _ in range(_LOCK_TRIES):
        if flock_try(dir, FlockMode.EXCLUSIVE) == FlockAnswer.TAKEN:
            return
        sleep(_LOCK_PAUSE_SECS)
    raise Error("another install holds the lock of the directory")


def _copy_into(dir: Int32, temp: String, source: Int32) raises:
    """Writes the temporary file `temp` in `dir` anew from `source`, read from
    where it stands to its end, mode 0755, synced."""
    try:
        unlinkat(dir, temp, False)
    except:
        pass
    var fd = openat(
        dir, temp, OpenFlags.WRITE_ONLY | OpenFlags.CREATE | OpenFlags.EXCLUSIVE | OpenFlags.NO_FOLLOW, 0o700
    )
    var buf = List[UInt8](length=_COPY_CHUNK, fill=UInt8(0))
    while True:
        var r = proc_read_avail(source, buf, _COPY_CHUNK)
        if r.bytes > 0:
            _ = write_all_fd(fd.raw(), Span[UInt8](buf)[0 : r.bytes], "service binary")
        elif r.eof:
            break
        elif r.would_block:
            _ = proc_wait_readable(source, 100)
        else:
            raise Error("a read of the binary failed")
    fchmod(fd.raw(), _MODE)
    fdatasync(fd.raw())
    _ = fd^


def install_service_binary(root: String, owner: UInt32, source: Int32) raises:
    """Replaces the copy at `SERVICE_BINARY` under `root` with the bytes of the
    file open as `source`, read from where it stands to its end, while an
    exclusive lock is held on the copy's directory. A failure removes the
    temporary file."""
    var parts = _service_parts()
    var name = parts[1].copy()
    var temp = _temp_name(name)
    var path = service_binary_path(root)
    var dir = _open_dir(root, owner, True)
    var failed = Optional[String]()
    try:
        _lock_dir(dir.raw())
        _copy_into(dir.raw(), temp, source)
        renameat(dir.raw(), temp, dir.raw(), name)
        fdatasync(dir.raw())
    except e:
        failed = Optional(String(e))
        try:
            unlinkat(dir.raw(), temp, False)
        except:
            pass
    # The directory stays open until the temporary file has been taken away.
    _ = dir^
    if failed:
        raise Error(String(path, ": ", failed.value()))


def remove_service_binary(root: String, owner: UInt32) raises:
    """Removes the copy and a temporary file beside it. When neither is there
    (a host that never had a copy: one of the Debian or RPM package, say)
    nothing is looked at or done; otherwise the directories are checked as for
    an install first."""
    var parts = _service_parts()
    var name = parts[1].copy()
    var temp = _temp_name(name)
    var path = service_binary_path(root)
    var beside = join_path(String(path[byte=0 : path.byte_length() - name.byte_length() - 1]), temp)
    if not _exists(path) and not _exists(beside):
        return
    var dir = _open_dir(root, owner, False)
    for file in [temp, name]:
        try:
            unlinkat(dir.raw(), file, False)
        except e:
            if e.errno != Errno.ENOENT:
                raise Error(String(join_path(String(path[byte=0 : path.byte_length() - name.byte_length() - 1]), file), ": ", e))
    fdatasync(dir.raw())
    _ = dir^
