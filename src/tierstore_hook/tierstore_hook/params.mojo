# =============================================================================
# params.mojo: the `--params <file>` table of both hooks (the Rust release's
# crates/tierstore/src/server/update_hook/params.rs, and the params part of
# its config_hook/mod.rs).
#
# hostkeeper writes one TOML file of scalars per run and passes it to every
# step: the manifest's opaque `[params]` and its own reserved keys, which are
# dotted and so quoted in the file (`"updater.staged_release" = "..."`). The
# hook reads:
#
# - `updater.staged_release` and `updater.target_version` (required): the
#   version directory hostkeeper verified and unpacked, and the version its
#   binary must report;
# - `updater.previous_release` and `updater.previous_version` (both or
#   neither): the release the host ran before; neither on a first install;
# - `updater.promotion_ceiling_secs` (optional): read, and never a reason to
#   fail, since hostkeeper applies the ceiling itself;
# - `updater.after_force` (optional, a boolean, false when absent): set by
#   hostkeeper once a force switched `current`, until the hook has run a step
#   of an update to its exit;
# - `service_manager` (optional): "systemd" (the default) or "launchd". Any
#   other value is kept as `ServiceManager.unknown`, which every step refuses;
# - `launchd_label` (required with launchd): the label of the one job;
# - `fs_launchd_label` (optional, read with launchd only): the label of the
#   launchd job of `tierstore fs`;
# - `config_file` (optional here): the path of the node's configuration;
# - `verify_retry_secs` (optional, `DEFAULT_VERIFY_RETRY_SECS`): the seconds
#   hostkeeper waits before it runs `verify` again;
# - `mode` (optional): the string "restart", the one value accepted.
#
# Any other key is ignored when it is a scalar. The TOML text is read with
# komira's parser, so the words of a `SYNTAX` refusal are komira's, not the
# Rust `toml` crate's.
#
# The config hook reads the same table and fills in what it leaves out from
# `Defaults` (`parse_config_params`).
# =============================================================================

from std.collections import Dict, Optional

from toml import TomlKind, TomlValue, parse_toml

from tierstore_config.units import quoted
from tierstore_hook.plain import is_plain

comptime STAGED_RELEASE_KEY = "updater.staged_release"
"""The reserved key of the verified staged release directory."""
comptime TARGET_VERSION_KEY = "updater.target_version"
"""The reserved key of the version being installed."""
comptime PREVIOUS_RELEASE_KEY = "updater.previous_release"
"""The reserved key of the release the host ran before."""
comptime PREVIOUS_VERSION_KEY = "updater.previous_version"
"""The reserved key of the version the host ran before."""
comptime PROMOTION_CEILING_KEY = "updater.promotion_ceiling_secs"
"""The reserved key of hostkeeper's ceiling on a pending promotion."""
comptime AFTER_FORCE_KEY = "updater.after_force"
"""The reserved key that says a force ran since the hook last ran a step."""
comptime SERVICE_MANAGER_KEY = "service_manager"
"""The key that names the service manager."""
comptime LAUNCHD_LABEL_KEY = "launchd_label"
"""The key of the label of the launchd job."""
comptime FS_LAUNCHD_LABEL_KEY = "fs_launchd_label"
"""The key of the label of the launchd job of `tierstore fs`."""
comptime CONFIG_FILE_KEY = "config_file"
"""The key of the node's configuration file."""
comptime MODE_KEY = "mode"
"""The key that forces a plain restart."""
comptime RESTART_MODE = "restart"
"""The one value of `MODE_KEY`."""
comptime VERIFY_RETRY_KEY = "verify_retry_secs"
"""The key of the seconds before `verify` is asked again."""
comptime DEFAULT_VERIFY_RETRY_SECS: UInt64 = 5
"""The default of `VERIFY_RETRY_KEY`."""
comptime SYSTEMD = "systemd"
"""The value of `SERVICE_MANAGER_KEY` for systemd."""
comptime LAUNCHD = "launchd"
"""The value of `SERVICE_MANAGER_KEY` for launchd."""

