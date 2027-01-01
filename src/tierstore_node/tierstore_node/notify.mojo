# =============================================================================
# notify.mojo: telling the service manager the node is ready (sd_notify's
# `READY=1`), as the Rust release does (crates/tierstore/src/server/treefs/
# sd.rs, `Manager::ready` and `say_ready`).
#
# The units of packaging/ are `Type=notify`: systemd counts a start done when
# the process sends `READY=1` to the datagram socket it names in
# `NOTIFY_SOCKET`. The program reads that variable (a mark the platform sets,
# not a setting: settings are flags and the node file) and hands its value
# here. An empty value is no manager, and nothing is sent. A value that starts
# with `@` is an abstract name (the rest of it), any other a path.
#
# A send that fails does not stop the node, as in the Rust release: the node
# serves, and the caller writes the warning this answers to standard error.
# Only `READY=1` is sent: the descriptor store (`FDSTORE=1` with the mount's
# descriptor, `BARRIER=1`) is the hand-over's (step T20), and komira's
# `unix_datagram_send` carries no descriptor.
# =============================================================================

from libc.unix_datagram import UnixAddress, unix_datagram_send

comptime READY = "READY=1"
"""The datagram that says the start is done."""


def manager_address(socket: String) -> Optional[UnixAddress]:
    """The address of the manager's socket `socket` (the value of
    `NOTIFY_SOCKET`): none for an empty value, an abstract name for one that
    starts with `@`, else a path."""
    if socket.byte_length() == 0:
        return None
    if socket.startswith("@"):
        return UnixAddress.abstract_name(String(socket[byte=1:]))
    return UnixAddress.path(socket)


def notify_ready(socket: String) -> Optional[String]:
    """Sends `READY=1` to the manager at `socket` (the module header); none
    when it was sent or there is no manager, else the warning to write."""
    var address = manager_address(socket)
    if not address:
        return None
    var bytes = List[UInt8]()
    bytes.extend(String(READY).as_bytes())
    try:
        _ = unix_datagram_send(address.value(), Span(bytes))
    except e:
        return String("tierstore: cannot tell the service manager it is ready: ", e)
    return None
