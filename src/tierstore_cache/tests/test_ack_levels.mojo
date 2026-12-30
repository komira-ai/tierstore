# =============================================================================
# test_ack_levels.mojo: the levels of acknowledgement, the header that asks
# for one, the policy that sets one and the level an answer names. It ports
# the decisions of crates/tierstore/src/server/ack_tests.rs that are about the
# level, the header and the refusals (the HTTP, body and upstream-call parts of
# those tests have no counterpart: the functions here take the request as
# plain values and call nothing).
#
# Catches: a level above the node's own that is taken; a header that is not
# exactly one level taken; a policy level taken from a shorter prefix; a level
# named on a request the header is not read on.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache.ack_levels import (
    ACK_HEADER,
    AckCache,
    AckLevel,
    AckPolicy,
    AckRefusal,
    AckRequest,
    ack_level_of,
    ack_set_for,
    asked_level,
    is_object_write,
    stamped_level,
)

comptime NOT_A_LEVEL: StaticString = "x-tierstore-ack must be one of page, disk, hot and cold, given once"
comptime NOT_CONFIRMED: StaticString = "x-tierstore-ack: cold is more than this node confirms; its writes are answered at hot"


def _some(level: AckLevel) -> Optional[AckLevel]:
    return Optional[AckLevel](level)


def _none() -> Optional[AckLevel]:
    return None


def _one(value: String) -> List[String]:
    var values = List[String]()
    values.append(value)
    return values^


def _two(first: String, second: String) -> List[String]:
    var values = List[String]()
    values.append(first)
    values.append(second)
    return values^


def _text(level: Optional[AckLevel]) -> String:
    """The name of `level`, or `none`."""
    if level:
        return String(level.value().name())
    return String("none")


def _request(method: String, key: String, values: List[String]) -> AckRequest:
    return AckRequest(method, True, key, String(), values.copy())


def _plain(method: String, key: String) -> AckRequest:
    return _request(method, key, List[String]())


def _asking(method: String, key: String, level: String) -> AckRequest:
    return _request(method, key, _one(level))


def _cache(upstream: AckLevel, policies: List[AckPolicy]) -> Optional[AckCache]:
    return Optional[AckCache](AckCache(upstream, policies.copy()))


def _cache_node(upstream: AckLevel) -> Optional[AckCache]:
    """A cache node's file that writes through and keeps `cas/`: one policy,
    `cas/`, with no level of its own."""
    var policies = List[AckPolicy]()
    policies.append(AckPolicy(String("cas/"), _none()))
    return _cache(upstream, policies)


def _no_cache() -> Optional[AckCache]:
    return None


def _answered(request: AckRequest, cache: Optional[AckCache]) -> String:
    """The level `request` is answered with, as its name or `none`, or the
    text of the refusal."""
    try:
        return _text(ack_level_of(request, cache))
    except e:
        return String(e)


def _refused(request: AckRequest, cache: Optional[AckCache]) -> Optional[AckRefusal]:
    """The refusal of `request`, if it is refused."""
    try:
        _ = ack_level_of(request, cache)
    except e:
        return Optional[AckRefusal](e.copy())
    return None


def _asked_refusal(values: List[String]) -> Optional[AckRefusal]:
    try:
        _ = asked_level(values)
    except e:
        return Optional[AckRefusal](e.copy())
    return None


def _assert_refusal(refusal: Optional[AckRefusal], status: Int, code: String, message: StaticString, what: String) raises:
    """Asserts the status, the error code and the message of `refusal`, as
    the Rust test reads them off the answer."""
    assert_true(Bool(refusal), String(what, ": refused"))
    assert_equal(refusal.value().status, status, String(what, ": status"))
    assert_equal(refusal.value().code, code, String(what, ": code"))
    assert_equal(refusal.value().message, String(message), String(what, ": message"))


