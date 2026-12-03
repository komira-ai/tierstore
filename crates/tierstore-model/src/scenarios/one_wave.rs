//! The one-wave put of `docs/design/hot-tier-at-store-speed.md` (section 4.4): its scenarios under
//! the configuration `newput`, the late landings of a crashed request's write (as `ghost/*`), and
//! one wrong variant per switch of [`NEWPUT`] but `one_wave` (the put itself), with that switch
//! off.

use super::*;
use crate::marks::{Body, Cfg, GhostKind, Init, Op};
use Body::{Replay, Stream};
use Expect::{Fail, Pass};

fn push(
    v: &mut Vec<Scenario>,
    id: &'static str,
    claims: &'static str,
    desc: &'static str,
    cfg: Cfg,
    expect: Expect,
    heavy: bool,
) {
    let liveness = cfg.copier;
    v.push(Scenario {
        id,
        claims,
        desc,
        sys: Sys::Marks(cfg),
        expect,
        heavy,
        liveness,
    });
}

pub(super) fn one_wave(v: &mut Vec<Scenario>) {
    let mut add = |id: &'static str,
                   claims: &'static str,
                   desc: &'static str,
                   cfg: Cfg,
                   expect: Expect,
                   heavy: bool| { push(v, id, claims, desc, cfg, expect, heavy) };
    let nw = |init: Init, p0: &[Op], p1: &[Op]| newput(base(init, p0, p1));
    let evicting = |c: Cfg| with(c, |c| c.evictions = 1);
    let puts = [Op::Put(Replay), Op::Get];
    let puts2 = [Op::Put(Stream), Op::Get];
    add(
        "one-wave/puts-get-both",
        "A1 A2 A7",
        "two one-wave plain puts and a reader of a key both tiers hold",
        nw(Init::Both, &puts, &puts2),
        Pass,
        false,
    );
    add(
        "one-wave/puts-get-lagging",
        "A1 A2 A7",
        "the same with hot ahead of cold",
        nw(Init::Lagging, &puts, &puts2),
        Pass,
        false,
    );
    let race = [Op::Put(Replay), Op::Get];
    let race2 = [Op::Put(Stream), Op::List];
    add(
        "one-wave/overwrite-race-both",
        "A1 A7 A8",
        "two one-wave overwrites of a copied key racing the copier and one eviction",
        evicting(nw(Init::Both, &race, &race2)),
        Pass,
        false,
    );
    add(
        "one-wave/overwrite-race-lagging",
        "A1 A7 A8",
        "the same with hot ahead of cold",
        evicting(nw(Init::Lagging, &race, &race2)),
        Pass,
        false,
    );
    add(
        "one-wave/overwrite-race-crash",
        "A4 A7 A18",
        "the same as overwrite-race-both with a crash of a proxy or the leader at every step",
        crashy(evicting(nw(Init::Both, &race, &race2)), None),
        Pass,
        false,
    );
    let del = [Op::Delete, Op::Get];
    add(
        "one-wave/put-delete-both",
        "A1 A2",
        "a one-wave plain put racing a client delete of a copied key",
        nw(Init::Both, &puts, &del),
        Pass,
        false,
    );
    add(
        "one-wave/put-delete-empty",
        "A1 A2",
        "the same for an absent key",
        nw(Init::Empty, &puts, &del),
        Pass,
        false,
    );
    add(
        "one-wave/put-delete-cold-only",
        "A1 A2",
        "the same for an evicted key, whose hot tier holds a stub",
        nw(Init::ColdOnly, &puts, &del),
        Pass,
        false,
    );
    let co = [Op::PutCo(Replay), Op::Get];
    add(
        "one-wave/put-vs-create-only-empty",
        "A1 A5",
        "a one-wave plain put racing a one-wave create-only put of an absent key",
        nw(Init::Empty, &[Op::Put(Replay)], &co),
        Pass,
        false,
    );
    add(
        "one-wave/put-vs-create-only-both",
        "A1 A5",
        "the same for a copied key",
        nw(Init::Both, &[Op::Put(Replay)], &co),
        Pass,
        false,
    );
    let co2 = [Op::PutCo(Stream), Op::Get];
    add(
        "one-wave/create-only-race",
        "A5",
        "two one-wave create-only puts of an absent key: exactly one is 200",
        nw(Init::Empty, &co, &co2),
        Pass,
        false,
    );
    add(
        "one-wave/create-only-race-crash",
        "A4 A5 A7",
        "the same with a crash of a proxy or the leader at every step",
        crashy(nw(Init::Empty, &co, &co2), None),
        Pass,
        false,
    );
    add(
        "one-wave/create-only-cold-only",
        "A5",
        "a one-wave create-only put of an evicted key against a reader: its stub refuses it",
        nw(Init::ColdOnly, &[Op::PutCo(Replay)], &[Op::Get]),
        Pass,
        false,
    );
    add(
        "one-wave/create-only-vs-evict-both",
        "A5 A16",
        "a one-wave create-only put racing the eviction that writes the stub, key copied",
        evicting(nw(Init::Both, &[Op::PutCo(Replay)], &[Op::Get])),
        Pass,
        false,
    );
    add(
        "one-wave/create-only-vs-evict-lagging",
        "A5 A16",
        "the same with hot ahead of cold",
        evicting(nw(Init::Lagging, &[Op::PutCo(Replay)], &[Op::Get])),
        Pass,
        false,
    );
    let reads = [Op::Get, Op::List];
    add(
        "one-wave/create-only-deleted-cold",
        "A2 A5 A12",
        "a one-wave create-only put over a gone marker whose cold copy is not yet removed",
        nw(Init::DeletedCold, &[Op::PutCo(Replay)], &reads),
        Pass,
        false,
    );
    add(
        "one-wave/put-deleted-cold",
        "A2 A12",
        "a one-wave plain put over the same",
        nw(Init::DeletedCold, &[Op::Put(Replay)], &reads),
        Pass,
        false,
    );
    add(
        "one-wave/copy-back-vs-put",
        "A1 A17",
        "a one-wave plain put racing the copy-back that replaces a stub",
        nw(Init::ColdOnly, &[Op::Get, Op::Get], &puts),
        Pass,
        false,
    );
    add(
        "heavy/one-wave-mix",
        "A1 A2 A5 A7 A8 A16 A17",
        "plain and create-only puts, a delete and reads against the copier, an eviction and the copy-back",
        evicting(nw(
            Init::Both,
            &[Op::Put(Replay), Op::PutCo(Replay), Op::Get],
            &[Op::Delete, Op::Put(Stream), Op::Get],
        )),
        Pass,
        true,
    );
    // Not in the design: a delete of an evicted key that dies after it wrote gone leaves the stub;
    // the leader rolls the delete forward (cold DELETE, hold, clear) and nothing removes the stub,
    // so a create-only put of the absent key is refused 412.
    add(
        "one-wave/crashed-delete-leaves-stub",
        "A5",
        "a delete of an evicted key crashes after it wrote gone; a create-only put follows",
        crashy(
            nw(Init::ColdOnly, &[Op::Delete], &[Op::Get, Op::PutCo(Replay)]),
            None,
        ),
        Fail("A5"),
        false,
    );
    // A crashed request's write landing late, as ghost/*: the same verdicts.
    add(
        "one-wave/ghost-hot-delete",
        "A19 (R1)",
        "a stalled delete's hot DELETE lands after a newer one-wave put",
        crashy(
            nw(Init::Both, &[Op::Delete], &puts),
            Some(GhostKind::HotDelete),
        ),
        Fail("A8"),
        false,
    );
    add(
        "one-wave/ghost-hot-delete-damage",
        "A19 (R1)",
        "the same with the exclusion assertion off",
        crashy(
            with(nw(Init::Both, &[Op::Delete], &puts), |c| c.a8 = false),
            Some(GhostKind::HotDelete),
        ),
        Fail("A1"),
        false,
    );
    add(
        "one-wave/ghost-hot-create",
        "A19 (R3')",
        "a stalled one-wave put's object lands after its orphan marker was cleared",
        crashy(
            nw(Init::Empty, &[Op::Put(Replay)], &[Op::Get]),
            Some(GhostKind::HotCreate),
        ),
        Fail("A7"),
        false,
    );
    add(
        "one-wave/ghost-hot-replace",
        "A19 (R3')",
        "a stalled one-wave put's object replaces hot after its marker was cleared",
        crashy(
            nw(Init::Both, &[Op::Put(Replay)], &puts),
            Some(GhostKind::HotReplace),
        ),
        Fail("A7"),
        false,
    );
    // Each switch of `newput` but `one_wave` (the put itself) is needed: off alone, a run is
    // rejected.
    let without =
        |skip: &str, init: Init, p0: &[Op], p1: &[Op]| newput_without(base(init, p0, p1), skip);
    add(
        "negative/no-pending-check",
        "A7",
        "pending_check off: the copier clears a marker whose put has not landed its object",
        without("pending_check", Init::Both, &[Op::Put(Replay)], &[Op::Get]),
        Fail("A7"),
        false,
    );
    add(
        "negative/bump-drops-put",
        "A7",
        "cas_keeps_put off: a second put's CAS drops the name of the first put's object",
        without("cas_keeps_put", Init::Both, &[Op::Put(Replay)], &puts),
        Fail("A7"),
        false,
    );
    add(
        "negative/plain-delete",
        "A1",
        "cond_delete off: a delete's plain hot DELETE removes a put answered after it wrote gone",
        without("cond_delete", Init::ColdOnly, &[Op::Delete], &puts),
        Fail("A1"),
        false,
    );
    add(
        "negative/plain-evict",
        "A1",
        "cond_evict off with stubs: the eviction's plain stub write replaces a put that landed after its compare",
        evicting(without(
            "cond_evict",
            Init::Both,
            &[Op::Put(Replay)],
            &[Op::Get],
        )),
        Fail("A1"),
        false,
    );
    add(
        "negative/no-stubs",
        "A5",
        "stubs off: a one-wave create-only put of an evicted key answers 200",
        without("stubs", Init::ColdOnly, &[Op::PutCo(Replay)], &[Op::Get]),
        Fail("A5"),
        false,
    );
}
