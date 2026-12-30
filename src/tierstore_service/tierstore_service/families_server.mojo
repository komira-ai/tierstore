# =============================================================================
# families_server.mojo: the families of the upstream connections, the mount
# provider, the drain, the bounds of the front, the resources, the hand-off,
# the blocking calls and the heap.
#
# One call of `FamilyTable` per family, in the order the page renders them:
# its name, its `# HELP` line, for a histogram its bounds, and its labels
# (`name=value,value;name=...`, a label with no value after `=` taking any
# value). The names, kinds, labels and bounds are those the Rust release
# renders (server/local_cache/, server/bounds.rs, server/runtime/limits.rs,
# server/handoff/sessions.rs, blocking.rs, server/heap.rs, server/metricz.rs),
# and each name is on crates/tierstore/docs/metrics.md ("On /metricz today"
# and the sections of each under "Not in a release yet"); the help is the
# page's account of the family.
# =============================================================================

from metrics.text_format import MetricsTextError

from .family_table import FamilyTable, prepare_seconds_bounds, start_seconds_bounds, upstream_seconds_bounds


def add_upstream_families(mut t: FamilyTable) raises MetricsTextError:
    """The connections of the cache to its upstream: their waits, holds,
    requests and bounds."""
    t.histogram(
        "tierstore_upstream_class_connection_wait_seconds",
        "Seconds each upstream request waited for a connection, by request class",
        upstream_seconds_bounds(),
        "class=metadata,demand,prepare,background",
    )
    t.gauge(
        "tierstore_upstream_class_requests_waiting",
        "Upstream requests of each class waiting for a connection now, every endpoint together",
        "class=metadata,demand,prepare,background",
    )
    t.histogram(
        "tierstore_upstream_connection_held_seconds",
        "Seconds each upstream request held its connection, counted when the connection is let go,"
        " by operation",
        upstream_seconds_bounds(),
        "op=get,head,put,copy,delete,list,multipart,session",
    )
    t.histogram(
        "tierstore_upstream_connection_wait_seconds",
        "Seconds each upstream request waited for a connection, from asking for one to taking it",
        upstream_seconds_bounds(),
    )
    t.gauge(
        "tierstore_upstream_connections_in_use",
        "Requests that hold a connection of the endpoint now, from before sending until the answer is dropped",
        "endpoint=",
    )
    t.gauge(
        "tierstore_upstream_connections_limit",
        "Most connections allowed for each upstream endpoint: 64, a constant of the release",
    )
    t.histogram(
        "tierstore_upstream_request_seconds",
        "Seconds from just before an upstream request is signed until its answer headers arrive or it fails",
        upstream_seconds_bounds(),
        "op=get,head,put,copy,delete,list,multipart,session;outcome=2xx,3xx,4xx,5xx,other,failed",
    )
    t.counter(
        "tierstore_upstream_requests_refused_total",
        "Upstream requests that got no connection and were not sent: queue full or no connection free in time",
        "reason=queue_full,waited_out",
    )
    t.gauge(
        "tierstore_upstream_requests_waiting",
        "Upstream requests waiting for a connection now, every endpoint and class together",
    )
    t.gauge(
        "tierstore_upstream_requests_waiting_limit",
        "Most requests of one upstream class that may wait for a connection: 4096, a constant of the release",
    )


def add_provider_families(mut t: FamilyTable) raises MetricsTextError:
    """The mount provider: its sources and preparations, the time to a start,
    the steps of a preparation, the tree lists it refused, its UNAVAILABLE
    answers, the trees of records and the put ingest queue."""
    t.gauge(
        "tierstore_provider_preparing",
        "Preparations admitted that read their list or make their tree now",
    )
    t.counter(
        "tierstore_provider_unavailable_total",
        "Answers UNAVAILABLE of the mount provider, by reason",
        "reason=no_fs,not_ready,not_prepared_here,tree_gone,read_failed,store_failed,not_released",
    )
    t.histogram(
        "tierstore_prepare_seconds",
        "Seconds from the Prepare that began a tree's preparation to the tree placed",
        prepare_seconds_bounds(),
    )
    t.histogram(
        "tierstore_prepare_step_seconds",
        "Seconds each step of a preparation took, by step",
        prepare_seconds_bounds(),
        "step=turn,sidecar,list,parse,place,size,roots,open",
    )
    t.histogram(
        "tierstore_request_to_start_seconds",
        "Seconds from a run's first Prepare to the first lookup or listing tierstore fs serves in its trees",
        start_seconds_bounds(),
    )
    t.counter(
        "tierstore_list_refused_total",
        "Preparations refused because a tree's list is of a version or cell digest this release does not read",
        "reason=v1_list,missing_sidecar,unknown_cell_digest,unknown_version",
    )
    t.counter(
        "tierstore_l2_sidecar_missing_total",
        "Preparations that found no L2 sidecar of their tree, whether the list was then placed or refused",
    )
    t.counter(
        "tierstore_l2_sidecar_fallback_total",
        "Trees placed from their list cas/l/<id> for want of an L2 sidecar",
    )
    t.gauge(
        "tierstore_trees_record_bytes",
        "Estimated bytes the trees of records the store holds keep in memory",
    )
    t.gauge(
        "tierstore_trees_record_bytes_limit",
        "Most bytes the trees of records may hold in memory: 4294967296",
    )
    t.counter(
        "tierstore_trees_record_refused_total",
        "Placements of a new tree of records refused because the bound would be passed",
    )
    t.counter(
        "tierstore_put_ingest_queue_full_total",
        "Files not queued for a put because the queue was at its bound",
    )
    t.gauge(
        "tierstore_put_ingest_queued",
        "Files waiting for one of the puts to end",
    )


