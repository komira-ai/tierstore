//! What is read off an instance's answers.

use super::probe::tree_list_ram_bytes_of;
use super::{Build, CacheMode, PortError, PortKind, Reply, build_of, config_of, readiness};

fn reply(status: u16, body: &str) -> Result<Reply, PortError> {
    Ok(Reply {
        status,
        body: body.to_owned(),
    })
}

/// Asserts the reading of `/readyz`: the three bodies of a 200, and no mode for anything else.
/// It would catch a draining instance (503) or an answer that is not tierstore's taken for ready.
#[test]
fn readiness_is_read_from_the_status_and_the_body() {
    assert_eq!(
        readiness(&reply(200, "ready read-only")),
        Some(CacheMode::ReadOnly)
    );
    assert_eq!(
        readiness(&reply(200, "ready read-write\n")),
        Some(CacheMode::ReadWrite)
    );
    assert_eq!(readiness(&reply(200, "ready")), Some(CacheMode::Plain));
    assert_eq!(readiness(&reply(200, "ready read-sideways")), None);
    assert_eq!(readiness(&reply(503, "draining")), None);
    assert_eq!(readiness(&reply(200, "")), None);
    let refused = Err(PortError::failed(PortKind::Instances, "refused"));
    assert_eq!(readiness(&refused), None);
}

const GAUGE: &str = "# TYPE tierstore_build_info gauge\n\
tierstore_build_info{version=\"0.4.0\",commit=\"abc123\",slot=\"9302\"} 1\n";

/// Asserts that the gauge is found among other lines and its labels are read, and that a gauge
/// without a commit or a slot, or with a slot that is no number, still reads. It would catch a
/// reader that needs the whole gauge or takes a slot from the wrong label.
#[test]
fn the_build_gauge_is_read_from_the_metrics() {
    let text = format!("tierstore_hits_total 3\n{GAUGE}tierstore_other 1\n");
    let build = build_of(&text).unwrap();
    assert_eq!(
        build,
        Build {
            version: "0.4.0".into(),
            commit: Some("abc123".into()),
            slot: Some(9302)
        }
    );
    let bare = build_of("tierstore_build_info{version=\"1\"} 1\n").unwrap();
    assert_eq!((bare.commit, bare.slot), (None, None));
    let odd = build_of("tierstore_build_info{version=\"1\",slot=\"x\"} 1\n").unwrap();
    assert_eq!(odd.slot, None);
}

/// Asserts what the reader refuses: no gauge, no version label, an unclosed label or brace.
#[test]
fn a_metrics_text_without_a_usable_gauge_gives_none() {
    assert_eq!(build_of("tierstore_hits_total 3\n"), None);
    assert_eq!(build_of(""), None);
    assert_eq!(build_of("tierstore_build_info{commit=\"a\"} 1\n"), None);
    assert_eq!(build_of("tierstore_build_info{version=\"1} 1\n"), None);
    assert_eq!(build_of("tierstore_build_info{version=\"1\" 1\n"), None);
}

/// Asserts that the digest of the file an instance read is read from its config gauge, as the
/// server renders it, among other series and after the build gauge; and what the reader refuses:
/// no gauge (a release before it), no `sha256` label, an unclosed label or brace, and a series
/// whose name only starts like it. Catches a reader that takes another series' label for the
/// digest, which would let a Mac's cutover take the old image for the one on the new file.
#[test]
fn the_digest_of_the_file_is_read_from_the_config_gauge() {
    let sha = crate::server::build_info::config_sha256("[server]\n");
    let text = format!(
        "tierstore_hits_total 3\n{GAUGE}{}tierstore_other 1\n",
        crate::server::build_info::config_gauge(&sha)
    );
    assert_eq!(config_of(&text), Some(sha));
    assert_eq!(config_of(GAUGE), None);
    assert_eq!(config_of(""), None);
    assert_eq!(config_of("tierstore_config_info{other=\"a\"} 1\n"), None);
    assert_eq!(config_of("tierstore_config_info{sha256=\"a} 1\n"), None);
    assert_eq!(config_of("tierstore_config_info{sha256=\"a\" 1\n"), None);
    assert_eq!(config_of("tierstore_config_info_x{sha256=\"a\"} 1\n"), None);
}