def test_the_levels_are_ordered_weakest_first_and_named_as_the_header_spells_them() raises:
    """Asserts page < disk < hot < cold, each level's name, and that a name is
    a level only when it is exactly one of the four.

    Catches: an order that puts two levels the wrong way round (a floor that
    takes a weaker level as stronger), a name that is spelled otherwise than
    the header spells it, a name taken in another case, two levels that
    compare equal."""
    assert_true(AckLevel.PAGE < AckLevel.DISK)
    assert_true(AckLevel.DISK < AckLevel.HOT)
    assert_true(AckLevel.HOT < AckLevel.COLD)
    assert_true(AckLevel.COLD > AckLevel.PAGE)
    assert_true(AckLevel.HOT >= AckLevel.HOT)
    assert_true(AckLevel.HOT <= AckLevel.HOT)
    assert_true(AckLevel.HOT == AckLevel.HOT)
    assert_true(AckLevel.HOT != AckLevel.COLD)
    assert_false(AckLevel.DISK >= AckLevel.HOT)
    assert_equal(String(AckLevel.PAGE), "page")
    assert_equal(String(AckLevel.DISK), "disk")
    assert_equal(String(AckLevel.HOT), "hot")
    assert_equal(String(AckLevel.COLD), "cold")
    assert_equal(String(ACK_HEADER), "x-tierstore-ack")
    for name in ["page", "disk", "hot", "cold"]:
        var level = AckLevel.named(String(name))
        assert_true(Bool(level), String(name))
        assert_equal(String(level.value().name()), String(name))
    for name in ["", "Page", "HOT", " hot", "hot ", "warm", "none"]:
        assert_false(Bool(AckLevel.named(String(name))), String(name))
    # The four constants are the only levels: each has its own name, and a
    # level compares equal to itself alone.
    var levels = [AckLevel.PAGE, AckLevel.DISK, AckLevel.HOT, AckLevel.COLD]
    for i in range(len(levels)):
        for j in range(len(levels)):
            assert_equal(levels[i] == levels[j], i == j, String(i, " ", j))
            assert_equal(levels[i] < levels[j], i < j, String(i, " ", j))


def test_the_header_names_no_level_one_level_or_is_refused() raises:
    """Asserts that no value is no level, one value naming a level is that
    level, and anything else is the 400 refusal.

    Catches: a missing header refused, a level read from the first of two
    values, an empty value read as no level."""
    assert_false(Bool(asked_level(List[String]())))
    for name in ["page", "disk", "hot", "cold"]:
        var asked = asked_level(_one(String(name)))
        assert_equal(_text(asked), String(name))
    _assert_refusal(_asked_refusal(_one(String(""))), 400, "InvalidArgument", NOT_A_LEVEL, "empty")
    _assert_refusal(_asked_refusal(_two(String("hot"), String("cold"))), 400, "InvalidArgument", NOT_A_LEVEL, "two")


def test_a_cold_request_the_node_cannot_confirm_is_501_before_the_body() raises:
    """Asserts that `cold` on a node whose writes reach `hot` is refused 501
    `NotImplemented` naming both levels, on a put and on a delete, and that a
    node without a local cache refuses it too. The decision is a function of
    the request's method, key and header only; the Rust test's checks that
    the body is not read and the upstream not called belong to the HTTP front
    and are not asserted here.

    Catches: a level above the node's own taken; a message that names one
    level only; a delete let through."""
    for method in ["PUT", "DELETE"]:
        var cache_refusal = _refused(_asking(String(method), "cas/a", "cold"), _cache_node(AckLevel.HOT))
        _assert_refusal(cache_refusal, 501, "NotImplemented", NOT_CONFIRMED, String(method, " cache"))
        var storage_refusal = _refused(_asking(String(method), "k", "cold"), _no_cache())
        _assert_refusal(storage_refusal, 501, "NotImplemented", NOT_CONFIRMED, String(method, " storage"))
    assert_equal(
        _answered(_asking("PUT", "cas/a", "cold"), _cache_node(AckLevel.HOT)),
        String("AckError: ", NOT_CONFIRMED),
    )


def test_an_unknown_level_is_400() raises:
    """Asserts that a header that is not one of the four levels, in any case
    or spacing, with a byte that is not ASCII, empty, or given twice (even
    twice the same level), is refused 400 `InvalidArgument`, on a put and on a
    delete.

    Catches: a value matched without its case or spacing, a value with a byte
    beyond ASCII read as a level, a repeated header read as one, a refusal
    that differs between a put and a delete."""
    var cache = _cache_node(AckLevel.HOT)
    for value in ["warm", "HOT", "Hot", " hot", "hot,cold", "", "none"]:
        for method in ["PUT", "DELETE"]:
            var refusal = _refused(_asking(String(method), "cas/a", String(value)), cache)
            _assert_refusal(refusal, 400, "InvalidArgument", NOT_A_LEVEL, String(method, " ", value))
    var raw = String("h", chr(255), "ot")
    _assert_refusal(_refused(_asking("PUT", "cas/a", raw), cache), 400, "InvalidArgument", NOT_A_LEVEL, "raw")
    var twice = _request("PUT", "cas/a", _two(String("hot"), String("hot")))
    _assert_refusal(_refused(twice, cache), 400, "InvalidArgument", NOT_A_LEVEL, "twice")
    assert_equal(_answered(twice, cache), String("AckError: ", NOT_A_LEVEL))


