# =============================================================================
# reserved.mojo: the keys the S3 front keeps out of a client's reach.
#
# The Rust release keeps three prefixes for itself (`crates/tierstore/src/
# journal.rs`, `RESERVED_PREFIXES` and `is_reserved`): `_journal/`,
# `_tiering/` and `_entries/`. A key is reserved when it starts with one of
# them, byte for byte: `_journal` with no slash is not, nor is `a/_journal/x`,
# nor `_Journal/x`. `pins/` is not among them: a key under it is an ordinary
# object (the Rust release's `server/ops/pins_keys_tests.rs`).
# =============================================================================

comptime JOURNAL_PREFIX = "_journal/"
"""The prefix of the proxies' journal."""
comptime TIERING_PREFIX = "_tiering/"
"""The prefix of the records of tiering."""
comptime ENTRIES_PREFIX = "_entries/"
"""The prefix of the entry store."""


def is_reserved(key: String) -> Bool:
    """Whether `key` is under a prefix the proxy keeps for itself."""
    return key.startswith(JOURNAL_PREFIX) or key.startswith(TIERING_PREFIX) or key.startswith(ENTRIES_PREFIX)
