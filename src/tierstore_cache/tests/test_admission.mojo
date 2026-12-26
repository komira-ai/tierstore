# =============================================================================
# test_admission.mojo: `reserve` at job assignment (admission.mojo).
#
# The cases follow the Rust release's admission tests
# (crates/tierstore-evict/tests/admission.rs):
#   jobs_are_admitted_up_to_nine_tenths_of_the_budget_and_no_further,
#   a_needed_set_larger_than_the_budget_is_refused_as_oversize,
#   a_device_that_cannot_hold_the_reserved_bytes_refuses_as_enospc,
#   the_closed_entries_of_the_store_count_as_room_the_device_can_give,
#   a_device_whose_space_cannot_be_read_is_an_error_not_a_refusal,
#   statvfs_reads_the_free_space_of_the_cache_directory,
#   the_limit_is_nine_tenths_of_the_budget_rounded_down_and_does_not_overflow,
#   refusals_and_the_account_say_what_happened (the messages),
#   reserve_asks_the_legacy_cache_for_room_before_refusing,
#   reserve_refuses_when_the_legacy_cache_has_only_objects_in_use,
#   room_that_frees_less_than_is_lacking_is_refused_with_what_it_made,
#   the_room_is_asked_only_before_an_enospc_refusal_and_attached_once (the
#   asked-only-before part),
#   a_device_that_cannot_be_read_after_the_room_is_an_error_not_a_refusal,
#   the_outage_numbers_admit_the_tree_once_the_object_cache_lets_go,
#   a_reservation_over_90_percent_of_cache_reserved_is_refused_with_numbers,
#   reservation_and_account_agree_after_drop,
#   a_whole_tree_reservation_succeeds_when_the_cache_is_85_percent_full_of_data,
#   a_cache_above_its_high_mark_still_admits_a_job,
#   room_that_frees_part_of_what_is_lacking_is_asked_again_until_the_job_fits,
#   a_room_that_frees_in_several_slices_is_asked_until_the_shortfall_is_met,
#   the_second_outage_numbers_admit_the_tree_when_one_pass_frees_too_little.
# Not ported: the metrics, the manager's rows, `charge`, `adopt`,
# `count_refusal`, `share_room` (the device is an argument here), the evictor
# part of the held-only test, and the test in which the room admits another job
# while it runs (a room cannot reach the admission it is an argument of).
# =============================================================================

from std.os import getenv, makedirs
from std.testing import assert_equal, assert_true

from tierstore_cache.admission import (
    ADMIT_PERMILLE,
    Admission,
    CacheDevice,
    Statvfs,
)

comptime MIB: UInt64 = 1 << 20
# A budget of 100 cells: jobs may hold 90.
comptime BUDGET: UInt64 = 100 * MIB


struct _Device(CacheDevice):
    """A device with `free` bytes free, beside which an object cache holds
    `unused` bytes it may let go of; each ask of the room frees what is asked
    of the unused, as far as they go and at most `pass_bytes`, and is noted."""

    var free: UInt64
    var unused: UInt64
    var pass_bytes: UInt64
    var asked: List[UInt64]
    var failing: Bool
    var fail_after_room: Bool

    def __init__(
        out self,
        free: UInt64,
        unused: UInt64 = 0,
        pass_bytes: UInt64 = UInt64.MAX,
        failing: Bool = False,
        fail_after_room: Bool = False,
    ):
        self.free = free
        self.unused = unused
        self.pass_bytes = pass_bytes
        self.asked = List[UInt64]()
        self.failing = failing
        self.fail_after_room = fail_after_room

    def free_bytes(mut self) raises -> UInt64:
        if self.failing:
            raise Error("statvfs failed")
        return self.free

    def make_room(mut self, free: UInt64):
        self.asked.append(free)
        if self.fail_after_room:
            self.failing = True
            return
        var lacking = free - self.free if free > self.free else UInt64(0)
        var freed = min(min(lacking, self.unused), self.pass_bytes)
        self.unused -= freed
        self.free += freed


def _over(limit: UInt64, held: UInt64, needed: UInt64) -> String:
    return String(
        "AdmissionError: budget: cache_reserved: budget ",
        limit,
        ", held ",
        held,
        " (",
        held,
        " in use), needed ",
        needed,
        ": every item that holds it is in use",
    )


