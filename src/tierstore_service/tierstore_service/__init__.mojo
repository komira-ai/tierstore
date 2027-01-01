"""The service of the Mojo tierstore: its start, its listeners, its drain, and
the sizes of its lanes and pools (docs/design/mojo-tierstore.md, section 3,
step T4 of 6.2).

`start_service` loads and checks a node file, sizes the lanes and pools
(`LaneSizes`), maps the read pool, starts the work-stealing runtime with its
I/O lane (`IoLane`) and binds the S3 front's `Listeners`. `Service` takes
requests through a `RequestGate` and drains: it serves through
`server.drain_lb_wait`, then closes its listeners and takes no new request,
and ends when the requests it took have ended or at `server.drain_deadline`
(`Drained`). `LiveGauges` carries the figures of five live series of `/metricz` from the threads that know them to the
front. `Service.metricz` makes the page of `/metricz` (`Metricz`): the
metric families of crates/tierstore/docs/metrics.md, in blocks
(`MetriczBlocks`), with the build (`BuildInfo`) and the digest of the node
file (`config_sha256`).
"""

from .drain import (
    DRAIN_ENDED,
    DRAIN_SETTLE,
    DRAIN_WAITING,
    NOT_READY,
    SERVING,
    SETTLED,
    Admitted,
    Drained,
    DrainRun,
    RequestGate,
)
from .io_lane import IoLane, IoSubmission
from .listeners import Listeners, bind_set
from .live_gauges import LiveGauges, live_blocks
from .metricz import BuildInfo, Metricz, MetriczBlocks, config_sha256
from .service import Service, ServiceHost, start_service
from .sizes import (
    IO_QUEUE_PER_THREAD,
    READ_BUFFER_BYTES,
    READ_BUFFERS_PER_READ,
    SERVICE_TASKS,
    LaneSizes,
    lane_sizes,
)
