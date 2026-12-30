"""`shared_host_run`: the shared-host measurement (bin/shared_host.mojo) run as a Buck2 build action, so that it runs on the
build farm and its report is the action's output, as crates/tierstore-measure/measure.bzl runs `ts-measure`.

The action is `<program> --out <report> --scratch <scratch> <args...>`. Two directories are declared: the report (`<name>`, the
default output, with the sub-targets `shared-host.json` and `shared-host.md`) and `<name>.scratch`, where each arm's node file,
cache folder and tree store go: an output, because an action cannot write elsewhere that it may count on.

A farm answers an action with the same command, environment and inputs from its action cache, and a measurement taken from the
cache is the measurement of another day. So `nonce` is put in the action's environment (`TS_MEASURE_NONCE`) and nowhere else: a
new value is a new action key with the same command, and the action runs again. The program never reads it. Empty, the
environment is empty.
"""

load("@komira//tools/build/mojo:providers.bzl", "MojoRunnableInfo")

def _impl(ctx):
    program = ctx.attrs.program[MojoRunnableInfo]
    report = ctx.actions.declare_output(ctx.label.name, dir = True)
    scratch = ctx.actions.declare_output(ctx.label.name + ".scratch", dir = True)
    ctx.actions.run(
        cmd_args(
            program.command,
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
    return [DefaultInfo(
        default_output = report,
        other_outputs = [scratch],
        sub_targets = {
            name: [DefaultInfo(default_output = report.project(name))]
            for name in ["shared-host.json", "shared-host.md"]
        },
    )]

shared_host_run = rule(
    impl = _impl,
    attrs = {
        # The program: a `mojo_binary` whose `main` is bin/shared_host.mojo.
        "program": attrs.exec_dep(providers = [MojoRunnableInfo]),
        # Its flags beyond `--out` and `--scratch` (flags.mojo), as they are written on the command line.
        "args": attrs.list(attrs.string(), default = []),
        # Any string: a value not used before makes the farm run the action again instead of answering it from its cache.
        # Empty: no environment.
        "nonce": attrs.string(default = ""),
    },
)
