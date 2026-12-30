# =============================================================================
# mount_verb.mojo: the verbs `tierstore mount [--config <node file>] <id>
# <path>` and `tierstore unmount [--config <node file>] <path>` (the Rust
# release's crates/tierstore/src/server/verbs/mount.rs; docs/design/
# trees-for-users.md, sections 4.1 to 4.4): a tree of the node's store shown
# at a path by its id, through the node's mount service and, on Linux, a bind
# mount, or a link to the tree's directory (macOS, and Linux without
# CAP_SYS_ADMIN).
#
# `mount`, in this order: the arguments (mount_args.mojo); the node file
# (mount_node.mojo: the socket of its `mount-provider` interface,
# `trees.ttl_max`, the folder); the path made absolute and checked for the
# mounter's way, asking the service nothing; a path that is a mount already
# is refused after one `Prepare` that names its tree (`<path> has tree <id>
# mounted; unmount it first`), releasing nothing; `Prepare` of the source
# `tierstore-mount/path.<hash of the path>` with the ref `<folder>l/<id>`,
# read-only, asked again while it answers UNAVAILABLE (each new reason said
# once: `waiting for the mount service: <why>`); for a bind, a path that is
# not empty is refused; `Prepare` and `Mount` again until `Mount` answers
# the tree's directory; a refusal releases the source and leaves the path as
# it was (`no tree <id> in this store`, `tree <id> has expired`, `tree <id>
# is refused: <reason>`); the bind (or the link); and `mounted <id> at <path>
# (read-only); stop with Ctrl-C or `tierstore unmount <path>``. Then it
# holds, in the foreground: every `WATCH_MS` it looks whether the path is
# still mounted (a path unmounted from another shell releases the source and
# ends), and every third of `trees.ttl_max` it asks `Mount` again, which
# renews the lease; a renewal not answered with the directory the bind shows
# removes the bind, says so, places the tree again and binds again. A stop
# (SIGTERM, SIGINT) at any step after the path checks removes the bind,
# releases the source and says `unmounted <path>`; a bind that cannot be
# removed keeps the source and exits 1.
#
# `unmount` removes the mount (or the link, and nothing that is not a link)
# at the path if there is one, releases the source of the path (which
# succeeds also when it was released already), and says `unmounted <path>`.
#
# Every message is on standard error, after `tierstore mount: ` or
# `tierstore unmount: `; nothing is on standard output but `--help`. The
# exit status is 0 when the verb did what it says (a stop included), 2 for a
# command line it cannot read, and 1 for every other failure.
#
# The verb is synchronous: the Rust verb's `stop` future is `Waits.stopped`
# and `Waits.sleep_ms` (mount_waits.mojo), asked where its `select!` has the
# stop first: before each call of the service, before each renewal and
# around the placement again. The service is `MountCalls`
# (mount_service.mojo; the system's is mount_grpc.mojo), the mounts are
# `Mounter` (mount_system.mojo), and the output a `Speaker`. `mount` and
# `unmount` are the verbs on those seams; `mount_main_with` and
# `unmount_main_with` are the commands on them (a test gives its own), and
# `mount_main` and `unmount_main` the commands on this system.
#
# Where it differs from the Rust release: a call of the service is not
# cancelled by a stop that comes while it is asked (the stop is seen at the
# next point above); a failed write of standard error cannot be told (the
# Rust verb's `writing the output: <why>`); the words of system errors are
# komira's, in the Rust release's form where `os_words` knows them.
# =============================================================================

from std.collections import Optional
from std.os import listdir

from tierstore_config import HostFacts

from .mount_args import MountArgs, mount_help, parse_mount, parse_unmount, unmount_help
from .mount_grpc import UnixCalls
from .mount_node import MOUNT, MountNode, UNMOUNT, absolute, os_words, read_node, refusal, source_of, unfit
from .mount_service import (
    CODE_FAILED_PRECONDITION,
    CODE_INVALID_ARGUMENT,
    CODE_UNAVAILABLE,
    Fault,
    MountCalls,
    said,
)
from .mount_system import Mounter, Way, system_mounter
from .mount_waits import AGAIN_MS, SystemWaits, WATCH_MS, Waits
from .provider_error import ANOTHER_REF
from .provider_wire import Source
from .seams import Speaker, SystemSpeaker
from .tree_verb import _system_host

