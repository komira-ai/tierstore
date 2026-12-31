# =============================================================================
# test_metricz.mojo: the metric families of `/metricz` (docs/design/
# mojo-tierstore.md, step T16 of section 6.2).
#
# The Rust release holds crates/tierstore/docs/metrics.md to what its
# `/metricz` renders (server/metrics_page_tests.rs): every series name the
# page names, in any section, is a family of the `/metricz` of a node with
# every source, and every family it renders is named by the page. The same
# rule holds here, with two differences that are this release's own:
#
# - the families of the parts this release does not serve (section 1.1: the
#   hot and cold tiers of a storage node, with the requests of their stores,
#   and the OCI front) are not rendered; `NOT_SERVED` names each, and each
#   must stay on the page;
# - a histogram is one family, under the name of its `# TYPE` line: a name
#   of the page that is a histogram's `_bucket`, `_sum` or `_count` is that
#   histogram (the Rust test needs a series of each histogram for them).
#
# The page is staged at its path in the repository by BUCK's `test_data`.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_config import RunFlags
from tierstore_service import BuildInfo, Metricz, MetriczBlocks, config_sha256, start_service
from tierstore_service.testing import HeldJob, RequestTask, node_file, node_host

comptime PAGE = "crates/tierstore/docs/metrics.md"

comptime NOT_SERVED = (
    # The hot and cold tiers of a storage node (the proxy), and the requests of its stores.
    "tierstore_bytes_read_total tierstore_bytes_served_total tierstore_hits_total tierstore_misses_total"
    " tierstore_promoted_bytes_total tierstore_promotions_skipped_total tierstore_promotions_total"
    " tierstore_read_errors_total tierstore_reads_total tierstore_store_request_seconds"
    " tierstore_store_request_seconds_bucket tierstore_store_request_seconds_count tierstore_store_request_seconds_sum"
    # The OCI front.
    " tierstore_oci_bytes_served_total tierstore_oci_digest_mismatches_total tierstore_oci_drain_late_requests_total"
    " tierstore_oci_front_info tierstore_oci_requests_total tierstore_oci_tag_recheck_failures_total"
    " tierstore_oci_upload_chunks_most tierstore_oci_upload_chunks_refused_total"
)
"""The families of the page from the parts this release does not serve, with
the `_bucket`, `_count` and `_sum` names the page gives of its histogram
(which no rendered histogram folds)."""

comptime SHA_OF_SERVER_LINE = "0280a291e08088521c5132793496c4ebaffabd2237bd0b7eb1cd689525e30d16"
"""The SHA-256 of the bytes `[server]` and a newline (`sha256sum`)."""
comptime SHA_OF_NOTHING = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
"""The SHA-256 of no bytes."""


def _build() -> BuildInfo:
    return BuildInfo(String("1.2.3"), String("0123456789ab"))


def _page(blocks: MetriczBlocks, slot: Optional[UInt64] = None) raises -> Metricz:
    return Metricz(blocks, _build(), slot, String(SHA_OF_SERVER_LINE))


def _read(path: String) raises -> String:
    with open(path, "r") as f:
        return f.read()


def _is_name_byte(c: UInt8) -> Bool:
    var letter = c >= UInt8(ord("a")) and c <= UInt8(ord("z"))
    var digit = c >= UInt8(ord("0")) and c <= UInt8(ord("9"))
    return letter or digit or c == UInt8(ord("_"))


def _metrics_in(text: String) -> List[String]:
    """Every word of `text` that starts `tierstore_` and goes on in lower case
    letters, digits and `_`, and is longer than the prefix, as the Rust
    test's `metrics_in` finds them; a word that ends in `_` is a prefix
    (`tierstore_cache_`), not a name, and is left out."""
    var out = List[String]()
    var b = text.as_bytes()
    var at = 0
    while True:
        var start = text.find("tierstore_", at).or_else(-1)
        if start < 0:
            break
        var end = start
        while end < len(b) and _is_name_byte(b[end]):
            end += 1
        var word = String(text[byte=start:end])
        if word.byte_length() > String("tierstore_").byte_length() and not word.endswith("_"):
            out.append(word)
        at = max(end, start + 1)
    return out^


