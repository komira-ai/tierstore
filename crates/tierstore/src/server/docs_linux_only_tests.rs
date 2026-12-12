use super::super::{check, code, parse, read_docs, said, with_appended};
use super::{OFF_LINUX_REFUSAL, judged, turns_put_on};
use crate::server::config_testing::{DEFAULTS, loads};

/// A whole file that turns the put directory on, as the page's example does: the `fs` interface is
/// the second entry, which the refusal off Linux names (`interface[1]`).
const PUT_FILE: &str = r#"[[interface]]
type   = "s3"
params = { port = 9300 }

[[interface]]
type = "fs"
[interface.params]
client_group = "1000"
owner = "1000:1000"

[interface.params.put]
enabled   = true
prefixes  = ["cas/b/"]
stage_dir = "/var/lib/tierstore-cache/cas/put-stage"

[server]
proxy_id        = "c1"
bucket          = "cas"
access_key_file = "/etc/tierstore/access.key"

[local_cache]
path   = "/var/lib/tierstore-cache/cas"
budget = "185GiB"

[cold_store]
kind = "memory"

[[policy]]
prefix = "cas/"
cache  = true
"#;

fn refused(why: &str) -> Result<(), String> {
    Err(why.to_owned())
}

/// Asserts that a file that does not turn the put directory on must load on every system: taken
/// it is no problem, and refused it is, with the loader's words, the put refusal off Linux
/// included.
#[test]
fn a_file_without_the_put_directory_must_load_everywhere() {
    for on_linux in [true, false] {
        assert_eq!(judged(Ok(()), false, on_linux), None);
        assert_eq!(
            judged(refused("server.x: wrong"), false, on_linux).as_deref(),
            Some("the loader refuses the file: server.x: wrong")
        );
    }
    assert_eq!(
        judged(refused(OFF_LINUX_REFUSAL), false, false),
        Some(format!("the loader refuses the file: {OFF_LINUX_REFUSAL}"))
    );
}

/// Asserts that on Linux a file that turns the put directory on must load: any refusal is a
/// problem, the put refusal too (the loader never gives it on Linux).
#[test]
fn a_linux_file_must_load_on_linux() {
    assert_eq!(judged(Ok(()), true, true), None);
    assert_eq!(
        judged(refused(OFF_LINUX_REFUSAL), true, true),
        Some(format!("the loader refuses the file: {OFF_LINUX_REFUSAL}"))
    );
}

/// Asserts that off Linux a file that turns the put directory on must be refused with exactly the
/// put refusal: the message with a word more before or after it, or another message, is a problem,
/// and a file the loader takes is a problem (the page's word that it is Linux's alone is stale).
#[test]
fn a_linux_file_must_be_refused_off_linux_for_the_put_directory_alone() {
    assert_eq!(judged(refused(OFF_LINUX_REFUSAL), true, false), None);
    let other = "the loader refuses the file that turns the put directory on off Linux, and not \
                 for the put directory: ";
    for why in [
        "interface[1].params.put.stage_dir: must be an absolute path".to_owned(),
        format!("{OFF_LINUX_REFUSAL} "),
        format!("x{OFF_LINUX_REFUSAL}"),
        String::new(),
    ] {
        assert_eq!(
            judged(Err(why.clone()), true, false),
            Some(format!("{other}{why}"))
        );
    }
    assert_eq!(
        judged(Ok(()), true, false).as_deref(),
        Some(
            "the loader takes the file that turns the put directory on off Linux, where it must \
             refuse it with: interface[1].params.put.enabled: the put directory is served by the \
             FUSE frontend (Linux) alone in this release"
        )
    );
}

/// Asserts that the refusal the check expects is the one the loader holds: the key it names and
/// the message are in the source (on Linux too, where the loader never says it), and a file that
/// turns the put directory on gets what this system must give it from the real loader.
#[test]
fn the_refusal_is_the_loaders_and_the_put_file_is_judged_by_it() {
    let (key, message) = OFF_LINUX_REFUSAL
        .split_once(": ")
        .expect("the refusal names its key");
    let source = code().source;
    assert!(source.contains(&format!("\"{message}\"")), "{message}");
    let place = key
        .strip_suffix(".enabled")
        .expect("the key of the table's switch");
    let refusal = crate::server::treefs::put_off_linux(place).to_string();
    assert_eq!(refusal, OFF_LINUX_REFUSAL);
    let on_linux = cfg!(target_os = "linux");
    assert_eq!(judged(loads(PUT_FILE, DEFAULTS), true, on_linux), None);
}

/// Asserts that the put example of the configuration page is the one block of it that turns the
/// put directory on, so it is the block the check judges by this system.
#[test]
fn the_put_example_of_the_page_is_the_linux_file() {
    let docs = read_docs();
    let page = docs
        .iter()
        .find(|d| d.name == "configuration.md")
        .expect("the page exists");
    let marked: Vec<_> = parse(&page.text)
        .blocks
        .into_iter()
        .filter(|b| b.linux_only())
        .collect();
    assert_eq!(marked.len(), 1, "the blocks that turn the put directory on");
    assert!(
        marked[0]
            .body
            .contains("[interface.params.put]\nenabled = true\n")
    );
}

/// Asserts that the checker of the pages judges a block that turns the put directory on: the put
/// file is no problem on this system, a file the loader refuses for a fault of its `put` params (a
/// relative `stage_dir`, refused before the system is looked at) is found on every system, and the
/// keys of such a block are checked as those of any TOML block are.
#[test]
fn the_checker_judges_a_block_that_turns_the_put_directory_on() {
    let fenced = |body: &str| format!("\n```toml\n{body}```\n");
    let problems = check(
        &with_appended("configuration.md", &fenced(PUT_FILE)),
        &code(),
    );
    assert!(!said(&problems, "the loader"), "{problems:?}");
    let broken = PUT_FILE.replace(
        "\"/var/lib/tierstore-cache/cas/put-stage\"",
        "\"put-stage\"",
    );
    let problems = check(
        &with_appended("configuration.md", &fenced(&broken)),
        &code(),
    );
    assert!(
        said(&problems, "the loader refuses the file"),
        "{problems:?}"
    );
    let misspelt = PUT_FILE.replace("owner =", "ownerr =");
    let problems = check(
        &with_appended("configuration.md", &fenced(&misspelt)),
        &code(),
    );
    assert!(
        said(&problems, "params.ownerr is not a key"),
        "{problems:?}"
    );
}

/// Asserts what turns the put directory on: an `[[interface]]` entry with `params.put.enabled =
/// true`, the second as the first; not `enabled = false`, not a `put` table without the key, not
/// a file without interfaces, and not text that is not TOML.
#[test]
fn a_file_turns_the_put_directory_on_by_its_enabled_put_params() {
    assert!(turns_put_on(PUT_FILE));
    let first = "[[interface]]\ntype = \"fs\"\n[interface.params.put]\nenabled = true\n";
    assert!(turns_put_on(first));
    assert!(!turns_put_on(
        &PUT_FILE.replace("enabled   = true", "enabled   = false")
    ));
    assert!(!turns_put_on(&PUT_FILE.replace("enabled   = true\n", "")));
    assert!(!turns_put_on("[server]\nbucket = \"cas\"\n"));
    assert!(!turns_put_on("[[interface]\n"));
}
