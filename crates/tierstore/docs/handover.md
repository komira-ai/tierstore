# The hand-over

How a Linux node moves from one release of tierstore to the next without closing its listening sockets: the update hook starts the other instance, which takes the sockets over the hand-off control socket (`server.handoff_socket`) from the instance that serves; that one then drains and exits. Every function and file named here is held to the source by a test of the crate. What an operator runs and sees is in [the update hook](update-hook.md#the-hand-over-socket) and [operations](operations.md#live-update-by-hand-off-of-the-sockets); the design is `docs/design/tierstore-handover.md`.

In the diagram a solid arrow is a call the caller's body makes, and a dashed one is a message on the control socket or a step of the host updater.

## An update of the release on a Linux node

```mermaid
sequenceDiagram
participant P0 as host updater
participant P1 as update hook
participant P2 as new instance
participant P3 as old instance
P0-->>P1: update-hook cutover
P1-->>P2: the unit of the other instance starts
P2->>P2: bind_fronts
P2->>P2: take
P2->>P2: take_as
P2->>P2: exchange
P2->>P2: offer_of
P2-->>P3: take 1, on the control socket
P3->>P3: converse
P3-->>P2: offer, with the listening sockets
P2-->>P3: ack
P3-->>P2: done
P3-->>P3: the sockets are taken: the instance drains and exits
P0-->>P1: update-hook verify
P0-->>P1: update-hook cleanup
```

## The new instance takes the sockets

1. The host updater runs `tierstore update-hook cutover`: `cutover()` in `crates/tierstore/src/server/update_hook/systemd/cutover.rs` installs the staged binary, starts the other instance (by a hand-over, a restart or a first start), waits for it to serve the target version, and records `swapped`.
2. `run_handing()` in `crates/tierstore/src/server/cli_serve.rs` starts the new instance as one of a live update: it first asks the instance that answers on the control socket for its listening sockets, binds its own only where none answers, and then answers the control socket itself, so that the next update can take from it.
3. `bind_fronts()` in `crates/tierstore/src/server/cli_serve.rs` gets the sockets of both fronts (S3 and OCI): it takes those of the instance that answers on the control socket, and the start fails if their addresses are not the ones the settings name; it binds its own only when no instance answers. It then makes the control socket, offering a copy of each.
4. `take()` in `crates/tierstore/src/server/handoff/take.rs` takes the listening sockets of the instance that answers on the control socket.
5. `take_as()` in `crates/tierstore/src/server/handoff/take.rs` runs the exchange within the waits the settings give.
6. `exchange()` in `crates/tierstore/src/server/handoff/take.rs` is the whole exchange with the running instance.
7. `offer_of()` in `crates/tierstore/src/server/handoff/take.rs` sends the request, `take 1`, reads the offer and checks it whole, and says `nak` to an offer found wrong (the start then fails).

## The old instance gives them up

1. `Offer::session()` in `crates/tierstore/src/server/handoff/offer.rs` is the old instance's side of one taker's conversation.
2. `Offer::converse()` in `crates/tierstore/src/server/handoff/offer.rs` reads the request, offers the sockets, and on `ack` gives up the control socket.
3. `Offered::answer()` in `crates/tierstore/src/server/handoff/take.rs` is the new instance saying `ack` and reading `done`.
4. `Offer::hand()` in `crates/tierstore/src/server/handoff/offer.rs` is what the old instance does once the taker has the sockets.
5. `stopped_by()` in `crates/tierstore/src/server/cli_serve.rs` ends the old instance's serving at a stop, or at the moment a successor has taken its sockets, whichever is first; it then drains and exits.

A node that hands its mount and its cache lock over with its sockets asks for more in the same conversation: `offered_with()` in `crates/tierstore/src/server/handoff/take.rs` adds the `ready` step to the request. After `done`, `Ready::send_keeping()` in `crates/tierstore/src/server/handoff/take.rs` sends `ready` and keeps the connection, on which the old instance says `written` once its cache writes have ended; `awaits_ready()` in `crates/tierstore/src/server/handoff/offer.rs` is the old instance reading that `ready`, and `Offer::hand()` in `crates/tierstore/src/server/handoff/offer.rs` then gives the mount up, starts no cache write and answers `bye`.

## The update is checked and committed

1. The host updater runs `tierstore update-hook verify`: `verify()` in `crates/tierstore/src/server/update_hook/systemd/verify.rs` requires, before the commit, that the new instance is active and serves the target version as the cache's writer (the step is deferred while it activates or while its cache is read-only), and that it passes the mount check on a node with a mount provider; it records `verified`.
2. The host updater runs `tierstore update-hook cleanup`: `cleanup()` in `crates/tierstore/src/server/update_hook/systemd/cleanup.rs` is the commit: after a `verify` that succeeded it confirms that the new instance serves, records `stopping` and finishes the update, without waiting for the old instance, which drains and exits by itself.