def _families(metricz: String) -> List[String]:
    """The families of a `/metricz` text: the name of each `# TYPE` line, and
    of each sample, a histogram's `_bucket`, `_sum` and `_count` folded into
    its name. Sorted, each once."""
    var histograms = List[String]()
    var found = List[String]()
    for line in metricz.split("\n"):
        var text = String(line)
        if text.startswith("# TYPE "):
            var parts = text.split(" ")
            found.append(String(parts[2]))
            if String(parts[3]) == "histogram":
                histograms.append(String(parts[2]))
        elif text.byte_length() > 0 and not text.startswith("#"):
            var end = text.find("{").or_else(-1)
            if end < 0:
                end = text.find(" ").or_else(-1)
            found.append(String(text[byte=0:end]))
    var folded = List[String]()
    for name in found:
        folded.append(_folded(name, histograms))
    return _sorted_once(folded)


def _folded(name: String, histograms: List[String]) -> String:
    """`name`, or the histogram whose `_bucket`, `_sum` or `_count` it is."""
    for h in histograms:
        for suffix in ["_bucket", "_sum", "_count"]:
            if name == h + suffix:
                return h.copy()
    return name.copy()


def _histograms(metricz: String) -> List[String]:
    var out = List[String]()
    for line in metricz.split("\n"):
        var text = String(line)
        if text.startswith("# TYPE ") and text.endswith(" histogram"):
            out.append(String(text.split(" ")[2]))
    return out^


def _sorted_once(names: List[String]) -> List[String]:
    var out = names.copy()
    sort(out)
    var once = List[String]()
    for name in out:
        if len(once) == 0 or once[len(once) - 1] != name:
            once.append(name.copy())
    return once^


def _not_served() -> List[String]:
    var out = List[String]()
    for name in String(NOT_SERVED).split(" "):
        out.append(String(name))
    return out^


def _without(names: List[String], dropped: List[String]) -> List[String]:
    var out = List[String]()
    for name in names:
        if name not in dropped:
            out.append(name.copy())
    return out^


def _drift(named: List[String], shown: List[String]) -> String:
    """Each name the page names that `/metricz` does not show, and each family
    it shows that the page does not name, one to a line."""
    var out = String()
    for name in named:
        if name not in shown:
            out += String("the page names ", name, ", which /metricz does not show\n")
    for name in shown:
        if name not in named:
            out += String("/metricz shows ", name, ", which the page does not name\n")
    return out^


def _every_block_families() raises -> List[String]:
    return _families(_page(MetriczBlocks.every()).render())


def test_the_families_of_metricz_equal_those_of_the_metrics_page() raises:
    """The page of `/metricz` with every block on names exactly the families
    of the metrics page, less those of `NOT_SERVED`: no name of the page is
    left unrendered, and no family is rendered that the page does not name.
    Catches: a family of the page left out, one rendered under a name the
    page does not give (a typo, an old name), and a histogram rendered as a
    counter (its `_bucket` names would then stand unfolded)."""
    var page = _read(PAGE)
    var text = _page(MetriczBlocks.every()).render()
    var histograms = _histograms(text)
    var folded = List[String]()
    for name in _metrics_in(page):
        folded.append(_folded(name, histograms))
    var named = _without(_sorted_once(folded), _not_served())
    var shown = _families(text)
    assert_equal(_drift(named, shown), "")
    assert_true(len(shown) > 150, String("every family is shown: ", len(shown)))


def test_each_family_the_release_does_not_serve_is_named_by_the_page_and_not_shown() raises:
    """Every name of `NOT_SERVED` is a name of the metrics page and no family
    of `/metricz` with every block on, so the list cannot hide a family the
    page no longer names, nor one this release renders. Catches: a name
    left in the list after the page dropped it, and a family of a part that
    is not served rendered anyway."""
    var named = _sorted_once(_metrics_in(_read(PAGE)))
    var shown = _every_block_families()
    for name in _not_served():
        assert_true(name in named, String(name, " is on the metrics page"))
        assert_false(name in shown, String(name, " is not on /metricz"))


