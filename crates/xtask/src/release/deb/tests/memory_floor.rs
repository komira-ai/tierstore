//! The memory floor of tierstore's units: the template's `MemoryMin=`, the same in hostkeeper's
//! template, the slice's `MemoryMin=` that holds both instances of a hand-over, and no cap on the
//! memory of either.

use super::*;

/// hostkeeper's template of the instances, which the package's template equals but for its binary
/// and the lines only the package has (`crates/tierstore/tests/packaging_hostkeeper.rs`).
const ARCHIVE_UNIT: &str =
    include_str!("../../../../../../packaging/hostkeeper/units/tierstore@.service");

/// A mebibyte, in bytes.
const MIB: u64 = 1 << 20;

/// The anonymous memory of one instance: the most the instances held on six build nodes
/// (`memory.stat` anon of their cgroups, 2.5 to 2.7 GiB each), 2.7 GiB to the whole mebibyte.
const ANONYMOUS: u64 = 2765 * MIB;

/// The page cache of one instance that must stay resident: the tree lists it keeps mapped, at
/// `fs.tree_list_ram_bytes` as the build nodes set it.
const TREE_LISTS: u64 = 2048 * MIB;

/// The settings that cap a unit's memory or swap; none of tierstore's sets one.
const CAPS: [&str; 5] = [
    "MemoryHigh",
    "MemoryLimit",
    "MemoryMax",
    "MemorySwapMax",
    "MemoryZSwapMax",
];

/// The bytes systemd reads from a size of a resource setting: a whole number, with no suffix or
/// with `K`, `M`, `G` or `T`, each 1024 times the one before. `None` for anything else: a
/// percentage, `infinity`, a fraction, a size past 64 bits.
fn systemd_bytes(value: &str) -> Option<u64> {
    let (digits, shift) = match value.char_indices().last()? {
        (at, 'K') => (&value[..at], 10),
        (at, 'M') => (&value[..at], 20),
        (at, 'G') => (&value[..at], 30),
        (at, 'T') => (&value[..at], 40),
        _ => (value, 0),
    };
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()?.checked_mul(1 << shift)
}

/// The floor a unit file sets: the bytes of its one `MemoryMin=` line, when that line is in
/// `section` (`[Service]`, `[Slice]`); `None` with no line, two, one in another section, where
/// systemd does not read it, or one that is not a size in bytes.
fn floor_of(unit: &str, section: &str) -> Option<u64> {
    let mut current = "";
    let mut floors = Vec::new();
    for line in unit.lines() {
        if line.starts_with('[') {
            current = line;
        } else if let Some(value) = line.strip_prefix("MemoryMin=") {
            floors.push((current, value));
        }
    }
    match floors.as_slice() {
        [(found, value)] if *found == section => systemd_bytes(value),
        _ => None,
    }
}

#[test]
fn the_template_keeps_its_anonymous_memory_and_its_tree_lists_and_the_slice_both_instances() {
    // Catches: a floor dropped from either template or from the slice, one set outside the
    // section systemd reads it in, a percentage of the host's memory in place of the bytes, a
    // template floor without the tree lists or the anonymous memory, and a slice floor that holds
    // one instance and not the two of a hand-over.
    let instance = floor_of(UNIT, "[Service]");
    assert_eq!(instance, Some(ANONYMOUS + TREE_LISTS));
    assert_eq!(floor_of(ARCHIVE_UNIT, "[Service]"), instance);
    assert_eq!(
        floor_of(SLICE_DROP_IN, "[Slice]"),
        instance.map(|bytes| 2 * bytes)
    );
}

#[test]
fn no_unit_of_tierstore_caps_its_memory_or_its_swap() {
    // Catches: a MemoryMax=, MemoryHigh= or swap limit on the template, hostkeeper's template or
    // the slice, which would end or stall the process every job's mount and reads go through.
    for (name, unit) in [
        ("template", UNIT),
        ("archive template", ARCHIVE_UNIT),
        ("slice", SLICE_DROP_IN),
    ] {
        for key in CAPS {
            assert_eq!(
                unit_values(unit, key),
                Vec::<String>::new(),
                "{name}: {key}"
            );
        }
    }
}

#[test]
fn the_floor_is_read_only_as_bytes_from_one_line_in_its_section() {
    // Catches: a reader of the floor that would pass a template whose floor systemd reads
    // otherwise or not at all, so that the two tests above hold the bytes systemd protects.
    assert_eq!(systemd_bytes("7"), Some(7));
    assert_eq!(systemd_bytes("7K"), Some(7 << 10));
    assert_eq!(systemd_bytes("7M"), Some(7 << 20));
    assert_eq!(systemd_bytes("7G"), Some(7 << 30));
    assert_eq!(systemd_bytes("7T"), Some(7 << 40));
    for refused in [
        "",
        "M",
        "10%",
        "infinity",
        "4.7G",
        "-1M",
        "99999999T",
        "99999999999999999999",
    ] {
        assert_eq!(systemd_bytes(refused), None, "{refused:?}");
    }
    let unit = "[Unit]\nDescription=x\n[Service]\nMemoryMin=4M\n";
    assert_eq!(floor_of(unit, "[Service]"), Some(4 * MIB));
    assert_eq!(floor_of(unit, "[Slice]"), None);
    assert_eq!(floor_of("[Service]\nCPUWeight=1000\n", "[Service]"), None);
    assert_eq!(floor_of("MemoryMin=4M\n[Service]\n", "[Service]"), None);
    assert_eq!(
        floor_of("[Service]\nMemoryMin=4M\nMemoryMin=8M\n", "[Service]"),
        None
    );
    assert_eq!(floor_of("[Service]\nMemoryMin=10%\n", "[Service]"), None);
    // A floor written with spaces around `=`, which systemd reads too, is not taken as one here:
    // the floor of tierstore's units is written without them, and a test that misses it fails.
    assert_eq!(floor_of("[Service]\nMemoryMin = 4M\n", "[Service]"), None);
}
