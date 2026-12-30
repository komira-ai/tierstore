# =============================================================================
# test_params.mojo: the params file of both hooks (the Rust release's
# crates/tierstore/src/server/update_hook/params_tests.rs and
# config_hook/params_tests.rs; the last test of the config hook's file, which
# runs the verb, is test_verb.mojo's).
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from runtime_paths import test_tmpdir

from tierstore_hook.params import (
    AFTER_FORCE_KEY,
    CONFIG_FILE_KEY,
    FS_LAUNCHD_LABEL_KEY,
    LAUNCHD,
    LAUNCHD_LABEL_KEY,
    LINUX_CONFIG_FILE,
    MACOS_CONFIG_FILE,
    MACOS_LABEL,
    MAX_LABEL_LEN,
    MAX_VERSION_LEN,
    MODE_KEY,
    PREVIOUS_RELEASE_KEY,
    PREVIOUS_VERSION_KEY,
    PROMOTION_CEILING_KEY,
    RESTART_MODE,
    SERVICE_MANAGER_KEY,
    STAGED_RELEASE_KEY,
    SYSTEMD,
    TARGET_VERSION_KEY,
    VERIFY_RETRY_KEY,
    Defaults,
    Params,
    ParamsError,
    Previous,
    ServiceManager,
    is_label,
    is_version,
    linux_defaults,
    macos_defaults,
    parse_config_params,
    read_config_params,
    staged_copy,
)

comptime STAGED_LINE = '"updater.staged_release" = "/var/lib/hostkeeper/packages/tierstore/0.5.0"\n'
comptime VERSION_LINE = '"updater.target_version" = "0.5.0+0123456789ab"\n'
comptime PREVIOUS_RELEASE_LINE = '"updater.previous_release" = "/var/lib/hostkeeper/packages/tierstore/0.4.0"\n'
comptime PREVIOUS_VERSION_LINE = '"updater.previous_version" = "0.4.0+abcdef012345"\n'
comptime CONFIG_STAGED = (
    '"updater.staged_release" = "/var/lib/hostkeeper/packages/tierstore-config-g/0.4.0"\n'
    '"updater.target_version" = "0.4.0"\n'
)


def _good() -> String:
    return String(STAGED_LINE, VERSION_LINE)


def _with(extra: String) -> String:
    return String(_good(), extra)


def _with_previous() -> String:
    return _with(String(PREVIOUS_RELEASE_LINE, PREVIOUS_VERSION_LINE))


def _launchd(extra: String) -> String:
    return String('service_manager = "launchd"\n', extra)


def _ok(text: String) raises -> Params:
    try:
        return Params.parse(text)
    except e:
        raise Error(String("the params were refused: ", e))


def _refused(text: String) raises -> ParamsError:
    try:
        _ = Params.parse(text)
    except e:
        return e.copy()
    raise Error(String("the params were accepted: ", text))


def _read_refused(path: String) raises -> ParamsError:
    try:
        _ = Params.read(path)
    except e:
        return e.copy()
    raise Error(String("the params file was read: ", path))


def _config_refused(text: String) raises -> ParamsError:
    try:
        _ = parse_config_params(text, linux_defaults())
    except e:
        return e.copy()
    raise Error(String("the params were accepted: ", text))


def _read_config_refused(path: String) raises -> ParamsError:
    try:
        _ = read_config_params(path)
    except e:
        return e.copy()
    raise Error(String("the params file was read: ", path))


def _manager(extra: String) raises -> ServiceManager:
    return _ok(_with(extra)).service_manager.copy()


def _same[T: Equatable & Copyable](a: Optional[T], b: Optional[T]) -> Bool:
    return a == b


def _file(name: String, text: String) raises -> String:
    var path = String(test_tmpdir(), "/", name)
    with open(path, "w") as file:
        file.write(text)
    return path^


