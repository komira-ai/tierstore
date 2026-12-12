"""`ts_measure_run`: a verb of `ts-measure` run as a Buck2 build action, so that it runs on the build farm and its report is the action's output.

A measurement of this crate is a program that times something on the machine it runs on. As a build action it runs where the farm runs
actions: no network, not root, no `PATH`, a deep `TMPDIR` (docs/farm.md), which is the same place for every run, and nobody has to log in to a node
to start it. The action is `ts-measure <verb> --out <report> --scratch <scratch> <args...>`, `ts-measure` being the member's optimized binary
(`cargo_package`'s `:release`, found among the outputs by its basename as blackbox.bzl finds its programs).

Two directories are declared, the report (`<name>`, the default output: `--out`) and `<name>.scratch` (`--scratch`). The scratch directory is an
output because the node's files must be on the file system the farm gives an action's outputs, which is the file system the measurement is about,
and an action cannot write elsewhere that it may count on. The verb removes what it put there, so the scratch output stays empty and only the
report is of any size.

A farm answers an action with the same command, environment and inputs from its action cache. A measurement taken from the cache is the
measurement of another day, so `nonce` is put in the action's environment (`TS_MEASURE_NONCE`) and nowhere else: a new value is a new action key
with the same command and the same outputs, so the action runs again. `ts-measure` never reads it. Empty, the environment is empty.
"""

def _impl(ctx):
    exes = {out.basename: out for out in ctx.attrs.bins[DefaultInfo].default_outputs}
    exe = exes.get("ts-measure")
    if exe == None:
        fail("{}: {} has no binary ts-measure (it has {})".format(ctx.label, ctx.attrs.bins.label, ", ".join(sorted(exes.keys()))))
    report = ctx.actions.declare_output(ctx.label.name, dir = True)
    scratch = ctx.actions.declare_output(ctx.label.name + ".scratch", dir = True)
    ctx.actions.run(
        cmd_args(
            exe,
            ctx.attrs.verb,
            "--out",
            report.as_output(),
            "--scratch",
            scratch.as_output(),
            ctx.attrs.args,
        ),
        env = {"TS_MEASURE_NONCE": ctx.attrs.nonce} if ctx.attrs.nonce else {},
        category = "ts_measure",
        identifier = ctx.label.name,
    )
    return [DefaultInfo(default_output = report, other_outputs = [scratch])]

ts_measure_run = rule(
    impl = _impl,
    attrs = {
        # This member's optimized binaries (`cargo_package`'s `:release`): `ts-measure` among them.
        "bins": attrs.dep(),
        # The verb of `ts-measure` to run.
        "verb": attrs.string(),
        # Its flags beyond `--out` and `--scratch`, as they are written on the command line.
        "args": attrs.list(attrs.string(), default = []),
        # Any string: a value not used before makes the farm run the action again instead of answering it from its cache. Empty: no environment.
        "nonce": attrs.string(default = ""),
    },
)
