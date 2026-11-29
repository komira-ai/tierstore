//! The text of `--capabilities` and of the build gauge, and the shape of what the build embeds.

use super::{
    CAPABILITIES, COMMIT, RELEASE_VERSION, VERSION, capabilities_text, config_gauge, config_sha256,
    gauge,
};

/// A commit as the build embeds it: twelve lowercase hex digits, or `unknown` where git gave
/// nothing.
fn is_commit(text: &str) -> bool {
    text == "unknown"
        || (text.len() == 12
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

/// Asserts that each capability is a line of its own that ends in a newline, in the order given,
/// and that none gives no output at all. Catches: names joined by a space or a comma, which a
/// reader that splits on newlines would take for one name, and a missing final newline.
#[test]
fn capabilities_are_printed_one_to_a_line() {
    assert_eq!(capabilities_text(&[]), "");
    assert_eq!(capabilities_text(&["one"]), "one\n");
    assert_eq!(capabilities_text(&["one", "two"]), "one\ntwo\n");
}

/// Asserts that every capability the build lists is a plain lowercase word with `-` and digits,
/// and is listed once. Catches: a name with a space or a newline in it, which would print as two
/// capabilities or as none, and one named twice.
#[test]
fn the_capability_names_are_plain_and_unique() {
    for name in CAPABILITIES {
        let plain = !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        assert!(plain, "{name:?}");
    }
    let mut sorted = CAPABILITIES.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), CAPABILITIES.len(), "{CAPABILITIES:?}");
}

/// Asserts the text of the gauge: a `TYPE` line, then one sample of value 1 with the version and
/// the commit as labels, in that order, each line ending in a newline. Catches: a gauge that has
/// no `TYPE` line, one with another value, or labels left out or swapped.
#[test]
fn the_gauge_is_one_sample_with_version_and_commit() {
    assert_eq!(
        gauge("1.2.3", "0123456789ab", None),
        "# TYPE tierstore_build_info gauge\n\
         tierstore_build_info{version=\"1.2.3\",commit=\"0123456789ab\"} 1\n"
    );
}

/// Asserts that a slot is the third label, after the version and the commit, as a decimal port
/// with no padding, and that a gauge without a slot has no `slot` text at all, not an empty
/// label: the scrapes of a node that does not run as a slot read the text they always did.
#[test]
fn the_gauge_has_a_slot_label_only_when_there_is_a_slot() {
    assert_eq!(
        gauge("1.2.3", "0123456789ab", Some(9301)),
        "# TYPE tierstore_build_info gauge\n\
         tierstore_build_info{version=\"1.2.3\",commit=\"0123456789ab\",slot=\"9301\"} 1\n"
    );
    assert!(gauge("1.2.3", "0123456789ab", Some(65535)).contains(",slot=\"65535\"}"));
    assert!(!gauge("1.2.3", "0123456789ab", None).contains("slot"));
}

/// Asserts that the commit the build embeds is twelve lowercase hex digits or `unknown`, and that
/// the version `--version` prints is the crate's version, `+`, and that commit: the form the
/// release check reads. Catches: an empty value (the build script's variable not read), a
/// placeholder that is not a commit, and a version string that leaves the commit out or joins
/// it another way.
#[test]
fn the_build_embeds_a_commit_and_the_version_names_it() {
    assert!(is_commit(COMMIT), "{COMMIT:?}");
    assert_eq!(VERSION, env!("TIERSTORE_BUILD_VERSION"));
    assert_eq!(RELEASE_VERSION, format!("{VERSION}+{COMMIT}"));
}

/// Asserts that the version the build embeds is the crate's own, from `Cargo.toml` (the release
/// workflow writes the version of the tag there before it builds), that it is
/// `<major>.<minor>.<patch>`, and that the build gauge and `--version` carry exactly it. Catches: a
/// version taken from anywhere but the manifest, and one that reaches only some of the constant,
/// `--version` and the gauge label.
#[test]
fn the_crate_version_reaches_the_version_and_the_gauge() {
    assert_eq!(VERSION, env!("CARGO_PKG_VERSION"));
    let parts: Vec<&str> = VERSION.split('.').collect();
    assert_eq!(parts.len(), 3, "{VERSION}");
    assert!(parts.iter().all(|p| p.parse::<u64>().is_ok()), "{VERSION}");
    assert!(RELEASE_VERSION.starts_with(&format!("{VERSION}+")));
    assert!(gauge(VERSION, COMMIT, None).contains(&format!("version=\"{VERSION}\"")));
}

/// Asserts that the digest of a file is the SHA-256 of its bytes as 64 lowercase hex digits (the
/// vectors of FIPS 180-2 for the empty text and `abc`), that one byte more changes it, and the text
/// of the config gauge: a `TYPE` line, then one sample of value 1 whose one label is the digest.
/// Catches a digest of anything but the bytes (a trimmed or parsed file, which two files that
/// differ in a comment would share), uppercase or short hex, and a gauge that is not one sample.
#[test]
fn the_config_gauge_is_one_sample_with_the_sha256_of_the_file() {
    assert_eq!(
        config_sha256(""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        config_sha256("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_ne!(config_sha256("abc\n"), config_sha256("abc"));
    assert_eq!(
        config_gauge("ba7816bf"),
        "# TYPE tierstore_config_info gauge\n\
         tierstore_config_info{sha256=\"ba7816bf\"} 1\n"
    );
}