def test_the_keys_are_spelt_as_hostkeeper_writes_them() raises:
    """The keys of the contract are spelt as hostkeeper spells them.

    Catches: a key renamed in the hook that hostkeeper still writes under the
    old name."""
    assert_equal(STAGED_RELEASE_KEY, "updater.staged_release")
    assert_equal(TARGET_VERSION_KEY, "updater.target_version")
    assert_equal(PREVIOUS_RELEASE_KEY, "updater.previous_release")
    assert_equal(PREVIOUS_VERSION_KEY, "updater.previous_version")
    assert_equal(PROMOTION_CEILING_KEY, "updater.promotion_ceiling_secs")
    assert_equal(SERVICE_MANAGER_KEY, "service_manager")
    assert_equal(LAUNCHD_LABEL_KEY, "launchd_label")
    assert_equal(FS_LAUNCHD_LABEL_KEY, "fs_launchd_label")
    assert_equal(CONFIG_FILE_KEY, "config_file")
    assert_equal(MODE_KEY, "mode")
    assert_equal(RESTART_MODE, "restart")
    assert_equal(SYSTEMD, "systemd")
    assert_equal(LAUNCHD, "launchd")
    assert_equal(AFTER_FORCE_KEY, "updater.after_force")
    assert_equal(VERIFY_RETRY_KEY, "verify_retry_secs")


def test_after_force_is_a_boolean_and_false_when_absent() raises:
    """`updater.after_force` is read as hostkeeper writes it: `true` sets it,
    `false` and an absent key leave it unset, `after_force` without the prefix
    is not it, and a string, a whole number or a float is refused with the key
    named, word for word.

    Catches: a hook that ignores the key a force hands it, and one that takes
    a value hostkeeper never writes for a boolean."""
    assert_true(_ok(_with('"updater.after_force" = true\n')).after_force)
    assert_false(_ok(_with('"updater.after_force" = false\n')).after_force)
    assert_false(_ok(_with("")).after_force)
    assert_false(_ok(_with("after_force = true\n")).after_force)
    var bad = List[String]()
    bad.append('"true"')
    bad.append("1")
    bad.append("1.0")
    for value in bad:
        var why = _refused(_with(String('"updater.after_force" = ', value, "\n")))
        assert_equal(why.kind, ParamsError.NOT_BOOL)
        assert_equal(String(why), 'params key "updater.after_force" must be a boolean')


def test_the_required_keys_are_read_and_the_rest_default() raises:
    """The two required keys are read and the rest default: a first install,
    systemd, no ceiling, no config file, no declared restart. A key the hook
    does not know, of any scalar type, is ignored.

    Catches: a hook that refuses a params file because hostkeeper added a
    reserved key or a manifest a key of its own."""
    var params = _ok(_with('"updater.something_new" = true\nother = 1.5\nname = "x"\ncount = 3\n'))
    var expected = Params(
        String("/var/lib/hostkeeper/packages/tierstore/0.5.0"),
        String("0.5.0+0123456789ab"),
        Optional[Previous](None),
        Optional[UInt64](None),
        ServiceManager.systemd(),
        Optional[String](None),
        False,
        UInt64(5),
        False,
    )
    assert_true(params == expected)
    assert_false(params != expected)
    assert_true(params.first_install())


def test_a_previous_release_and_version_make_an_update() raises:
    """A previous release and its version make an update, not a first
    install.

    Catches: an update read as a first install, whose rollback then has
    nothing to go back to."""
    var params = _ok(_with_previous())
    assert_true(
        params.previous
        == Optional[Previous](
            Previous(String("/var/lib/hostkeeper/packages/tierstore/0.4.0"), String("0.4.0+abcdef012345"))
        )
    )
    assert_false(params.first_install())
    var other = Previous(String("/a"), String("1"))
    assert_true(other == Previous(String("/a"), String("1")))
    assert_true(other != Previous(String("/a"), String("2")))
    assert_true(other != Previous(String("/b"), String("1")))


