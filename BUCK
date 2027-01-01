# Written once by `buildrules sync`; yours after that. The workspace's targets: :check, and one aggregate per step.
load("//:buildrules.bzl", "cargo_workspace")

cargo_workspace(
    path = ".",
    # Cargo.toml's [workspace] members, one directory each and in the same order, so that the sync on the farm
    # (`:sync_patch`) stages a member the table does not list yet.
    members = [
        "crates/compat",
        "crates/coverage-gate",
        "crates/fsbench",
        "crates/objstore-conformance",
        "crates/objstore-s3",
        "crates/tierstore",
        "crates/tierstore-blackbox",
        "crates/tierstore-budget",
        "crates/tierstore-docs",
        "crates/tierstore-entry",
        "crates/tierstore-evict",
        "crates/tierstore-examples",
        "crates/tierstore-fetch",
        "crates/tierstore-fetch-api",
        "crates/tierstore-format",
        "crates/tierstore-harness",
        "crates/tierstore-hashpool",
        "crates/tierstore-index",
        "crates/tierstore-journal",
        "crates/tierstore-limits",
        "crates/tierstore-list",
        "crates/tierstore-measure",
        "crates/tierstore-metrics",
        "crates/tierstore-model",
        "crates/tierstore-mount-client",
        "crates/tierstore-mount-server",
        "crates/tierstore-node",
        "crates/tierstore-outbox-index",
        "crates/tierstore-plan",
        "crates/tierstore-store-api",
        "crates/tierstore-testkit",
        "crates/tierstore-tree",
        "crates/tierstore-trees-api",
        "crates/tsfuse",
        "crates/xtask",
    ],
)

# The files of the repository outside the crates that a crate's code or tests read: an `include_str!`
# or `#[path]` at compile time, or a file a test opens. A Buck2 action sees only its declared inputs,
# so each member that reads one names it in `extra_srcs` (its BUCK file). Each is exported by
# reference: the file stays at its path in the repository, so the relative path the code uses
# (`../../packaging/...`) resolves in the action as in a checkout.
_READ_BY_CRATES = [
    "LICENSE",
    "README.md",
    "docs/design/fetch-cache-serve.md",
    "docs/design/tierstore-handover.md",
    "docs/measurements",
    "examples",
    "packaging",
]

[
    export_file(
        name = path,
        src = path,
        mode = "reference",
        visibility = ["PUBLIC"],
    )
    for path in _READ_BY_CRATES
]

# Read by a test of a Mojo package of src/ (its BUCK file's `test_data`), exported by reference like the files above.
export_file(
    name = "docs/stored-formats.md",
    src = "docs/stored-formats.md",
    mode = "reference",
    visibility = ["PUBLIC"],
)

# The Mojo packages of src/ (docs/design/mojo-tierstore.md, section 2.3), which the farm lane builds beside
# `:ci` (.github/workflows/farm.yml). Building a package runs its tests and its README's examples first,
# and the package exists only when they all pass. One line per package, sorted, the program of
# tierstore_measure, which is only compiled, and the program `tierstore` with the test that runs its `--version`.
filegroup(
    name = "mojo",
    srcs = [
        "//src/tierstore_cache:tierstore_cache",
        # The program `tierstore`, and its `--version` run once (src/tierstore_cli/BUCK).
        "//src/tierstore_cli:tierstore",
        "//src/tierstore_cli:tierstore_cli",
        "//src/tierstore_cli:tierstore_is_named_tierstore",
        "//src/tierstore_config:tierstore_config",
        "//src/tierstore_fetch:tierstore_fetch",
        "//src/tierstore_fill:tierstore_fill",
        "//src/tierstore_front:tierstore_front",
        "//src/tierstore_fs:tierstore_fs",
        "//src/tierstore_hook:tierstore_hook",
        # The program of the farm measurement of section 3.5, compiled only: building it measures nothing.
        "//src/tierstore_measure:shared_host_bin",
        "//src/tierstore_measure:tierstore_measure",
        "//src/tierstore_node:tierstore_node",
        "//src/tierstore_service:tierstore_service",
        "//src/tierstore_trees:tierstore_trees",
        "//src/tierstore_upstream:tierstore_upstream",
    ],
)

# The documentation site (crates/tierstore/docs.toml), which the farm lane builds beside `:ci` and `:mojo`
# (.github/workflows/farm.yml): `dist`, made only once every check of the pages passed (each block that runs, the links,
# the manifest, the example files), with the bundle of the skill under skills/; the marker that `docsite check-dist` passed
# on it; the check that its skills/ is the bundle `skillbundle assemble` wrote, byte for byte (skill_in_dist.bzl); and the
# marker that the command reference in it is the help of the binary built beside it, and the test that that binary is named
# `tierstore` (program.bzl's `program_name_test`).
filegroup(
    name = "docs",
    srcs = [
        "//crates/tierstore:bundle_in_dist_equals_assembled_tree",
        "//crates/tierstore:cli_reference",
        "//crates/tierstore:docs",
        "//crates/tierstore:docs_check_dist",
        "//crates/tierstore:tierstore_bin_is_named_tierstore",
    ],
)