comptime MAX_VERSION_LEN = 255
"""The longest version string."""
comptime MAX_LABEL_LEN = 255
"""The longest launchd label."""

comptime LINUX_CONFIG_FILE = "/etc/tierstore/config.toml"
"""The configuration file of a Linux node, when the params name none."""
comptime MACOS_CONFIG_FILE = "/usr/local/tierstore/etc/tierstore.toml"
"""The configuration file of a Mac, when the params name none."""
comptime MACOS_LABEL = "tierstore"
"""The label of the launchd job of a Mac, when the params name no manager."""


struct ParamsError(Copyable, Movable, Writable):
    """Why a params file was refused: its kind, and the key or the words that
    complete its message."""

    var kind: Int
    var key: String

    comptime READ = 0
    """The file could not be read (`key` holds why)."""
    comptime SYNTAX = 1
    """The text is not TOML (`key` holds why)."""
    comptime NOT_SCALAR = 2
    """A value is an array, a table or a date."""
    comptime MISSING = 3
    """A key this hook needs is absent."""
    comptime NOT_NUMBER = 4
    """A key that must be a whole number is not one."""
    comptime NOT_TEXT = 5
    """A key that must be text is not."""
    comptime NOT_BOOL = 6
    """A key that must be a boolean is not."""
    comptime NOT_PLAIN = 7
    """A path is not an absolute path of plain components."""
    comptime BAD_VERSION = 8
    """A version holds a character a version does not."""
    comptime PREVIOUS_PAIR = 9
    """The previous release without the previous version, or the reverse."""
    comptime BAD_MODE = 10
    """`mode` is not the string "restart"."""
    comptime BAD_LABEL = 11
    """The launchd label holds a character a label does not."""

    def __init__(out self, kind: Int, var key: String = String()):
        self.kind = kind
        self.key = key^

    def write_to[W: Writer](self, mut writer: W):
        """The Rust release's message."""
        if self.kind == ParamsError.READ:
            writer.write("cannot read the params file: ", self.key)
        elif self.kind == ParamsError.SYNTAX:
            writer.write("the params file is not a TOML table: ", self.key)
        elif self.kind == ParamsError.NOT_SCALAR:
            writer.write("params key ", quoted(self.key), " is not a scalar (a dotted key must be quoted)")
        elif self.kind == ParamsError.MISSING:
            writer.write("params key ", quoted(self.key), " is required")
        elif self.kind == ParamsError.NOT_NUMBER:
            writer.write("params key ", quoted(self.key), " must be a whole number, not negative")
        elif self.kind == ParamsError.NOT_TEXT:
            writer.write("params key ", quoted(self.key), " must be a string")
        elif self.kind == ParamsError.NOT_BOOL:
            writer.write("params key ", quoted(self.key), " must be a boolean")
        elif self.kind == ParamsError.NOT_PLAIN:
            writer.write("params key ", quoted(self.key), " must be an absolute path of plain components")
        elif self.kind == ParamsError.BAD_VERSION:
            writer.write("params key ", quoted(self.key), " is not a version of letters, digits and . _ + ~ -")
        elif self.kind == ParamsError.PREVIOUS_PAIR:
            writer.write(
                PREVIOUS_RELEASE_KEY,
                " and ",
                PREVIOUS_VERSION_KEY,
                " go together: a first install has neither, an update both",
            )
        elif self.kind == ParamsError.BAD_MODE:
            writer.write("params key ", quoted(self.key), ' must be the string "restart", the one mode it can force')
        else:
            writer.write("params key ", quoted(self.key), " is not a label of 1 to 255 letters, digits and . _ -")


