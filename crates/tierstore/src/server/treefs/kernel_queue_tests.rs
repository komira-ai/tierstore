//! The gauges of the kernel's queue of the mount's connection on `/metricz`.

use tierstore_testkit::dir::TestDir;

use super::gauges;
use crate::server::treefs::recover::Connection;

/// The three gauges of a connection whose `waiting` file says `waiting`, as `/metricz` shows them.
fn all(waiting: u64) -> String {
    format!(
        "# TYPE tierstore_fuse_kernel_waiting gauge\n\
         tierstore_fuse_kernel_waiting {waiting}\n\
         # TYPE tierstore_fuse_kernel_max_background gauge\n\
         tierstore_fuse_kernel_max_background 1024\n\
         # TYPE tierstore_fuse_kernel_congestion_threshold gauge\n\
         tierstore_fuse_kernel_congestion_threshold 768\n"
    )
}

/// Asserts that each figure the kernel shows of the connection is a gauge, read again at each
/// render: a change of the kernel's file is the next render's number.
#[test]
fn each_figure_the_kernel_shows_is_a_gauge_read_at_each_render() {
    let root = TestDir::under(std::env::temp_dir(), "tfs-queue-all");
    let dir = root.path().join("45");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("waiting"), "412\n").unwrap();
    std::fs::write(dir.join("max_background"), "1024\n").unwrap();
    std::fs::write(dir.join("congestion_threshold"), "768\n").unwrap();
    let render = gauges(Connection::new(root.path(), 45));
    assert_eq!(render(), all(412));
    std::fs::write(dir.join("waiting"), "0\n").unwrap();
    assert_eq!(render(), all(0));
}

/// Asserts that a figure the kernel does not show, or shows as no number, has no line, never a
/// number it is not, and that a connection the kernel no longer shows has none at all.
#[test]
fn a_figure_the_kernel_does_not_show_has_no_line() {
    let root = TestDir::under(std::env::temp_dir(), "tfs-queue-some");
    let dir = root.path().join("45");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("waiting"), "7\n").unwrap();
    std::fs::write(dir.join("congestion_threshold"), "many").unwrap();
    let render = gauges(Connection::new(root.path(), 45));
    assert_eq!(
        render(),
        "# TYPE tierstore_fuse_kernel_waiting gauge\ntierstore_fuse_kernel_waiting 7\n"
    );
    assert_eq!(gauges(Connection::new(root.path(), 46))(), "");
}
