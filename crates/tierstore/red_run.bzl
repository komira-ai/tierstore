# Not for main: runs one test of a test binary as a farm action and keeps its
# output and exit status.

def _impl(ctx):
    exe = ctx.attrs.bin[DefaultInfo].default_outputs[0]
    out = ctx.actions.declare_output(ctx.attrs.out)
    script = "\"$1\" \"$2\" --test-threads=1 > \"$3\" 2>&1; echo \"exit status $?\" >> \"$3\""
    ctx.actions.run(
        cmd_args("/bin/sh", "-c", script, "red", exe, ctx.attrs.filter, out.as_output()),
        category = "red_run",
    )
    return [DefaultInfo(default_output = out)]

red_run = rule(
    impl = _impl,
    attrs = {
        "bin": attrs.dep(),
        "filter": attrs.string(),
        "out": attrs.string(),
    },
)
