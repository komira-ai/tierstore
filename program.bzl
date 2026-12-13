"""`program`: one binary of a member, picked by its name from the member's `:bin` (or `:release`), as a target whose one default output
is that binary and that runs it (`RunInfo`).

A member's `:bin` (buildrules' cargo_package) is a group of its binaries, with no `RunInfo`; a rule that runs a program, such as the
tools, runners and test programs of buildrules' `docs_site` and `doc_examples`, takes a target with `RunInfo` and exactly one default
output. `crates/tierstore/BUCK` binds the `tierstore` node and the programs of `crates/tierstore-docs` through it. With `exe_name`, the
output is a copy of the binary under that name, for a program whose output names it by the path it is run by (clap's usage line).

`program_name_test`: the test of a `program`'s output and its `RunInfo`. The analysis fails unless the one default output is named `want`;
the action runs the program through its `RunInfo` with `--version` (buildrules' `check expect`), and its marker is written only when the
program ran and its stdout starts with `want` and a space.
"""

def _program_impl(ctx):
    exes = {out.basename: out for out in ctx.attrs.bins[DefaultInfo].default_outputs}
    if ctx.attrs.main not in exes:
        fail("{}: no binary called {} in {} (it has: {})".format(ctx.label.raw_target(), ctx.attrs.main, ctx.attrs.bins.label.raw_target(), ", ".join(sorted(exes.keys()))))
    exe = exes[ctx.attrs.main]
    if ctx.attrs.exe_name:
        exe = ctx.actions.copy_file(ctx.attrs.exe_name, exe)
    return [DefaultInfo(default_output = exe), RunInfo(args = cmd_args(exe))]

program = rule(
    impl = _program_impl,
    attrs = {
        # The member's binaries: its `:bin` or `:release`.
        "bins": attrs.dep(),
        # The name of the binary, as cargo names it (`[[bin]] name`).
        "main": attrs.string(),
        # The name of the output, when it is not `main`: a copy of the binary named so.
        "exe_name": attrs.option(attrs.string(), default = None),
    },
)

def _program_name_test_impl(ctx):
    outputs = ctx.attrs.program[DefaultInfo].default_outputs
    if len(outputs) != 1 or outputs[0].basename != ctx.attrs.want:
        fail("{}: the output of {} is {}, not one file named {}".format(
            ctx.label.raw_target(),
            ctx.attrs.program.label.raw_target(),
            ", ".join([out.basename for out in outputs]) or "nothing",
            ctx.attrs.want,
        ))
    marker = ctx.actions.declare_output(ctx.label.name + ".version")
    ctx.actions.run(
        cmd_args(
            ctx.attrs._check[RunInfo],
            "expect",
            "--want",
            ctx.attrs.want + " ",
            "--prefix",
            "--out",
            marker.as_output(),
            "--",
            ctx.attrs.program[RunInfo],
            "--version",
        ),
        category = "program_name_test",
    )
    return [DefaultInfo(default_output = marker)]

_program_name_test = rule(
    impl = _program_name_test_impl,
    attrs = {
        # The `program` target under test.
        "program": attrs.dep(providers = [RunInfo]),
        # The name its one output must have, and the first word its `--version` must print.
        "want": attrs.string(),
        "_check": attrs.exec_dep(default = "buildrules//rules/check:check", providers = [RunInfo]),
    },
)

def program_name_test(name, program, want, visibility = None):
    """The test above, its action on a linux x86_64 execution platform, where buildrules' `check` is built."""
    _program_name_test(
        name = name,
        program = program,
        want = want,
        exec_compatible_with = ["buildrules//platforms:linux", "buildrules//platforms:x86_64"],
        visibility = visibility,
    )
