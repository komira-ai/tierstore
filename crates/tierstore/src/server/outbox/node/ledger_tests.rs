//! The loss ledger: counts by why, the list of named losses bounded by its limit, and the words of
//! the reasons.

use super::{Ledger, LostRecord, LostWhy};

fn record(seq: u64, why: LostWhy) -> LostRecord {
    LostRecord {
        seq,
        key: format!("k{seq}"),
        why,
    }
}

/// Asserts that the words of the reasons are in the order of the metric's `why` label, that each
/// parses back to itself, and that a word that is no reason does not parse.
#[test]
fn the_reasons_have_their_words_and_parse_back() {
    let words: Vec<&str> = LostWhy::ALL.iter().map(|why| why.label()).collect();
    assert_eq!(
        words,
        [
            "sync_failed",
            "read_back",
            "missing_at_start",
            "dropped",
            "fenced"
        ]
    );
    for (at, why) in LostWhy::ALL.iter().enumerate() {
        assert_eq!(*why as usize, at);
        assert_eq!(LostWhy::parse(why.label()), Some(*why));
    }
    assert_eq!(LostWhy::parse("lost"), None);
    assert_eq!(LostWhy::parse(""), None);
}

/// Asserts that a loss is counted by its reason and named while the list has room; those past the
/// limit are counted, and only counted in the number of the rest.
#[test]
fn the_losses_named_are_the_first_up_to_the_limit_and_the_rest_are_counted() {
    let ledger = Ledger::new(2);
    assert_eq!(ledger.named(), (Vec::new(), 0));
    ledger.lose(record(1, LostWhy::SyncFailed));
    ledger.lose(record(2, LostWhy::Dropped));
    ledger.lose(record(3, LostWhy::Dropped));
    ledger.lose(record(4, LostWhy::ReadBack));
    assert_eq!(ledger.counts(), [1, 1, 0, 2, 0]);
    let named = vec![record(1, LostWhy::SyncFailed), record(2, LostWhy::Dropped)];
    assert_eq!(ledger.named(), (named, 2));
}

/// Asserts that a loss an earlier start found is named without being counted, and that it takes
/// room of the list as the losses found here do, the rest being counted among those not named.
#[test]
fn a_carried_loss_is_named_and_not_counted() {
    let ledger = Ledger::new(2);
    ledger.carry(record(7, LostWhy::MissingAtStart));
    ledger.lose(record(8, LostWhy::Dropped));
    ledger.carry(record(9, LostWhy::SyncFailed));
    assert_eq!(ledger.counts(), [0, 0, 0, 1, 0]);
    let named = vec![
        record(7, LostWhy::MissingAtStart),
        record(8, LostWhy::Dropped),
    ];
    assert_eq!(ledger.named(), (named, 1));
}

/// Asserts that a ledger whose limit is none names nothing and counts every loss among the rest.
#[test]
fn a_ledger_of_no_names_counts_every_loss_as_not_named() {
    let ledger = Ledger::new(0);
    ledger.lose(record(1, LostWhy::ReadBack));
    assert_eq!(ledger.counts(), [0, 1, 0, 0, 0]);
    assert_eq!(ledger.named(), (Vec::new(), 1));
}

/// Asserts that a record is named once for each reason, though a loss of it is counted each time
/// it is found: a record whose loss the last report carried, and that a restart fences again, is
/// counted again and not named twice, nor when the start carries it twice (from the report it read
/// and once more); the same record lost for another reason is named too.
#[test]
fn a_record_is_named_once_for_each_reason() {
    let ledger = Ledger::new(8);
    ledger.carry(record(4, LostWhy::Fenced));
    ledger.carry(record(4, LostWhy::Fenced));
    ledger.lose(record(4, LostWhy::Fenced));
    ledger.lose(record(4, LostWhy::Fenced));
    ledger.lose(record(4, LostWhy::Dropped));
    assert_eq!(ledger.counts(), [0, 0, 0, 1, 2]);
    let named = vec![record(4, LostWhy::Fenced), record(4, LostWhy::Dropped)];
    assert_eq!(ledger.named(), (named, 0));
}