struct ServiceManager(Copyable, Equatable, Movable, Writable):
    """The service manager the hook drives: systemd, one launchd job (and the
    job of `tierstore fs` when the params name it), or a word the hook does
    not know, which every step refuses."""

    var kind: Int
    var label: String
    """The label of the launchd job (launchd only)."""
    var fs_label: Optional[String]
    """The label of the launchd job of `tierstore fs` (launchd only)."""
    var word: String
    """The value as the file spells it (unknown only)."""

    comptime SYSTEMD_KIND = 0
    """systemd: two instances of one template."""
    comptime LAUNCHD_KIND = 1
    """launchd: one job, and the job of `tierstore fs` when named."""
    comptime UNKNOWN_KIND = 2
    """A value this hook does not know."""

    def __init__(out self, kind: Int, var label: String, var fs_label: Optional[String], var word: String):
        self.kind = kind
        self.label = label^
        self.fs_label = fs_label^
        self.word = word^

    @staticmethod
    def systemd() -> ServiceManager:
        """The systemd arm."""
        return ServiceManager(ServiceManager.SYSTEMD_KIND, String(), Optional[String](None), String())

    @staticmethod
    def launchd(var label: String, var fs_label: Optional[String]) -> ServiceManager:
        """The launchd arm: the job `label`, and the job of `tierstore fs`."""
        return ServiceManager(ServiceManager.LAUNCHD_KIND, label^, fs_label^, String())

    @staticmethod
    def unknown(var word: String) -> ServiceManager:
        """A value the hook does not know, as the file spells it."""
        return ServiceManager(ServiceManager.UNKNOWN_KIND, String(), Optional[String](None), word^)

    def __eq__(self, other: ServiceManager) -> Bool:
        return (
            self.kind == other.kind
            and self.label == other.label
            and self.fs_label == other.fs_label
            and self.word == other.word
        )

    def __ne__(self, other: ServiceManager) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """The arm, for a failed assertion."""
        if self.kind == ServiceManager.SYSTEMD_KIND:
            writer.write("Systemd")
        elif self.kind == ServiceManager.LAUNCHD_KIND:
            writer.write("Launchd { label: ", quoted(self.label), ", fs_label: ")
            if self.fs_label:
                writer.write("Some(", quoted(self.fs_label.value()), ")")
            else:
                writer.write("None")
            writer.write(" }")
        else:
            writer.write("Unknown(", quoted(self.word), ")")


@fieldwise_init
struct Previous(Copyable, Equatable, Movable):
    """The release the host ran before an update."""

    var release: String
    """Its version directory."""
    var version: String
    """Its version."""

    def __eq__(self, other: Previous) -> Bool:
        return self.release == other.release and self.version == other.version

    def __ne__(self, other: Previous) -> Bool:
        return not self == other


@fieldwise_init
struct Params(Copyable, Equatable, Movable):
    """What the hook reads of its params file."""

    var staged_release: String
    """The verified staged release directory."""
    var target_version: String
    """The version being installed."""
    var previous: Optional[Previous]
    """The release the host ran before; none on a first install."""
    var promotion_ceiling_secs: Optional[UInt64]
    """hostkeeper's ceiling on a pending promotion; the hook never acts on it."""
    var service_manager: ServiceManager
    """The service manager."""
    var config_file: Optional[String]
    """The node's configuration file."""
    var declared_restart: Bool
    """Whether the params say `mode = "restart"`."""
    var verify_retry_secs: UInt64
    """Seconds hostkeeper waits before a deferred `verify` runs again."""
    var after_force: Bool
    """Whether a force ran since the hook last ran a step of an update to its exit."""

    @staticmethod
    def read(path: String) raises ParamsError -> Params:
        """Reads a params file. Raises `READ` when it cannot be read and the
        refusal of `parse` when its text is refused."""
        return Params.parse(_read_text(path))

    @staticmethod
    def parse(text: String) raises ParamsError -> Params:
        """Reads the text of a params file: a flat table of scalars with the
        required keys."""
        return _build(_scalars_of(text))

    def fs_launchd_label(self) -> Optional[String]:
        """The label of the job of `tierstore fs` that a launchd update
        drives; none for systemd, or when the params do not name one."""
        if self.service_manager.kind == ServiceManager.LAUNCHD_KIND:
            return self.service_manager.fs_label.copy()
        return None

    def first_install(self) -> Bool:
        """Whether this is a first install: no previous release."""
        return not self.previous

    def __eq__(self, other: Params) -> Bool:
        return (
            self.staged_release == other.staged_release
            and self.target_version == other.target_version
            and self.previous == other.previous
            and self.promotion_ceiling_secs == other.promotion_ceiling_secs
            and self.service_manager == other.service_manager
            and self.config_file == other.config_file
            and self.declared_restart == other.declared_restart
            and self.verify_retry_secs == other.verify_retry_secs
            and self.after_force == other.after_force
        )

    def __ne__(self, other: Params) -> Bool:
        return not self == other