/// Asserts when a build runs a version: the crate version the gauge names, or that, `+` and the
/// commit (the form hostkeeper's versions take), and no other. It would catch a probe that takes
/// the old release's answer for the new one's, which would let a cutover pass with traffic still
/// on the old release.
#[test]
fn a_build_is_a_version_when_the_version_or_the_version_and_commit_agree() {
    let build = build_of(GAUGE).unwrap();
    assert!(build.is("0.4.0"));
    assert!(build.is("0.4.0+abc123"));
    assert!(!build.is("0.3.0"));
    assert!(!build.is("0.4.0+other"));
    assert!(!build.is("0.4.0+"));
    assert!(!build.is("abc123"));
    assert!(!build.is(""));
    let no_commit = build_of("tierstore_build_info{version=\"0.4.0\"} 1\n").unwrap();
    assert!(no_commit.is("0.4.0"));
    assert!(!no_commit.is("0.4.0+abc123"));
}

/// Asserts that the reader of the hook reads the gauge the server renders, as the server renders
/// it ([`gauge`], the function `/metricz` calls), with a slot and without: the build is the
/// version and the commit the server names. It would catch a server and a hook that no longer
/// agree on the label, which no hand-written text in these tests shows.
#[test]
fn the_reader_reads_the_gauge_the_server_renders() {
    use crate::server::build_info::{COMMIT, VERSION, gauge};
    let with = build_of(&gauge(VERSION, COMMIT, Some(9301))).unwrap();
    assert_eq!(with.slot, Some(9301));
    assert_eq!(with.version, VERSION);
    assert_eq!(with.commit.as_deref(), Some(COMMIT));
    assert!(with.is(VERSION));
    assert!(with.is(&format!("{VERSION}+{COMMIT}")));
    let without = build_of(&gauge(VERSION, COMMIT, None)).unwrap();
    assert_eq!(without.slot, None);
    assert!(without.is(VERSION));
    assert!(without.is(&format!("{VERSION}+{COMMIT}")));
}

/// Asserts that the cap of the tree lists is read off the gauge of the one mount asked for, among
/// the gauges of other mounts and other families whose names begin alike, and that a mount with no
/// sample, or a sample that is not a whole number, gives none. Catches a read-back that takes the
/// gauge of a mount of an earlier process, which the node still shows.
#[test]
fn the_cap_of_the_tree_lists_is_read_off_the_gauge_of_its_mount() {
    let text = "# TYPE tierstore_fs_tree_list_ram_bytes gauge\n\
tierstore_fs_tree_list_ram_bytes_other{mount=\"m2\"} 7\n\
tierstore_fs_tree_list_ram_bytes{mount=\"m1\"} 4096\n\
tierstore_fs_tree_list_ram_bytes{mount=\"m2\"} 1073741824\n\
tierstore_fs_tree_list_ram_bytes{mount=\"m3\"} lots\n\
tierstore_fs_tree_list_ram_bytes 9\n";
    assert_eq!(tree_list_ram_bytes_of(text, "m2"), Some(1 << 30));
    assert_eq!(tree_list_ram_bytes_of(text, "m1"), Some(4096));
    assert_eq!(tree_list_ram_bytes_of(text, "m3"), None);
    assert_eq!(tree_list_ram_bytes_of(text, "m4"), None);
    assert_eq!(tree_list_ram_bytes_of("", "m1"), None);
}

/// Asserts that the reader reads the gauge as the node renders it on `/metricz` from the mounts'
/// reports (`local_cache/tree_lists.rs`): the cap of each mount, by its id. Catches a node and a
/// hook that no longer agree on the family or its label.
#[test]
fn the_reader_reads_the_cap_the_node_renders() {
    use crate::server::local_cache::testing::Rig;
    use crate::server::local_cache::tree_lists::{Totals, TreeLists};
    let rig = Rig::new("probe-tree-lists");
    for (mount, cap) in [("0f1e2d3c", 8192), ("4b5a6978", 1 << 30)] {
        rig.cache.tree_lists_reported(TreeLists {
            mount: mount.to_owned(),
            process: 1,
            mapped: 0,
            bytes: 0,
            cap,
            totals: Totals::default(),
        });
    }
    let metrics = rig.cache.metrics();
    assert_eq!(tree_list_ram_bytes_of(&metrics, "0f1e2d3c"), Some(8192));
    assert_eq!(tree_list_ram_bytes_of(&metrics, "4b5a6978"), Some(1 << 30));
}
