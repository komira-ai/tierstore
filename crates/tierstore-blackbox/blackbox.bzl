"""`blackbox_driver`: the driver of a `blackbox_test` (buildrules' rules/blackbox) of this crate; `release_file`: a file a release passes.

The rule runs its driver as one program with one argument, the root the packages were unpacked onto. This crate's driver,
`tierstore-blackbox`, takes `fake-s3` from beside its own binary under a root (src/driver.rs), so the two binaries of `:bin` are copied into one
directory and the driver's path in it is the program: the fake goes with the driver, and needs no package of its own. The `cases` of a `blackbox_driver`
are the `--case` flags of its program: a driver of one case, which the runner calls with the root as the last argument.
"""

load("@buildrules//rules/blackbox:checks.bzl", "candidate_keys", "check_candidate")
load("@buildrules//rules/core:pinned_file.bzl", "pinned_file")

_PROGRAMS = ["tierstore-blackbox", "fake-s3"]

def _impl(ctx):
    exes = {out.basename: out for out in ctx.attrs.bins[DefaultInfo].default_outputs}
    missing = [name for name in _PROGRAMS if name not in exes]
    if missing:
        fail("{}: {} has no binary {} (it has {})".format(ctx.label, ctx.attrs.bins.label, ", ".join(missing), ", ".join(sorted(exes.keys()))))
    bundle = ctx.actions.copied_dir(ctx.label.name, {name: exes[name] for name in _PROGRAMS})
    flags = []
    for case in ctx.attrs.cases:
        flags += ["--case", case]
    return [
        DefaultInfo(default_output = bundle),
        RunInfo(args = cmd_args([bundle.project("tierstore-blackbox")] + flags, hidden = bundle)),
    ]

blackbox_driver = rule(
    impl = _impl,
    attrs = {
        # The member's binaries (`cargo_package`'s `:bin`): `tierstore-blackbox` and `fake-s3` among them.
        "bins": attrs.dep(),
        # The cases it runs (`--case <name>` for each, before the root the runner appends); none: the driver's own choice under a root, the cases that need no mount.
        "cases": attrs.list(attrs.string(), default = []),
    },
)

def release_file(name, candidate, waiting, visibility = None):
    """The file a release names by `-c blackbox.<candidate>_url=... -c blackbox.<candidate>_sha256=... -c blackbox.<candidate>_size=...`, a
    download pinned to them, which a `blackbox_test` takes as a package by its label. With none of the three keys, a target that requires `waiting`, a
    constraint no platform has: it is incompatible, and so is every test that takes it, so nothing runs without a release's file and nothing runs an
    older release's in its place. One or two of the keys given, or a key given empty, is refused when the BUCK file loads (buildrules'
    `check_candidate`, as for a pin's `candidate`)."""
    who = "//{}:{}".format(native.package_name(), name)
    pin = check_candidate(who, candidate, [read_root_config("blackbox", key, None) for key in candidate_keys(candidate)])
    if pin == None:
        native.filegroup(name = name, srcs = [], target_compatible_with = [waiting], visibility = visibility)
        return
    pinned_file(name = name, url = pin.url, sha256 = pin.sha256, size_bytes = pin.size, visibility = visibility)
