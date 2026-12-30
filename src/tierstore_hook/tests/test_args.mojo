# =============================================================================
# test_args.mojo: the command line of the hook (the Rust release's
# crates/tierstore/src/server/update_hook/args_tests.rs).
#
# Not ported: the four tests of `install-binary` (its command line, its
# `--release` and `--run-as` flags), because this release of the Mojo
# tierstore has no `install-binary`.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.args import ArgsError, Invocation, Step


def _words(line: String) -> List[String]:
    """The words of `line`, split at single spaces; none for an empty line."""
    var out = List[String]()
    if line.byte_length() == 0:
        return out^
    for part in line.split(" "):
        out.append(String(part))
    return out^


def _error_of(line: String) -> Optional[ArgsError]:
    """The refusal of the command line `line`, or none when it is accepted."""
    try:
        _ = Invocation.parse(_words(line))
    except e:
        return Optional[ArgsError](e^)
    return None


def _step_error_of(word: String) -> Optional[ArgsError]:
    """The refusal of `word` as a step, or none when it is one."""
    try:
        _ = Step.parse(word)
    except e:
        return Optional[ArgsError](e^)
    return None


def _refusal(line: String) -> String:
    """The message the command line `line` is refused with, or `accepted`."""
    var error = _error_of(line)
    if error:
        return String(error.value())
    return "accepted"


def _invocation(line: String) raises -> Invocation:
    """The invocation `line` is read as; a test failure when it is refused."""
    try:
        return Invocation.parse(_words(line))
    except e:
        raise Error(String("refused: ", e))


def _step(word: String) raises -> Step:
    """The step `word` names; a test failure when it names none."""
    try:
        return Step.parse(word)
    except e:
        raise Error(String("refused: ", e))


def test_every_step_is_read_from_its_word() raises:
    """Every step is read from its own word and written as it, the steps are
    the seven of the contract in order, and a word that is none of them is
    named in the refusal. Catches: a step added to the type and not to the
    parser, which hostkeeper would see as `unknown step`."""
    var words: List[String] = [
        "prepare", "cutover", "verify", "rollback", "cleanup", "uninstall", "restore"
    ]
    var steps = Step.all()
    assert_equal(len(steps), len(words))
    for i in range(len(steps)):
        assert_equal(steps[i].name(), words[i])
        assert_true(_step(words[i]) == steps[i])
        assert_equal(String(steps[i]), words[i])
    var bang = _step_error_of("cutover!")
    assert_equal(bang.value().kind, ArgsError.UNKNOWN_STEP)
    assert_equal(bang.value().word, "cutover!")
    assert_equal(String(bang.value()), 'unknown step "cutover!"')
    assert_equal(_step_error_of("Prepare").value().word, "Prepare")
    assert_equal(String(_step_error_of("").value()), 'unknown step ""')


def test_prepare_takes_the_staged_release_and_the_params_file() raises:
    """`prepare` takes the staged release and the params file in either order,
    and the artifact is the staged release as given. Catches: an order of the
    flags that changes what the step runs on."""
    var prepare = _invocation("prepare /releases/new --params /p.toml")
    assert_true(prepare.step == Step.PREPARE)
    assert_equal(prepare.artifact.value(), "/releases/new")
    assert_equal(prepare.params, "/p.toml")
    var flag_first = _invocation("prepare --params /p.toml /releases/new")
    assert_true(flag_first.step == Step.PREPARE)
    assert_equal(flag_first.artifact.value(), "/releases/new")
    assert_equal(flag_first.params, "/p.toml")


def test_the_other_steps_take_only_the_params_file() raises:
    """Every step but `prepare`, the boot step `restore` included, takes the
    params file and no artifact. Catches: a boot step that needs no params file
    when hostkeeper always writes one, or an artifact taken by a step that has
    none."""
    for step in Step.all():
        if step == Step.PREPARE:
            continue
        var invocation = _invocation(String(step.name(), " --params /p.toml"))
        assert_true(invocation.step == step)
        assert_false(Bool(invocation.artifact))
        assert_equal(invocation.params, "/p.toml")


def test_a_wrong_command_line_is_refused() raises:
    """Each refusal of a command line is made with its words. Catches: a hook
    that runs a step on a command line hostkeeper did not mean, such as a
    second artifact, an artifact on a step that has none, or `--params` given
    twice."""
    assert_equal(_refusal(""), "no step given")
    assert_equal(_refusal("bounce --params p"), 'unknown step "bounce"')
    assert_equal(_refusal("prepare --params p"), "prepare needs the staged release directory")
    assert_equal(_refusal("prepare /a /b --params p"), 'unexpected argument "/b"')
    assert_equal(_refusal("verify /a --params p"), 'unexpected argument "/a"')
    assert_equal(_refusal("verify --params"), "--params needs a file")
    assert_equal(_refusal("verify --params a --params b"), "--params given twice")
    assert_equal(_refusal("verify"), "--params <file> is required")
    assert_equal(_refusal("restore"), "--params <file> is required")
    assert_equal(_refusal("prepare /a"), "--params <file> is required")
    assert_equal(_refusal("prepare /a --params p"), "accepted")


def test_each_refusal_has_its_kind() raises:
    """Each refusal has the kind that names it, with the refused word where
    the kind has one. Catches: a refusal told apart from another only by its
    text."""
    var kinds: List[Int] = [
        ArgsError.MISSING_STEP,
        ArgsError.UNKNOWN_STEP,
        ArgsError.MISSING_ARTIFACT,
        ArgsError.UNEXPECTED,
        ArgsError.MISSING_PARAMS_FILE,
        ArgsError.DUPLICATE_PARAMS,
        ArgsError.MISSING_PARAMS,
    ]
    var lines: List[String] = [
        "",
        "bounce --params p",
        "prepare --params p",
        "verify /a --params p",
        "verify --params",
        "verify --params a --params b",
        "verify",
    ]
    for i in range(len(lines)):
        var error = _error_of(lines[i])
        assert_true(Bool(error), String("the command line was accepted: ", lines[i]))
        assert_equal(error.value().kind, kinds[i], lines[i])
    assert_equal(_error_of("verify /a --params p").value().word, "/a")
    assert_equal(_error_of("bounce --params p").value().word, "bounce")


def main() raises:
    test_every_step_is_read_from_its_word()
    test_prepare_takes_the_staged_release_and_the_params_file()
    test_the_other_steps_take_only_the_params_file()
    test_a_wrong_command_line_is_refused()
    test_each_refusal_has_its_kind()
