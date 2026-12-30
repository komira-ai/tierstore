# =============================================================================
# test_units.mojo: the command lines the packaging gives the binary, read as
# the Mojo binary reads them (docs/design/mojo-tierstore.md, step T19: "the
# units' command line parses"; the Rust release's
# crates/tierstore/tests/packaging.rs and packaging_hostkeeper.rs, the tests
# that parse the units' lines with the binary's own parser).
#
# The files are this repository's `packaging/`, staged at that path by BUCK's
# `test_data`: the hostkeeper template and plist that a release of the update
# hook runs (`hostkeeper/units/`), the template and the example unit of the
# Debian and RPM packages, the cache volume's unit, and the plist of the
# macOS package. A line is read as the Rust tests read it: a `\` at the end
# of a line joins it to the next with a space, the value of `Key=` is split
# at white space, and a leading `+` stays on the program's word. A plist's
# command line is the strings of its `ProgramArguments`.
# =============================================================================

from std.ffi import external_call
from std.os import listdir, makedirs, stat
from std.os.path import isdir
from std.testing import assert_equal, assert_false, assert_true

from runtime_paths import test_tmpdir

from tierstore_config import HostFacts
from tierstore_config.host import effective_uid
from tierstore_hook.ports import SERVICE_BINARY
from tierstore_cli import Command, Release, Run, run_with

comptime PACKAGING = "packaging"
comptime HOSTKEEPER_TEMPLATE = "packaging/hostkeeper/units/tierstore@.service"
comptime HOSTKEEPER_PLIST = "packaging/hostkeeper/units/tierstore.plist"
comptime PACKAGE_TEMPLATE = "packaging/tierstore@.service"
comptime EXAMPLE_UNIT = "packaging/tierstore.service"
comptime VOLUME_UNIT = "packaging/tierstore-cache-volume.service"
comptime MACOS_PLIST = "packaging/macos-pkg/tierstore.plist"
comptime CURRENT = "/var/lib/hostkeeper/packages/tierstore/current"
comptime PACKAGE_BINARY = "/usr/libexec/tierstore/tierstore"
comptime NODE_FILE = "/etc/tierstore/config.toml"
comptime MAC_NODE_FILE = "/usr/local/tierstore/etc/tierstore.toml"


def _strs(*words: String) -> List[String]:
    var out = List[String]()
    for word in words:
        out.append(word)
    return out^


def _joined(words: List[String]) -> String:
    var out = String()
    for word in words:
        if out.byte_length() > 0:
            out += " "
        out += word
    return out^


def _read(path: String) raises -> String:
    with open(path, "r") as f:
        return f.read()


def _write(path: String, text: String) raises:
    with open(path, "w") as f:
        f.write(text)


def _values(unit: String, key: String) -> List[String]:
    """The values of every `key=` line of `unit`, its continuations joined."""
    var out = List[String]()
    var prefix = String(key, "=")
    for line in unit.replace("\\\n", " ").split("\n"):
        var text = String(line)
        if text.startswith(prefix):
            out.append(String(text[byte = prefix.byte_length() :]))
    return out^


def _words(value: String) -> List[String]:
    """The words of `value`, split at white space."""
    var out = List[String]()
    for word in value.replace("\t", " ").split(" "):
        if String(word).byte_length() > 0:
            out.append(String(word))
    return out^


def _value(unit: String, key: String) raises -> List[String]:
    """The words of the one `key=` line of `unit`."""
    var values = _values(unit, key)
    assert_equal(len(values), 1, key)
    return _words(values[0])


def _plist_arguments(text: String) raises -> List[String]:
    """The strings of the plist's `ProgramArguments`, in order."""
    var out = List[String]()
    var key = text.find("<key>ProgramArguments</key>")
    assert_true(key >= 0, "the plist has ProgramArguments")
    var end = text.find("</array>", key)
    assert_true(end > key, "ProgramArguments is an array")
    var at = text.find("<string>", key)
    while at >= 0 and at < end:
        var start = at + 8
        var close = text.find("</string>", start)
        out.append(String(text[byte=start:close]))
        at = text.find("<string>", close)
    return out^


def _command(words: List[String]) raises -> Command:
    """The command the binary reads from a unit's words: the program's word
    is its name, the rest its arguments."""
    var argv = List[String]()
    argv.append("tierstore")
    for i in range(1, len(words)):
        argv.append(words[i])
    try:
        return Command.parse(argv)
    except e:
        raise Error(String("the binary refuses ", _joined(argv), ": ", e))


def _plus(words: List[String], word: String) -> List[String]:
    var out = words.copy()
    out.append(word)
    return out^


def _assert_words(got: List[String], want: List[String]) raises:
    assert_equal(len(got), len(want), _joined(got))
    for i in range(len(want)):
        assert_equal(got[i], want[i])


