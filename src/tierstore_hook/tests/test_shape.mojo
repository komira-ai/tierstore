# =============================================================================
# test_shape.mojo: what `prepare` reads of a node's configuration file: its
# `fs` and `mount-provider` interfaces, its shape (cache, hand-over socket,
# directory hot tier, mount), and the image of its `[local_cache.volume]`
# (the Rust release's tests of shape.rs and config_volume_tests.rs of
# crates/tierstore/src/server/, and the refusals of read_shape in
# systemd/prepare.rs). The Rust tests of `provider_interface`, `nfs_front` and
# of the loader's refusals of a volume are not ported: this release's hook
# reads none of them.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.report import Done, Outcome, Reason
from tierstore_hook.shape import (
    FsShape,
    NodeShape,
    fs_interface,
    has_provider,
    node_shape,
    volume_image,
)

comptime FS = '[[interface]]\ntype = "fs"\n'
comptime S3 = '[[interface]]\ntype = "s3"\n'


def _shape(mountpoint: String, control_socket: String, runtime_dir: String) -> FsShape:
    return FsShape(mountpoint=mountpoint, control_socket=control_socket, runtime_dir=runtime_dir)


def _read_fs(text: String) raises -> FsShape:
    var found = fs_interface(text)
    assert_true(Bool(found), String("no fs interface in ", text))
    return found.value().copy()


def test_the_fs_interface_is_read_with_the_loaders_defaults() raises:
    """A file's `fs` interface is found among its interfaces, with the paths
    its params give and the loader's defaults for those it leaves out (the
    control socket in the runtime directory, wherever that is); a path that is
    not a string is kept as it reads. Catches: a node with a mount taken for
    one without (whose update would then restart and drop the mount), and a
    default that differs from the loader's."""
    assert_true(
        _read_fs(String(S3, FS))
        == _shape("/run/tierstore/fs", "/run/tierstore-fs/control.sock", "/run/tierstore-fs")
    )
    var given = String(
        FS,
        '[interface.params]\nmountpoint = "/mnt/t"\ncontrol_socket = "/run/c.sock"\nruntime_dir = "/run/x"\n',
    )
    assert_true(_read_fs(given) == _shape("/mnt/t", "/run/c.sock", "/run/x"))
    var runtime = String(FS, '[interface.params]\nruntime_dir = "/run/x"\n')
    assert_true(_read_fs(runtime) == _shape("/run/tierstore/fs", "/run/x/control.sock", "/run/x"))
    # A path that is not a string is kept as it reads, so that a change of it is seen.
    assert_equal(_read_fs(String(FS, "[interface.params]\nmountpoint = 5\n")).mountpoint, "5")
    assert_equal(_read_fs(String(FS, "[interface.params]\nmountpoint = true\n")).mountpoint, "true")
    assert_equal(_read_fs(String(FS, "[interface.params]\nmountpoint = [1, \"a\"]\n")).mountpoint, '[1, "a"]')
    assert_equal(_read_fs(String(FS, "[interface.params]\nmountpoint = { a = 1 }\n")).mountpoint, "{ a = 1 }")
    assert_equal(_read_fs(String(FS, "[interface.params]\nmountpoint = {}\n")).mountpoint, "{}")
    assert_equal(_read_fs(String(FS, "[interface.params]\nmountpoint = 1979-05-27\n")).mountpoint, "1979-05-27")
    # Params that are no table are no params.
    assert_equal(_read_fs('[[interface]]\ntype = "fs"\nparams = 3\n').mountpoint, "/run/tierstore/fs")


def test_a_float_or_a_table_of_two_keys_as_a_path_is_kept_as_it_reads() raises:
    """A path of the `fs` interface that is a float, or a table of two keys,
    is kept as TOML writes it, so that a change of it is seen. Catches: a
    node whose mount moved to a value that is no string, which the hook then
    takes for the same path."""
    assert_equal(_read_fs(String(FS, "[interface.params]\nmountpoint = 1.5\n")).mountpoint, "1.5")
    assert_equal(
        _read_fs(String(FS, '[interface.params]\nmountpoint = { a = 1, b = "x" }\n')).mountpoint,
        '{ a = 1, b = "x" }',
    )


def test_a_file_without_an_fs_interface_has_none() raises:
    """A file with no `fs` interface, with interfaces of other types, with an
    `interface` that is no array, with an entry that is no table or has no
    type, or that is not TOML, has none. Catches: a node that reads as holding
    a mount when it holds none."""
    var none = List[String]()
    none.append("")
    none.append("[server]\n")
    none.append(S3)
    none.append("interface = 1\n")
    none.append("[[interface]]\nparams = {}\n")
    none.append("interface = [1]\n")
    none.append("[[interface]]\ntype = 5\n")
    none.append("= not toml")
    for text in none:
        assert_false(Bool(fs_interface(text)), text)