def _refusal(mut a: Admission, estimate: UInt64, store_bytes: UInt64, mut device: _Device) -> String:
    """The message of the refusal of a reserve, or `admitted`."""
    try:
        var r = a.reserve(estimate, store_bytes, device)
        _ = r^
    except e:
        return String(e)
    return String("admitted")


def _scratch(name: String) raises -> String:
    var tmp = getenv("TEST_TMPDIR", "")
    assert_true(tmp.byte_length() > 0, "TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(dir, exist_ok=True)
    return dir^


def test_jobs_are_admitted_up_to_nine_tenths_of_the_budget_and_no_further() raises:
    """Reservations of 60 and 30 of a 100 budget are admitted (exactly the
    limit), one byte more is refused with the account's numbers and charges
    nothing, a dropped reservation gives its bytes back, and the account is
    empty once all are dropped."""
    var a = Admission(BUDGET)
    var d = _Device(BUDGET)
    var first = a.reserve(60 * MIB, 0, d)
    assert_equal(first.bytes(), 60 * MIB)
    var second = a.reserve(30 * MIB, 0, d)
    assert_equal(a.held_bytes(), 90 * MIB)
    assert_equal(_refusal(a, 1, 0, d), _over(90 * MIB, 90 * MIB, 1))
    assert_equal(a.held_bytes(), 90 * MIB)
    _ = first^
    assert_equal(a.held_bytes(), 30 * MIB)
    var third = a.reserve(60 * MIB, 0, d)
    _ = second^
    _ = third^
    assert_equal(a.held_bytes(), 0)


def test_a_needed_set_larger_than_the_budget_is_refused_as_oversize() raises:
    """One byte over the budget is oversize with both numbers; the whole
    budget is not oversize but is over the limit (a budget refusal); a job
    needing nothing is always admitted; the oversize refusal reads no
    device (a failing one is not asked)."""
    var a = Admission(BUDGET)
    var d = _Device(BUDGET)
    assert_equal(
        _refusal(a, BUDGET + 1, 0, d),
        "AdmissionError: oversize: 104857601 bytes needed exceed the cache budget of 104857600 bytes",
    )
    assert_equal(_refusal(a, BUDGET, 0, d), _over(90 * MIB, 0, BUDGET))
    var nothing = a.reserve(0, 0, d)
    assert_equal(nothing.bytes(), 0)
    var broken = _Device(0, failing=True)
    assert_equal(
        _refusal(a, BUDGET + 1, 0, broken),
        "AdmissionError: oversize: 104857601 bytes needed exceed the cache budget of 104857600 bytes",
    )
    _ = nothing^


def test_a_device_that_cannot_hold_the_reserved_bytes_refuses_as_enospc() raises:
    """With 10 cells cached and 20 free the device can give 30: 25 and 5 are
    admitted, one more byte is refused naming held 30 and available 30, a
    refusal charges nothing, and a dropped reservation makes room again."""
    var a = Admission(BUDGET)
    var d = _Device(20 * MIB)
    var held = a.reserve(25 * MIB, 10 * MIB, d)
    var ok = a.reserve(5 * MIB, 10 * MIB, d)
    assert_equal(
        _refusal(a, 1, 10 * MIB, d),
        "AdmissionError: enospc: 31457280 bytes held and 1 bytes needed exceed the 31457280 bytes the cache device can give",
    )
    assert_equal(a.held_bytes(), 30 * MIB)
    _ = ok^
    var again = a.reserve(5 * MIB, 10 * MIB, d)
    assert_equal(again.bytes(), 5 * MIB)
    _ = held^
    _ = again^


def test_the_bytes_of_the_store_count_as_room_the_device_can_give() raises:
    """20 free and 50 in the store (open and closed entries) give 70: a
    reservation of 70 is admitted and one byte more is refused with 70 held
    and 70 available."""
    var a = Admission(BUDGET)
    var d = _Device(20 * MIB)
    var held = a.reserve(70 * MIB, 50 * MIB, d)
    assert_equal(
        _refusal(a, 1, 50 * MIB, d),
        "AdmissionError: enospc: 73400320 bytes held and 1 bytes needed exceed the 73400320 bytes the cache device can give",
    )
    _ = held^


def test_a_device_whose_space_cannot_be_read_is_an_error_not_a_refusal() raises:
    """A device that cannot be read gives the read error with its cause, also
    for an estimate over the limit (the device is read first), and holds
    nothing."""
    var a = Admission(BUDGET)
    var d = _Device(0, failing=True)
    assert_equal(
        _refusal(a, MIB, 0, d),
        "AdmissionError: reading the free space of the cache device: statvfs failed",
    )
    assert_equal(
        _refusal(a, 95 * MIB, 0, d),
        "AdmissionError: reading the free space of the cache device: statvfs failed",
    )
    assert_equal(a.held_bytes(), 0)
    assert_equal(len(d.asked), 0)


def test_statvfs_reads_the_free_space_of_the_cache_directory() raises:
    """The free bytes of a real directory are above zero, a missing path
    raises with the errno's name, and `reserve` words that as the device read
    error."""
    var dir = _scratch("admission-statvfs")
    var device = Statvfs(dir)
    assert_true(device.free_bytes() > 0)
    var missing = Statvfs(String(dir, "/missing"))
    var cause = String("")
    try:
        _ = missing.free_bytes()
    except e:
        cause = String(e)
    assert_true("ENOENT" in cause, String("unexpected: ", cause))
    var a = Admission(BUDGET)
    var refusal = String("")
    try:
        var r = a.reserve(MIB, 0, missing)
        _ = r^
    except e:
        refusal = String(e)
    assert_equal(
        refusal,
        String("AdmissionError: reading the free space of the cache device: ", cause),
    )
    missing.make_room(0)


def test_the_limit_is_nine_tenths_of_the_budget_rounded_down_and_does_not_overflow() raises:
    """The limit is 900 permille rounded down (1000 gives 900, 999 gives 899,
    UInt64.MAX gives its nine tenths with no overflow); the limit is admitted,
    one byte more is a budget refusal, and one over it again after the drop."""
    assert_equal(ADMIT_PERMILLE, 900)
    var top = UInt64.MAX
    var cases = List[Tuple[UInt64, UInt64]]()
    cases.append((UInt64(1000), UInt64(900)))
    cases.append((UInt64(999), UInt64(899)))
    cases.append((top, (top // 10) * 9 + (top % 10) * 9 // 10))
    for pair in cases:
        var budget = pair[0]
        var limit = pair[1]
        var a = Admission(budget)
        assert_equal(a.limit(), limit)
        assert_equal(a.budget_bytes(), budget)
        var d = _Device(top)
        var fits = a.reserve(limit, 0, d)
        assert_equal(_refusal(a, 1, 0, d), _over(limit, limit, 1))
        _ = fits^
        assert_equal(_refusal(a, limit + 1, 0, d), _over(limit, 0, limit + 1))


def test_the_messages_name_the_numbers() raises:
    """The oversize and enospc messages word the numbers as the Rust release
    does."""
    var a = Admission(6)
    var d = _Device(0)
    assert_equal(
        _refusal(a, 7, 0, d),
        "AdmissionError: oversize: 7 bytes needed exceed the cache budget of 6 bytes",
    )
    var b = Admission(BUDGET)
    var held = b.reserve(2, 2, d)
    assert_equal(
        _refusal(b, 1, 2, d),
        "AdmissionError: enospc: 2 bytes held and 1 bytes needed exceed the 2 bytes the cache device can give",
    )
    _ = held^


def test_a_reservation_over_90_percent_is_refused_with_numbers() raises:
    """With 60 held, 31 more are refused with the limit 94371840, held
    62914560 and needed 32505856, word for word."""
    var a = Admission(BUDGET)
    var d = _Device(BUDGET)
    var held = a.reserve(60 * MIB, 0, d)
    assert_equal(
        _refusal(a, 31 * MIB, 0, d),
        "AdmissionError: budget: cache_reserved: budget 94371840, held 62914560 (62914560 in use), needed 32505856: every item that holds it is in use",
    )
    _ = held^


def test_budget_is_judged_before_the_device_is_compared() raises:
    """A job over the limit on a device that is also short is refused for the
    budget, not for lack of space, and the room is not asked."""
    var a = Admission(BUDGET)
    var d = _Device(0, unused=BUDGET)
    assert_equal(_refusal(a, 95 * MIB, 0, d), _over(90 * MIB, 0, 95 * MIB))
    assert_equal(len(d.asked), 0)


def test_reservation_and_account_agree_after_drop() raises:
    """The account holds what the live reservations hold: 40 after two, an
    enospc refusal leaves it, dropping each gives its bytes back, and none is
    held after the last."""
    var a = Admission(BUDGET)
    var d = _Device(30 * MIB)
    var first = a.reserve(25 * MIB, 10 * MIB, d)
    var second = a.reserve(15 * MIB, 10 * MIB, d)
    assert_equal(a.held_bytes(), 40 * MIB)
    assert_true(_refusal(a, MIB, 10 * MIB, d).startswith("AdmissionError: enospc: "))
    assert_equal(a.held_bytes(), 40 * MIB)
    _ = first^
    assert_equal(a.held_bytes(), 15 * MIB)
    _ = second^
    assert_equal(a.held_bytes(), 0)


def test_a_whole_tree_reservation_succeeds_when_the_cache_is_85_percent_full() raises:
    """A cache holding 85 of its 100 budget (all of it room the device can
    give) with 15 free still admits a tree of 80: the cache's bytes are not
    added to the bytes reserved."""
    var a = Admission(BUDGET)
    var d = _Device(15 * MIB)
    var tree = a.reserve(80 * MIB, 85 * MIB, d)
    assert_equal(tree.bytes(), 80 * MIB)
    assert_equal(a.held_bytes(), 80 * MIB)
    _ = tree^


def test_a_cache_above_its_high_mark_still_admits_a_job() raises:
    """A cache whose 95 of 100 bytes are in use and nothing free still
    admits a job of 50: admission does not judge the cache's own bytes."""
    var a = Admission(BUDGET)
    var d = _Device(0)
    var job = a.reserve(50 * MIB, 95 * MIB, d)
    assert_equal(a.held_bytes(), job.bytes())
    _ = job^


def test_reserve_asks_for_room_before_refusing() raises:
    """20 free and 15 in the store give 35; with 25 live, a reservation of 30
    is 20 short: the room is asked once, for 40 free, frees 20 of the 60 it may
    let go of, and the 30 are admitted; the first, which fits, asked nothing."""
    var a = Admission(BUDGET)
    var d = _Device(20 * MIB, unused=60 * MIB)
    var running = a.reserve(25 * MIB, 15 * MIB, d)
    assert_equal(len(d.asked), 0)
    var job = a.reserve(30 * MIB, 15 * MIB, d)
    assert_equal(job.bytes(), 30 * MIB)
    assert_equal(a.held_bytes(), 55 * MIB)
    assert_equal(len(d.asked), 1)
    assert_equal(d.asked[0], 40 * MIB)
    assert_equal(d.unused, 40 * MIB)
    assert_equal(d.free, 40 * MIB)
    _ = running^
    _ = job^


def test_reserve_refuses_when_the_room_has_only_what_is_in_use() raises:
    """With nothing the room may let go of, the refusal is enospc with the
    numbers read after the room was asked (held 25, available 35), the room
    was asked once for 40, and nothing is charged."""
    var a = Admission(BUDGET)
    var d = _Device(20 * MIB)
    var running = a.reserve(25 * MIB, 15 * MIB, d)
    assert_equal(
        _refusal(a, 30 * MIB, 15 * MIB, d),
        "AdmissionError: enospc: 26214400 bytes held and 31457280 bytes needed exceed the 36700160 bytes the cache device can give",
    )
    assert_equal(len(d.asked), 1)
    assert_equal(d.asked[0], 40 * MIB)
    assert_equal(d.free, 20 * MIB)
    assert_equal(a.held_bytes(), 25 * MIB)
    _ = running^


def test_room_that_frees_less_than_is_lacking_is_refused_with_what_it_made() raises:
    """With 10 the room can let go of: the refusal names available 45, the
    room is asked twice (the first ask freed something, the second freed
    nothing and was the last), and a later reservation that fits the 45 asks
    nothing."""
    var a = Admission(BUDGET)
    var d = _Device(20 * MIB, unused=10 * MIB)
    var running = a.reserve(25 * MIB, 15 * MIB, d)
    assert_equal(
        _refusal(a, 30 * MIB, 15 * MIB, d),
        "AdmissionError: enospc: 26214400 bytes held and 31457280 bytes needed exceed the 47185920 bytes the cache device can give",
    )
    assert_equal(len(d.asked), 2)
    assert_equal(d.asked[0], 40 * MIB)
    assert_equal(d.asked[1], 40 * MIB)
    assert_equal(d.unused, 0)
    var fits = a.reserve(20 * MIB, 15 * MIB, d)
    assert_equal(len(d.asked), 2)
    _ = running^
    _ = fits^


def test_the_room_is_not_asked_for_a_budget_or_oversize_refusal() raises:
    """The room is asked only before an enospc refusal: not for a reservation
    that fits, not for one over the limit, not for one over the budget."""
    var a = Admission(BUDGET)
    var d = _Device(20 * MIB, unused=60 * MIB)
    var running = a.reserve(25 * MIB, 15 * MIB, d)
    assert_equal(_refusal(a, 70 * MIB, 15 * MIB, d), _over(90 * MIB, 25 * MIB, 70 * MIB))
    assert_true(_refusal(a, BUDGET + 1, 15 * MIB, d).startswith("AdmissionError: oversize: "))
    assert_equal(len(d.asked), 0)
    _ = running^


def test_a_device_that_cannot_be_read_after_the_room_is_an_error_not_a_refusal() raises:
    """A device whose free bytes cannot be read once the room was made gives
    the read error, not an enospc refusal, and charges nothing."""
    var a = Admission(BUDGET)
    var d = _Device(20 * MIB, fail_after_room=True)
    assert_equal(
        _refusal(a, 25 * MIB, 0, d),
        "AdmissionError: reading the free space of the cache device: statvfs failed",
    )
    assert_equal(len(d.asked), 1)
    assert_equal(a.held_bytes(), 0)


def test_the_outage_numbers_admit_the_tree_once_the_room_lets_go() raises:
    """49,959,890,141 held, a tree of 2,830,258,851, free and store giving
    50,056,925,184 and 173 GB of room: the tree is admitted, the room asked once,
    for the free bytes plus the 2,733,223,808 lacking."""
    var free = UInt64(23_300_000_000)
    var store = UInt64(26_756_925_184)
    var held = UInt64(49_959_890_141)
    var estimate = UInt64(2_830_258_851)
    var a = Admission(200_000_000_000)
    var d = _Device(free, unused=173_000_000_000)
    var mounted = a.reserve(held, store, d)
    assert_equal(free + store, 50_056_925_184)
    var tree = a.reserve(estimate, store, d)
    assert_equal(tree.bytes(), estimate)
    var lacking = held + estimate - (free + store)
    assert_equal(lacking, 2_733_223_808)
    assert_equal(len(d.asked), 1)
    assert_equal(d.asked[0], free + lacking)
    assert_equal(d.unused, 173_000_000_000 - lacking)
    assert_equal(a.held_bytes(), 52_790_148_992)
    _ = mounted^
    _ = tree^


def test_room_that_frees_part_of_what_is_lacking_is_asked_again_until_the_job_fits() raises:
    """20 lacking and 8 freed a pass: admitted at the third ask, each ask for
    40, no more let go of than was lacking."""
    var a = Admission(BUDGET)
    var d = _Device(20 * MIB, unused=60 * MIB, pass_bytes=8 * MIB)
    var running = a.reserve(25 * MIB, 15 * MIB, d)
    var job = a.reserve(30 * MIB, 15 * MIB, d)
    assert_equal(job.bytes(), 30 * MIB)
    assert_equal(len(d.asked), 3)
    for ask in d.asked:
        assert_equal(ask, 40 * MIB)
    assert_equal(d.free, 40 * MIB)
    assert_equal(d.unused, 40 * MIB)
    _ = running^
    _ = job^


def test_a_room_that_frees_in_several_slices_is_asked_until_the_shortfall_is_met() raises:
    """1 freed a pass, 20 lacking: admitted at the twentieth ask (no count of
    asks). Then 5 left in the room and a job 10 short: five asks that each free
    1 and a sixth that frees nothing, the last, then enospc with the numbers
    read after, and nothing charged."""
    var a = Admission(BUDGET)
    var d = _Device(20 * MIB, unused=25 * MIB, pass_bytes=MIB)
    var running = a.reserve(25 * MIB, 15 * MIB, d)
    var job = a.reserve(30 * MIB, 15 * MIB, d)
    assert_equal(job.bytes(), 30 * MIB)
    assert_equal(len(d.asked), 20)
    for ask in d.asked:
        assert_equal(ask, 40 * MIB)
    assert_equal(d.free, 40 * MIB)
    assert_equal(d.unused, 5 * MIB)
    assert_equal(
        _refusal(a, 10 * MIB, 15 * MIB, d),
        "AdmissionError: enospc: 57671680 bytes held and 10485760 bytes needed exceed the 62914560 bytes the cache device can give",
    )
    assert_equal(len(d.asked), 26)
    for i in range(20, 26):
        assert_equal(d.asked[i], 50 * MIB)
    assert_equal(d.unused, 0)
    assert_equal(a.held_bytes(), 55 * MIB)
    _ = running^
    _ = job^


def test_the_second_outage_numbers_admit_the_tree_when_one_pass_frees_too_little() raises:
    """55,363,149,251 held, a tree of 1,195,154,334, the device giving
    56,219,652,096, and a room whose pass frees only 200,000,000 of the
    338,651,489 lacking: the tree is admitted at the second ask."""
    var free = UInt64(28_000_000_000)
    var store = UInt64(28_219_652_096)
    var held = UInt64(55_363_149_251)
    var estimate = UInt64(1_195_154_334)
    var a = Admission(200_000_000_000)
    var d = _Device(free, unused=165_424_571_946, pass_bytes=200_000_000)
    var mounted = a.reserve(held, store, d)
    assert_equal(free + store, 56_219_652_096)
    var tree = a.reserve(estimate, store, d)
    assert_equal(tree.bytes(), estimate)
    var lacking = held + estimate - (free + store)
    assert_equal(lacking, 338_651_489)
    assert_equal(len(d.asked), 2)
    assert_equal(d.asked[0], free + lacking)
    assert_equal(d.asked[1], free + lacking)
    assert_equal(d.unused, 165_424_571_946 - lacking)
    _ = mounted^
    _ = tree^


def main() raises:
    test_jobs_are_admitted_up_to_nine_tenths_of_the_budget_and_no_further()
    test_a_needed_set_larger_than_the_budget_is_refused_as_oversize()
    test_a_device_that_cannot_hold_the_reserved_bytes_refuses_as_enospc()
    test_the_bytes_of_the_store_count_as_room_the_device_can_give()
    test_a_device_whose_space_cannot_be_read_is_an_error_not_a_refusal()
    test_statvfs_reads_the_free_space_of_the_cache_directory()
    test_the_limit_is_nine_tenths_of_the_budget_rounded_down_and_does_not_overflow()
    test_the_messages_name_the_numbers()
    test_a_reservation_over_90_percent_is_refused_with_numbers()
    test_budget_is_judged_before_the_device_is_compared()
    test_reservation_and_account_agree_after_drop()
    test_a_whole_tree_reservation_succeeds_when_the_cache_is_85_percent_full()
    test_a_cache_above_its_high_mark_still_admits_a_job()
    test_reserve_asks_for_room_before_refusing()
    test_reserve_refuses_when_the_room_has_only_what_is_in_use()
    test_room_that_frees_less_than_is_lacking_is_refused_with_what_it_made()
    test_the_room_is_not_asked_for_a_budget_or_oversize_refusal()
    test_a_device_that_cannot_be_read_after_the_room_is_an_error_not_a_refusal()
    test_the_outage_numbers_admit_the_tree_once_the_room_lets_go()
    test_room_that_frees_part_of_what_is_lacking_is_asked_again_until_the_job_fits()
    test_a_room_that_frees_in_several_slices_is_asked_until_the_shortfall_is_met()
    test_the_second_outage_numbers_admit_the_tree_when_one_pass_frees_too_little()
    print("test_admission: PASS")