def test_a_put_with_no_level_is_exactly_todays_put() raises:
    """Asserts that a put and a delete that ask for no level name no level,
    both under a policy that sets none and on a key no policy holds: on a node
    with a cache and on one without.

    Catches: a level named on a write that asked for none and falls under no
    policy level."""
    for method in ["PUT", "DELETE"]:
        assert_equal(_answered(_plain(String(method), "cas/a"), _cache_node(AckLevel.HOT)), "none")
        assert_equal(_answered(_plain(String(method), "other/a"), _cache_node(AckLevel.HOT)), "none")
        assert_equal(_answered(_plain(String(method), "cas/a"), _no_cache()), "none")


def test_a_cold_put_through_an_upstream_that_is_the_final_store_is_answered_cold() raises:
    """Asserts that on a cache node whose upstream is the final store, a
    `cold` header is taken and answered `cold`, and so is every weaker one, on
    a put and on a delete; and that a policy with `ack = "cold"` names `cold`
    for a write that asks nothing.

    Catches: the node's own level ignored (a weaker level answered as the
    level asked), a policy level not named."""
    var policies = List[AckPolicy]()
    policies.append(AckPolicy(String("cas/"), _none()))
    policies.append(AckPolicy(String("tables/"), _some(AckLevel.COLD)))
    var cache = _cache(AckLevel.COLD, policies)
    assert_equal(_answered(_asking("PUT", "cas/a", "cold"), cache), "cold")
    assert_equal(_answered(_asking("PUT", "cas/b", "hot"), cache), "cold")
    assert_equal(_answered(_asking("PUT", "cas/c", "page"), cache), "cold")
    assert_equal(_answered(_plain("PUT", "tables/t"), cache), "cold")
    assert_equal(_answered(_asking("DELETE", "cas/a", "cold"), cache), "cold")


def test_a_policy_level_is_named_by_the_longest_prefix_and_reads_ignore_the_header() raises:
    """Asserts that the level of a policy is named for a write that asks
    nothing where the longest prefix that holds its key sets one (the empty
    prefix holds every key no other policy holds), and not where the longest
    prefix sets none; and that a read with the header, valid or not, is neither
    refused nor named a level.

    Catches: the shortest or the first matching prefix deciding; a read
    refused for a bad header; a read named a level."""
    var policies = List[AckPolicy]()
    policies.append(AckPolicy(String("cas/"), _none()))
    policies.append(AckPolicy(String(""), _some(AckLevel.HOT)))
    var cache = _cache(AckLevel.HOT, policies)
    assert_equal(_answered(_plain("PUT", "other/a"), cache), "hot")
    assert_equal(_answered(_plain("PUT", "cas/a"), cache), "none")
    assert_equal(_answered(_plain("DELETE", "other/a"), cache), "hot")
    for method in ["GET", "HEAD"]:
        assert_equal(_answered(_asking(String(method), "cas/a", "cold"), cache), "none")
        assert_equal(_answered(_asking(String(method), "cas/a", "warm"), cache), "none")
    assert_equal(_answered(_asking("POST", "cas/a", "warm"), cache), "none")


def test_a_node_without_a_cache_answers_at_hot() raises:
    """Asserts that a node with no local cache answers a put and a delete that
    ask for `page`, `disk` or `hot` at `hot`, and a write that asks nothing
    with no level, and that a request for a target that is not an object names
    none.

    Catches: a storage node answering at the level asked; a bucket request
    read for the header."""
    for level in ["page", "disk", "hot"]:
        assert_equal(_answered(_asking("PUT", "a", String(level)), _no_cache()), "hot")
    assert_equal(_answered(_plain("PUT", "d"), _no_cache()), "none")
    assert_equal(_answered(_asking("DELETE", "a", "disk"), _no_cache()), "hot")
    var bucket = AckRequest(String("PUT"), False, String(), String(), _one(String("warm")))
    assert_equal(_answered(bucket, _no_cache()), "none")


def test_the_longest_prefix_decides_and_the_last_of_equal_prefixes() raises:
    """Asserts `ack_set_for`: none with no policy, none where no prefix holds
    the key, the level of the longest holding prefix, none where that prefix
    sets none, and the last of two policies of the same prefix.

    Catches: a shorter prefix deciding after a longer one set none, a policy
    that does not hold the key consulted, the first of equal prefixes winning."""
    assert_false(Bool(ack_set_for(List[AckPolicy](), "a/b")))
    var policies = List[AckPolicy]()
    policies.append(AckPolicy(String("a/"), _some(AckLevel.PAGE)))
    policies.append(AckPolicy(String("a/b/"), _none()))
    policies.append(AckPolicy(String("c/"), _some(AckLevel.DISK)))
    assert_equal(_text(ack_set_for(policies, "a/x")), "page")
    assert_equal(_text(ack_set_for(policies, "a/b/x")), "none")
    assert_equal(_text(ack_set_for(policies, "c/x")), "disk")
    assert_equal(_text(ack_set_for(policies, "z/x")), "none")
    policies.append(AckPolicy(String("c/"), _some(AckLevel.COLD)))
    assert_equal(_text(ack_set_for(policies, "c/x")), "cold")


