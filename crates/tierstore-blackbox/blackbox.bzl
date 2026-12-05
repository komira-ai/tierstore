"""`blackbox_driver`: the driver of a `blackbox_test` (buildrules' rules/blackbox) of this crate; `bench_deb`: a Buck2-built binary as a .deb;
`release_file`: a file a release passes.

The rule runs its driver as one program with one argument, the root the packages were unpacked onto. This crate's drivers, `tierstore-blackbox`
and `tierstore-bench`, take `fake-s3` from beside their own binary under a root (src/driver.rs, src/bench/args.rs), so the binaries are copied
into one directory and the driver's path in it is the program: the fake goes with the driver, and needs no package of its own. The `cases` of a
`blackbox_driver` are the `--case` flags of its program: a driver of one case, which the runner calls with the root as the last argument. Its `flags`
are further arguments of its program, after the cases and before the root.

The runner calls the program with the root alone and refuses further arguments in its RunInfo, so the cases and flags of a `tierstore-blackbox`
driver are not in its RunInfo: they are written, one per line, into `tierstore-blackbox.args` beside it, which the driver reads when it is given the
root alone (src/driver.rs). Another program's flags stay in its RunInfo.
"""

load("@buildrules//rules/blackbox:checks.bzl", "candidate_keys", "check_candidate")
load("@buildrules//rules/core:pinned_file.bzl", "pinned_file")

_PROGRAMS = ["tierstore-blackbox", "fake-s3"]

def _impl(ctx):
    exes = {out.basename: out for out in ctx.attrs.bins[DefaultInfo].default_outputs}
    missing = [name for name in ctx.attrs.programs if name not in exes]
    if missing:
        fail("{}: {} has no binary {} (it has {})".format(ctx.label, ctx.attrs.bins.label, ", ".join(missing), ", ".join(sorted(exes.keys()))))
    if ctx.attrs.main not in ctx.attrs.programs:
        fail("{}: the program to run, {}, is not among the programs {}".format(ctx.label, ctx.attrs.main, ", ".join(ctx.attrs.programs)))
    flags = []
    for case in ctx.attrs.cases:
        flags += ["--case", case]
    files = {name: exes[name] for name in ctx.attrs.programs}
    args = flags + ctx.attrs.flags
    if ctx.attrs.main == "tierstore-blackbox" and args:
        files["tierstore-blackbox.args"] = ctx.actions.write(ctx.label.name + ".args", "".join([arg + "\n" for arg in args]))
        args = []
    bundle = ctx.actions.copied_dir(ctx.label.name, files)
    return [
        DefaultInfo(default_output = bundle),
        RunInfo(args = cmd_args([bundle.project(ctx.attrs.main)] + args, hidden = bundle)),
    ]

blackbox_driver = rule(
    impl = _impl,
    attrs = {
        # The member's binaries (`cargo_package`'s `:bin`, or its `:release`, the optimized units): the programs among them.
        "bins": attrs.dep(),
        # The programs copied into the one directory: the driver and what it starts beside itself.
        "programs": attrs.list(attrs.string(), default = _PROGRAMS),
        # The program of them that is the driver.
        "main": attrs.string(default = "tierstore-blackbox"),
        # The cases it runs (`--case <name>` for each, before the root the runner appends); none: the driver's own choice under a root, the cases that need no mount.
        "cases": attrs.list(attrs.string(), default = []),
        # More arguments of the program, as they are written on its command line (`--pass`, `heap`), after the `--case` flags and before the root the runner appends.
        "flags": attrs.list(attrs.string(), default = []),
    },
)

def _deb_impl(ctx):
    exes = {out.basename: out for out in ctx.attrs.bins[DefaultInfo].default_outputs}
    exe = exes.get(ctx.attrs.binary)
    if exe == None:
        fail("{}: {} has no binary {} (it has {})".format(ctx.label, ctx.attrs.bins.label, ctx.attrs.binary, ", ".join(sorted(exes.keys()))))
    deb = ctx.actions.declare_output(ctx.label.name + ".deb")

    # The packer of buildrules' blackbox toy (rules/blackbox/toy): a Debian package whose data member holds the binary at `dest`, mode 0755, the
    # form the runner unpacks. Its `channels` packer is gated on a test that reads its fixtures relative to buildrules' own root, so it is
    # built only there.
    ctx.actions.run(
        cmd_args(
            ctx.attrs._pack[RunInfo],
            "pack",
            "--out",
            deb.as_output(),
            "--file",
            cmd_args(ctx.attrs.dest, "=", exe, delimiter = ""),
        ),
        category = "deb",
        identifier = ctx.label.name,
    )
    return [DefaultInfo(default_output = deb)]

bench_deb = rule(
    impl = _deb_impl,
    attrs = {
        # The member's optimized binaries (`cargo_package`'s `:release`).
        "bins": attrs.dep(),
        # The binary of them the package ships, and the path it has in the package (no leading slash).
        "binary": attrs.string(),
        "dest": attrs.string(),
        "_pack": attrs.exec_dep(default = "buildrules//rules/blackbox/toy:toy", providers = [RunInfo]),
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