def _rows(page: String) -> List[List[String]]:
    """The cells of each row of the page's tables that names a series:
    `| `name` | kind | labels | ... |`, each cell stripped."""
    var out = List[List[String]]()
    for line in page.split("\n"):
        var text = String(line)
        if not text.startswith("| `tierstore_"):
            continue
        var cells = List[String]()
        for cell in text.split("|"):
            cells.append(String(String(cell).strip()))
        out.append(cells^)
    return out^


def _kind_of(metricz: String, name: String) -> String:
    """The kind the `# TYPE` line of `name` gives, or `<none>`."""
    var head = String("\n# TYPE ", name, " ")
    var at = metricz.find(head).or_else(-1)
    if at < 0:
        return "<none>"
    var rest = String(metricz[byte = at + head.byte_length() :])
    return String(rest[byte = 0 : rest.find("\n").or_else(-1)])


def _samples(metricz: String, name: String) -> List[String]:
    """The label text of each sample line of the counter or gauge `name`
    (`{reason="a"}`, or empty for no labels), sorted."""
    var out = List[String]()
    for line in metricz.split("\n"):
        var text = String(line)
        if text.startswith(name + "{"):
            out.append(String(text[byte = name.byte_length() : text.find("} ").or_else(-1) + 1]))
        elif text.startswith(name + " "):
            out.append(String(""))
    return _sorted_once(out)


def _one_fixed_label(cell: String) -> List[String]:
    """For a labels cell of the form `` `label`: `a`, `b` `` (one label, every
    value given and nothing else), the sample label texts it names, sorted;
    else nothing."""
    var pieces = cell.split("`")
    var n = len(pieces)
    if n < 5 or n % 2 == 0 or String(pieces[0]) != "" or String(pieces[n - 1]) != "" or String(pieces[2]) != ": ":
        return List[String]()
    var out = List[String]()
    for i in range(3, n, 2):
        if i > 3 and String(pieces[i - 1]) != ", ":
            return List[String]()
        out.append(String("{", pieces[1], '="', pieces[i], '"}'))
    return _sorted_once(out)


def _bounds_in(cell: String) -> String:
    """The bounds a labels cell gives after its `le`, up to `+Inf`, as
    `0.001,0.002,...`; empty when it gives none."""
    var at = cell.find("`le`").or_else(-1)
    var end = cell.find("+Inf").or_else(-1)
    if at < 0 or end < 0:
        return ""
    var out = List[String]()
    for token in String(cell[byte=at:end]).replace("`", " ").replace(",", " ").split(" "):
        var word = String(token)
        if word.byte_length() > 0 and (word.as_bytes()[0] >= UInt8(ord("0")) and word.as_bytes()[0] <= UInt8(ord("9"))):
            out.append(word^)
    return String(",").join(out)


def _rendered_bounds(metricz: String, name: String) -> String:
    """The `le` of the first series of the histogram `name`, `+Inf` left out,
    as `0.001,0.002,...`."""
    var out = List[String]()
    var head = String(name, "_bucket{")
    var first = String()
    for line in metricz.split("\n"):
        var text = String(line)
        if not text.startswith(head):
            continue
        var le_at = text.find('le="').or_else(-1)
        var series = String(text[byte=0:le_at])
        if first.byte_length() == 0:
            first = series.copy()
        if series != first:
            break
        var value = String(text[byte = le_at + 4 : text.find('"', le_at + 4).or_else(-1)])
        if value != "+Inf":
            out.append(value^)
    return String(",").join(out)


comptime FS_BOUNDS = "0.001,0.002,0.005,0.01,0.025,0.05,0.1,0.25,0.5,1,2.5,5,10,30,60,300"
"""`BOUNDS_MS` of the Rust release's server/local_cache/attaches.rs, in
seconds: the bounds of every `tierstore_fs_*_seconds` histogram."""
comptime COPY_BOUNDS = "0.005,0.01,0.025,0.05,0.1,0.2,0.5,1,2.5,5,10,30,60,120,300,900"
"""`COPY_BOUNDS_MS` of the Rust release's server/outbox/node/counted.rs, in
seconds."""