def test_the_previous_release_and_version_go_together() raises:
    """Either the previous release or the previous version alone is refused,
    with the words that say they go together.

    Catches: a rollback that has a release to go back to and no version to
    look for, or the other way round."""
    var texts = List[String]()
    texts.append(_with(PREVIOUS_RELEASE_LINE))
    texts.append(_with(PREVIOUS_VERSION_LINE))
    for text in texts:
        var why = _refused(text)
        assert_equal(why.kind, ParamsError.PREVIOUS_PAIR)
        assert_equal(
            String(why),
            (
                "updater.previous_release and updater.previous_version go together: a first install has neither, an"
                " update both"
            ),
        )


def test_the_promotion_ceiling_is_a_whole_number_of_seconds() raises:
    """The ceiling is read as a whole number of seconds (zero included), and a
    negative number, a float and a string are refused with the key named.

    Catches: a ceiling read as text or as a float, and a negative one let
    through."""
    var params = _ok(_with('"updater.promotion_ceiling_secs" = 3600\n'))
    assert_true(params.promotion_ceiling_secs == Optional[UInt64](UInt64(3600)))
    var zero = _ok(_with('"updater.promotion_ceiling_secs" = 0\n'))
    assert_true(zero.promotion_ceiling_secs == Optional[UInt64](UInt64(0)))
    var bad = List[String]()
    bad.append("-5")
    bad.append("1.5")
    bad.append('"x"')
    for value in bad:
        var why = _refused(_with(String('"updater.promotion_ceiling_secs" = ', value, "\n")))
        assert_equal(why.kind, ParamsError.NOT_NUMBER)
        assert_equal(why.key, PROMOTION_CEILING_KEY)
        assert_equal(String(why), 'params key "updater.promotion_ceiling_secs" must be a whole number, not negative')


def test_the_service_manager_is_read_from_its_key() raises:
    """Absent and "systemd" are systemd, "launchd" is the job whose label is
    `launchd_label`, and any other value, a string or not, is kept as unknown
    for every step to refuse.

    Catches: a typo read as systemd, which would then drive units on a Mac or
    the other way round."""
    assert_equal(_manager(""), ServiceManager.systemd())
    assert_equal(_manager('service_manager = "systemd"\n'), ServiceManager.systemd())
    assert_equal(
        _manager(_launchd('launchd_label = "com.komira.tierstore"\n')),
        ServiceManager.launchd(String("com.komira.tierstore"), Optional[String](None)),
    )
    assert_equal(_manager('service_manager = "foo"\n'), ServiceManager.unknown(String("foo")))
    assert_equal(_manager('service_manager = "Systemd"\n'), ServiceManager.unknown(String("Systemd")))
    assert_equal(_manager("service_manager = 5\n"), ServiceManager.unknown(String("5")))
    assert_equal(_manager("service_manager = true\n"), ServiceManager.unknown(String("true")))
    assert_equal(_manager("service_manager = false\n"), ServiceManager.unknown(String("false")))
    assert_equal(_manager("service_manager = 1.5\n"), ServiceManager.unknown(String("1.5")))
    assert_true(ServiceManager.systemd() != ServiceManager.unknown(String("systemd")))
    assert_true(
        ServiceManager.launchd(String("a"), Optional[String](None))
        != ServiceManager.launchd(String("a"), Optional[String](String("b")))
    )


def test_the_service_manager_writes_its_arm() raises:
    """Each arm of the service manager writes itself, the launchd arm with or
    without the job of `tierstore fs`.

    Catches: an assertion failure that hides which arm a test got."""
    assert_equal(String(ServiceManager.systemd()), "Systemd")
    assert_equal(
        String(ServiceManager.launchd(String("a"), Optional[String](None))),
        'Launchd { label: "a", fs_label: None }',
    )
    assert_equal(
        String(ServiceManager.launchd(String("a"), Optional[String](String("b")))),
        'Launchd { label: "a", fs_label: Some("b") }',
    )
    assert_equal(String(ServiceManager.unknown(String("x"))), 'Unknown("x")')


