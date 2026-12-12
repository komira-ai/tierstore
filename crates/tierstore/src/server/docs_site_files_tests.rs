//! What is left of `site/`: no TypeScript. The pages of tierstore.dev are `docs/`, built by the
//! docs tools of buildrules (`docs.toml`, the `docs` target of the crate's BUCK), and the scripts
//! the pages run in a browser are buildrules' too, pinned as release assets of its docs tools; so
//! no TypeScript file of this repository belongs under `site/`, which holds `static/install.sh`
//! and its README.

use std::path::{Path, PathBuf};

use tierstore_testkit::dir::TestDir;

/// The extensions of TypeScript sources: modules, JSX, ES and CommonJS modules (a declaration file
/// `.d.ts` ends in `.ts`).
const TYPESCRIPT: &[&str] = &["cts", "mts", "ts", "tsx"];

/// The TypeScript files under `dir`, at any depth, by their path from `dir`, in order.
fn typescript_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut todo = vec![PathBuf::new()];
    while let Some(rel) = todo.pop() {
        for entry in std::fs::read_dir(dir.join(&rel)).expect("a directory of site/") {
            let entry = entry.expect("a directory entry");
            let path = rel.join(entry.file_name());
            if entry.file_type().expect("a file type").is_dir() {
                todo.push(path);
            } else if path
                .extension()
                .is_some_and(|ext| TYPESCRIPT.iter().any(|ts| ext == *ts))
            {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// Asserts that no TypeScript file is under `site/`, and that the walk is over the real directory:
/// the install script it keeps is there. Catches a generator, a test or a browser script of the
/// retired TypeScript site added back, at any depth.
#[test]
fn no_typescript_site_files_remain() {
    let site = Path::new(env!("CARGO_MANIFEST_DIR")).join("site");
    assert!(
        site.join("static/install.sh").is_file(),
        "{}",
        site.display()
    );
    assert_eq!(typescript_files(&site), Vec::<PathBuf>::new());
}

/// Asserts that a TypeScript file added to a copy of `site/` is found, at the top and deep
/// down, with each extension and as a declaration file, and that other files, a name that only
/// holds `ts` and a directory named like a TypeScript file are not.
#[test]
fn no_typescript_site_files_remain_fails_on_an_added_file() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-site-files");
    let site = dir.path();
    for sub in ["static", "tools/deep", "src.ts"] {
        std::fs::create_dir_all(site.join(sub)).expect("a directory");
    }
    for name in [
        "README.md",
        "static/install.sh",
        "static/copy.js",
        "static/ts",
        "static/types.tsv",
        "build.ts",
        "tools/deep/pages.tsx",
        "tools/deep/served.d.ts",
        "tools/a.mts",
        "tools/b.cts",
    ] {
        std::fs::write(site.join(name), "x").expect("a file");
    }
    let want: Vec<PathBuf> = [
        "build.ts",
        "tools/a.mts",
        "tools/b.cts",
        "tools/deep/pages.tsx",
        "tools/deep/served.d.ts",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    assert_eq!(typescript_files(site), want);
    // The site as this repository keeps it has none.
    for name in want {
        std::fs::remove_file(site.join(name)).expect("remove");
    }
    assert_eq!(typescript_files(site), Vec::<PathBuf>::new());
}