comptime FAILURE_OCCUPIED: UInt8 = 0
"""The path has a tree mounted, whose ref `text` is: nothing is released."""

comptime FAILURE_RELEASED: UInt8 = 1
"""The source is released, and `text` is said."""

comptime FAILURE_KEPT: UInt8 = 2
"""The source is kept, for a bind or a link is left at the path; `text` is
said."""

comptime FAILURE_STOPPED: UInt8 = 3
"""A stop came."""


struct Failure(Copyable, Movable, Writable):
    """Why a mount did not end as it was asked."""

    var kind: UInt8
    var text: String

    def __init__(out self, kind: UInt8, var text: String):
        self.kind = kind
        self.text = text^

    @staticmethod
    def stopped() -> Failure:
        return Failure(FAILURE_STOPPED, String())

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self.text)


struct Mounting[S: MountCalls, M: Mounter, W: Waits, P: Speaker](Movable):
    """One mount of the tree `id` at the absolute path `path`, and what it
    says."""

    var service: Self.S
    var mounter: Self.M
    var waits: Self.W
    var speaker: Self.P
    var node: MountNode
    var id: String
    var path: String
    var source: Source
    var reference: String

    def __init__(
        out self,
        var service: Self.S,
        var mounter: Self.M,
        var waits: Self.W,
        var speaker: Self.P,
        node: MountNode,
        id: String,
        path: String,
    ):
        self.service = service^
        self.mounter = mounter^
        self.waits = waits^
        self.speaker = speaker^
        self.node = node.copy()
        self.id = id
        self.path = path
        self.source = source_of(path)
        self.reference = node.reference(id)

    def say(mut self, line: String):
        """Says `line` on standard error."""
        self.speaker.print_err(String("tierstore ", MOUNT, ": ", line))

    def release(mut self):
        """Releases the source; a failure is said, and the source left to its
        lease."""
        var fault = Optional[Fault]()
        try:
            self.service.release(self.source)
        except caught:
            fault = caught.copy()
        if fault:
            var why = said(self.service, fault.value())
            self.say(
                String(
                    "the tree of ", self.path, " was not released: ", why, "; `tierstore unmount ", self.path, "` releases it"
                )
            )

    def released(mut self, why: String) -> Failure:
        """Releases the source, and gives the failure `why`."""
        self.release()
        return Failure(FAILURE_RELEASED, why)

    def again(mut self, why: String, mut last: String) -> Bool:
        """Waits `AGAIN_MS` before the service is asked again for `why`,
        which is said when it is not what was said last; true when a stop
        came."""
        if last != why:
            self.say(String("waiting for the mount service: ", why))
            last = why
        return self.waits.sleep_ms(AGAIN_MS)

    def prepare(mut self, mut last: String) raises Failure:
        """`Prepare` of the source, asked again while it answers
        UNAVAILABLE."""
        while True:
            if self.waits.stopped():
                raise Failure.stopped()
            var fault = Optional[Fault]()
            try:
                self.service.prepare(self.source, self.reference)
            except caught:
                fault = caught.copy()
            if not fault:
                return
            var failed = fault.value().copy()
            if failed.is_answered(CODE_UNAVAILABLE):
                if self.again(failed.why, last):
                    raise Failure.stopped()
                continue
            if failed.is_answered(CODE_FAILED_PRECONDITION):
                if failed.why.startswith(ANOTHER_REF):
                    raise Failure(FAILURE_OCCUPIED, String(failed.why[byte = ANOTHER_REF.byte_length() :]))
                raise self.released(refusal(self.id, failed.why))
            if failed.is_answered(CODE_INVALID_ARGUMENT):
                raise self.released(refusal(self.id, failed.why))
            raise self.released(said(self.service, failed))

    def told(self, failure: Failure) -> String:
        """What a person is told of `failure`: a tree mounted at the path is
        named by its id."""
        if failure.kind == FAILURE_OCCUPIED:
            var tree = self.node.digest_of(failure.text)
            var shown = failure.text.copy()
            if tree:
                shown = tree.value()
            return String(self.path, " has tree ", shown, " mounted; unmount it first")
        return failure.text.copy()

    def occupied(mut self) -> String:
        """The refusal of a path that is a mount already: one `Prepare` names
        the tree the path's source holds (its refusal carries the other ref;
        a success is this tree), and nothing is released whatever it answers,
        for the source is the running mount's."""
        var fault = Optional[Fault]()
        try:
            self.service.prepare(self.source, self.reference)
        except caught:
            fault = caught.copy()
        if not fault:
            return self.told(Failure(FAILURE_OCCUPIED, self.reference))
        var failed = fault.value().copy()
        if failed.is_answered(CODE_FAILED_PRECONDITION) and failed.why.startswith(ANOTHER_REF):
            return self.told(Failure(FAILURE_OCCUPIED, String(failed.why[byte = ANOTHER_REF.byte_length() :])))
        if failed.is_answered(CODE_FAILED_PRECONDITION) or failed.is_answered(CODE_INVALID_ARGUMENT):
            return self.told(Failure(FAILURE_OCCUPIED, self.reference))
        return said(self.service, failed)

    def place(mut self) raises Failure -> String:
        """`Prepare` and `Mount` of the source, asked again while either
        answers UNAVAILABLE: the directory of the tree."""
        var last = String()
        while True:
            self.prepare(last)
            if self.waits.stopped():
                raise Failure.stopped()
            var fault = Optional[Fault]()
            var dir: String
            try:
                dir = self.service.mount(self.source)
            except caught:
                dir = String()
                fault = caught.copy()
            if not fault:
                return dir^
            var failed = fault.value().copy()
            if failed.is_answered(CODE_UNAVAILABLE):
                if self.again(failed.why, last):
                    raise Failure.stopped()
                continue
            if failed.is_answered(CODE_FAILED_PRECONDITION) or failed.is_answered(CODE_INVALID_ARGUMENT):
                raise self.released(refusal(self.id, failed.why))
            raise self.released(said(self.service, failed))

    def bind(mut self, dir: String) raises Failure:
        """Binds `dir` at the path; a bind refused releases the source."""
        if self.waits.stopped():
            raise Failure.stopped()
        var why = Optional[String]()
        try:
            self.mounter.bind(dir, self.path)
        except e:
            why = String(e)
        if why:
            raise self.released(String("cannot mount at ", self.path, ": ", os_words(why.value())))

    def mounted(mut self) raises -> Bool:
        """Whether the path is still mounted; a table that cannot be read is
        a failure, after which the caller removes the bind."""
        try:
            return self.mounter.mounted(self.path)
        except e:
            raise Error(String("cannot read the mount table: ", os_words(String(e))))

    def unbind(mut self) raises:
        """Removes the bind at the path, if there is one: a refusal is said
        with the source kept."""
        var present: Bool
        try:
            present = self.mounter.mounted(self.path)
        except:
            present = True
        if not present:
            return
        try:
            self.mounter.unmount(self.path)
        except e:
            raise Error(
                String(
                    "cannot unmount ", self.path, ": ", os_words(String(e)), "; the tree is kept until `tierstore unmount ",
                    self.path, "` releases it",
                )
            )

    def end(mut self, failed: Optional[String]) raises:
        """Removes the bind, if the path is mounted, and releases the source,
        at a stop (`failed` none) or after `failed`. A bind that cannot be
        removed keeps the source, so the path never shows a placement that
        is gone, and says so. Raises the failure, if there is one."""
        var stuck = Optional[String]()
        try:
            self.unbind()
        except e:
            stuck = String(e)
        if stuck:
            if failed:
                raise Error(String(failed.value(), "; ", stuck.value()))
            raise Error(stuck.value())
        self.release()
        if failed:
            raise Error(failed.value())
        self.say(String("unmounted ", self.path))

    def unmounted_elsewhere(mut self):
        """The end of a mount whose path another command unmounted: the
        source released, and said."""
        self.release()
        self.say(String(self.path, " was unmounted; the tree is released"))

    def look(mut self) raises -> Bool:
        """A look at the path: true while it is mounted. A path no longer
        mounted ends the mount (released, said) and gives false; a table that
        cannot be read ends it with the failure."""
        var present: Bool
        var failed = Optional[String]()
        try:
            present = self.mounted()
        except e:
            present = False
            failed = String(e)
        if failed:
            self.end(failed)
        if not present:
            self.unmounted_elsewhere()
            return False
        return True

    def check_path(mut self) raises Failure:
        """The check of the path once the source is prepared: a path that is
        not empty is refused and the source released."""
        var entries = 0
        var why = Optional[String]()
        try:
            entries = len(listdir(self.path))
        except e:
            why = String(e)
        if why:
            raise self.released(String(self.path, ": ", os_words(why.value())))
        if entries != 0:
            raise self.released(String(self.path, " is not an empty directory"))

    def stage(mut self) raises Failure -> String:
        """The tree placed and bound at the path: the directory bound. A link
        needs no check of the path here: it is made only where nothing is."""
        var first = String()
        self.prepare(first)
        if self.mounter.way() == Way.BIND:
            self.check_path()
        var dir = self.place()
        self.bind(dir)
        return dir^

    def again_after(mut self, answer: String) raises Failure -> String:
        """The tree placed again and bound again after a renewal answered
        `answer`."""
        self.say(String("the renewal of ", self.path, " was answered ", answer, "; mounting it again"))
        var why = Optional[String]()
        try:
            self.unbind()
        except e:
            why = String(e)
        if why:
            raise Failure(FAILURE_KEPT, why.value())
        var dir = self.place()
        self.bind(dir)
        return dir^

    def hold(mut self, var dir: String, renew_every_ms: UInt64) raises:
        """The renewal of the placement, every `renew_every_ms`, and the looks
        at the path, every `WATCH_MS`, until a stop, until the path is no
        longer mounted, or until a failure."""
        var looks = Int(renew_every_ms // WATCH_MS)
        if looks < 1:
            looks = 1
        while True:
            for _ in range(looks):
                if self.waits.sleep_ms(WATCH_MS):
                    self.end(None)
                    return
                if not self.look():
                    return
            if self.waits.stopped():
                self.end(None)
                return
            var answer = String()
            var same = False
            try:
                var renewed = self.service.mount(self.source)
                if renewed == dir:
                    same = True
                else:
                    answer = String("with another directory, ", renewed)
            except fault:
                answer = said(self.service, fault)
            if same:
                continue
            # A renewal that failed because another command unmounted the path
            # and released the source while it was asked is that unmount, not
            # a lost placement.
            if not self.look():
                return
            if self.waits.stopped():
                self.end(None)
                return
            try:
                dir = self.again_after(answer)
            except failure:
                if failure.kind == FAILURE_STOPPED:
                    self.end(None)
                    return
                raise Error(self.told(failure))


def mount[
    S: MountCalls, M: Mounter, W: Waits, P: Speaker
](
    node: MountNode,
    id: String,
    path: String,
    var service: S,
    var mounter: M,
    var waits: W,
    var speaker: P,
) raises:
    """`tierstore mount` of the tree `id` (64 lower-case hex digits) at `path`
    on the node `node`, until a stop: what it says on `speaker`'s stderr, or
    raises why it failed."""
    var shown = absolute(path)
    var way = mounter.way()
    var why = unfit(way, shown)
    if why:
        raise Error(why.value())
    var mounting = Mounting[S, M, W, P](service^, mounter^, waits^, speaker^, node, id, shown)
    if mounting.mounted():
        raise Error(mounting.occupied())
    var dir: String
    try:
        dir = mounting.stage()
    except failure:
        if failure.kind == FAILURE_STOPPED:
            mounting.release()
            mounting.say(String("stopped before ", shown, " was mounted; the tree is released"))
            return
        raise Error(mounting.told(failure))
    var how = String() if way == Way.BIND else String(", a link to ", dir)
    mounting.say(
        String("mounted ", id, " at ", shown, " (read-only", how, "); stop with Ctrl-C or `tierstore unmount ", shown, "`")
    )
    mounting.hold(dir^, node.ttl_max_ms // 3)


def unmount[
    S: MountCalls, M: Mounter, P: Speaker
](path: String, var service: S, var mounter: M, var speaker: P) raises:
    """`tierstore unmount` of `path` on the node whose mount service is
    `service`: what it says on `speaker`'s stderr, or raises why it
    failed."""
    var shown = absolute(path)
    var present: Bool
    try:
        present = mounter.mounted(shown)
    except e:
        raise Error(String("cannot read the mount table: ", os_words(String(e))))
    if present:
        try:
            mounter.unmount(shown)
        except e:
            raise Error(String("cannot unmount ", shown, ": ", os_words(String(e))))
    var fault = Optional[Fault]()
    try:
        service.release(source_of(shown))
    except caught:
        fault = caught.copy()
    if fault:
        raise Error(said(service, fault.value()))
    speaker.print_err(String("tierstore ", UNMOUNT, ": unmounted ", shown))


# ---- the commands -----------------------------------------------------------


def _usage_error[P: Speaker](mut speaker: P, error: Error) -> Int:
    """Says a usage error line by line on stderr: exit status 2."""
    for line in String(error).split("\n"):
        speaker.print_err(String(line))
    return 2


def mount_main_with[
    S: MountCalls, M: Mounter, W: Waits, P: Speaker
](
    argv: List[String],
    service: S,
    host_of: def () thin -> HostFacts,
    var mounter: M,
    var waits: W,
    var speaker: P,
) -> Int:
    """`tierstore mount ...` (`argv` from the program's name on) on the
    service `service` (moved to the node file's socket), the host `host_of`
    reads once the arguments are good, the mounts `mounter`, the waits and
    stop `waits` and the output `speaker`: the exit status."""
    var args: MountArgs
    try:
        args = parse_mount(argv)
    except e:
        return _usage_error(speaker, e)
    if args.help:
        for line in mount_help():
            speaker.print_out(line)
        return 0
    try:
        var node = read_node(args.config, host_of())
        mount(node, args.id, args.path, service.at(node.socket), mounter^, waits^, speaker.copy())
    except e:
        speaker.print_err(String("tierstore ", MOUNT, ": ", e))
        return 1
    return 0


def unmount_main_with[
    S: MountCalls, M: Mounter, P: Speaker
](
    argv: List[String],
    service: S,
    host_of: def () thin -> HostFacts,
    var mounter: M,
    var speaker: P,
) -> Int:
    """`tierstore unmount ...` (`argv` from the program's name on) on the
    service `service` (moved to the node file's socket), the host `host_of`
    reads once the arguments are good, the mounts `mounter` and the output
    `speaker`: the exit status."""
    var args: MountArgs
    try:
        args = parse_unmount(argv)
    except e:
        return _usage_error(speaker, e)
    if args.help:
        for line in unmount_help():
            speaker.print_out(line)
        return 0
    try:
        var node = read_node(args.config, host_of())
        unmount(args.path, service.at(node.socket), mounter^, speaker.copy())
    except e:
        speaker.print_err(String("tierstore ", UNMOUNT, ": ", e))
        return 1
    return 0


def mount_main(argv: List[String]) -> Int:
    """`tierstore mount ...` on this system: its exit status."""
    return mount_main_with(argv, UnixCalls(), _system_host, system_mounter(), SystemWaits(), SystemSpeaker())


def unmount_main(argv: List[String]) -> Int:
    """`tierstore unmount ...` on this system: its exit status."""
    return unmount_main_with(argv, UnixCalls(), _system_host, system_mounter(), SystemSpeaker())
