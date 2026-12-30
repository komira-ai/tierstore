# =============================================================================
# attachments_verb_testing.mojo: a control socket for the tests of
# `tierstore attachments` and the README's example: a thread that listens at
# a path, answers each connection it takes from a script (a line, or nothing:
# a hang-up) and keeps the request line it read of each. Nothing waits on a
# clock: the thread's accepts and reads are what the client's connects and
# sends make ready.
# =============================================================================

from std.collections import Optional

from async_rt.runtime.named_thread import NamedThread, ThreadBody
from libc.owned_fd import OwnedFd
from libc.unix_socket import recv_frame, send_frame, unix_accept, unix_listen


def request(fd: Int32) raises -> String:
    """The line the client sends on `fd`, with its line feed."""
    var line = List[UInt8]()
    var chunk = List[UInt8](length=256, fill=UInt8(0))
    while True:
        var got = recv_frame(fd, Span(chunk))
        if got.byte_count == 0:
            break
        for i in range(got.byte_count):
            line.append(chunk[i])
            if chunk[i] == 10:
                return String(unsafe_from_utf8=Span(line))
    return String(unsafe_from_utf8=Span(line))


def send_some(fd: Int32, data: Span[UInt8, _]):
    """Sends `data`, or as much as the peer takes before it hangs up."""
    var sent = 0
    try:
        while sent < len(data):
            var count = send_frame(fd, data[sent:])
            if count <= 0:
                return
            sent += count
    except:
        return


struct Control(ThreadBody):
    """A control socket: answers each connection it takes from its script, a
    line, or nothing (a hang-up), and keeps the request lines."""

    var listener: OwnedFd
    var answers: List[Optional[String]]
    var requests: List[String]

    def __init__(out self, var listener: OwnedFd, var answers: List[Optional[String]]):
        self.listener = listener^
        self.answers = answers^
        self.requests = List[String]()

    def run(mut self) raises:
        for i in range(len(self.answers)):
            var connection = unix_accept(self.listener.raw())
            self.requests.append(request(connection.raw()))
            if self.answers[i]:
                send_some(connection.raw(), self.answers[i].value().as_bytes())
            _ = connection^


def answers(*lines: String) -> List[Optional[String]]:
    var out = List[Optional[String]]()
    for line in lines:
        out.append(Optional[String](line))
    return out^


def serve(socket: String, var answers: List[Optional[String]]) raises -> NamedThread[Control]:
    """Listens at `socket` and answers one connection for each of `answers`."""
    var listener = unix_listen(socket)
    return NamedThread[Control]("ts-attach-ctl", Control(listener^, answers^))