def test_a_launchd_label_is_required_and_plain() raises:
    """A launchd params file needs a label of the plain kind: absent, not a
    string and every spelling of a label `launchctl` could take for something
    else are refused; systemd params may carry any scalar of that name.

    Catches: a label that reaches `launchctl` as an option or a path."""
    var why = _refused(_with(_launchd("")))
    assert_equal(why.kind, ParamsError.MISSING)
    assert_equal(why.key, LAUNCHD_LABEL_KEY)
    assert_equal(String(why), 'params key "launchd_label" is required')
    why = _refused(_with(_launchd("launchd_label = 5\n")))
    assert_equal(why.kind, ParamsError.NOT_TEXT)
    assert_equal(why.key, LAUNCHD_LABEL_KEY)
    var bad = List[String]()
    bad.append("")
    bad.append("-x")
    bad.append("a b")
    bad.append("a/b")
    bad.append(".hidden")
    bad.append("sp\\u00e4t")
    for label in bad:
        why = _refused(_with(_launchd(String('launchd_label = "', label, '"\n'))))
        assert_equal(why.kind, ParamsError.BAD_LABEL)
        assert_equal(why.key, LAUNCHD_LABEL_KEY)
        assert_equal(
            String(why), 'params key "launchd_label" is not a label of 1 to 255 letters, digits and . _ -'
        )
    var long = String("a") * (MAX_LABEL_LEN + 1)
    why = _refused(_with(_launchd(String('launchd_label = "', long, '"\n'))))
    assert_equal(why.kind, ParamsError.BAD_LABEL)
    var longest = String("a") * MAX_LABEL_LEN
    _ = _ok(_with(_launchd(String('launchd_label = "', longest, '"\n'))))
    _ = _ok(_with("launchd_label = 5\n"))


def test_labels_and_versions_are_held_to_their_alphabets() raises:
    """The spelling rule of a label and of a version, directly, at their
    edges: the empty text, a leading mark, a doubled dot, a separator, the
    longest length and one more.

    Catches: a version or a label with a character that is a path or an
    option to the tool it reaches."""
    assert_true(is_label("com.komira.tierstore"))
    assert_true(is_label("a_b-c.9"))
    assert_false(is_label(""))
    assert_false(is_label("_a"))
    assert_false(is_label("a:b"))
    assert_true(is_version("0.5.0+0123456789ab"))
    assert_true(is_version("1.0.0-rc.1~x_y"))
    assert_true(is_version("AZaz09"))
    assert_false(is_version(""))
    assert_false(is_version("-1"))
    assert_false(is_version("a..b"))
    assert_false(is_version("a b"))
    assert_false(is_version("a/b"))
    assert_false(is_version("a:b"))
    assert_true(is_version(String("1") * MAX_VERSION_LEN))
    assert_false(is_version(String("1") * (MAX_VERSION_LEN + 1)))


def test_the_config_file_and_the_mode_are_read() raises:
    """`config_file` is read as a plain absolute path and a relative or dotted
    one is refused; `mode = "restart"` is read as a declared restart while
    every other value (another word, another case, empty, a number, a boolean)
    is refused with the key named.

    Catches: a hook that hands over on a host whose manifest asked for a
    restart because a typo was read as no preference."""
    var params = _ok(_with('config_file = "/etc/tierstore/config.toml"\n'))
    assert_true(params.config_file == Optional[String](String("/etc/tierstore/config.toml")))
    var paths = List[String]()
    paths.append("etc/config.toml")
    paths.append("/etc/../config.toml")
    paths.append("/etc//config.toml")
    paths.append("/etc/")
    for bad in paths:
        var why = _refused(_with(String('config_file = "', bad, '"\n')))
        assert_equal(why.kind, ParamsError.NOT_PLAIN)
        assert_equal(why.key, CONFIG_FILE_KEY)
        assert_equal(String(why), 'params key "config_file" must be an absolute path of plain components')
    assert_true(_ok(_with('mode = "restart"\n')).declared_restart)
    assert_false(_ok(_with("")).declared_restart)
    var modes = List[String]()
    modes.append('mode = "handover"\n')
    modes.append('mode = "Restart"\n')
    modes.append('mode = ""\n')
    modes.append("mode = 1\n")
    modes.append("mode = true\n")
    for bad in modes:
        var why = _refused(_with(bad))
        assert_equal(why.kind, ParamsError.BAD_MODE)
        assert_equal(
            String(why), 'params key "mode" must be the string "restart", the one mode it can force'
        )


