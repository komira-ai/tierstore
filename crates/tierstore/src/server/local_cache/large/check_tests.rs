//! What the read path of a build node needs of the file system before it starts
//! ([`stack::check`]), which `--check-config` checks too: `packs-v2/` can be made and written
//! under `cache.root` (or `local_cache.path` without `[cache]`), and the budgets fit the file
//! system, summed when `local_cache.path` shares it with a `[cache]` budget, and not judged again
//! when the read path shares the local cache's one budget. Each refusal is asserted by its whole
//! message.

use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tierstore_testkit::dir::TestDir;
use tracing::Level;
use tracing::subscriber::with_default;

use super::stack::{self, budgets};
use super::testing::{build_node_file, cache_settings};
use crate::server::boot_source::BootSource;
use crate::server::build_info::stderr_log::LineLog;
use crate::server::cli::checked;
use crate::server::config::Settings;
use crate::server::config_cache::CacheSettings;
use crate::server::config_cache::read_path::ReadPath;
use crate::server::local_cache::CacheConfig;
use crate::server::local_cache::testing::{FakeDisk, Quirk};

const GIB: u64 = 1 << 30;

/// A writer whose bytes the test reads back: the operator's stderr.
#[derive(Clone, Default)]
struct Stderr(Arc<Mutex<Vec<u8>>>);

impl Stderr {
    fn text(&self) -> String {
        let bytes = self.0.lock().expect("the buffer is not poisoned").clone();
        String::from_utf8(bytes).expect("the lines are text")
    }
}

