# =============================================================================
# known.mojo: every key of every table of the Rust release's node file.
#
# Each list is the field list of the Rust release's table (its serde struct,
# in declaration order), so a key the Rust release reads is never "unknown"
# here, whether this release serves it, refuses it by name, or refuses it in
# this shape of node. `server.io_lane_threads` and `server.memory_limit` are
# this release's own: the threads of the I/O lane (docs/design/mojo-tierstore.md,
# section 3.2) and the limit the memory pools must fit in (memory.mojo); the
# Rust release warns about each and ignores it, as it does any key it does not
# know.
# =============================================================================

def top_keys() -> List[String]:
    return _words(
        "server hot_store cold_store interface oci local_cache policy trees cache content_addressed"
    )


def server_keys() -> List[String]:
    return _words(
        "listen proxy_id proxy_id_from_facts slot bucket region access_key_file tls_cert_file "
        "tls_key_file read_only_key_files presign_key_files gc_key_files scoped_key_files "
        "presign_max_expires grant_key_files grant_max_lifetime max_request_bytes max_concurrent_puts "
        "domains delete_concurrency put_permit_wait put_min_bytes_per_sec put_rate_grace "
        "body_idle_timeout aws_chunked_max_line_bytes min_secret_bytes s3_request_timeout "
        "backend_check_wait s3_connect_timeout s3_min_bytes_per_sec s3_pool_idle_timeout s3_read_retries "
        "s3_read_retry_wait s3_endpoint_attempts header_timeout accept_pause listen_backlog door_grace "
        "door_look put_pieces_queued oci_handshake_timeout max_connections max_concurrent_reads "
        "max_blocking_threads s3_chunks_waiting dir_copy_chunk dir_read_chunk s3_single_put_max "
        "s3_part_bytes drain_lb_wait drain_deadline handoff_socket handoff_wait io_lane_threads memory_limit"
    )


# The keys a cold tier of a cache node takes; the other keys of tier_keys()
# belong to the hot tier (hot_only_keys()).
def tier_common_keys() -> List[String]:
    return _words(
        "kind path bucket endpoint endpoints region credentials_file credential_source credential_profile "
        "conditional_delete skip_checks"
    )


# The keys only `[hot_store]` has, in the order the Rust release refuses
# them in `[cold_store]` (`refuse_hot_keys`, then `refuse_marks_keys`).
def hot_only_keys() -> List[String]:
    return _words(
        "marks_bucket budget high_water low_water critical copy_parallel lease_ttl lock_file "
        "usage_stale_after journal_linger journal_retention journal_batch_entries usage_refresh "
        "journal_page_size copy_rounds compare_range delete_rounds listing_heads upload_listing_calls "
        "abandoned_upload_after retry_min retry_max stray_grace stray_interval copy_back_ttl "
        "usage_interval usage_scan_interval proxy_usage_stale_after format_refresh delete_wait "
        "delete_poll_min delete_poll_max stray_rate copy_back_max scan_pages candidate_limit "
        "tag_record_limit entry_rounds heartbeat departure held_ttl emergency_cold_landing step_attempts "
        "step_retry_min step_retry_max read_window read_retries list_marker_pages want_retry "
        "want_recent_limit copy_back_max_bytes create_head_min_bytes deadline_margin reconcile_interval registration_retention "
        "idle_min idle_max lease_renew lease_margin listing_page_size stop_wait lock_retry "
        "first_beat_poll copy_concurrency marks_page orphan_after tombstone_hold lock_lease evict_min_age"
    )


def tier_keys() -> List[String]:
    var keys = tier_common_keys()
    keys.extend(hot_only_keys())
    return keys^


def local_cache_keys() -> List[String]:
    return _words(
        "path layout budget high_water low_water critical free_floor pin_limit max_concurrent_fills "
        "max_concurrent_keeps read_buffers keep_wait keep_deadline write_through upstream_level outbox "
        "whole_fill_limit cache scrub_rate scrub_min_round pass_interval lock_interval scrub_tick "
        "listing_calls forget_limit revalidate_after head_before_put fill_chunk keep_queue_bytes "
        "fill_socket fill_socket_concurrency fill_socket_wait put_ingest put_ingest_prefixes"
    )


def trees_keys() -> List[String]:
    return _words(
        "enabled ttl ttl_max max_entries max_depth max_dir_entries max_request_bytes max_bytes "
        "max_placements prepare_concurrency max_sources prefetch_default "
        "prepare_prefetch create_timeout max_failures"
    )


def content_keys() -> List[String]:
    return _words(
        "prefix hash"
    )


def policy_keys() -> List[String]:
    return _words(
        "prefix cache revalidate_after ack writers order"
    )


# The keys of an `[[interface]]` entry's params, in the Rust release's order
# (its `Params`), which an unknown key's refusal lists.
def params_keys() -> List[String]:
    return _words(
        "port addresses tls_cert_file tls_key_file prefix max_connections connection_lifetime "
        "require_auth stage_read max_manifest_bytes read_chunk_bytes echo_bytes upstream socket "
        "mountpoint fetch_timeout owner client_group runtime_dir control_socket threads handoff_wait "
        "recover_wait reattach_concurrency tree_idle_secs tree_list_ram_bytes read_buffers nfs put "
        "fill_socket cache_path handoff_socket"
    )


# The params of the OCI front, which no other type takes.
def oci_params() -> List[String]:
    return _words(
        "port addresses tls_cert_file tls_key_file prefix max_connections connection_lifetime "
        "require_auth stage_read max_manifest_bytes read_chunk_bytes echo_bytes upstream"
    )


# The params only an fs interface takes, in the order other types refuse them.
def fs_params() -> List[String]:
    return _words(
        "owner client_group runtime_dir control_socket threads handoff_wait recover_wait "
        "reattach_concurrency tree_idle_secs tree_list_ram_bytes read_buffers nfs put fill_socket "
        "cache_path handoff_socket"
    )


def nfs_keys() -> List[String]:
    return _words(
        "listen mount mount_user mount_wait mount_retry fd_cache_shards fd_cache_per_shard jukebox_after "
        "drain_wait dead_timeout unmount_wait"
    )


def put_keys() -> List[String]:
    return _words(
        "enabled prefixes stage_dir max_object_bytes max_dir_bytes max_dir_files min_free_bytes "
        "commit_deadline_secs stage_ttl_secs committed_ttl_secs"
    )


def _words(text: String) -> List[String]:
    """The space-separated names of `text`."""
    var out = List[String]()
    for word in text.split(" "):
        if word.byte_length() > 0:
            out.append(String(word))
    return out^


def contains(names: List[String], name: String) -> Bool:
    for known in names:
        if known == name:
            return True
    return False


def one_of(names: List[String]) -> String:
    """The names as the Rust release lists the keys it expected:
    `` `a`, `b` ``."""
    var out = String()
    for i in range(len(names)):
        if i > 0:
            out += ", "
        out += String("`", names[i], "`")
    return out