def test_a_wrong_params_file_is_refused() raises:
    """Each refusal of the text of a params file and its words: not TOML, a
    duplicate key, a value that is an array, a table or a date (a dotted key
    that was not quoted becomes a table), a missing required key, a number
    where text is needed, a path that is not plain and a version outside its
    alphabet.

    Catches: a params file read leniently, so a step acts on a path or a
    version that was never checked."""
    var why = _refused("updater.staged_release = ")
    assert_equal(why.kind, ParamsError.SYNTAX)
    assert_true(String(why).startswith("the params file is not a TOML table: "))
    assert_equal(_refused(_with(_good())).kind, ParamsError.SYNTAX)
    why = _refused(_with("list = [1]\n"))
    assert_equal(why.kind, ParamsError.NOT_SCALAR)
    assert_equal(why.key, "list")
    assert_equal(String(why), 'params key "list" is not a scalar (a dotted key must be quoted)')
    why = _refused(_with("when = 2030-01-02\n"))
    assert_equal(why.kind, ParamsError.NOT_SCALAR)
    assert_equal(why.key, "when")
    why = _refused('updater.staged_release = "/a"\n')
    assert_equal(why.kind, ParamsError.NOT_SCALAR)
    assert_equal(why.key, "updater")
    # Of several values that are not scalars, the one named is the least key in
    # byte order, as the Rust release's `BTreeMap` finds it, whatever the order
    # of the file (an upper-case letter comes before every lower-case one).
    why = _refused(_with("zeta = [1]\nalpha = {x = 1}\n"))
    assert_equal(String(why), 'params key "alpha" is not a scalar (a dotted key must be quoted)')
    why = _refused(_with("list = [1]\nok = 1\nLater = 2030-01-02\nalso = [2]\n"))
    assert_equal(String(why), 'params key "Later" is not a scalar (a dotted key must be quoted)')
    why = _refused(VERSION_LINE)
    assert_equal(why.kind, ParamsError.MISSING)
    assert_equal(why.key, STAGED_RELEASE_KEY)
    assert_equal(String(why), 'params key "updater.staged_release" is required')
    why = _refused(STAGED_LINE)
    assert_equal(why.kind, ParamsError.MISSING)
    assert_equal(why.key, TARGET_VERSION_KEY)
    why = _refused(_good().replace('"0.5.0+0123456789ab"', "5"))
    assert_equal(why.kind, ParamsError.NOT_TEXT)
    assert_equal(why.key, TARGET_VERSION_KEY)
    assert_equal(String(why), 'params key "updater.target_version" must be a string')
    var versions = List[String]()
    versions.append("")
    versions.append("-1")
    versions.append("a..b")
    versions.append("a b")
    versions.append("a/b")
    for bad in versions:
        why = _refused(_good().replace("0.5.0+0123456789ab", bad))
        assert_equal(why.kind, ParamsError.BAD_VERSION)
        assert_equal(why.key, TARGET_VERSION_KEY)
        assert_equal(
            String(why), 'params key "updater.target_version" is not a version of letters, digits and . _ + ~ -'
        )
    var releases = List[String]()
    releases.append("releases/abc")
    releases.append("/releases/../abc")
    releases.append("/releases//abc")
    releases.append("/releases/")
    releases.append("/releases/./abc")
    for bad in releases:
        why = _refused(_good().replace("/var/lib/hostkeeper/packages/tierstore/0.5.0", bad))
        assert_equal(why.kind, ParamsError.NOT_PLAIN)
        assert_equal(why.key, STAGED_RELEASE_KEY)
    why = _refused(_with_previous().replace("0.4.0+abcdef012345", "a b"))
    assert_equal(why.kind, ParamsError.BAD_VERSION)
    assert_equal(why.key, PREVIOUS_VERSION_KEY)
    why = _refused(_with_previous().replace("/var/lib/hostkeeper/packages/tierstore/0.4.0", "x"))
    assert_equal(why.kind, ParamsError.NOT_PLAIN)
    assert_equal(why.key, PREVIOUS_RELEASE_KEY)