def test_each_family_has_the_kind_labels_and_bounds_of_the_page() raises:
    """Against the tables of the metrics page: every family of `/metricz`
    has the kind its row gives; a counter or gauge whose row gives one label
    and all its values shows exactly a series for each value, at zero, and
    one whose row says `none` shows one series with no labels; a histogram
    whose row lists its bounds has those bounds, those the page gives `as
    above` or `as below` have their sibling's, and the mount's and the
    outbox's have the Rust release's `BOUNDS_MS` and `COPY_BOUNDS_MS`.
    Catches: a counter declared a gauge, a label value missing, added or
    misspelt, a label on an unlabelled family, and a bound dropped or
    moved."""
    var page = _read(PAGE)
    var every = _page(MetriczBlocks.every())
    every.observe("tierstore_upstream_connection_held_seconds", ["get"], 0.5)
    every.observe("tierstore_upstream_class_connection_wait_seconds", ["metadata"], 0.5)
    every.observe("tierstore_upstream_request_seconds", ["get", "2xx"], 0.5)
    every.observe("tierstore_prepare_step_seconds", ["turn"], 0.5)
    every.observe("tierstore_fs_tree_attach_seconds", ["ok"], 0.5)
    every.observe("tierstore_fs_request_seconds", ["read"], 0.5)
    every.observe("tierstore_fs_run_attach_seconds", ["ok"], 0.5)
    var text = every.render()
    var shown = _families(text)
    var kinds = 0
    var labelled = 0
    var bounded = 0
    for row in _rows(page):
        var name = String(row[1][byte = 1 : row[1].byte_length() - 1])
        if name not in shown or _kind_of(text, name) == "<none>":
            continue
        assert_equal(_kind_of(text, name), row[2], name)
        kinds += 1
        if row[2] == "histogram":
            var given = _bounds_in(row[3])
            if given.byte_length() > 0:
                assert_equal(_rendered_bounds(text, name), given, name)
                bounded += 1
            continue
        if row[3] == "none":
            assert_equal(String(",").join(_samples(text, name)), "", name)
            labelled += 1
            continue
        var fixed = _one_fixed_label(row[3])
        if len(fixed) > 0:
            assert_equal(String(",").join(_samples(text, name)), String(",").join(fixed), name)
            labelled += 1
    assert_true(kinds > 150, String("kinds checked: ", kinds))
    assert_true(labelled > 80, String("label sets checked: ", labelled))
    assert_equal(bounded, 4)
    var wait = _rendered_bounds(text, "tierstore_upstream_connection_wait_seconds")
    assert_equal(_rendered_bounds(text, "tierstore_upstream_class_connection_wait_seconds"), wait)
    assert_equal(_rendered_bounds(text, "tierstore_upstream_request_seconds"), wait)
    assert_equal(
        _rendered_bounds(text, "tierstore_prepare_step_seconds"), _rendered_bounds(text, "tierstore_prepare_seconds")
    )
    for name in ["tierstore_fs_tree_attach_seconds", "tierstore_fs_request_seconds", "tierstore_fs_run_attach_seconds"]:
        assert_equal(_rendered_bounds(text, String(name)), FS_BOUNDS, String(name))
    assert_equal(_rendered_bounds(text, "tierstore_outbox_copy_seconds"), COPY_BOUNDS)


def _blocks_alone() -> List[MetriczBlocks]:
    """Each block on its own, in the order of `MetriczBlocks`' fields."""
    var out = List[MetriczBlocks]()
    for i in range(11):
        var b = MetriczBlocks.none()
        b.cache = i == 0
        b.upstream = i == 1
        b.provider = i == 2
        b.fs = i == 3
        b.outbox = i == 4
        b.late_requests = i == 5
        b.front_bounds = i == 6
        b.resources = i == 7
        b.handoff = i == 8
        b.blocking = i == 9
        b.heap = i == 10
        out.append(b)
    return out^


def test_each_block_shows_its_own_families_and_together_they_are_every_family() raises:
    """With one block on, the page shows the build and config gauges and that
    block's families, at least one; no two blocks show the same family; the
    blocks together show every family of the page with every block on.
    Catches: a block whose flag is not read (it shows nothing, or always
    shows), a family put in two blocks, and one in no block."""
    var base = _families(_page(MetriczBlocks.none()).render())
    assert_equal(String(", ").join(base), "tierstore_build_info, tierstore_config_info")
    var seen = base.copy()
    for blocks in _blocks_alone():
        var own = _without(_families(_page(blocks).render()), base)
        assert_true(len(own) > 0, "a block shows a family of its own")
        for name in own:
            assert_false(name in seen, String(name, " is shown by one block only"))
            seen.append(name.copy())
    assert_equal(String(", ").join(_sorted_once(seen)), String(", ").join(_every_block_families()))


