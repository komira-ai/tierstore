"""`blackbox_driver`: the driver of a `blackbox_test` (buildrules' rules/blackbox) of this crate; `bench_deb`: a Buck2-built binary as a .deb;
`runnable_deb`: a Buck2-built program's directory (the binary and its `lib/`) as the release's .deb, made by the release's own builder;
`release_file`: a file a release passes; `archive_member_package`: one program of a pinned release archive as a package; `unzstd_debs`: pinned
Debian packages whose data member is zstd, rewritten into the form the runner unpacks.

The rule runs its driver as one program with one argument, the root the packages were unpacked onto. This crate's drivers, `tierstore-blackbox`
and `tierstore-bench`, take `fake-s3` from beside their own binary under a root (src/driver.rs, src/bench/args.rs), so the binaries are copied
into one directory and the driver's path in it is the program: the fake goes with the driver, and needs no package of its own. The `cases` of a
`blackbox_driver` are the `--case` flags of its program: a driver of one case, which the runner calls with the root as the last argument. Its `flags`
are further arguments of its program, after the cases and before the root.

The runner calls the program with the root alone and refuses further arguments in its RunInfo, so the cases and flags of a driver are not in
its RunInfo: they are written, one per line, into `<program>.args` beside it (`tierstore-blackbox.args`, `tierstore-bench.args`), which the program
reads when it is given the root alone (src/driver.rs, src/bench/run.rs).
"""