def test_a_params_file_is_read_from_disk() raises:
    """A params file is read from disk, and a missing one is a read error
    that says it could not be read, not an empty table.

    Catches: a reader that takes an absent params file for no params."""
    var path = _file("params_read.toml", _with_previous())
    var params = Params.read(path)
    assert_equal(params.target_version, "0.5.0+0123456789ab")
    assert_false(params.first_install())
    var missing = String(test_tmpdir(), "/params_none.toml")
    var why = _read_refused(missing)
    assert_equal(why.kind, ParamsError.READ)
    assert_true(String(why).startswith("cannot read the params file: "))
    var empty = _file("params_empty.toml", "")
    assert_equal(_read_refused(empty).kind, ParamsError.MISSING)


def test_the_verify_retry_is_a_positive_whole_number_of_seconds_and_defaults_to_five() raises:
    """`verify_retry_secs` is 5 when absent, is read as a positive whole
    number, and zero, a negative number, a float and a string are refused with
    the key named.

    Catches: a retry of zero seconds that makes hostkeeper spin, and a
    default other than five."""
    assert_equal(_ok(_with("")).verify_retry_secs, UInt64(5))
    assert_equal(_ok(_with("verify_retry_secs = 12\n")).verify_retry_secs, UInt64(12))
    var bad = List[String]()
    bad.append("0")
    bad.append("-5")
    bad.append("1.5")
    bad.append('"x"')
    for value in bad:
        var why = _refused(_with(String("verify_retry_secs = ", value, "\n")))
        assert_equal(why.kind, ParamsError.NOT_NUMBER)
        assert_equal(why.key, VERIFY_RETRY_KEY)


def test_the_fs_launchd_label_is_read_for_launchd_alone() raises:
    """`fs_launchd_label` is read with the launchd manager only: absent is
    none, a plain label is kept beside the main one and is what
    `fs_launchd_label` returns, a label of the wrong kind or a value that is
    not text is refused with the key named, and systemd params (or an unknown
    manager) ignore the key whatever it holds.

    Catches: an fs job label that reaches `launchctl` unchecked, and a systemd
    update refused over a key it does not read."""
    var main = String('launchd_label = "com.komira.tierstore"\n')
    var params = _ok(_with(_launchd(main)))
    assert_true(_same(params.fs_launchd_label(), Optional[String](None)))
    params = _ok(_with(_launchd(String(main, 'fs_launchd_label = "tierstore-fs"\n'))))
    assert_true(_same(params.fs_launchd_label(), Optional[String](String("tierstore-fs"))))
    assert_equal(
        params.service_manager,
        ServiceManager.launchd(String("com.komira.tierstore"), Optional[String](String("tierstore-fs"))),
    )
    var bad = List[String]()
    bad.append("")
    bad.append("-x")
    bad.append("a b")
    bad.append("a/b")
    bad.append(".hidden")
    for label in bad:
        var why = _refused(_with(_launchd(String(main, 'fs_launchd_label = "', label, '"\n'))))
        assert_equal(why.kind, ParamsError.BAD_LABEL)
        assert_equal(why.key, FS_LAUNCHD_LABEL_KEY)
    var why = _refused(_with(_launchd(String(main, "fs_launchd_label = 5\n"))))
    assert_equal(why.kind, ParamsError.NOT_TEXT)
    assert_equal(why.key, FS_LAUNCHD_LABEL_KEY)
    var managers = List[String]()
    managers.append("")
    managers.append('service_manager = "systemd"\n')
    managers.append('service_manager = "runit"\n')
    for manager in managers:
        var other = _ok(_with(String(manager, "fs_launchd_label = 5\n")))
        assert_true(_same(other.fs_launchd_label(), Optional[String](None)))


