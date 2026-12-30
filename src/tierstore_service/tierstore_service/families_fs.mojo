# =============================================================================
# families_fs.mojo: the families of the mount and of the outbox.
#
# One call of `FamilyTable` per family, in the order the page renders them:
# its name, its `# HELP` line, for a histogram its bounds, and its labels
# (`name=value,value;name=...`, a label with no value after `=` taking any
# value). The names, kinds, labels and bounds are those the Rust release
# renders (server/local_cache/, server/treefs/, server/outbox/), and each name
# is on crates/tierstore/docs/metrics.md (the sections "Cache node: ..." and
# "Commits of the put directory" under "Not in a release yet"); the help is
# the page's account of the family.
# =============================================================================

from metrics.text_format import MetricsTextError

from .family_table import FamilyTable, fs_seconds_bounds, start_seconds_bounds


def add_fs_families(mut t: FamilyTable) raises MetricsTextError:
    """The mount and its file system core: attaches, descriptors, opens, mapped
    tree lists, maps and permits, trees in memory, requests, the kernel
    queue, runs and commits."""
    t.histogram(
        "tierstore_fs_tree_attach_seconds",
        "Seconds from a lookup's start to its answer for each lookup that attached a tree, by outcome",
        fs_seconds_bounds(),
        "outcome=ok,absent,failed",
    )
    t.gauge(
        "tierstore_fs_cache_descriptors",
        "Cache files that a mount's fs process held open at its last report",
        "mount=",
    )
    t.counter(
        "tierstore_fs_open_descriptor_failures_total",
        "Opens of a mount's files that failed for lack of descriptors (EMFILE, ENFILE),"
        " summed over its reports",
        "mount=",
    )
    t.histogram(
        "tierstore_fs_open_seconds",
        "Seconds from a request's arrival to its answer for each open of a file of a tree,"
        " by outcome and source",
        fs_seconds_bounds(),
        "outcome=ok,error;source=cached,filled",
    )
    t.gauge(
        "tierstore_fs_opens_waiting",
        "Opens begun and not yet answered at each mount's last report, summed over the mounts",
    )
    t.gauge(
        "tierstore_fs_tree_lists_mapped",
        "Tree lists mapped in a mount's process at its last report, each counted once",
        "mount=",
    )
    t.gauge(
        "tierstore_fs_tree_list_mapped_bytes",
        "Bytes of the mapped tree lists of a mount, in whole pages, as budgeted against the cap",
        "mount=",
    )
    t.gauge(
        "tierstore_fs_tree_list_ram_bytes",
        "The cap on mapped tree lists of a mount, fs.tree_list_ram_bytes or the value the control socket set",
        "mount=",
    )
    t.counter(
        "tierstore_fs_tree_list_releases_total",
        "Tree lists a mount released, by why: cap to make room under the cap,"
        " idle at the sweep for idle trees",
        "mount=;why=cap,idle",
    )
    t.counter(
        "tierstore_fs_tree_list_over_cap_total",
        "Lists mapped past the cap because every list mapped was held",
        "mount=",
    )
    t.gauge(
        "tierstore_fs_known_dirs",
        "Directories above the fs locations whose paths the core holds, at most 65536",
        "mount=",
    )
    t.gauge(
        "tierstore_fs_read_buffers_in_use",
        "Buffers of the read pool held now by READs, at most fs.read_buffers",
        "mount=",
    )
    t.gauge(
        "tierstore_fs_tree_read_counts",
        "Trees the core counts the reads of, at most 65536",
        "mount=",
    )
    t.gauge(
        "tierstore_fs_tree_reads_running",
        "Reads of placed trees of records that run now, at most 32",
        "mount=",
    )
    t.gauge(
        "tierstore_fs_tree_reads_waiting",
        "Reads of trees of records waiting now for one of the 32 permits; none is refused",
        "mount=",
    )
    t.counter(
        "tierstore_fs_known_dirs_cleared_total",
        "Times the map of known directories was cleared at its bound",
        "mount=",
    )
    t.counter(
        "tierstore_fs_read_buffer_waits_total",
        "READs of a cache file that found no read buffer free and waited for one; none is refused",
        "mount=",
    )
    t.counter(
        "tierstore_fs_tree_read_counts_cleared_total",
        "Times the map of tree read counts was cleared at its bound",
        "mount=",
    )
    t.gauge(
        "tierstore_fs_holder_held",
        "What each count-bounded holder of a mount holds now",
        "mount=;holder=attach_failures,control_connections,implicit_tree_bytes,put_commits,"
        "put_committed,put_dirs,put_readdir_items,put_staged,tree_heap_bytes,tree_numbers,trees_in_memory",
    )
    t.gauge(
        "tierstore_fs_holder_limit",
        "The count or byte bound of each holder of a mount; 0 means no limit",
        "mount=;holder=attach_failures,control_connections,implicit_tree_bytes,put_commits,"
        "put_committed,put_dirs,put_readdir_items,put_staged,tree_heap_bytes,tree_numbers,trees_in_memory",
    )
    t.counter(
        "tierstore_fs_holder_refused_total",
        "Refusals by each bounded holder of a mount, grown by what each process's total grew by",
        "mount=;holder=attach_failures,control_connections,implicit_tree_bytes,put_commits,"
        "put_committed,put_dirs,put_readdir_items,put_staged,tree_heap_bytes,tree_numbers,trees_in_memory",
    )
    t.histogram(
        "tierstore_fs_request_seconds",
        "Seconds from arrival to answer of each request of a mount's frontend, by kind, whatever the answer",
        fs_seconds_bounds(),
        "kind=lookup,getattr,access,open,read,readdir,readlink,other",
    )
    t.gauge(
        "tierstore_fuse_kernel_waiting",
        "Requests of the FUSE connection waiting for an answer, read by the process or not yet read",
    )
    t.gauge(
        "tierstore_fuse_kernel_max_background",
        "Most requests the kernel keeps in the background on the FUSE connection,"
        " as the process's INIT answer asked",
    )
    t.gauge(
        "tierstore_fuse_kernel_congestion_threshold",
        "Background requests at which the kernel counts the FUSE connection as congested",
    )
    t.histogram(
        "tierstore_fs_run_attach_seconds",
        "Seconds from request to answer of each attach of a tree for a run, by outcome",
        fs_seconds_bounds(),
        "outcome=ok,failed",
    )
    t.histogram(
        "tierstore_fs_run_attach_part_seconds",
        "Seconds of each part (fetch, flatten, append) of an attach of a tree for a run, by part and outcome",
        fs_seconds_bounds(),
        "part=fetch,flatten,append;outcome=ok,failed",
    )
    t.histogram(
        "tierstore_fs_run_detach_seconds",
        "Seconds from request to answer of each detach of a run, holds given back included, by outcome",
        fs_seconds_bounds(),
        "outcome=ok,failed",
    )
    t.histogram(
        "tierstore_fs_put_commit_seconds",
        "Seconds from the rename to its answer for each commit of the put directory, by outcome",
        fs_seconds_bounds(),
        "outcome=ok,failed",
    )
    t.histogram(
        "tierstore_fs_put_commit_part_seconds",
        "Seconds of each part (wait, hash, upload, record) of a commit of the put directory,"
        " by part and outcome",
        fs_seconds_bounds(),
        "part=wait,hash,upload,record;outcome=ok,failed",
    )