def test_a_page_with_no_block_is_the_build_and_config_gauges() raises:
    """The page of a process with none of the blocks is the line the Rust
    release writes when it has no source of counters, then the build gauge
    and the config gauge, each a family of one series of value 1. Its
    sample lines are those the Rust release writes, which its update hook
    reads back (`build_of`, `config_of`): `version` and `commit`, then
    `slot` only when `server.slot` is given. Catches: a label out of order
    or given when there is no slot, a digest that is not the one given, and
    a value other than 1."""
    assert_equal(
        _page(MetriczBlocks.none()).render(),
        String(
            "# this server has no proxy, no OCI read front and no local cache\n",
            "# HELP tierstore_build_info Always 1: the version and the commit of the build that answered\n",
            "# TYPE tierstore_build_info gauge\n",
            'tierstore_build_info{version="1.2.3",commit="0123456789ab"} 1\n',
            "# HELP tierstore_config_info Always 1: the SHA-256 of the configuration file the process read at its start\n",
            "# TYPE tierstore_config_info gauge\n",
            'tierstore_config_info{sha256="', SHA_OF_SERVER_LINE, '"} 1\n',
        ),
    )
    var slotted = _page(MetriczBlocks.none(), Optional[UInt64](UInt64(9001))).render()
    assert_true('tierstore_build_info{version="1.2.3",commit="0123456789ab",slot="9001"} 1\n' in slotted)
    var cached = MetriczBlocks.none()
    cached.cache = True
    assert_false("# this server has no" in _page(cached).render())


def test_the_config_digest_is_the_sha256_of_the_bytes_the_start_read() raises:
    """`config_sha256` is the lower-case hex SHA-256 of its text, and a
    started service's is that of the bytes of its node file, which its page
    carries; two files that differ by one byte have different digests.
    Catches: a digest of the path or of the settings rather than the bytes,
    upper-case hex, and one read again after the start."""
    assert_equal(config_sha256("[server]\n"), SHA_OF_SERVER_LINE)
    assert_equal(config_sha256(""), SHA_OF_NOTHING)
    var file = node_file("metricz-digest")
    var service = start_service[RequestTask, HeldJob](file, node_host(file), RunFlags.none())
    var digest = config_sha256(_read(file))
    assert_equal(service.config_sha256(), digest)
    var page = service.metricz(_build(), MetriczBlocks.none()).render()
    assert_true(String('tierstore_config_info{sha256="', digest, '"} 1\n') in page)
    assert_false("slot=" in page)
    var other = node_file("metricz-digest-other", "slot = 9001\n")
    var second = start_service[RequestTask, HeldJob](other, node_host(other), RunFlags.none())
    assert_true(second.config_sha256() != digest)
    var slotted = second.metricz(_build(), MetriczBlocks.none()).render()
    assert_true('commit="0123456789ab",slot="9001"} 1\n' in slotted)
    _ = service^
    _ = second^


def test_the_series_with_fixed_labels_are_shown_at_zero() raises:
    """A counter or gauge whose labels have a fixed set of values shows every
    series at zero before anything is counted (as the Rust release renders
    them), an unlabelled histogram shows its one series at zero, and a
    family with a label of no fixed set (a mount's id) shows its `# HELP`
    and `# TYPE` lines alone. Catches: a series of a fixed set missing until
    it is first counted, and a series made up for an open label."""
    var text = _page(MetriczBlocks.every()).render()
    assert_true("\ntierstore_cache_hits_total 0\n" in text)
    for reason in ["aborted", "changed", "hash_mismatch", "local_io", "short_body", "upstream_error"]:
        assert_true(String('\ntierstore_cache_fill_failures_total{reason="', reason, '"} 0\n') in text, reason)
    assert_true('\ntierstore_request_to_start_seconds_bucket{le="+Inf"} 0\n' in text)
    assert_true("\ntierstore_request_to_start_seconds_count 0\n" in text)
    var at = text.find("# TYPE tierstore_fs_cache_descriptors gauge\n").or_else(-1)
    assert_true(at > 0)
    assert_true(text[byte = at + String("# TYPE tierstore_fs_cache_descriptors gauge\n").byte_length() :].startswith("# HELP "))


