# =============================================================================
# test_node_settings.mojo: what each part of a node is given from its node
# file (node_settings.mojo), and the word to the service manager
# (notify.mojo).
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from libc.unix_datagram import UnixAddress, unix_datagram_bind
from libc.unix_socket import recv_frame
from tierstore_config import RunFlags, load_checked
from tierstore_service.testing import node_file, node_host

from tierstore_node.node_settings import (
    cache_dir_of,
    cold_store_of,
    has_mount,
    mode_of,
    provider_settings_of,
    start_line,
    trees_config_of,
)
from tierstore_node.notify import READY, manager_address, notify_ready


def test_the_start_line_is_the_rust_releases() raises:
    """The start line names the version, every address joined by a comma,
    the mode and the commit, in the Rust release's order, with its newline.
    Catches: another separator, order or word, which the black-box driver
    and an operator read."""
    var addresses = List[String]()
    addresses.append(String("127.0.0.1:9300"))
    addresses.append(String("[::1]:9300"))
    assert_equal(
        start_line(String("0.4.0"), String("0123456789ab"), addresses, String("write-through-cache")),
        "tierstore 0.4.0 listen=127.0.0.1:9300,[::1]:9300 mode=write-through-cache commit=0123456789ab\n",
    )


def test_the_parts_read_the_keys_of_their_node_file() raises:
    """A cache node's file gives the cold store its endpoint, bucket, the
    region `us-east-1` it names none of, and the id and secret of its
    credentials file; the cache its path; the tree store the folder's
    objects `cas/l/` and the defaults of `[trees]`; and its mode is
    write-through. A file with no fs interface has no mount. Catches: a key
    read from another table, a region left empty (every request then signed
    for none), or the credentials of the front's key in place of the
    upstream's."""
    var file = node_file("tsnode-keys", cache="write_through = true\n")
    var host = node_host(file)
    var settings = load_checked(file, host.facts, RunFlags.none()).settings.copy()
    var store = cold_store_of(settings, host.facts)
    assert_equal(len(store.endpoints), 1)
    assert_equal(store.endpoints[0], "http://127.0.0.1:8333")
    assert_equal(store.bucket, "build-cas")
    assert_equal(store.region, "us-east-1")
    assert_equal(store.key_id, "AKIDFIXTURE")
    assert_equal(store.secret, "fixture-secret-of-upstream")
    assert_true(cache_dir_of(settings).endswith("/tsnode-keys/cache"))
    var trees = trees_config_of(settings)
    assert_equal(trees.objects_prefix, "cas/l/")
    assert_equal(trees.max_placements, 1024)
    assert_true(trees.enabled)
    assert_equal(mode_of(settings), "write-through-cache")
    assert_false(has_mount(settings))


def test_a_region_given_is_the_one_signed_for() raises:
    """`cold_store.region` given is the upstream's region. Catches: the
    default taken over the file's."""
    var file = node_file("tsnode-region", cache="write_through = true\n")
    var text = String()
    with open(file, "r") as f:
        text = f.read()
    with open(file, "w") as f:
        f.write(text.replace("[cold_store]\n", '[cold_store]\nregion = "eu-west-1"\n'))
    var host = node_host(file)
    var settings = load_checked(file, host.facts, RunFlags.none()).settings.copy()
    assert_equal(cold_store_of(settings, host.facts).region, "eu-west-1")


def test_a_credential_source_other_than_a_file_is_refused_by_name() raises:
    """A `credential_source` of `environment` is refused, naming the key
    and what to give. Catches: a node that starts and signs with no
    credentials."""
    var file = node_file("tsnode-source", cache="write_through = true\n")
    var host = node_host(file)
    var settings = load_checked(file, host.facts, RunFlags.none()).settings.copy()
    settings.put(String("cold_store.credential_source"), String("environment"))
    var said = String()
    try:
        _ = cold_store_of(settings, host.facts)
    except e:
        said = String(e)
    assert_equal(
        said,
        "cold_store.credential_source: environment is not served by this release of the Mojo tierstore: give"
        " credentials_file",
    )


def test_a_read_cache_says_so_in_its_mode() raises:
    """With `write_through` left out the mode is `read-cache`. Catches: a
    start line that says write-through for every node."""
    var file = node_file("tsnode-mode")
    var host = node_host(file)
    var settings = load_checked(file, host.facts, RunFlags.none()).settings.copy()
    assert_equal(mode_of(settings), "read-cache")


def test_the_provider_answers_under_the_mount_point_with_the_sources_of_the_file() raises:
    """The provider's settings are the fs interface's mount point and
    `trees.max_sources`. Catches: a provider that answers directories under
    another path than the mount's."""
    var file = node_file("tsnode-provider", cache="write_through = true\n")
    var host = node_host(file)
    var settings = load_checked(file, host.facts, RunFlags.none()).settings.copy()
    settings.put(String("fs.mountpoint"), String("/run/somewhere"))
    var provider = provider_settings_of(settings)
    assert_equal(provider.mountpoint, "/run/somewhere")
    assert_equal(provider.max_sources, 16384)
    assert_true(has_mount(settings))


def test_the_manager_address_is_none_a_path_or_an_abstract_name() raises:
    """An empty `NOTIFY_SOCKET` is no manager, one with `@` an abstract
    name without it, any other a path. Catches: a send to a path named
    `@...`, or a send where there is no manager."""
    assert_false(Bool(manager_address(String(""))))
    assert_true(manager_address(String("@sd/notify")).value() == UnixAddress.abstract_name(String("sd/notify")))
    assert_true(manager_address(String("/run/sd.sock")).value() == UnixAddress.path(String("/run/sd.sock")))


def test_ready_is_one_datagram_to_the_managers_socket() raises:
    """With a socket bound where `NOTIFY_SOCKET` says, `notify_ready` sends
    the one datagram `READY=1` and no warning; with none bound there, it
    sends nothing and gives the warning, and nothing at all with no
    manager. Catches: a start that never tells systemd it is ready, or one
    that stops when it cannot."""
    var file = node_file("tsnode-notify")
    var socket = String(file[byte = 0 : file.rfind("/").or_else(-1)], "/notify.sock")
    var fd = unix_datagram_bind(UnixAddress.path(socket))
    assert_false(Bool(notify_ready(socket)))
    var buffer = List[UInt8](length=64, fill=0)
    var count = recv_frame(fd.raw(), Span(buffer)).byte_count
    assert_equal(String(from_utf8=Span(buffer)[0:count]), READY)
    _ = fd^
    var missing = String(file[byte = 0 : file.rfind("/").or_else(-1)], "/none.sock")
    var warned = notify_ready(missing)
    assert_true(Bool(warned))
    assert_true(warned.value().startswith("tierstore: cannot tell the service manager it is ready: "), warned.value())
    assert_false(Bool(notify_ready(String(""))))


def main() raises:
    test_the_start_line_is_the_rust_releases()
    test_the_parts_read_the_keys_of_their_node_file()
    test_a_region_given_is_the_one_signed_for()
    test_a_credential_source_other_than_a_file_is_refused_by_name()
    test_a_read_cache_says_so_in_its_mode()
    test_the_provider_answers_under_the_mount_point_with_the_sources_of_the_file()
    test_the_manager_address_is_none_a_path_or_an_abstract_name()
    test_ready_is_one_datagram_to_the_managers_socket()