def test_a_mount_provider_is_found_among_the_interfaces() raises:
    """A file has a mount provider when one of its interfaces has the type
    `mount-provider`, beside others or alone, and none when no interface has
    that type, when `interface` is no array, or when the text is not TOML.
    Catches: a Mac of the two-process layout taken for one with nothing to
    serve, whose update would then leave its provider answering directories no
    process serves."""
    var provider = '[[interface]]\ntype = "mount-provider"\n'
    assert_true(has_provider(provider))
    assert_true(has_provider(String(S3, provider)))
    var none = List[String]()
    none.append("")
    none.append(S3)
    none.append(FS)
    none.append("interface = 1\n")
    none.append("[[interface]]\nparams = {}\n")
    none.append("= not toml")
    for text in none:
        assert_false(has_provider(text), text)


def _names(moved: List[String]) -> String:
    var out = String()
    for i in range(len(moved)):
        if i > 0:
            out += ","
        out += moved[i]
    return out


def test_moved_names_every_path_that_differs() raises:
    """`moved` names each path that differs, in the order of the params, and
    none for equal shapes. Catches: a move of the control socket or the runtime
    directory that a config update would take for a hand-over, which the new
    instance then refuses with a `nak`."""
    var a = _shape("/m", "/c", "/r")
    assert_equal(_names(a.moved(a)), "")
    assert_equal(_names(a.moved(_shape("/n", "/c", "/r"))), "mountpoint")
    assert_equal(_names(a.moved(_shape("/m", "/d", "/r"))), "control_socket")
    assert_equal(_names(a.moved(_shape("/m", "/c", "/s"))), "runtime_dir")
    assert_equal(_names(a.moved(_shape("/n", "/d", "/s"))), "mountpoint,control_socket,runtime_dir")


def test_moved_compares_the_paths_by_component() raises:
    """`moved` compares paths as the Rust release's `PathBuf`s compare: by
    component, so a trailing `/`, a doubled `/` or a `.` between names moves
    nothing, while a changed name, a path made relative and a leading `./`
    still do.

    Catches: a hand-over refused as a moved mount because one file writes
    `/run/x/` and the other `/run/x`."""
    var a = _shape("/run/m", "/run/r/c.sock", "/run/r")
    assert_equal(_names(a.moved(_shape("/run/m/", "/run/r/c.sock", "/run/r/"))), "")
    assert_equal(_names(a.moved(_shape("//run//m", "/run//r/c.sock", "/run/r//"))), "")
    assert_equal(_names(a.moved(_shape("/run/./m", "/run/r/./c.sock", "/run/r/."))), "")
    assert_equal(_names(a.moved(_shape("/run/m/", "/run/r/d.sock", "/run/r/"))), "control_socket")
    assert_equal(_names(a.moved(_shape("/run/m/n", "/run/r/c.sock", "/run"))), "mountpoint,runtime_dir")
    var relative = _shape("run/m", "./run/r/c.sock", "")
    assert_equal(_names(a.moved(relative)), "mountpoint,control_socket,runtime_dir")
    assert_equal(_names(relative.moved(_shape("run/m/", "./run//r/c.sock", ""))), "")
    assert_equal(_names(relative.moved(_shape("./run/m", "run/r/c.sock", "."))), "mountpoint,control_socket,runtime_dir")
    assert_equal(_names(_shape("/", "/", "/").moved(_shape("//", "/.", "///"))), "")


def _refused(path: String, text: String) raises -> Done:
    """The `Done` `node_shape` raises; fails the test when it returns."""
    try:
        _ = node_shape(path, text)
    except done:
        return done.copy()
    raise Error(String("node_shape accepted ", text))


def _shape_of(text: String) raises -> NodeShape:
    try:
        return node_shape("/etc/tierstore/config.toml", text)
    except done:
        raise Error(String("node_shape refused: ", done))


def test_the_shape_of_a_node_is_read_from_its_file() raises:
    """The shape reads a cache table, a named hand-over socket, a directory hot
    tier and an `fs` interface, each on its own: a bare file has none of them.
    Catches: a node whose way of update is chosen from a table it does not
    have, or from one it has but the hook did not see."""
    var bare = _shape_of("[server]\nproxy_id = \"p\"\n")
    assert_false(bare.cache or bare.socket_named or bare.dir_hot or bare.fs)
    assert_true(_shape_of("[local_cache]\npath = \"/c\"\n").cache)
    assert_true(_shape_of("[server]\nhandoff_socket = \"/run/h.sock\"\n").socket_named)
    assert_true(_shape_of('[hot_store]\nkind = "dir"\n').dir_hot)
    assert_false(_shape_of('[hot_store]\nkind = "memory"\n').dir_hot)
    assert_false(_shape_of("[hot_store]\nkind = 3\n").dir_hot)
    assert_false(_shape_of("hot_store = 3\n").dir_hot)
    assert_false(_shape_of("[hot_store]\n").dir_hot)
    assert_true(_shape_of(FS).fs)
    assert_false(_shape_of(S3).fs)
    assert_false(_shape_of("server = 3\n").socket_named)