def _query_request(method: String, query: String, is_object: Bool) -> AckRequest:
    return AckRequest(method, is_object, String("k"), query, List[String]())


def test_only_the_whole_write_of_an_object_is_an_answer_to_count() raises:
    """Asserts which requests are the whole write of an object: a `PUT` or
    `DELETE` of an object, with or without a query that is no part of a
    multipart upload; and not a part of an upload, the abort of one, its start,
    a read, a post, or a request of the bucket.

    Catches: a part of an upload counted as a write of the key; a multipart
    query name found only as a whole query, or only after an `=`; a read
    counted."""
    assert_true(is_object_write(_query_request("PUT", "", True)))
    assert_true(is_object_write(_query_request("DELETE", "", True)))
    assert_true(is_object_write(_query_request("PUT", "x-id=PutObject", True)))
    assert_false(is_object_write(_query_request("PUT", "partNumber=1&uploadId=u", True)))
    assert_false(is_object_write(_query_request("DELETE", "uploadId=u", True)))
    assert_false(is_object_write(_query_request("PUT", "uploads", True)))
    assert_false(is_object_write(_query_request("PUT", "x-id=a&uploads", True)))
    assert_false(is_object_write(_query_request("PUT", "x=1&partNumber", True)))
    assert_true(is_object_write(_query_request("PUT", "x-id=uploads&y=partNumber", True)))
    assert_false(is_object_write(_query_request("GET", "", True)))
    assert_false(is_object_write(_query_request("POST", "", True)))
    assert_false(is_object_write(_query_request("PUT", "", False)))


def test_an_answer_that_names_a_level_keeps_it() raises:
    """Asserts `stamped_level`: an answer that names a level keeps its own, one
    that names none is stamped with the level of the request, and with neither
    it names none.

    Catches: a write that went behind and named `disk` stamped over with the
    node's level."""
    assert_equal(_text(stamped_level(_some(AckLevel.DISK), _some(AckLevel.HOT))), "disk")
    assert_equal(_text(stamped_level(_none(), _some(AckLevel.HOT))), "hot")
    assert_equal(_text(stamped_level(_some(AckLevel.PAGE), _none())), "page")
    assert_equal(_text(stamped_level(_none(), _none())), "none")


def test_a_refusal_writes_its_message_after_the_error_prefix() raises:
    """Asserts that a refusal writes `AckError: ` and its message, and that
    two refusals are equal only when status, code and message all are.

    Catches: a message written without the prefix of the unit's errors; an
    equality that ignores a field."""
    var level = AckRefusal.not_a_level()
    assert_equal(String(level), String("AckError: ", NOT_A_LEVEL))
    var confirmed = AckRefusal.not_confirmed(AckLevel.DISK, AckLevel.PAGE)
    assert_equal(
        String(confirmed),
        "AckError: x-tierstore-ack: disk is more than this node confirms; its writes are answered at page",
    )
    assert_true(level == AckRefusal.not_a_level())
    assert_true(level != confirmed)
    assert_false(AckRefusal(400, String("InvalidArgument"), String("other")) == level)
    assert_false(AckRefusal(400, String("Other"), String(NOT_A_LEVEL)) == level)
    assert_false(AckRefusal(500, String("InvalidArgument"), String(NOT_A_LEVEL)) == level)


def main() raises:
    test_the_levels_are_ordered_weakest_first_and_named_as_the_header_spells_them()
    test_the_header_names_no_level_one_level_or_is_refused()
    test_a_cold_request_the_node_cannot_confirm_is_501_before_the_body()
    test_an_unknown_level_is_400()
    test_a_put_with_no_level_is_exactly_todays_put()
    test_a_cold_put_through_an_upstream_that_is_the_final_store_is_answered_cold()
    test_a_policy_level_is_named_by_the_longest_prefix_and_reads_ignore_the_header()
    test_a_node_without_a_cache_answers_at_hot()
    test_the_longest_prefix_decides_and_the_last_of_equal_prefixes()
    test_only_the_whole_write_of_an_object_is_an_answer_to_count()
    test_an_answer_that_names_a_level_keeps_it()
    test_a_refusal_writes_its_message_after_the_error_prefix()
    print("test_ack_levels: PASS")
