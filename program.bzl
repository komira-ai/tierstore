"""`program`: one binary of a member, picked by its name from the member's `:bin` (or `:release`), as a target whose one default output
is that binary and that runs it (`RunInfo`).

A member's `:bin` (buildrules' cargo_package) is a group of its binaries, with no `RunInfo`; a rule that runs a program, such as the
tools, runners and test programs of buildrules' `docs_site` and `doc_examples`, takes a target with `RunInfo` and exactly one default
output. `crates/tierstore/BUCK` binds the `tierstore` node and the programs of `crates/tierstore-docs` through it. With `exe_name`, the
output is a copy of the binary under that name, for a program whose output names it by the path it is run by (clap's usage line).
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