def is_version(text: String) -> Bool:
    """A version string: 1 to `MAX_VERSION_LEN` letters, digits and `. _ + ~
    -`, not starting with `-`, with no `..`."""
    var bytes = text.as_bytes()
    if len(bytes) < 1 or len(bytes) > MAX_VERSION_LEN:
        return False
    if text.startswith("-") or ".." in text:
        return False
    for b in bytes:
        if not (_is_alnum(b) or b == 46 or b == 95 or b == 43 or b == 126 or b == 45):
            return False
    return True


def is_label(text: String) -> Bool:
    """A launchd label: 1 to `MAX_LABEL_LEN` letters, digits and `. _ -`,
    starting with a letter or digit. Anything else is refused before it
    reaches `launchctl`."""
    var bytes = text.as_bytes()
    if len(bytes) < 1 or len(bytes) > MAX_LABEL_LEN:
        return False
    if not _is_alnum(bytes[0]):
        return False
    for b in bytes:
        if not (_is_alnum(b) or b == 46 or b == 95 or b == 45):
            return False
    return True


def _is_alnum(b: UInt8) -> Bool:
    return (b >= 48 and b <= 57) or (b >= 65 and b <= 90) or (b >= 97 and b <= 122)


# ---------------------------------------------------------------------------
# The config hook (the Rust release's config_hook/mod.rs).
# ---------------------------------------------------------------------------


struct Defaults(Copyable, Movable):
    """What a config package's params may leave out, by the system the hook
    runs on."""

    var config_file: String
    """The configuration file, when `config_file` is absent."""
    var service_manager: ServiceManager
    """The service manager, when `service_manager` is absent."""

    def __init__(out self, var config_file: String, var service_manager: ServiceManager):
        self.config_file = config_file^
        self.service_manager = service_manager^


def linux_defaults() -> Defaults:
    """The defaults of a Linux node: systemd and `LINUX_CONFIG_FILE`. The Mojo
    release runs on Linux alone, so this is the system's own."""
    return Defaults(String(LINUX_CONFIG_FILE), ServiceManager.systemd())


def macos_defaults() -> Defaults:
    """The defaults of a Mac: the launchd job `MACOS_LABEL` and
    `MACOS_CONFIG_FILE`."""
    return Defaults(String(MACOS_CONFIG_FILE), ServiceManager.launchd(String(MACOS_LABEL), Optional[String](None)))


def parse_config_params(text: String, defaults: Defaults) raises ParamsError -> Params:
    """Reads the text of a config package's params file as `Params.parse`
    does, then fills in what it leaves out from `defaults`: a package built
    for a group need not name the service's files."""
    var scalars = _scalars_of(text)
    var params = _build(scalars)
    if String(SERVICE_MANAGER_KEY) not in scalars:
        params.service_manager = defaults.service_manager.copy()
    if not params.config_file:
        params.config_file = Optional[String](defaults.config_file.copy())
    return params^


