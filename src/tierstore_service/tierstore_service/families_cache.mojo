# =============================================================================
# families_cache.mojo: the families of the cache of a cache node.
#
# One call of `FamilyTable` per family, in the order the page renders them:
# its name, its `# HELP` line, for a histogram its bounds, and its labels
# (`name=value,value;name=...`, a label with no value after `=` taking any
# value). The names, kinds, labels and bounds are those the Rust release
# renders (server/local_cache/), and each name is on
# crates/tierstore/docs/metrics.md ("The cache-node cache (v1)" and the
# sections of the cache under "Not in a release yet"); the help is the page's
# account of the family.
# =============================================================================

from metrics.text_format import MetricsTextError

from .family_table import FamilyTable


def add_cache_families(mut t: FamilyTable) raises MetricsTextError:
    """The families of the cache: its reads, fills, evictions, scrub, gauges,
    extents, mode, writes, read path, and its calls to the upstream."""
    t.counter(
        "tierstore_cache_hits_total",
        "GETs of an object the cache holds, answered from disk, whole or ranged",
    )
    t.counter(
        "tierstore_cache_misses_total",
        "GETs of a key the cache is set to keep that were not answered from disk",
    )
    t.counter(
        "tierstore_cache_bytes_served_local_total",
        "Bytes of the answers that counted as cache hits",
    )
    t.counter(
        "tierstore_cache_bytes_served_upstream_total",
        "Bytes of every answer that was not a hit: pass-through reads and the read from disk after a fill",
    )
    t.counter(
        "tierstore_cache_fills_total",
        "Fills that wrote a new object into the cache",
    )
    t.counter(
        "tierstore_cache_fills_skipped_total",
        "Fills not started or not kept with nothing gone wrong: no free slot, no room, or a dropped copy",
    )
    t.counter(
        "tierstore_cache_fills_skipped_busy_total",
        "Skipped fills that found every fill slot taken",
    )
    t.counter(
        "tierstore_cache_fills_skipped_cut_total",
        "Skipped fills: copies of a missed S3 GET whose reader went away before the last byte",
    )
    t.counter(
        "tierstore_cache_fills_skipped_slow_total",
        "Skipped fills: copies of a missed S3 GET that the disk fell behind (the read went on)",
    )
    t.counter(
        "tierstore_cache_fill_failures_total",
        "Fills that ended without leaving an object in the cache, by reason",
        "reason=hash_mismatch,upstream_error,short_body,local_io,changed,aborted",
    )
    t.counter(
        "tierstore_cache_evictions_total",
        "Objects evicted from the cache, by reason",
        "reason=budget,floor,count",
    )
    t.counter(
        "tierstore_cache_pinned_skips_total",
        "Eviction passes that passed over an object because it has more than one hard link",
    )
    t.counter(
        "tierstore_cache_pin_skips_total",
        "Eviction passes that passed over an object because a tree pins it",
    )
    t.counter(
        "tierstore_cache_scrubbed_objects_total",
        "Objects the scrub hashed again",
    )
    t.counter(
        "tierstore_cache_scrubbed_bytes_total",
        "Bytes the scrub read for the objects it hashed again",
    )
    t.counter(
        "tierstore_cache_scrub_mismatches_total",
        "Objects the scrub dropped because their bytes no longer matched their digest",
    )
    t.counter(
        "tierstore_cache_scrub_errors_total",
        "Objects the scrub could not judge because a read failed or its check panicked",
    )
    t.counter(
        "tierstore_cache_discarded_at_start_total",
        "Files removed at start: incomplete files the scan found and what a fill left in the stage directory",
    )
    t.gauge(
        "tierstore_cache_bytes",
        "Bytes of objects in the cache",
    )
    t.gauge(
        "tierstore_cache_objects",
        "Objects in the cache",
    )
    t.gauge(
        "tierstore_cache_objects_limit",
        "Bound on the objects and entries by extents that the cache index holds together",
    )
    t.gauge(
        "tierstore_cache_evict_names_most",
        "Most names one batch of an eviction pass has held since the process started",
    )
    t.gauge(
        "tierstore_cache_scrub_names_most",
        "Most names one batch of the scrub has held since the process started",
    )
    t.gauge(
        "tierstore_cache_fs_free_bytes",
        "Free bytes of the file system of the cache directory",
    )
    t.gauge(
        "tierstore_cache_staging_files",
        "Files in the stage directory now: fills that are running",
    )
    t.counter(
        "tierstore_cache_fill_joins_total",
        "Fills the file system or the S3 front joined while running instead of starting one, by path",
        "path=mount,s3",
    )
    t.gauge(
        "tierstore_cache_fill_socket_waiting",
        "Range fills the file system asked for that wait now for a fill_socket_concurrency permit",
    )
    t.gauge(
        "tierstore_cache_fill_socket_running",
        "Fills that hold a fill_socket_concurrency permit now",
    )
    t.gauge(
        "tierstore_cache_upstream_reads_in_flight",
        "HEADs and GETs sent to the upstream and not yet answered",
    )
    t.counter(
        "tierstore_cache_fill_socket_busy_total",
        "File system fills answered busy because no fill_socket_concurrency permit came free in time",
    )
    t.gauge(
        "tierstore_cache_extent_entries",
        "Packs the cache holds only some ranges of (entries by extents)",
    )
    t.gauge(
        "tierstore_cache_extent_bytes",
        "Bytes the entries by extents have filled, each counted once",
    )
    t.gauge(
        "tierstore_cache_extent_flights",
        "Fills of ranges running now, whether waiting for a permit or reading",
    )
    t.counter(
        "tierstore_cache_extent_fills_total",
        "Ranges filled from the upstream and hashed against the digest the caller gave",
    )
    t.counter(
        "tierstore_cache_extent_fill_bytes_total",
        "Bytes the range fills added to the cache",
    )
    t.counter(
        "tierstore_cache_extent_fill_failures_total",
        "Fills of a range that left nothing, by reason",
        "reason=upstream,mismatch,short,no_space,busy,read_only,io,changed,aborted",
    )
    t.counter(
        "tierstore_cache_extent_joins_total",
        "Requests for a range that joined a fill of the same range already running",
    )
    t.counter(
        "tierstore_cache_extent_held_total",
        "Requests for a range found in the cache that asked the upstream nothing",
    )
    t.counter(
        "tierstore_cache_extent_promotions_total",
        "Entries by extents filled to the whole pack and moved into obj/ as an ordinary object",
    )
    t.counter(
        "tierstore_cache_extent_evictions_total",
        "Entries by extents removed by the eviction pass",
    )
    t.counter(
        "tierstore_cache_extent_flights_refused_total",
        "Range requests answered busy because the most range fills were already running",
    )
    t.counter(
        "tierstore_cache_span_checks_total",
        "Spans of a pack hashed from disk before their first read in this process",
    )
    t.counter(
        "tierstore_cache_span_check_bytes_total",
        "Bytes read for the span checks",
    )
    t.counter(
        "tierstore_cache_scrubbed_spans_total",
        "Spans of a tree the scrub hashed again against the SHA-256 of their file",
    )
    t.counter(
        "tierstore_cache_span_mismatches_total",
        "Spans that did not hash to their file's digest, found at first read or by the scrub",
        "by=open,scrub",
    )
    t.gauge(
        "tierstore_cache_pin_edges",
        "Pairs of an owner (a tree of a mount) and a blob it pins, now",
    )
    t.gauge(
        "tierstore_cache_pin_edges_limit",
        "Most owner and blob pairs the pins hold",
    )
    t.counter(
        "tierstore_cache_pin_edges_refused_total",
        "Pins of a new pair refused because the pins already held the most",
    )
    t.gauge(
        "tierstore_cache_mode",
        "One series per mode: 1 for the mode the cache is in now, 0 for the other",
        "mode=read_only,read_write",
    )
    t.counter(
        "tierstore_cache_revalidations_total",
        "Checks of a hit against the upstream, by result",
        "result=same,changed,gone,failed",
    )
    t.counter(
        "tierstore_cache_writes_through_total",
        "Whole-body create-only or plain puts the upstream took",
    )
    t.counter(
        "tierstore_cache_write_exists_total",
        "Puts answered already exists",
    )
    t.counter(
        "tierstore_cache_keeps_expired_total",
        "Puts answered before the local copy finished because it took longer than keep_wait",
    )
    t.counter(
        "tierstore_cache_write_keep_skipped_total",
        "Puts the upstream took where the node did not keep a copy, by reason",
        "reason=budget,io,busy,head,deleted,slow,deadline,read_only",
    )
    t.counter(
        "tierstore_cache_read_buffer_waits_total",
        "GETs that found too few buffers of the pool free and waited for theirs",
    )
    t.gauge(
        "tierstore_cache_read_buffers_in_use",
        "Buffers of the read pool held now by GETs",
    )
    t.counter(
        "tierstore_cache_upstream_reads_total",
        "Calls the cache sent to the upstream, by op",
        "op=get,head,list,list_uploads",
    )
    t.counter(
        "tierstore_cache_upstream_bytes_read_total",
        "Bytes that the cache's upstream GETs brought back",
    )
    t.counter(
        "tierstore_cache_head_hits_total",
        "HEADs the cache answered from its index",
    )
    t.counter(
        "tierstore_cache_head_misses_total",
        "HEADs the cache answered by asking the upstream",
    )
    t.counter(
        "tierstore_cache_upstream_puts_total",
        "Create-only or plain puts, or multipart completions, the upstream accepted",
    )
    t.counter(
        "tierstore_cache_upstream_put_bytes_total",
        "Bytes of the puts the upstream accepted, and of each part it accepted",
    )
    t.counter(
        "tierstore_cache_upstream_put_failures_total",
        "Puts or completions that reached the upstream and failed, or whose HEAD before the put failed,"
        " by reason",
        "reason=exists,unavailable,full,bad_digest,other",
    )
    t.counter(
        "tierstore_cache_upstream_short_objects_total",
        "Short objects a no-answer single PUT may leave at the S3 upstream, by what the check did",
        "result=removed,left,failed,skipped",
    )
    t.gauge(
        "tierstore_cache_upstream_failed_aborts",
        "Multipart uploads of the S3 upstream whose abort failed, kept to be aborted again",
    )
    t.counter(
        "tierstore_cache_upstream_failed_aborts_dropped_total",
        "Failed aborts dropped from the retry list and left to the bucket's lifecycle rule",
    )
    t.gauge(
        "tierstore_fetch_fills",
        "Fills the fetch engine holds now: packs with a want, a wait or a part in progress",
    )
    t.gauge(
        "tierstore_fetch_wants",
        "Cells the fills want now, until their cell is published or the fill fails or is lost",
    )
    t.counter(
        "tierstore_fetch_wants_declined_total",
        "Wants of a cell, other than a read's, declined because the wants were at their limit",
    )
    t.gauge(
        "tierstore_fetch_wants_limit",
        "The bound of the wants",
    )
    t.gauge(
        "tierstore_upstream_answer_limit_bytes",
        "Most bytes the S3 client reads of one upstream answer of a kind; 0 for a non-S3 upstream",
        "kind=list,parts,uploads,create,complete,copy,object",
    )
    t.counter(
        "tierstore_upstream_answers_refused_total",
        "Upstream answers refused for being larger than the limit of their kind",
        "kind=list,parts,uploads,create,complete,copy,object",
    )
    t.counter(
        "tierstore_s3_put_failures_total",
        "Streamed PUTs on the S3 listener answered with an error, by the reason of the answer",
        "reason=timeout,incomplete,bad_digest,too_large,busy,full,exists,upstream,other",
    )
