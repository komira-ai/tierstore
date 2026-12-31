# =============================================================================
# listeners.mojo: the listening sockets of the S3 front.
#
# A start binds the addresses of `interface.s3.addresses` (the loaded
# settings: `1.2.3.4:80`, or `[a:b:c:d:e:f:g:h]:80` for IPv6) in their
# order, each with `server.listen_backlog`, as the Rust release does
# (`server/listen.rs`, `bind_all_with`): the first address that cannot be
# bound stops the start, named as the Rust release names it, `binding
# {address}: {why}`, and the sockets bound before it are closed.
#
# A cache node has a local cache, so its S3 port is served on loopback too
# (`bind_set` of `server/listen.rs`): for each configured port, `127.0.0.1`
# on that port is bound after the configured addresses, unless the list has
# `127.0.0.1` or `0.0.0.0` on that port already. A loopback socket that
# cannot be bound is named in the Rust release's words for it.
#
# The sockets are komira's `TcpListener` (SO_REUSEADDR, non-blocking). An
# IPv6 socket keeps the system's IPV6_V6ONLY, where the Rust release sets it:
# so on Linux, whose default is off, `0.0.0.0:P` and `[::]:P` cannot both be
# bound, and a file that lists both is refused at the second until komira's
# `bind_v6` sets the option.
# Closing the listeners closes every socket: from then on the kernel refuses
# a connect to their ports.
#
# A front that accepts on the sockets from threads of its own borrows their
# descriptors (`lend`). From then on the settle of a drain (`settle`) only
# forgets their addresses: the sockets stay open while the front's threads
# may still poll them, and the front closes them (`close`) once its threads
# have ended, so no descriptor is closed under a thread that waits on it.
# =============================================================================

from std.collections import Optional

from async_rt.runtime.tcp_stream import TcpListener
from containers.slab import Slab

comptime _LOOPBACK = "127.0.0.1"
comptime _WILDCARD = "0.0.0.0"


def _port_text(address: String) -> String:
    return String(address[byte = address.rfind(":").or_else(-1) + 1 :])


def _host_text(address: String) -> String:
    return String(address[byte = 0 : address.rfind(":").or_else(-1)])


def bind_set(configured: List[String]) -> List[String]:
    """The addresses a cache node binds for `configured`: each of them, then
    `127.0.0.1` on each configured port that has neither `127.0.0.1` nor
    `0.0.0.0` in the list (see the header)."""
    var all = configured.copy()
    for address in configured:
        var port = _port_text(address)
        var loopback = String(_LOOPBACK, ":", port)
        var wildcard = String(_WILDCARD, ":", port)
        if loopback not in all and wildcard not in all:
            all.append(loopback)
    return all^


def _number(text: String, low: Int, high: Int, base: Int) -> Optional[Int]:
    """`text` as a number in `base` (10 or 16) from `low` to `high`, or none."""
    if text.byte_length() == 0 or text.byte_length() > 5:
        return None
    var value = 0
    for b in text.as_bytes():
        var digit = -1
        if b >= 48 and b <= 57:
            digit = Int(b) - 48
        elif base == 16 and b >= 97 and b <= 102:
            digit = Int(b) - 87
        if digit < 0:
            return None
        value = value * base + digit
    if value < low or value > high:
        return None
    return value


def _ipv4(text: String) -> Optional[UInt32]:
    """The address `a.b.c.d` in network byte order, or none."""
    var parts = text.split(".")
    if len(parts) != 4:
        return None
    var be = UInt32(0)
    for i in range(4):
        var part = _number(String(parts[i]), 0, 255, 10)
        if not part:
            return None
        be |= UInt32(part.value()) << UInt32(8 * i)
    return be


def _ipv6(text: String) -> Optional[SIMD[DType.uint8, 16]]:
    """The 16 bytes of `[a:b:c:d:e:f:g:h]` (eight groups, as the loader
    writes an IPv6 address), or none."""
    if not text.startswith("[") or not text.endswith("]"):
        return None
    var groups = String(text[byte = 1 : text.byte_length() - 1]).split(":")
    if len(groups) != 8:
        return None
    var bytes = SIMD[DType.uint8, 16](0)
    for i in range(8):
        var group = _number(String(groups[i]), 0, 0xFFFF, 16)
        if not group:
            return None
        bytes[2 * i] = UInt8(group.value() >> 8)
        bytes[2 * i + 1] = UInt8(group.value() & 0xFF)
    return bytes


def _bind_one(address: String, backlog: Int32) raises -> TcpListener:
    var port = _number(_port_text(address), 0, 65535, 10)
    if address.find(":").or_else(-1) < 0 or not port:
        raise Error("not a socket address")
    var host = _host_text(address)
    var v4 = _ipv4(host)
    if v4:
        return TcpListener.bind(v4.value(), UInt16(port.value()), backlog)
    var v6 = _ipv6(host)
    if not v6:
        raise Error("not a socket address")
    return TcpListener.bind_v6(v6.value(), UInt16(port.value()), backlog)


struct Listeners(Movable):
    """The bound sockets of the S3 front, open until `close`."""

    var _sockets: Slab[TcpListener]
    var _addresses: List[String]
    var _lent: Bool

    def __init__(out self):
        """No socket."""
        self._sockets = Slab[TcpListener]()
        self._addresses = List[String]()
        self._lent = False

    @staticmethod
    def bind(configured: List[String], backlog: Int32) raises -> Listeners:
        """Binds `bind_set(configured)` in order (see the header). Raises the
        line of the first address that cannot be bound."""
        var listeners = Listeners()
        var all = bind_set(configured)
        for i in range(len(all)):
            var address = all[i]
            try:
                var socket = _bind_one(address, backlog)
                var port = String(socket.local_port())
                listeners._addresses.append(String(_host_text(address), ":", port))
                listeners._sockets.append(socket^)
            except e:
                if i < len(configured):
                    raise Error(String("binding ", address, ": ", e))
                raise Error(
                    String(
                        "binding loopback ",
                        address,
                        ": ",
                        e,
                        " (a local cache is defined, so the S3 port is also served on loopback)",
                    )
                )
        return listeners^

    def addresses(self) -> List[String]:
        """The address of each open socket, in the order they were bound, with
        the port the kernel gave where the file asked for port 0."""
        return self._addresses.copy()

    def count(self) -> Int:
        """The open sockets."""
        return len(self._sockets)

    def lend(mut self) -> List[Int32]:
        """The descriptor of each open socket, in the order of `addresses`,
        for a front to accept on until it calls `close`; from now on
        `settle` leaves the sockets open (see the header)."""
        self._lent = True
        var fds = List[Int32](capacity=len(self._sockets))
        for i in range(len(self._sockets)):
            fds.append(self._sockets[i].fd())
        return fds^

    def settle(mut self):
        """The settle of a drain: closes every socket, or, when they are
        lent, forgets their addresses and leaves them open for the front to
        close."""
        if self._lent:
            self._addresses.clear()
            return
        self.close()

    def close(mut self):
        """Closes every socket. A second call does nothing."""
        self._sockets.clear()
        self._addresses.clear()