load("@buildrules//rules/blackbox:checks.bzl", "candidate_keys", "check_candidate")
load("@buildrules//rules/core:pinned_file.bzl", "pinned_file")
load("@buildrules//rules/core:unpack.bzl", "UNPACK", "unpack_cmd")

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
    if args:
        files[ctx.attrs.main + ".args"] = ctx.actions.write(ctx.label.name + ".args", "".join([arg + "\n" for arg in args]))
    bundle = ctx.actions.copied_dir(ctx.label.name, files)
    return [
        DefaultInfo(default_output = bundle),
        RunInfo(args = cmd_args(bundle.project(ctx.attrs.main), hidden = bundle)),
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

_DEB_ARCHITECTURES = {"linux-arm64": "arm64", "linux-x86_64": "amd64"}

def _runnable_deb_impl(ctx):
    exes = {out.basename: out for out in ctx.attrs.xtask[DefaultInfo].default_outputs}
    xtask = exes.get("xtask")
    if xtask == None:
        fail("{}: {} has no binary xtask (it has {})".format(ctx.label, ctx.attrs.xtask.label, ", ".join(sorted(exes.keys()))))
    if ctx.attrs.platform not in _DEB_ARCHITECTURES:
        fail("{}: the platform {} has no Debian package (only {})".format(ctx.label, ctx.attrs.platform, ", ".join(sorted(_DEB_ARCHITECTURES.keys()))))
    out = ctx.actions.declare_output(ctx.label.name, dir = True)

    # The release's own builder, `xtask release deb-runnable` (crates/xtask/src/release/deb/runnable.rs): the package of the release with the
    # program's directory, whole, at usr/lib/tierstore/ and links to its binary at usr/libexec/tierstore/tierstore and usr/bin/tierstore.
    ctx.actions.run(
        cmd_args(
            xtask,
            "release",
            "deb-runnable",
            "--dir",
            ctx.attrs.runnable[DefaultInfo].default_outputs[0],
            "--version",
            ctx.attrs.version,
            "--platform",
            ctx.attrs.platform,
            "--licenses",
            ctx.attrs.licenses,
            "--out",
            out.as_output(),
        ),
        category = "deb",
        identifier = ctx.label.name,
    )
    return [DefaultInfo(default_output = out.project("tierstore_{}_{}.deb".format(ctx.attrs.version, _DEB_ARCHITECTURES[ctx.attrs.platform])))]

runnable_deb = rule(
    impl = _runnable_deb_impl,
    attrs = {
        # The third-party licence notice the package installs under usr/share/doc/tierstore.
        "licenses": attrs.source(),
        # The platform the program was built for, `linux-x86_64` or `linux-arm64`.
        "platform": attrs.string(default = "linux-x86_64"),
        # The program's directory: a `mojo_binary`'s `[runnable]`, the binary `tierstore` and its `lib/`.
        "runnable": attrs.dep(),
        # The package's version, `<major>.<minor>.<patch>`.
        "version": attrs.string(default = "0.0.0"),
        # The xtask program (`//crates/xtask:bin`), built for the farm's Linux, where the action runs.
        "xtask": attrs.dep(default = "//crates/xtask:bin"),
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

def _member_impl(ctx):
    archive = ctx.attrs.archive[DefaultInfo].default_outputs[0]
    tree = ctx.actions.declare_output(ctx.label.name + ".unpacked", dir = True)

    # buildrules' pinned `unpack`, with the archive's digest, size and a bound on what it may decompress to (rules/core/unpack.bzl).
    ctx.actions.run(
        unpack_cmd(ctx.label, ctx.attrs._unpack, archive, tree, ctx.attrs.sha256, ctx.attrs.size, ctx.attrs.max_output, 0, "tar.gz"),
        category = "unpack",
        identifier = ctx.label.name,
    )
    out = ctx.actions.declare_output(ctx.label.name + (".tar.gz" if ctx.attrs.tar_gz else ".deb"))

    # The toy's packer, as `bench_deb`: the member at `dest`, mode 0755, in a Debian package (a Linux test's package) or, with `tar_gz`, a gzip'd
    # tar (a Mac test's).
    ctx.actions.run(
        cmd_args(
            ctx.attrs._pack[RunInfo],
            "pack",
            "--out",
            out.as_output(),
            "--file",
            cmd_args(ctx.attrs.dest, "=", tree.project(ctx.attrs.member), delimiter = ""),
            ["--tar-gz"] if ctx.attrs.tar_gz else [],
        ),
        category = "pack",
        identifier = ctx.label.name,
    )
    return [DefaultInfo(default_output = out)]

_archive_member_package = rule(
    impl = _member_impl,
    attrs = {
        "archive": attrs.dep(),
        "dest": attrs.string(),
        "max_output": attrs.int(),
        "member": attrs.string(),
        "sha256": attrs.string(),
        "size": attrs.int(),
        "tar_gz": attrs.bool(default = False),
        "_pack": attrs.exec_dep(default = "buildrules//rules/blackbox/toy:toy", providers = [RunInfo]),
        "_unpack": attrs.exec_dep(default = UNPACK, providers = [RunInfo]),
    },
)

def archive_member_package(name, url, sha256, size, member, dest, max_output, tar_gz = False, visibility = None):
    """The program `member` (its path in the archive) of the release archive (a .tar.gz) at `url`, pinned by `sha256` and `size`, as a package that
    puts it at `dest` (no leading slash): a Debian package, or with `tar_gz` a gzip'd tar, the form a Mac test's package takes. A project that
    publishes its program as an archive and no package (a client an example runs) goes onto a test's root this way. `max_output` bounds the bytes
    the archive may decompress to."""
    pinned_file(name = name + "_archive", url = url, sha256 = sha256, size_bytes = size)
    _archive_member_package(
        name = name,
        archive = ":" + name + "_archive",
        dest = dest,
        max_output = max_output,
        member = member,
        sha256 = sha256,
        size = size,
        tar_gz = tar_gz,
        visibility = visibility,
    )

def _unzstd_impl(ctx):
    exes = {out.basename: out for out in ctx.attrs.bins[DefaultInfo].default_outputs}
    tool = exes.get("deb-unzstd")
    if tool == None:
        fail("{}: {} has no binary deb-unzstd (it has {})".format(ctx.label, ctx.attrs.bins.label, ", ".join(sorted(exes.keys()))))
    out = ctx.actions.declare_output(ctx.label.name + ".deb")

    # `deb-unzstd` of this member (src/deb.rs): the package with its `data.tar.zst` decompressed into a `data.tar`, every other member as it is.
    ctx.actions.run(
        cmd_args(tool, ctx.attrs.deb[DefaultInfo].default_outputs[0], out.as_output()),
        category = "deb_unzstd",
        identifier = ctx.label.name,
    )
    return [DefaultInfo(default_output = out)]

_unzstd_deb = rule(
    impl = _unzstd_impl,
    attrs = {
        # This member's binaries (`cargo_package`'s `:bin`), built for the farm's Linux, where the action runs.
        "bins": attrs.dep(),
        # The pinned package.
        "deb": attrs.dep(),
    },
)

def unzstd_debs(prefix, packages):
    """The Debian packages `packages` (each `{"url", "sha256", "size"}`, as a `blackbox_test` takes a pinned package), pinned and rewritten by
    `deb-unzstd`: buildrules' runner reads a package's `data.tar`, `data.tar.gz` or `data.tar.xz` and refuses `data.tar.zst` by name, and Ubuntu
    compresses with zstd. One target for each, `<prefix>_<package name>` (the file name up to its first `_`), and the list of their labels, which a
    `blackbox_test` takes as packages. A package whose data member is not zstd fails its build, by name."""
    labels = []
    for p in packages:
        name = "{}_{}".format(prefix, p["url"].rsplit("/", 1)[-1].split("_", 1)[0])
        pinned_file(name = name + "_zst", url = p["url"], sha256 = p["sha256"], size_bytes = p["size"])
        _unzstd_deb(name = name, bins = ":bin", deb = ":" + name + "_zst")
        labels.append(":" + name)
    return labels
