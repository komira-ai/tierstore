# =============================================================================
# release.mojo: what the build says of itself (the Rust release's
# crates/tierstore/src/server/build_info.rs): its version and commit, which
# `--version` prints, and the capabilities `--capabilities` lists.
#
# This release lists no capability (docs/design/mojo-tierstore.md, section
# 5.4, item 3): none of the hand-over words an update hook reads
# (`handoff-socket-v1`, `handoff-cache-v1`, `handoff-state-dir-v1`,
# `handoff-service-v1`, `handoff-exec-v1`), since it neither offers nor takes
# a hand-over, and not `handover-v1`, whose behaviours it has none of either.
# A hook then switches to it or from it only by a restart. The step that
# brings the hand-over (T20) lists its words.
# =============================================================================


@fieldwise_init
struct Release(Copyable, Movable):
    """The version and the commit of the build, as the program was given
    them."""

    var version: String
    """The version, `x.y.z`."""
    var commit: String
    """The commit: twelve hex digits, or `unknown`."""


def capabilities() -> List[String]:
    """The capabilities this release lists, in the order it prints them:
    none (the module header)."""
    return List[String]()


def capabilities_text(names: List[String]) -> String:
    """The text `--capabilities` prints for `names`: each name and a newline,
    nothing for none."""
    var text = String()
    for name in names:
        text += String(name, "\n")
    return text^


def version_text(version: String, commit: String) -> String:
    """What `--version` prints: the program's name, the version, `+`, the
    commit and a newline."""
    return String("tierstore ", version, "+", commit, "\n")