def test_every_refusal_writes_its_words() raises:
    """Each kind of refusal writes its message word for word, the key quoted
    as Rust's `{:?}` writes it.

    Catches: a changed word in a message hostkeeper shows to a person, and a
    key that is not quoted."""
    assert_equal(String(ParamsError(ParamsError.READ, String("no such file"))), "cannot read the params file: no such file")
    assert_equal(String(ParamsError(ParamsError.SYNTAX, String("bad"))), "the params file is not a TOML table: bad")
    assert_equal(
        String(ParamsError(ParamsError.NOT_SCALAR, String('a"b'))),
        'params key "a\\"b" is not a scalar (a dotted key must be quoted)',
    )
    assert_equal(String(ParamsError(ParamsError.MISSING, String("k"))), 'params key "k" is required')
    assert_equal(
        String(ParamsError(ParamsError.NOT_NUMBER, String("k"))),
        'params key "k" must be a whole number, not negative',
    )
    assert_equal(String(ParamsError(ParamsError.NOT_TEXT, String("k"))), 'params key "k" must be a string')
    assert_equal(String(ParamsError(ParamsError.NOT_BOOL, String("k"))), 'params key "k" must be a boolean')
    assert_equal(
        String(ParamsError(ParamsError.NOT_PLAIN, String("k"))),
        'params key "k" must be an absolute path of plain components',
    )
    assert_equal(
        String(ParamsError(ParamsError.BAD_VERSION, String("k"))),
        'params key "k" is not a version of letters, digits and . _ + ~ -',
    )
    assert_equal(
        String(ParamsError(ParamsError.BAD_MODE, String("k"))),
        'params key "k" must be the string "restart", the one mode it can force',
    )
    assert_equal(
        String(ParamsError(ParamsError.BAD_LABEL, String("k"))),
        'params key "k" is not a label of 1 to 255 letters, digits and . _ -',
    )


# ---------------------------------------------------------------------------
# The config hook's params.
# ---------------------------------------------------------------------------


def _config(text: String, defaults: Defaults) raises -> Params:
    try:
        return parse_config_params(text, defaults)
    except e:
        raise Error(String("the params were refused: ", e))


def test_params_that_name_no_file_get_the_linux_file_and_systemd() raises:
    """A config package's params that name only the reserved keys get the
    Linux file and systemd on Linux.

    Catches: a config package that reaches the hook with no file to check."""
    var defaults = linux_defaults()
    assert_equal(defaults.config_file, LINUX_CONFIG_FILE)
    assert_equal(defaults.service_manager, ServiceManager.systemd())
    var params = _config(CONFIG_STAGED, defaults)
    assert_true(params.config_file == Optional[String](String("/etc/tierstore/config.toml")))
    assert_equal(params.service_manager, ServiceManager.systemd())
    assert_equal(params.target_version, "0.4.0")


def test_params_that_name_no_file_get_the_macs_file_and_job() raises:
    """The same params get the Mac's file and its launchd job on a Mac.

    Catches: a Mac's config package checked against the Linux file."""
    var defaults = macos_defaults()
    assert_equal(defaults.config_file, MACOS_CONFIG_FILE)
    var params = _config(CONFIG_STAGED, defaults)
    assert_true(params.config_file == Optional[String](String("/usr/local/tierstore/etc/tierstore.toml")))
    assert_equal(params.service_manager, ServiceManager.launchd(String(MACOS_LABEL), Optional[String](None)))
    assert_equal(String(MACOS_LABEL), "tierstore")


def test_what_the_params_name_is_kept() raises:
    """A file and a service manager the params name are kept over the
    defaults, including "systemd" named where the default is launchd.

    Catches: a default that overrides what the package says."""
    var text = String(
        CONFIG_STAGED,
        'config_file = "/srv/tierstore.toml"\nservice_manager = "launchd"\nlaunchd_label = "dev.tierstore"\n',
    )
    var params = _config(text, linux_defaults())
    assert_true(params.config_file == Optional[String](String("/srv/tierstore.toml")))
    assert_equal(params.service_manager, ServiceManager.launchd(String("dev.tierstore"), Optional[String](None)))
    var systemd = String(CONFIG_STAGED, 'service_manager = "systemd"\n')
    assert_equal(_config(systemd, macos_defaults()).service_manager, ServiceManager.systemd())