def add_outbox_families(mut t: FamilyTable) raises MetricsTextError:
    """The outbox of write-behind: its acknowledgements, records, copies and
    claims, and the reads of its peers."""
    t.counter(
        "tierstore_outbox_acks_total",
        "PUTs and DELETEs of an object answered 2xx, by the ack level named in x-tierstore-ack",
        "level=page,disk,hot,cold",
    )
    t.gauge(
        "tierstore_outbox_unpassed_records",
        "Records not yet copied to the upstream, those kept for the operator included",
    )
    t.gauge(
        "tierstore_outbox_unpassed_bytes",
        "Bytes of the bodies of the records not yet copied: what is left to copy",
    )
    t.gauge(
        "tierstore_outbox_lane_bytes",
        "Bytes of the outbox's lane files on disk, which the outbox's byte bound is judged on",
    )
    t.gauge(
        "tierstore_outbox_oldest_unpassed_seconds",
        "Age of the oldest record not yet copied; 0 when none is held",
    )
    t.histogram(
        "tierstore_outbox_copy_seconds",
        "Seconds from commit to the upstream's answer for each record that reached the upstream",
        start_seconds_bounds(),
    )
    t.counter(
        "tierstore_outbox_passed_total",
        "Records that left the outbox without loss, by outcome: created, same, cancelled or deleted",
        "outcome=created,same,cancelled,deleted",
    )
    t.counter(
        "tierstore_outbox_copy_failures_total",
        "Attempts to copy a record that failed, each counted once, by reason",
        "reason=unavailable,slow_down,upstream_conflict,full,not_found,refused,read_back,exists",
    )
    t.gauge(
        "tierstore_outbox_kept_records",
        "Records kept for the operator: conflicts, refusals and fenced records, until dropped",
    )
    t.counter(
        "tierstore_outbox_written_through_total",
        "Writes asking for page or disk that were written through to the upstream and answered at hot,"
        " by reason",
        "reason=bytes,records,age,sync_failed,not_open,unreadable,unclaimed",
    )
    t.counter(
        "tierstore_outbox_barrier_waits_total",
        "Barriers and flushes that waited for the records before them, by how the wait ended",
        "outcome=passed,deadline,kept",
    )
    t.counter(
        "tierstore_outbox_dropped_total",
        "Lane files cut at a bad record when the outbox was opened; the records before the cut are kept",
        "why=torn",
    )
    t.counter(
        "tierstore_outbox_lost_records_total",
        "Records the node had answered and lost, by why",
        "why=sync_failed,read_back,missing_at_start,dropped,fenced",
    )
    t.gauge(
        "tierstore_claims",
        "Claims of claimable prefixes the node keeps in memory, by state",
        "state=held,lapsed,released_unpassed",
    )
    t.counter(
        "tierstore_claim_answers_total",
        "Answers of the node's claim calls, by outcome: granted, renewed or refused",
        "outcome=granted,renewed,refused",
    )
    t.counter(
        "tierstore_peer_reads_total",
        "Reads of a key the upstream lacks that asked the claim's nodes, by what they answered",
        "outcome=record,tombstone,none,unreachable",
    )
