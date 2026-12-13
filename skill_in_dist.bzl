"""`skill_in_dist`: the check that a documentation site carries the bundle of its skill as `skillbundle assemble` wrote it.

buildrules' `docs_site` makes the bundle (`:<name>_skill`, a directory holding the tree `<skill>/` and the tarball `<skill>.tar.gz`) and
the site (`:<name>`, whose `skills/` the render copies the bundle into). This target is made only when:

  - `skills/` of the site and the bundle are the same paths, each a file in both or a directory in both, and each file the same bytes
    (buildrules' `dist_same`, the check of `docs_site`'s `:<name>_repro`, whose lines of a difference start `docs_repro:`); and
  - `skills/<skill>/SKILL.md` and `skills/<skill>.tar.gz` of the site are each there and the same bytes as the bundle's (buildrules'
    `check same`), so a site and a bundle that are the same but both without the skill do not pass.

Its outputs are the listing `dist_same` writes of the files and a marker for each of the two files. `crates/tierstore/BUCK` calls it as
`:bundle_in_dist_equals_assembled_tree`, which the farm lane builds (the root BUCK's `docs`).
"""

def _skill_in_dist_impl(ctx):
    dist = ctx.attrs.dist[DefaultInfo].default_outputs[0]
    bundle = ctx.attrs.bundle[DefaultInfo].default_outputs[0]
    listing = ctx.actions.declare_output(ctx.label.name + ".files")
    ctx.actions.run(
        cmd_args(
            ctx.attrs._dist_same[RunInfo],
            "--first",
            cmd_args(dist, format = "{}/skills"),
            "--second",
            bundle,
            "--out",
            listing.as_output(),
        ),
        category = "skill_in_dist",
        identifier = "tree",
    )
    outputs = [listing]
    for path in [ctx.attrs.skill + "/SKILL.md", ctx.attrs.skill + ".tar.gz"]:
        same = ctx.actions.declare_output(ctx.label.name + "/" + path + ".same")
        ctx.actions.run(
            cmd_args(
                ctx.attrs._check[RunInfo],
                "same",
                "--out",
                same.as_output(),
                cmd_args(dist, format = "{}/skills/" + path),
                cmd_args(bundle, format = "{}/" + path),
            ),
            category = "skill_in_dist",
            identifier = path,
        )
        outputs.append(same)
    return [DefaultInfo(default_outputs = outputs)]

_skill_in_dist = rule(
    impl = _skill_in_dist_impl,
    attrs = {
        # The `:<name>_skill` target of the site: the directory `skillbundle assemble` wrote.
        "bundle": attrs.dep(),
        # The `:<name>` target of the site: the directory `docsite render` wrote.
        "dist": attrs.dep(),
        # The name of the skill (`[skill] name` of docs.toml): the tree `<skill>/` and the tarball `<skill>.tar.gz`.
        "skill": attrs.string(),
        "_check": attrs.exec_dep(default = "buildrules//rules/check:check", providers = [RunInfo]),
        "_dist_same": attrs.exec_dep(default = "buildrules//rules/docs:dist_same", providers = [RunInfo]),
    },
)

def skill_in_dist(name, dist, bundle, skill, visibility = None):
    """The check above, its actions on a linux x86_64 execution platform, where the programs of buildrules it runs are built."""
    _skill_in_dist(
        name = name,
        dist = dist,
        bundle = bundle,
        skill = skill,
        exec_compatible_with = ["buildrules//platforms:linux", "buildrules//platforms:x86_64"],
        visibility = visibility,
    )
