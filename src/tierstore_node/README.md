# tierstore_node

The serving node of the Mojo tierstore (`docs/design/mojo-tierstore.md`, step T19a of section 6): the run of
`tierstore --config <file>`. It starts every part the node file asks for, tells the service manager it is ready,
serves until SIGTERM, drains and exits 0.

- `serve_node(args, host, build, notify_socket, mounting, waits)` is the run (serve.mojo). The arguments are read as
  a start reads them and the node file checked as `--check-config` checks it: a refusal exits 2 with
  `tierstore: <refusal>`. SIGPIPE is ignored and the node started (`start_node`): a failure exits 1 with
  `tierstore: <why>`. The notes of the start go to standard error, the start line to standard output
  (`tierstore <version> listen=<addresses> mode=<mode> commit=<commit>`, the Rust release's), and `READY=1` to the
  service manager when `notify_socket` (the value of `NOTIFY_SOCKET`) names one; a send that fails is a warning, and
  the node serves. It then serves until `waits` says a stop has come (the system's waits: SIGTERM or SIGINT),
  copying the live gauges every `SLICE_MS`, drains and stops: exit 0.
- `start_node(path, host, flags, build, mounting)` starts, in order (node.mojo): the service (tierstore_service: the
  node file loaded and checked, the runtime, the S3 front's sockets bound); the lock of the cache directory,
  `<local_cache.path>/.lock`, which another process holding fails the start, by name; the fill over `packs-v2/` and
  the cold store (tierstore_fill), with a GET worker for each of `local_cache.max_concurrent_fills`; the S3 front
  (tierstore_front), whose GETs of keys under a `cache = true` prefix read through the fill, whose `/readyz` says
  `ready read-write`, and whose `/metricz` shows the live gauges of the provider and of the blocking threads; and,
  with an `fs` interface, the tree store over the cache directory, shared by the mount and the provider; the mount
  (tierstore_fs) of the tree core over that store and the fill; and the mount provider (tierstore_trees) on
  `interface.mount_provider.socket`, reading tree lists from the cold store. A step that fails stops the steps
  before it.
- `Node.stop` drains the service (`/readyz` is 503 `draining` from the drain's start, the sockets close at
  `server.drain_lb_wait`, the requests taken end or are cut at `server.drain_deadline`), joins the front's threads,
  stops the provider (its socket removed), unmounts and joins the mount's readers, stops the fill and gives the lock
  back.
- `Mounting` is the seam of the mount: `SystemMounting` is komira's `Mounter` (`/dev/fuse`, then `fusermount3`);
  the tests' `FakeMounting` (testing.mojo) hands a connection on a socket pair.
- Each part reads its keys of the node file through node_settings.mojo: the cold store's endpoints, bucket,
  region (`us-east-1` when none is given) and `credentials_file` (only `credential_source = "file"` is served; any
  other source is refused by name), the tree store's `[trees]`, the provider's mount point and
  `trees.max_sources`.

What this release does not do yet, as the design orders it: the hand-over of a running node to the next (step T20),
so a restart is a stop and a start; the journal of the cache and its eviction (nothing the fill keeps is read again
after a restart, and the cache's budget is not enforced); the `obj/` folder of whole small objects (every cached
object is kept in `packs-v2/`); and a cache whose lock another process holds (the Rust release serves it
read-only).

The start line, and the address of the service manager's socket:

<!-- mojo-hidden from std.testing import assert_equal, assert_true -->
```mojo
from libc.unix_datagram import UnixAddress
from tierstore_node import start_line
from tierstore_node.notify import manager_address

var addresses = List[String]()
addresses.append(String("127.0.0.1:9300"))
assert_equal(
    start_line(String("0.4.0"), String("0123456789ab"), addresses, String("write-through-cache")),
    "tierstore 0.4.0 listen=127.0.0.1:9300 mode=write-through-cache commit=0123456789ab\n",
)
assert_true(manager_address(String("@systemd/notify")).value() == UnixAddress.abstract_name(String("systemd/notify")))
```