def add_late_requests_families(mut t: FamilyTable) raises MetricsTextError:
    """The requests that came too late in a drain."""
    t.counter(
        "tierstore_drain_late_requests_total",
        "In a drain, connections whose peer wrote after the server shut its end for writing,"
        " counted once each",
    )


def add_front_bounds_families(mut t: FamilyTable) raises MetricsTextError:
    """The bodies of the S3 front and their bound."""
    t.gauge(
        "tierstore_s3_bodies_in_flight",
        "Request bodies, streamed or read whole, that hold a permit now",
    )
    t.gauge(
        "tierstore_s3_bodies_waiting",
        "Request bodies waiting for a permit now, with no byte of them read",
    )
    t.gauge(
        "tierstore_s3_bodies_limit",
        ""
        "Most request bodies that may hold a permit: server.max_concurrent_puts as the process started with it",
    )


def add_resources_families(mut t: FamilyTable) raises MetricsTextError:
    """The budgets of the resources of the process and what holds them."""
    t.gauge(
        "tierstore_resource_budget",
        "Budget of each resource: the limit read at start less carve-outs and headroom,"
        " or the bound the settings give",
        "resource=",
    )
    t.gauge(
        "tierstore_resource_budget_source",
        "Where the budget of each resource read or derived at start came from, as the start logs it",
        "resource=descriptors,memory,put_dirs,committed_names,attachments,tree_spans;source=",
    )
    t.gauge(
        "tierstore_resource_carved",
        "What is taken out of the descriptors budget for each user bounded by a constant",
        "resource=descriptors;user=s3,front,oci_front,handoff,staged_files,fs_core",
    )
    t.gauge(
        "tierstore_resource_held",
        "What is charged against the budget of each resource, or read from its holders at this scrape",
        "resource=",
    )
    t.gauge(
        "tierstore_resource_in_use",
        "What of held cannot be let go, for each resource",
        "resource=",
    )
    t.gauge(
        "tierstore_resource_held_bytes_by_kind",
        "Bytes of cache_disk groups the holders hold,"
        " by kind of holder; the kinds sum to in_use of cache_disk",
        "resource=cache_disk;kind=session,other",
    )
    t.gauge(
        "tierstore_resource_in_use_peak",
        "Highest in_use of each resource since the start, as seen at a scrape or recorded by the engine",
        "resource=",
    )
    t.counter(
        "tierstore_resource_refusals_total",
        "Requests refused for want of the resource",
        "resource=",
    )
    t.gauge(
        "tierstore_resource_sweep_stuck",
        "1 while the sweep of the resource backs off, having let go of nothing",
        "resource=",
    )
    t.gauge(
        "tierstore_resource_unused",
        "Held less in use, for each resource",
        "resource=",
    )
    t.counter(
        "tierstore_resource_waits_total",
        "Requests that waited for room in the resource",
        "resource=",
    )


def add_handoff_families(mut t: FamilyTable) raises MetricsTextError:
    """The conversations of the hand-off."""
    t.gauge(
        "tierstore_handoff_sessions_open",
        "Conversations of the hand-off control socket open now",
    )
    t.gauge(
        "tierstore_handoff_sessions_limit",
        "Most hand-off conversations that may be open: 16, a constant of the release",
    )
    t.counter(
        "tierstore_handoff_sessions_full_total",
        "Times the hand-off control socket stopped accepting because 16 conversations were open",
    )
    t.counter(
        "tierstore_handoff_sessions_expired_total",
        "Hand-off conversations closed because the peer was silent too long",
    )


def add_blocking_families(mut t: FamilyTable) raises MetricsTextError:
    """The threads and lanes of the blocking calls of the process."""
    t.gauge(
        "tierstore_blocking_threads",
        "Blocking threads of the process that run now, busy or idle; never more than the limit",
    )
    t.gauge(
        "tierstore_blocking_threads_limit",
        "Most blocking threads that may run: server.max_blocking_threads as the process started with it",
    )
    t.gauge(
        "tierstore_blocking_calls_limit",
        "Slots of each blocking-call lane: half the threads for work, a quarter for wait",
        "lane=work,wait",
    )
    t.gauge(
        "tierstore_blocking_calls_running",
        "Blocking calls that hold a slot of the lane now",
        "lane=work,wait",
    )
    t.gauge(
        "tierstore_blocking_calls_waiting",
        "Blocking calls that wait for a slot of the lane now",
        "lane=work,wait",
    )


def add_heap_families(mut t: FamilyTable) raises MetricsTextError:
    """The memory the allocator has committed."""
    t.gauge(
        "tierstore_heap_resident_bytes",
        "Bytes of memory the allocator has committed from the system now: the heap alone,"
        " from mimalloc commit_current",
    )
