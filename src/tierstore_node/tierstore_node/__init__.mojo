"""The serving node of the Mojo tierstore (docs/design/mojo-tierstore.md,
step T19a of section 6): the run of `tierstore --config <file>`, which starts
every part the node file asks for (the service, the cache's fill, the S3
front reading through the cache, and with an `fs` interface the mount and
the mount provider), tells the service manager it is ready, serves until
SIGTERM, drains and exits 0 (README.md).

Modules:
  - tasks.mojo          `NodeTask`, `NodeJob`: the runtime's task and job.
  - node_settings.mojo  what each part reads of the node file; the start line.
  - notify.mojo         `READY=1` to the service manager.
  - mounting.mojo       `Mounting`, `SystemMounting`: the mount's seam.
  - node.mojo           `Node`, `start_node`: the parts, started and stopped.
  - serve.mojo          `serve_node`: the run, to its exit status.
  - testing.mojo        the tests' mounting, upstream and node files.
"""

from .mounting import Mounting, SystemMounting
from .node import Node, start_node
from .node_settings import start_line
from .notify import notify_ready
from .serve import SLICE_MS, serve_node
from .tasks import NodeJob, NodeTask