def test_an_empty_or_non_string_handoff_socket_is_refused() raises:
    """A `handoff_socket` that is an empty string or no string is refused as it
    names no socket, with the Rust release's words; a directory hot tier, which
    never hands over, is not refused for it. Catches: a hand-over to an empty
    path, and a refusal of a node whose update is a restart anyway."""
    var path = "/etc/tierstore/config.toml"
    var expected = String(
        path,
        " has an empty or non-string [server] handoff_socket: give the path of the socket, or leave the key out for",
        " the default in the service's state directory",
    )
    var texts = List[String]()
    texts.append('[server]\nhandoff_socket = ""\n')
    texts.append("[server]\nhandoff_socket = 5\n")
    for text in texts:
        var done = _refused(path, text)
        assert_true(done.outcome == Outcome.FAILURE)
        assert_true(Bool(done.report.reason) and done.report.reason.value() == Reason.HANDOFF_NOT_CONFIGURED)
        assert_equal(done.detail_text(), expected)
    var dir = _shape_of('[hot_store]\nkind = "dir"\n[server]\nhandoff_socket = ""\n')
    assert_true(dir.dir_hot)
    assert_true(dir.socket_named)


def test_a_file_that_is_not_toml_is_refused_naming_it() raises:
    """A file that is not TOML is refused with `handoff_not_configured` and a
    detail that names the file and says it is not TOML, then the parser's own
    words. Catches: a shape read from text that is no file."""
    var done = _refused("/etc/tierstore/config.toml", "[server\n")
    assert_true(done.outcome == Outcome.FAILURE)
    assert_true(Bool(done.report.reason) and done.report.reason.value() == Reason.HANDOFF_NOT_CONFIGURED)
    var said = done.detail_text()
    assert_true(said.startswith("/etc/tierstore/config.toml is not TOML: "), said)
    assert_true(said.byte_length() > String("/etc/tierstore/config.toml is not TOML: ").byte_length())


# ----- the image of [local_cache.volume] ------------------------------------

comptime CACHE = "/var/lib/tierstore-cache/cas"
comptime IMAGE = (
    'mount = "/var/lib/tierstore-cache"\n'
    'image = "/var/lib/tierstore-cache.img"\n'
    'size = "210GiB"'
)


def _file(path: String, volume: String) -> String:
    """A cache node's file whose `[local_cache]` has the cache directory `path`
    and the table `[local_cache.volume]` of the lines `volume`."""
    return String(
        '[[interface]]\ntype = "s3"\n\n[server]\nproxy_id = "c1"\n\n[local_cache]\npath = "',
        path,
        '"\nbudget = 1000\n\n[local_cache.volume]\n',
        volume,
        "\n",
    )


def test_the_image_of_a_volume_is_read() raises:
    """The image form gives the image's path, with the size as a string or as a
    whole number of bytes; the form with a mount the host makes itself (no
    image), a file without the table and a file without `[local_cache]` give
    none. Catches: a first install that waits for a program to make an image
    the file does not name, or none for one it does."""
    assert_equal(volume_image(_file(CACHE, IMAGE)).value(), "/var/lib/tierstore-cache.img")
    var own = 'mount = "/var/lib/tierstore-cache"'
    assert_false(Bool(volume_image(_file(CACHE, own))))
    var without = "[local_cache]\npath = \"/var/lib/tierstore-cache/cas\"\n"
    assert_false(Bool(volume_image(without)))
    assert_false(Bool(volume_image('[server]\nproxy_id = "p"\n')))
    var bytes = 'mount = "/var/lib/tierstore-cache"\nimage = "/c.img"\nsize = 8192'
    assert_equal(volume_image(_file(CACHE, bytes)).value(), "/c.img")
    # `.` and `..` of the cache directory are resolved by their text.
    assert_equal(volume_image(_file("/var/lib/tierstore-cache/x/../cas", IMAGE)).value(), "/var/lib/tierstore-cache.img")


def _add(mut cases: List[Tuple[String, String]], path: String, volume: String):
    cases.append((path, volume))