def read_config_params(path: String) raises ParamsError -> Params:
    """Reads a config package's params file with the defaults of this system
    (`linux_defaults`)."""
    return parse_config_params(_read_text(path), linux_defaults())


def staged_copy(staged_release: String, config: String) -> String:
    """Where a config package's staged copy of the file `config` is:
    hostkeeper unpacks a package into its version directory's `tree/`, so it
    is `<staged>/tree/<config without its leading />`."""
    if config.startswith("/"):
        return String(staged_release, "/tree/", config[byte=1:])
    return String(staged_release, "/tree/", config)


# ---------------------------------------------------------------------------
# The reading of the table.
# ---------------------------------------------------------------------------


def _read_text(path: String) raises ParamsError -> String:
    var text = String()
    var why = Optional[String](None)
    try:
        with open(path, "r") as file:
            text = file.read()
    except e:
        why = Optional[String](String(e))
    if why:
        raise ParamsError(ParamsError.READ, why.take())
    return text^


def _scalars_of(text: String) raises ParamsError -> Dict[String, TomlValue]:
    """The table of `text`, its scalars by key; refuses text that is not
    TOML, and a value that is not a scalar (a date included), naming of
    several such keys the least in byte order, as the Rust release's
    `BTreeMap` finds it."""
    var why = Optional[String](None)
    var scalars = Dict[String, TomlValue]()
    var bad = Optional[String](None)
    try:
        var table = parse_toml(text.as_bytes())
        for key in table.keys():
            var kind = table.get(key).kind()
            if kind == TomlKind.STRING or kind == TomlKind.INTEGER or kind == TomlKind.FLOAT or kind == TomlKind.BOOLEAN:
                scalars[key] = table.get(key).copy()
            elif not bad or key < bad.value():
                bad = Optional[String](key)
    except e:
        why = Optional[String](String(e))
    if why:
        raise ParamsError(ParamsError.SYNTAX, why.take())
    if bad:
        raise ParamsError(ParamsError.NOT_SCALAR, bad.take())
    return scalars^


def _word_of(value: TomlValue) -> Optional[String]:
    """The text of a string value; none for any other kind."""
    try:
        return Optional[String](value.as_string())
    except:
        return None


def _spelled(value: TomlValue) -> String:
    """A scalar that is not a string, as TOML writes it. A float is written
    as Mojo writes a Float64 (Rust's toml crate writes the same digits for
    the values a params file holds)."""
    try:
        if value.kind() == TomlKind.INTEGER:
            return String(value.as_int())
        if value.kind() == TomlKind.FLOAT:
            return String(value.as_float())
        return String("true") if value.as_bool() else String("false")
    except:
        return String()


def _text_of(scalars: Dict[String, TomlValue], key: String) raises ParamsError -> Optional[String]:
    """`key` as a string; none when it is absent."""
    var found = scalars.get(key)
    if not found:
        return None
    var word = _word_of(found.value())
    if not word:
        raise ParamsError(ParamsError.NOT_TEXT, key.copy())
    return word


def _path_of(scalars: Dict[String, TomlValue], key: String) raises ParamsError -> Optional[String]:
    """`key` as an absolute path of plain components; none when absent."""
    var text = _text_of(scalars, key)
    if text and not is_plain(text.value()):
        raise ParamsError(ParamsError.NOT_PLAIN, key.copy())
    return text


def _version_of(scalars: Dict[String, TomlValue], key: String) raises ParamsError -> Optional[String]:
    """`key` as a version; none when it is absent."""
    var text = _text_of(scalars, key)
    if text and not is_version(text.value()):
        raise ParamsError(ParamsError.BAD_VERSION, key.copy())
    return text


