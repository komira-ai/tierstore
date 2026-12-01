"""`skill_check`: runs the check of the agent skill (`.agents/skills/tierstore/verify.sh`) against the `tierstore` this tree builds.

Two actions on the execution platform. The first takes `curl` out of the pinned static curl archive with busybox tar. The second runs the script
with busybox's `sh`, giving it busybox (whose applets become its only `PATH`), the built `tierstore`, that `curl`, and the target's output
directory as its scratch directory, which the script makes and fills. The script exits non-zero at the first answer that is not the one the
skill says, and the action, and so the target, fails with it; `buck2 build` of the target is the check.
"""

load("//:buildrules.lock.bzl", "UNITS")

def tierstore_bin():
    """The target of the `tierstore` binary, built with the `server` feature it requires.

    buildrules makes a member's `:bin` of the binaries of its own build, and `tierstore`'s needs `server`, which only the crate's tests turn on
    (through its dev-dependency on itself): the binary is a unit of that graph alone, named by its content id in the table `buildrules sync`
    writes. It is found there, so the label follows every sync; anything but one such unit is refused when the BUCK file loads.
    """
    ids = [
        unit_id
        for unit_id, unit in UNITS.items()
        if unit["crate"] == "tierstore" and unit["source"] == "path" and unit["target_kind"] == ["bin"] and
           unit["mode"] == "build" and "server" in unit["features"]
    ]
    if len(ids) != 1:
        fail("skill.bzl: the table has {} units of the tierstore binary with the server feature, not one: {}".format(len(ids), ids))
    return "//crates/tierstore:" + ids[0].replace(":", "_")

def _impl(ctx):
    outputs = ctx.attrs.tierstore[DefaultInfo].default_outputs
    if len(outputs) != 1:
        fail("{}: {} has {} outputs, not the one binary".format(ctx.label, ctx.attrs.tierstore.label, len(outputs)))
    tierstore = outputs[0]
    busybox = ctx.attrs.busybox[DefaultInfo].default_outputs[0]
    archive = ctx.attrs.curl_archive[DefaultInfo].default_outputs[0]

    # The archive's top holds `curl`; an output declared with that name is the file busybox tar extracts, under the output's parent.
    curl = ctx.actions.declare_output("bin/curl")
    ctx.actions.run(
        cmd_args(busybox, "tar", "-xJf", archive, "-C", cmd_args(curl.as_output(), parent = 1), "curl"),
        category = "skill_curl_unpack",
    )

    scratch = ctx.actions.declare_output("scratch", dir = True)
    ctx.actions.run(
        cmd_args(
            busybox,
            "sh",
            ctx.attrs.script,
            "--busybox",
            busybox,
            "--tierstore",
            tierstore,
            "--curl",
            curl,
            "--scratch",
            scratch.as_output(),
        ),
        category = "skill_check",
    )
    return [DefaultInfo(default_output = scratch)]

skill_check = rule(
    impl = _impl,
    attrs = {
        # A pinned busybox: the shell of the script and the utilities it calls.
        "busybox": attrs.dep(),
        # A pinned `.tar.xz` with a static `curl` at its top.
        "curl_archive": attrs.dep(),
        # The script, exported by reference so that it stays at its path.
        "script": attrs.source(),
        # The unit of the `tierstore` binary (`tierstore_bin()`).
        "tierstore": attrs.dep(),
    },
)