def test_a_volume_that_breaks_a_rule_has_no_image() raises:
    """A table that breaks a rule of the release's loader gives no image: no
    mount; a mount that is not absolute, has `..` or is `/`; a cache directory
    that is not below the mount, is the mount or is relative; a size without an
    image; an image that is not plain or is the mount, inside it or around it;
    a size of 0, of a number of bytes that is not whole blocks, negative or no
    size at all. Catches: an image made for a table the node itself refuses at
    its start."""
    var mount = 'mount = "/var/lib/tierstore-cache"\n'
    var cases = List[Tuple[String, String]]()
    _add(cases, String(CACHE), 'image = "/i.img"\nsize = 4096')
    _add(cases, String(CACHE), 'mount = "var/lib/tierstore-cache"\nimage = "/c.img"\nsize = 4096')
    _add(cases, String(CACHE), 'mount = "/var/lib/../lib/tierstore-cache"\nimage = "/c.img"\nsize = 4096')
    _add(cases, String(CACHE), 'mount = "/"\nimage = "/c.img"\nsize = 4096')
    _add(cases, String("/var/lib/other"), String(mount, 'image = "/c.img"\nsize = 4096'))
    _add(cases, String("/var/lib/tierstore-cache"), String(mount, 'image = "/c.img"\nsize = 4096'))
    _add(cases, String("cas"), String(mount, 'image = "/c.img"\nsize = 4096'))
    _add(cases, String(CACHE), String(mount, "size = 4096"))
    _add(cases, String(CACHE), String(mount, 'image = "cache.img"\nsize = 4096'))
    _add(cases, String(CACHE), String(mount, 'image = "/var/lib/tierstore-cache/c.img"\nsize = 4096'))
    _add(cases, String(CACHE), String(mount, 'image = "/var/lib/tierstore-cache"\nsize = 4096'))
    _add(cases, String(CACHE), String(mount, 'image = "/var/lib"\nsize = 4096'))
    _add(cases, String(CACHE), String(mount, 'image = "/c.img"\nsize = 0'))
    _add(cases, String(CACHE), String(mount, 'image = "/c.img"\nsize = 4097'))
    _add(cases, String(CACHE), String(mount, 'image = "/c.img"\nsize = -4096'))
    _add(cases, String(CACHE), String(mount, 'image = "/c.img"'))
    _add(cases, String(CACHE), String(mount, 'image = "/c.img"\nsize = "4097B"'))
    _add(cases, String(CACHE), String(mount, 'image = "/c.img"\nsize = "big"'))
    _add(cases, String(CACHE), String(mount, 'image = "/c.img"\nsize = 1.5'))
    for entry in cases:
        assert_false(Bool(volume_image(_file(entry[0], entry[1]))), entry[1])


def test_a_volume_the_unit_cannot_read_has_no_image() raises:
    """A file that is not TOML, a table of the wrong type (`mount` or `image`
    that is no string), a `[local_cache]` with no path or a path that is no
    string, and a `volume` that is no table give no image. Catches: a refusal
    the node's start would make taken for an image to make."""
    assert_false(Bool(volume_image("[local_cache\n")))
    assert_false(Bool(volume_image(_file(CACHE, "mount = 7"))))
    assert_false(Bool(volume_image(_file(CACHE, 'mount = "/var/lib/tierstore-cache"\nimage = 7\nsize = 4096'))))
    assert_false(Bool(volume_image('[local_cache]\n[local_cache.volume]\nmount = "/v"\nimage = "/i"\nsize = 4096\n')))
    assert_false(Bool(volume_image('[local_cache]\npath = 3\n[local_cache.volume]\nmount = "/v"\n')))
    assert_false(Bool(volume_image('[local_cache]\npath = "/v/c"\nvolume = 3\n')))
    assert_false(Bool(volume_image('local_cache = 3\n')))


def test_an_unknown_key_of_the_volume_is_ignored() raises:
    """A key of the table that this release does not know does not hide the
    image. Catches: a table with one more key read as a table with none."""
    assert_equal(
        volume_image(_file(CACHE, String(IMAGE, '\nfilesystem = "btrfs"'))).value(),
        "/var/lib/tierstore-cache.img",
    )


def main() raises:
    test_the_fs_interface_is_read_with_the_loaders_defaults()
    test_a_float_or_a_table_of_two_keys_as_a_path_is_kept_as_it_reads()
    test_a_file_without_an_fs_interface_has_none()
    test_a_mount_provider_is_found_among_the_interfaces()
    test_moved_names_every_path_that_differs()
    test_moved_compares_the_paths_by_component()
    test_the_shape_of_a_node_is_read_from_its_file()
    test_an_empty_or_non_string_handoff_socket_is_refused()
    test_a_file_that_is_not_toml_is_refused_naming_it()
    test_the_image_of_a_volume_is_read()
    test_a_volume_that_breaks_a_rule_has_no_image()
    test_a_volume_the_unit_cannot_read_has_no_image()
    test_an_unknown_key_of_the_volume_is_ignored()