impl Write for Stderr {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut held = self.0.lock().expect("the buffer is not poisoned");
        held.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The settings of a build node under `dir` whose `[cache]` root is `root`, with `budget`.
fn node(dir: &TestDir, root: &Path, budget: &str) -> CacheSettings {
    let table = format!("root = \"{}\"\nbudget = \"{budget}\"", root.display());
    cache_settings(&build_node_file(
        dir.path(),
        "http://192.0.2.1:9000",
        &table,
    ))
}

/// A disk whose file system is `total` bytes with `free` of them free.
fn disk(total: u64, free: u64) -> FakeDisk {
    let disk = FakeDisk::new();
    disk.set_space(total, free);
    disk
}

/// The message of the refusal of `settings` on `disk`.
fn refusal(settings: &CacheSettings, disk: &FakeDisk) -> String {
    match stack::check(settings, disk) {
        Ok(()) => panic!("the check passes"),
        Err(why) => why.to_string(),
    }
}

/// A read path of `budget` bytes at `/srv/cache`.
fn read_path(budget: u64) -> ReadPath {
    ReadPath {
        root: PathBuf::from("/srv/cache"),
        budget,
        shared: false,
        boot: BootSource::system(),
    }
}

/// Asserts that a root that is a file is refused, naming `cache.root` and the file, by the check
/// and by `--check-config`, before anything is made.
#[test]
fn a_root_that_is_a_file_is_refused() {
    let dir = TestDir::under(std::env::temp_dir(), "tscheck-file");
    let root = dir.path().join("file");
    std::fs::write(&root, b"not a directory").unwrap();
    let settings = node(&dir, &root, "1GiB");
    let why = format!(
        "cache.root: {}/packs-v2 cannot be made: {} is not a directory",
        root.display(),
        root.display()
    );
    assert_eq!(refusal(&settings, &disk(1 << 40, 1 << 39)), why);
    let checked = checked(&Settings::Cache(Box::new(settings)));
    assert_eq!(checked.err().unwrap().to_string(), why);
}

/// Asserts that a root that does not exist yet is judged by the directory above it: one this user
/// may not write in is refused, naming it and what the system said; one it may write in passes,
/// and nothing is made by the check. The mode is put back before anything is asserted, so a
/// failure leaves no directory the test's own cleanup cannot remove.
#[test]
fn a_root_this_user_may_not_make_is_refused_and_one_it_may_is_not_made() {
    let dir = TestDir::under(std::env::temp_dir(), "tscheck-mode");
    let above = dir.path().join("above");
    std::fs::create_dir(&above).unwrap();
    let root = above.join("cache");
    let settings = node(&dir, &root, "1GiB");
    let roomy = disk(1 << 40, 1 << 39);
    std::fs::set_permissions(&above, std::fs::Permissions::from_mode(0o500)).unwrap();
    let why = stack::check(&settings, &roomy)
        .err()
        .map(|why| why.to_string());
    std::fs::set_permissions(&above, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        why.as_deref(),
        Some(
            format!(
                "cache.root: {}/packs-v2 cannot be made or written: this user may not write in \
                 {} (Permission denied (os error 13))",
                root.display(),
                above.display()
            )
            .as_str()
        )
    );
    stack::check(&settings, &roomy).unwrap();
    assert!(!root.exists());
}

/// Asserts that the farm's budgets (185 GiB of `cache.budget` and 185 GiB of
/// `local_cache.budget`, on one file system of 210 GiB, less its floor of 10 percent free) are
/// refused, naming both and the file system, and that 90 GiB of each fit.
#[test]
fn budgets_on_one_file_system_that_do_not_fit_it_are_refused() {
    let dir = TestDir::under(std::env::temp_dir(), "tscheck-farm");
    let root = dir.path().join("cache");
    let mut settings = node(&dir, &root, "185GiB");
    settings.cache.budget = 185 * GIB;
    let farm = disk(210 * GIB, 200 * GIB);
    assert_eq!(
        refusal(&settings, &farm),
        format!(
            "cache.budget: 198642237440 bytes and local_cache.budget's 198642237440 bytes, whose \
             path is on the same file system, are more than the 225485783040 bytes of the file \
             system at {} less local_cache.free_floor of 10 percent",
            dir.path().display()
        )
    );
    let mut fits = node(&dir, &root, "90GiB");
    fits.cache.budget = 90 * GIB;
    stack::check(&fits, &farm).unwrap();
}

/// Asserts that a build node without `[cache]` has one budget, which its read path shares with the
/// local cache: with the farm's 185 GiB of `local_cache.budget` on one file system of 210 GiB
/// (where a `[cache]` of 185 GiB beside it is refused, above), the check passes and says nothing,
/// for the local cache's start judges that one budget against the file system; and that
/// `packs-v2/` under `local_cache.path` is still checked, a path this user may not write in
/// refused naming `local_cache.path`.
#[test]
fn one_budget_shared_with_the_local_cache_is_not_summed() {
    let dir = TestDir::under(std::env::temp_dir(), "tscheck-shared");
    let mut settings = cache_settings(&build_node_file(dir.path(), "http://192.0.2.1:9000", ""));
    settings.cache.budget = 185 * GIB;
    let read = settings.read_path.clone().unwrap();
    assert!(read.shared);
    assert_eq!(read.root, settings.cache.path);
    let farm = disk(210 * GIB, 200 * GIB);
    let stderr = Stderr::default();
    with_default(LineLog::new(stderr.clone(), Level::INFO), || {
        stack::check(&settings, &farm).unwrap();
        stack::check(&settings, &disk(0, 0)).unwrap();
    });
    assert_eq!(stderr.text(), "");
    let above = dir.path().join("above");
    std::fs::create_dir(&above).unwrap();
    let mut closed = settings;
    closed.read_path.as_mut().unwrap().root = above.join("cache");
    std::fs::set_permissions(&above, std::fs::Permissions::from_mode(0o500)).unwrap();
    let why = stack::check(&closed, &farm)
        .err()
        .map(|why| why.to_string());
    std::fs::set_permissions(&above, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        why,
        Some(format!(
            "local_cache.path: {}/cache/packs-v2 cannot be made or written: this user may not \
             write in {} (Permission denied (os error 13))",
            above.display(),
            above.display()
        ))
    );
}

/// Asserts that `cache.budget` alone is judged when `local_cache.path` is on another file system:
/// 185 GiB fit 210 GiB less 10 percent, whatever `local_cache.budget` is, and 200 GiB do not;
/// summed, the same 185 GiB with 185 GiB do not fit.
#[test]
fn a_budget_on_its_own_file_system_is_judged_alone() {
    let local = CacheConfig::new("/srv/old", 185 * GIB, Vec::new());
    let at = Path::new("/srv/cache");
    budgets(&read_path(185 * GIB), &local, false, 210 * GIB, at).unwrap();
    let alone = budgets(&read_path(200 * GIB), &local, false, 210 * GIB, at);
    assert_eq!(
        alone.err().unwrap().to_string(),
        "cache.budget: 214748364800 bytes are more than the 225485783040 bytes of the file system \
         at /srv/cache less local_cache.free_floor of 10 percent"
    );
    assert!(budgets(&read_path(185 * GIB), &local, true, 210 * GIB, at).is_err());
}

/// Asserts that a file system whose size cannot be read, or that reports 0 bytes, is not judged,
/// and that each says so on stderr, word for word; and that a file without `[cache]` checks
/// nothing.
#[test]
fn a_file_system_of_unknown_size_is_not_judged() {
    let dir = TestDir::under(std::env::temp_dir(), "tscheck-unknown");
    let root = dir.path().join("cache");
    let settings = node(&dir, &root, "185GiB");
    let failing = FakeDisk::new();
    failing.set(Quirk::SpaceFails);
    let stderr = Stderr::default();
    with_default(LineLog::new(stderr.clone(), Level::INFO), || {
        stack::check(&settings, &disk(0, 0)).unwrap();
        stack::check(&settings, &failing).unwrap();
    });
    let at = dir.path().display();
    assert_eq!(
        stderr.text(),
        format!(
            "tierstore: warning: the file system of cache.root at {at}: the file system reports a \
             size of 0 bytes; cache.budget is not checked against it\n\
             tierstore: warning: the file system of cache.root at {at}: its size could not be \
             read: permission denied; cache.budget is not checked against it\n"
        )
    );
    let mut without = settings;
    without.read_path = None;
    stack::check(&without, &disk(1, 0)).unwrap();
}