def test_an_unknown_service_manager_is_not_replaced_by_the_default() raises:
    """A service manager the hook does not know is kept as such (every step
    then refuses it), not replaced by the default.

    Catches: a typo in `service_manager` that silently drives the default
    manager."""
    var params = _config(String(CONFIG_STAGED, 'service_manager = "runit"\n'), linux_defaults())
    assert_equal(params.service_manager, ServiceManager.unknown(String("runit")))


def test_params_the_update_hook_refuses_are_refused_by_the_config_hook() raises:
    """Params the update hook refuses are refused here with the same error: a
    missing required key and text that is not TOML.

    Catches: a config hook that fills in defaults over params that are
    broken."""
    assert_equal(_config_refused('"updater.target_version" = "0.4.0"\n').kind, ParamsError.MISSING)
    assert_equal(_config_refused("not toml =").kind, ParamsError.SYNTAX)


def test_the_staged_copy_is_under_the_tree() raises:
    """The staged copy of a file is under the version directory's `tree/`,
    whether the file is named absolute or not.

    Catches: a staged copy looked for beside the tree, or under a doubled
    slash."""
    var staged = String("/var/lib/hostkeeper/packages/c/1")
    assert_equal(
        staged_copy(staged, String("/etc/tierstore/config.toml")),
        "/var/lib/hostkeeper/packages/c/1/tree/etc/tierstore/config.toml",
    )
    assert_equal(staged_copy(staged, String("etc/x.toml")), "/var/lib/hostkeeper/packages/c/1/tree/etc/x.toml")


def test_the_config_params_are_read_from_disk_with_the_linux_defaults() raises:
    """A config package's params file is read from disk with the Linux
    defaults filled in, and a missing file is a read error.

    Catches: a config hook that reads the file without its defaults, or takes
    a missing params file for no params."""
    var path = _file("config_params_read.toml", CONFIG_STAGED)
    var params = read_config_params(path)
    assert_true(params.config_file == Optional[String](String(LINUX_CONFIG_FILE)))
    assert_equal(params.service_manager, ServiceManager.systemd())
    var why = _read_config_refused(String(test_tmpdir(), "/config_params_none.toml"))
    assert_equal(why.kind, ParamsError.READ)


def main() raises:
    test_the_keys_are_spelt_as_hostkeeper_writes_them()
    test_after_force_is_a_boolean_and_false_when_absent()
    test_the_required_keys_are_read_and_the_rest_default()
    test_a_previous_release_and_version_make_an_update()
    test_the_previous_release_and_version_go_together()
    test_the_promotion_ceiling_is_a_whole_number_of_seconds()
    test_the_service_manager_is_read_from_its_key()
    test_the_service_manager_writes_its_arm()
    test_a_launchd_label_is_required_and_plain()
    test_labels_and_versions_are_held_to_their_alphabets()
    test_the_config_file_and_the_mode_are_read()
    test_a_wrong_params_file_is_refused()
    test_a_params_file_is_read_from_disk()
    test_the_verify_retry_is_a_positive_whole_number_of_seconds_and_defaults_to_five()
    test_the_fs_launchd_label_is_read_for_launchd_alone()
    test_every_refusal_writes_its_words()
    test_params_that_name_no_file_get_the_linux_file_and_systemd()
    test_params_that_name_no_file_get_the_macs_file_and_job()
    test_what_the_params_name_is_kept()
    test_an_unknown_service_manager_is_not_replaced_by_the_default()
    test_params_the_update_hook_refuses_are_refused_by_the_config_hook()
    test_the_staged_copy_is_under_the_tree()
    test_the_config_params_are_read_from_disk_with_the_linux_defaults()