def _assert_check_then_serve(path: String, program: String) raises:
    """The unit at `path` checks the file as its last `ExecStartPre=`, with
    exactly the serving words and `--check-config`, and serves it with
    `ExecStart=`: both with the node file and no drain flag."""
    var unit = _read(path)
    var serving = _value(unit, "ExecStart")
    assert_equal(serving[0], program, path)
    var serve = _command(serving)
    assert_equal(serve.kind, Command.SERVE, path)
    assert_equal(serve.run.config.value(), NODE_FILE, path)
    assert_false(serve.run.flags.drain_lb_wait_ms, path)
    assert_false(serve.run.flags.drain_deadline_ms, path)
    var pre = _values(unit, "ExecStartPre")
    var checking = _words(pre[len(pre) - 1])
    _assert_words(checking, _plus(serving, "--check-config"))
    var check = _command(checking)
    assert_equal(check.kind, Command.CHECK, path)
    assert_equal(check.run.config.value(), NODE_FILE, path)


def test_the_hostkeeper_template_installs_the_binary_checks_the_file_and_serves() raises:
    """The template of the update hook puts the binary in place first
    (`update-hook install-binary` of the release `current`, as root), then
    checks the node file with the copy and serves it with the copy; the
    binary reads the first line as the install form with no release and no
    program, the second as a check and the last as a start, of the same
    file. Catches: a unit line the Mojo binary refuses, with which every
    start of an instance of a Mojo release fails before it serves."""
    var unit = _read(HOSTKEEPER_TEMPLATE)
    var pre = _values(unit, "ExecStartPre")
    assert_equal(len(pre), 2)
    var install_words = _words(pre[0])
    var want = List[String]()
    want.append(String("+", CURRENT, "/bin/tierstore"))
    want.append("update-hook")
    want.append("install-binary")
    _assert_words(install_words, want)
    var install = _command(install_words)
    assert_equal(install.kind, Command.INSTALL_BINARY)
    assert_false(install.install.value().release)
    assert_false(install.install.value().run_as)
    _assert_check_then_serve(HOSTKEEPER_TEMPLATE, SERVICE_BINARY)


def test_the_package_template_and_the_example_unit_check_the_file_then_serve() raises:
    """The template of the Debian and RPM packages and the example unit run the
    package's binary: one `ExecStartPre=` that checks the node file and an
    `ExecStart=` that serves it, both read by the binary. Catches: a package
    unit whose check passes on a line its start refuses, or the other way
    round."""
    for path in _strs(PACKAGE_TEMPLATE, EXAMPLE_UNIT):
        assert_equal(len(_values(_read(path), "ExecStartPre")), 1, path)
        _assert_check_then_serve(path, PACKAGE_BINARY)


def test_the_plists_serve_the_binary_with_the_macs_file() raises:
    """The plist of the update hook runs `update-hook install-binary` of the
    release `current` as root, with `--run-as _tierstore` and, after `--`,
    the copy started on the Mac's node file; the binary reads it as the
    install form with that release, account and program, and the program's
    words as a start of that file. The plist of the macOS package starts the
    package's binary on the same file. Catches: a plist whose program words
    the install form or the binary refuses, with which launchd restarts the
    job forever."""
    var args = _plist_arguments(_read(HOSTKEEPER_PLIST))
    assert_equal(args[0], String(CURRENT, "/bin/tierstore"))
    var install = _command(args)
    assert_equal(install.kind, Command.INSTALL_BINARY)
    var form = install.install.value().copy()
    assert_equal(form.release.value(), CURRENT)
    var run_as = form.run_as.value().copy()
    assert_equal(run_as.account, "_tierstore")
    assert_equal(run_as.program, SERVICE_BINARY)
    var serving = List[String]()
    serving.append(run_as.program)
    serving.extend(run_as.args.copy())
    var serve = _command(serving)
    assert_equal(serve.kind, Command.SERVE)
    assert_equal(serve.run.config.value(), MAC_NODE_FILE)
    var package = _plist_arguments(_read(MACOS_PLIST))
    assert_true(package[0].endswith("/bin/tierstore"), package[0])
    var start = _command(package)
    assert_equal(start.kind, Command.SERVE)
    assert_equal(start.run.config.value(), MAC_NODE_FILE)


def test_the_cache_volume_unit_runs_a_verb_this_release_refuses_by_name() raises:
    """The cache volume's unit runs the verb `cache-volume`, which this
    release does not have: the binary reads it as that verb and refuses it by
    name, never as a check of the file. Catches: a unit that would exit 0 and
    leave the cache volume unmade."""
    var words = _value(_read(VOLUME_UNIT), "ExecStart")
    assert_equal(words[0], PACKAGE_BINARY)
    var command = _command(words)
    assert_equal(command.kind, Command.NOT_HERE)
    assert_equal(command.verb, "cache-volume")


def _files(dir: String, mut out: List[String]) raises:
    for name in listdir(dir):
        var path = String(dir, "/", name)
        if isdir(path):
            _files(path, out)
        else:
            out.append(path)


def _is_tierstore(program: String) -> Bool:
    return program.endswith("/tierstore")


