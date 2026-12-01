//! The cookbook: each page of `docs/examples` of the `tierstore` crate that runs a program of
//! `examples/` is run here as it is written. Its `## Commands` block is the script (commands.rs
//! reads it); the node file it starts the node on, the program and the output are the files the
//! page shows (the site puts each file's bytes into the page, `llms-full.txt` and the page's
//! Markdown from the same file). A test passes when the program's output is the output the page
//! shows, byte for byte.
//!
//! The node is this commit's `tierstore` and the S3 services are the loopback fake of
//! `objstore-s3`, so the test needs no network and nothing installed (rig.rs).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod commands;
mod rig;

use std::path::Path;

use rig::Rig;

/// For each `(program, "page", "path")`: the program `examples/<program>.rs` read in as a module,
/// a test that runs the page's commands, then the program, whose output must be the page's, and
/// the page in `PAGES`.
macro_rules! cookbook {
    ($(($example:ident, $page:literal, $path:literal)),* $(,)?) => {
        $(
            #[path = $path]
            #[expect(
                dead_code,
                reason = "the test runs the program's `run`; `main` is the program's own"
            )]
            mod $example;

            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn $example() {
                let rig = Rig::page($page, stringify!($example)).await;
                let mut out = Vec::new();
                $example::run(rig.args.clone(), &mut out).await.unwrap();
                assert_eq!(String::from_utf8(out).unwrap(), rig.expected(), "{}.md", $page);
            }
        )*

        /// The pages the tests of this file run.
        const PAGES: &[&str] = &[$($page),*];
    };
}

cookbook! {
    (put_and_get, "put-and-get", "../../examples/put_and_get.rs"),
    (create_only_puts, "create-only-puts", "../../examples/create_only_puts.rs"),
    (range_reads, "range-reads", "../../examples/range_reads.rs"),
    (presigned_urls, "presigned-urls", "../../examples/presigned_urls.rs"),
    (read_through_cache, "read-through-cache", "../../examples/read_through_cache.rs"),
    (metrics_scrape, "metrics-scrape", "../../examples/metrics_scrape.rs"),
    (disk_in_front_of_a_bucket, "disk-in-front-of-a-bucket", "../../examples/disk_in_front_of_a_bucket.rs"),
    (ci_cache, "ci-cache", "../../examples/ci_cache.rs"),
    (content_addressed_cache, "content-addressed-cache", "../../examples/content_addressed_cache.rs"),
    (multipart_upload, "multipart-upload", "../../examples/multipart_upload.rs"),
}

/// Every page of the guide that shows a file of the cookbook is one of `PAGES`: no page shows a
/// program that this test does not run, and every program has its own page.
#[test]
fn every_page_that_shows_a_program_of_the_cookbook_is_run_here() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tierstore/docs/examples");
    let mut shown: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            std::fs::read_to_string(path)
                .unwrap()
                .contains("file=crates/tierstore-blackbox/examples/")
        })
        .map(|path| path.file_stem().unwrap().to_string_lossy().into_owned())
        .collect();
    shown.sort();
    let mut run: Vec<&str> = PAGES.to_vec();
    run.sort_unstable();
    assert_eq!(shown, run);
    let mut programs: Vec<String> = std::fs::read_dir(rig::examples_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "rs"))
        .map(|path| {
            path.file_stem()
                .unwrap()
                .to_string_lossy()
                .replace('_', "-")
        })
        .collect();
    programs.sort();
    assert_eq!(
        programs, run,
        "a program of examples/ with no page, or a page with no program"
    );
}