def _whole(scalars: Dict[String, TomlValue], key: String, positive: Bool) raises ParamsError -> Optional[UInt64]:
    """`key` as a whole number, not negative (and not zero when `positive`);
    none when it is absent."""
    var found = scalars.get(key)
    if not found:
        return None
    var n = Int64(-1)
    try:
        n = found.value().as_int()
    except:
        n = Int64(-1)
    if n < 0 or (positive and n == 0):
        raise ParamsError(ParamsError.NOT_NUMBER, key.copy())
    return Optional[UInt64](UInt64(Int(n)))


def _build(scalars: Dict[String, TomlValue]) raises ParamsError -> Params:
    var staged_release = _path_of(scalars, STAGED_RELEASE_KEY)
    if not staged_release:
        raise ParamsError(ParamsError.MISSING, String(STAGED_RELEASE_KEY))
    var target_version = _version_of(scalars, TARGET_VERSION_KEY)
    if not target_version:
        raise ParamsError(ParamsError.MISSING, String(TARGET_VERSION_KEY))
    var previous_release = _path_of(scalars, PREVIOUS_RELEASE_KEY)
    var previous_version = _version_of(scalars, PREVIOUS_VERSION_KEY)
    var previous = Optional[Previous](None)
    if previous_release and previous_version:
        previous = Optional[Previous](Previous(previous_release.take(), previous_version.take()))
    elif previous_release or previous_version:
        raise ParamsError(ParamsError.PREVIOUS_PAIR)
    var promotion_ceiling_secs = _whole(scalars, PROMOTION_CEILING_KEY, False)
    var service_manager = _service_manager(scalars)
    var declared_restart = False
    var mode = scalars.get(MODE_KEY)
    if mode:
        var word = _word_of(mode.value())
        if not word or word.value() != RESTART_MODE:
            raise ParamsError(ParamsError.BAD_MODE, String(MODE_KEY))
        declared_restart = True
    var verify_retry_secs = DEFAULT_VERIFY_RETRY_SECS
    var retry = _whole(scalars, VERIFY_RETRY_KEY, True)
    if retry:
        verify_retry_secs = retry.value()
    var after_force = False
    var forced = scalars.get(AFTER_FORCE_KEY)
    if forced:
        if forced.value().kind() != TomlKind.BOOLEAN:
            raise ParamsError(ParamsError.NOT_BOOL, String(AFTER_FORCE_KEY))
        try:
            after_force = forced.value().as_bool()
        except _:
            raise ParamsError(ParamsError.NOT_BOOL, String(AFTER_FORCE_KEY))
    var config_file = _path_of(scalars, CONFIG_FILE_KEY)
    return Params(
        staged_release.take(),
        target_version.take(),
        previous^,
        promotion_ceiling_secs^,
        service_manager^,
        config_file^,
        declared_restart,
        verify_retry_secs,
        after_force,
    )


def _service_manager(scalars: Dict[String, TomlValue]) raises ParamsError -> ServiceManager:
    var found = scalars.get(SERVICE_MANAGER_KEY)
    if not found:
        return ServiceManager.systemd()
    var word = _word_of(found.value())
    if not word:
        return ServiceManager.unknown(_spelled(found.value()))
    if word.value() == SYSTEMD:
        return ServiceManager.systemd()
    if word.value() != LAUNCHD:
        return ServiceManager.unknown(word.take())
    var label = _text_of(scalars, LAUNCHD_LABEL_KEY)
    if not label:
        raise ParamsError(ParamsError.MISSING, String(LAUNCHD_LABEL_KEY))
    if not is_label(label.value()):
        raise ParamsError(ParamsError.BAD_LABEL, String(LAUNCHD_LABEL_KEY))
    var fs_label = _text_of(scalars, FS_LAUNCHD_LABEL_KEY)
    if fs_label and not is_label(fs_label.value()):
        raise ParamsError(ParamsError.BAD_LABEL, String(FS_LAUNCHD_LABEL_KEY))
    return ServiceManager.launchd(label.take(), fs_label^)