def test_every_line_of_the_packaging_that_runs_tierstore_is_read() raises:
    """Every `Exec...=` line of every unit under `packaging/`, and the
    `ProgramArguments` of every plist, whose program is the tierstore binary,
    is read by the binary, and the files of the tests above are among them.
    Catches: a unit added to the packaging with a command line the Mojo
    binary refuses, which no test above names."""
    var files = List[String]()
    _files(PACKAGING, files)
    var seen = List[String]()
    for path in files:
        var lines = List[List[String]]()
        if path.endswith(".service"):
            var unit = _read(path)
            for key in _strs("ExecStartPre", "ExecStart", "ExecStartPost", "ExecReload", "ExecStop", "ExecStopPost"):
                for value in _values(unit, key):
                    lines.append(_words(value))
        elif path.endswith(".plist"):
            lines.append(_plist_arguments(_read(path)))
        for words in lines:
            if len(words) > 0 and _is_tierstore(words[0]):
                _ = _command(words)
                if path not in seen:
                    seen.append(path)
    for path in _strs(HOSTKEEPER_TEMPLATE, HOSTKEEPER_PLIST, PACKAGE_TEMPLATE, EXAMPLE_UNIT, VOLUME_UNIT, MACOS_PLIST):
        assert_true(path in seen, path)


def _host() -> HostFacts:
    """This process as the host: its user, no accounts, unknown memory."""
    return HostFacts(effective_uid(), UInt64(0))


def _ids(dir: String) raises -> Tuple[Int, Int]:
    var probe = String(dir, "/ids")
    _write(probe, "")
    var st = stat(probe)
    return (Int(st.st_uid), Int(st.st_gid))


def _chmod_600(path: String) raises:
    var p = path
    # SAFETY: `p` owns the NUL-terminated path and lives past this
    # synchronous call; chmod(2) keeps no pointer to it.
    var rc = external_call["chmod", Int32](p.as_c_string_slice().unsafe_ptr(), UInt32(0o600))
    assert_equal(Int(rc), 0, String("chmod 0600 of ", path))


def _swap(text: String, old: String, new: String) raises -> String:
    assert_true(old in text, old)
    return text.replace(old, new)


def _example_file_in(dir: String) raises -> String:
    """The example node file of the packages with its cache directory, owner,
    client group and key files moved into `dir` (the Rust release's
    tests/packaging/example.rs, `example_file_in`)."""
    var text = _read("packaging/config.toml")
    var ids = _ids(dir)
    var cache = String(dir, "/cache")
    makedirs(cache, exist_ok=True)
    text = _swap(text, '"/var/lib/tierstore/cache"', String('"', cache, '"'))
    text = _swap(text, '"tierstore:tierstore"', String('"', ids[0], ":", ids[1], '"'))
    text = _swap(text, 'client_group = "tierstore"', String('client_group = "', ids[1], '"'))
    var names = _strs("access.key", "daemons.key", "cold.credentials")
    for i in range(len(names)):
        var name = names[i]
        var key = String(dir, "/", name)
        _write(key, String("KEYID", i, "\nsecret-", name, "-0123456789\n"))
        _chmod_600(key)
        text = _swap(text, String("/etc/tierstore/", name), key)
    for line in text.split("\n"):
        var l = String(line)
        if not l.strip().startswith("#"):
            assert_false("/etc/tierstore/" in l, String("a file left on the host: ", l))
    var file = String(dir, "/config.toml")
    _write(file, text)
    return file^


def test_the_binary_checks_the_example_file_on_the_templates_command_line() raises:
    """The serving words of the hostkeeper template and of the package template,
    with the node file moved onto a scratch copy of the example `config.toml`
    and `--check-config` added, exit 0 with nothing on either stream: the
    example, a cache node with an `s3`, an `fs` and a `mount-provider`
    interface, loads. A word the binary does not take, added to the same run,
    exits 2 naming it. Catches: a flag or a file the binary refuses, with which
    every start of an instance fails at the check of its `ExecStartPre=`."""
    var dir = String(test_tmpdir(), "/cli_units_example")
    makedirs(dir, exist_ok=True)
    var file = _example_file_in(dir)
    for path in _strs(HOSTKEEPER_TEMPLATE, PACKAGE_TEMPLATE):
        var words = _value(_read(path), "ExecStart")
        var argv = List[String]()
        argv.append("tierstore")
        for i in range(1, len(words)):
            argv.append(file if words[i] == NODE_FILE else words[i])
        argv.append("--check-config")
        var run = run_with(argv, Release("1.2.3", "0123456789ab"), _host)
        assert_equal(run.err, "", path)
        assert_equal(run.out, "", path)
        assert_equal(run.code, 0, path)
        argv.append("--no-such-flag")
        var wrong = run_with(argv, Release("1.2.3", "0123456789ab"), _host)
        assert_equal(wrong.code, 2)
        assert_equal(wrong.out, "")
        assert_true("--no-such-flag" in wrong.err, wrong.err)


def main() raises:
    test_the_hostkeeper_template_installs_the_binary_checks_the_file_and_serves()
    test_the_package_template_and_the_example_unit_check_the_file_then_serve()
    test_the_plists_serve_the_binary_with_the_macs_file()
    test_the_cache_volume_unit_runs_a_verb_this_release_refuses_by_name()
    test_every_line_of_the_packaging_that_runs_tierstore_is_read()
    test_the_binary_checks_the_example_file_on_the_templates_command_line()