def test_a_count_shows_on_the_next_render() raises:
    """A counter counted, a gauge set and a histogram observed through the
    page show in its next render: an open label's series is made at its
    first count, and a histogram's observation lands in the bucket of the
    first bound at or above it. Catches: a count kept off the page, a
    series counted into another family's, and a bucket off by one."""
    var page = _page(MetriczBlocks.every())
    page.inc("tierstore_cache_hits_total", List[String](), 3)
    page.inc("tierstore_cache_fill_failures_total", ["changed"])
    page.set("tierstore_fs_cache_descriptors", ["mount-7"], 12.0)
    page.observe("tierstore_fs_request_seconds", ["read"], 0.002)
    var text = page.render()
    assert_true("\ntierstore_cache_hits_total 3\n" in text)
    assert_true('\ntierstore_cache_fill_failures_total{reason="changed"} 1\n' in text)
    assert_true('\ntierstore_cache_fill_failures_total{reason="aborted"} 0\n' in text)
    assert_true('\ntierstore_fs_cache_descriptors{mount="mount-7"} 12\n' in text)
    assert_true('\ntierstore_fs_request_seconds_bucket{kind="read",le="0.001"} 0\n' in text)
    assert_true('\ntierstore_fs_request_seconds_bucket{kind="read",le="0.002"} 1\n' in text)
    assert_true('\ntierstore_fs_request_seconds_count{kind="read"} 1\n' in text)
    assert_false('tierstore_fs_request_seconds_count{kind="lookup"}' in text)


def _refusal_of_inc(mut page: Metricz, name: String, labels: List[String]) -> String:
    try:
        page.inc(name, labels)
    except e:
        return String(e)
    return String("counted")


def test_a_family_not_on_the_page_or_a_call_of_the_wrong_kind_is_refused_by_name() raises:
    """A count into a family the page does not have (its block is off, or no
    release names it) is refused naming it; a count into a gauge, and one
    with the wrong number of label values, are refused as komira's
    `metrics` refuses them, naming the family; a refused call counts
    nothing. Catches: a count into a family whose block is off, which would
    then show, and a refusal that does not name what was refused."""
    var page = _page(MetriczBlocks.none())
    assert_equal(
        _refusal_of_inc(page, "tierstore_cache_hits_total", List[String]()),
        "tierstore: /metricz has no family tierstore_cache_hits_total",
    )
    var every = _page(MetriczBlocks.every())
    assert_equal(
        _refusal_of_inc(every, "tierstore_no_such_total", List[String]()),
        "tierstore: /metricz has no family tierstore_no_such_total",
    )
    assert_equal(
        _refusal_of_inc(every, "tierstore_cache_bytes", List[String]()),
        "tierstore_cache_bytes is a gauge; inc is for a counter",
    )
    assert_equal(
        _refusal_of_inc(every, "tierstore_cache_fill_failures_total", List[String]()),
        "tierstore_cache_fill_failures_total takes 1 label values, given 0",
    )
    assert_false("tierstore_cache_hits_total" in page.render())
    assert_true('\ntierstore_cache_fill_failures_total{reason="aborted"} 0\n' in every.render())


def main() raises:
    test_the_families_of_metricz_equal_those_of_the_metrics_page()
    test_each_family_the_release_does_not_serve_is_named_by_the_page_and_not_shown()
    test_each_family_has_the_kind_labels_and_bounds_of_the_page()
    test_each_block_shows_its_own_families_and_together_they_are_every_family()
    test_a_page_with_no_block_is_the_build_and_config_gauges()
    test_the_config_digest_is_the_sha256_of_the_bytes_the_start_read()
    test_the_series_with_fixed_labels_are_shown_at_zero()
    test_a_count_shows_on_the_next_render()
    test_a_family_not_on_the_page_or_a_call_of_the_wrong_kind_is_refused_by_name()
