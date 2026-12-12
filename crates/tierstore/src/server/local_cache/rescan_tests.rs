//! The first take of the write role after a read-only open: it reads again only the directories
//! of objects that changed since the open, keeps the open's reading of the others, and is as the
//! take that read every directory in all that it leaves on the disk and in the index.
//!
//! `Rig::cache`, which takes no lock, stands for the process that holds the directory and writes
//! to it, and `Rig::locked` makes the caches whose mode the lock decides. The tree is stamped with
//! a time long past (`testing::age`) and the cache's clock is set after it, so that the open notes
//! the directories it reads as settled; a test that wants a directory not noted sets the clock
//! nearer.

use std::collections::HashSet;
use std::io::{self, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::Path;
use tracing::Level;
use tracing::subscriber::with_default;

use super::super::hold::{Taken, Trace};
use super::super::layout::{Origin, Sidecar, data_path, digits_of, leaves, meta_path, name_of};
use super::super::metrics::Counters;
use super::super::testing::{Rig, age, digest, pattern};
use super::super::{LocalCache, Tick};
use super::{SETTLED_MS, open_index};
use crate::server::build_info::stderr_log::LineLog;
use crate::{Backend, Clock, Op};

/// A time of the cache's clock long after the time `testing::age` stamps the tree with.
const LATER_MS: u64 = 4_000_000_000_000;

/// The keys the holder fills before the open.
fn keys(count: usize) -> Vec<String> {
    (0..count).map(|n| format!("cas/b/o{n}")).collect()
}

/// A rig whose holder (`Rig::cache`) filled `keys`, each of 30 bytes.
async fn filled(name: &str, keys: &[String]) -> Rig {
    let rig = Rig::writing(name);
    for key in keys {
        rig.put(key, &pattern(30)).await;
        let _ = rig.cache.get(key, None).await.unwrap();
    }
    rig
}

/// Stamps the tree long past and sets the clock after it: what the open reads is settled.
fn settle(rig: &Rig) {
    age(&rig.config.path);
    rig.clock.set(LATER_MS);
}

/// The four digits of the directory of `key`'s files.
fn dir_of(key: &str) -> [u8; 4] {
    digits_of(&name_of(key).hex).unwrap()
}

/// The directories of objects under the rig's directory.
fn dirs(rig: &Rig) -> usize {
    leaves(&rig.config.path).len()
}

/// The keys of `keys` whose files are in one of `changed`.
fn in_dirs(keys: &[String], changed: &HashSet<[u8; 4]>) -> usize {
    keys.iter()
        .filter(|key| changed.contains(&dir_of(key)))
        .count()
}

/// Reads `key` through `cache` and asserts it is a hit: its bytes, and no read of the upstream.
async fn hit(rig: &Rig, cache: &LocalCache, key: &str) {
    let before = rig.calls_on(Op::Get, key);
    assert_eq!(cache.get(key, None).await.unwrap(), pattern(30), "{key}");
    assert_eq!(
        rig.calls_on(Op::Get, key),
        before,
        "{key} was read upstream"
    );
}

/// The directories of objects of a rig made unlistable (mode 0311) while it lives: they can be
/// passed through and their files opened, not listed. Dropped, also when the test fails first, it
/// gives them back mode 0755, so that the scratch directory can be removed.
struct Unlisted(Vec<std::path::PathBuf>);

impl Unlisted {
    fn new(rig: &Rig) -> Self {
        let dirs: Vec<_> = leaves(&rig.config.path)
            .into_iter()
            .map(|leaf| leaf.path)
            .collect();
        for dir in &dirs {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o311)).unwrap();
        }
        Self(dirs)
    }
}

impl Drop for Unlisted {
    fn drop(&mut self) {
        for dir in &self.0 {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755));
        }
    }
}

/// Asserts that the first take after a read-only open reads again only the directories the holder
/// changed since the open (one it published an object into, one it removed an object from), and
/// the objects in them; that the index it makes holds the object published after the open and not
/// the one removed, and every other object, each served as a hit; and that the take of the next
/// lock after it reads every directory. It would catch a take that reads every sidecar of the
/// cache again (the window of the hand-over as long as the cache is large), one that misses a
/// publish or keeps a removed object of a changed directory, and one that trusts a reading older
/// than its own time as the holder.
#[tokio::test]
async fn the_first_take_reads_again_only_the_directories_that_changed_since_the_open() {
    let mut keys = keys(48);
    let rig = filled("tscache-rescan-changed", &keys).await;
    let holder = rig.locked();
    settle(&rig);
    let reader = rig.locked();
    assert_eq!(reader.held(), (48 * 30, 48));

    // The holder publishes one more object and removes one, after the open.
    let (new, gone) = ("cas/b/new".to_owned(), keys.remove(7));
    rig.put(&new, &pattern(30)).await;
    let _ = rig.cache.get(&new, None).await.unwrap();
    rig.cache.delete(&gone).await.unwrap();
    assert!(!rig.has_file(&gone));
    keys.push(new.clone());

    let changed: HashSet<[u8; 4]> = [dir_of(&new), dir_of(&gone)].into();
    let dirs_now = dirs(&rig);
    drop(holder);
    assert_eq!(reader.tick().unwrap(), Tick::Took);
    assert_eq!(
        reader.last_take(),
        Some(Taken {
            dirs: dirs_now,
            read_dirs: changed.len(),
            read_objects: in_dirs(&keys, &changed),
        })
    );
    assert_eq!(reader.held(), (48 * 30, 48));
    for key in &keys {
        hit(&rig, &reader, key).await;
    }
    assert!(
        reader.get(&gone, None).await.is_err(),
        "deleted at the upstream"
    );

    // The lock file replaced and taken again: this cache held the directory since its open. The
    // take that reads the directory is under test, so the saved index the reader wrote at its
    // take is removed: it would be loaded instead.
    std::fs::remove_file(rig.config.path.join("index")).unwrap();
    std::fs::remove_file(rig.config.path.join(".lock")).unwrap();
    let other = rig.locked();
    assert_eq!(reader.tick().unwrap(), Tick::Lost);
    drop(other);
    assert_eq!(reader.tick().unwrap(), Tick::Took);
    let every = dirs(&rig);
    let taken = reader.last_take().unwrap();
    assert_eq!((taken.dirs, taken.read_dirs), (every, every));
    assert_eq!(taken.read_objects, 48);
}

/// Asserts that the take does not list a directory that did not change since the open: every
/// directory of objects is made unreadable (it can be passed through, not listed) after the open,
/// and the take still indexes every object, each a hit. It would catch a take that lists the
/// directories again, which here finds no object and starts cold.
#[tokio::test]
async fn a_take_lists_no_directory_that_did_not_change_since_the_open() {
    let keys = keys(24);
    let rig = filled("tscache-rescan-unlisted", &keys).await;
    let holder = rig.locked();
    settle(&rig);
    let reader = rig.locked();
    let unlisted = Unlisted::new(&rig);
    drop(holder);
    assert_eq!(reader.tick().unwrap(), Tick::Took);
    assert_eq!(reader.last_take().unwrap().read_dirs, 0);
    assert_eq!(reader.held(), (24 * 30, 24));
    for key in &keys {
        hit(&rig, &reader, key).await;
    }
    drop(unlisted);
}

/// Asserts the margin by which a directory must be older than the open's clock to be noted: a
/// directory whose last change was less than `SETTLED_MS` before the clock when the open read it is
/// read again at the take, and one exactly `SETTLED_MS` before is not. It would catch a take that
/// trusts a directory the holder may have changed in the same tick of the file system's clock as
/// the open read it, and a margin that is not the one documented.
#[tokio::test]
async fn a_directory_changed_within_the_margin_before_the_open_is_read_again() {
    for (name, before, read) in [
        ("tscache-rescan-margin-in", SETTLED_MS - 1, true),
        ("tscache-rescan-margin-at", SETTLED_MS, false),
    ] {
        let keys = keys(4);
        let rig = filled(name, &keys).await;
        let holder = rig.locked();
        age(&rig.config.path);
        let leaf = leaves(&rig.config.path).remove(0).path;
        let changed = std::fs::metadata(&leaf).unwrap().mtime();
        let changed_ms = u64::try_from(changed).unwrap() * 1000;
        rig.clock.set(changed_ms + before);
        let reader = rig.locked();
        drop(holder);
        assert_eq!(reader.tick().unwrap(), Tick::Took);
        let taken = reader.last_take().unwrap();
        let expected = if read { (dirs(&rig), 4) } else { (0, 0) };
        assert_eq!((taken.read_dirs, taken.read_objects), expected, "{name}");
        assert_eq!(reader.held(), (4 * 30, 4), "{name}");
    }
}

/// Asserts that a directory the open found not whole (a sidecar whose data file is not linked, a
/// data file with no sidecar: the middle of a publish of the holder, or what one that ended left)
/// is read again at the take though it did not change, and what is not whole in it is deleted and
/// counted, that a directory whose names are not those of a directory of objects is read again
/// too, and that the other directories are not read. It would catch a take that keeps the open's
/// reading of such a directory and leaves its files for good.
#[tokio::test]
async fn a_directory_the_open_found_not_whole_is_read_again_and_cleaned() {
    let keys = keys(6);
    let rig = filled("tscache-rescan-half", &keys).await;
    let root = rig.config.path.clone();
    let holder = rig.locked();
    let (half, lone) = (
        format!("aabb{}", "0".repeat(60)),
        format!("ccdd{}", "0".repeat(60)),
    );
    let write = |path: &Path, bytes: &[u8]| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    };
    write(&meta_path(&root, &half), b"{}");
    write(&data_path(&root, &lone), b"no sidecar");
    // Directories whose names are not two digits each, and a file where a directory would be.
    let objects = root.join("obj");
    for stray in ["zz/aa", "stray/aa"] {
        std::fs::create_dir_all(objects.join(stray)).unwrap();
    }
    write(&objects.join("ab").join("note"), b"not a directory");
    settle(&rig);
    let reader = rig.locked();
    drop(holder);
    assert_eq!(reader.tick().unwrap(), Tick::Took);
    let taken = reader.last_take().unwrap();
    let changed: HashSet<[u8; 4]> = [*b"aabb", *b"ccdd"].into();
    let read = (changed.len() + 2, in_dirs(&keys, &changed));
    assert_eq!((taken.read_dirs, taken.read_objects), read);
    assert_eq!(reader.counters().discarded_at_start(), 2);
    assert!(!meta_path(&root, &half).exists());
    assert!(!data_path(&root, &lone).exists());
    assert_eq!(reader.held(), (6 * 30, 6));
}

/// Asserts that an object deleted through the read-only cache, in a directory that did not change,
/// has its files removed at the take and is not in the index, though the take read no directory;
/// and that more deletes than the cache notes remove every object, in the directories it did not
/// read too. It would catch a take that keeps the holder's files of a deleted name it did not list
/// (a later fill of that name finds the old data file and indexes it under the new sidecar), and
/// one that trusts any object after it lost count of the deletes.
#[tokio::test]
async fn names_deleted_through_the_read_only_cache_are_removed_where_nothing_changed() {
    let keys = keys(8);
    let rig = filled("tscache-rescan-deleted", &keys).await;
    let holder = rig.locked();
    settle(&rig);
    let reader = rig.locked();
    reader.delete(&keys[3]).await.unwrap();
    assert!(
        rig.has_file(&keys[3]),
        "the holder's files stay while read-only"
    );
    drop(holder);
    assert_eq!(reader.tick().unwrap(), Tick::Took);
    assert_eq!(reader.last_take().unwrap().read_dirs, 0);
    assert!(!rig.has_file(&keys[3]));
    assert!(!meta_path(&rig.config.path, &name_of(&keys[3]).hex).exists());
    assert_eq!(reader.held(), (7 * 30, 7));

    let rig = filled("tscache-rescan-overflow", &keys).await;
    let holder = rig.locked();
    settle(&rig);
    let reader = rig.locked_with(|config| config.forget_limit = 1);
    reader.delete(&keys[0]).await.unwrap();
    reader.delete(&keys[1]).await.unwrap();
    drop(holder);
    assert_eq!(reader.tick().unwrap(), Tick::Took);
    assert_eq!(reader.held(), (0, 0));
    for key in &keys {
        assert!(!rig.has_file(key), "{key}");
        assert!(
            !meta_path(&rig.config.path, &name_of(key).hex).exists(),
            "{key}"
        );
    }
}

/// Asserts that a directory gone since the open takes its objects out of the index, and one made
/// since is read. It would catch a take that keeps the objects of a directory it no longer finds,
/// and one that reads only the directories the open noted.
#[tokio::test]
async fn a_directory_gone_or_new_since_the_open() {
    let mut keys = keys(8);
    let rig = filled("tscache-rescan-dirs", &keys).await;
    let holder = rig.locked();
    settle(&rig);
    let reader = rig.locked();
    let alone = |key: &String| {
        keys.iter()
            .filter(|other| dir_of(other) == dir_of(key))
            .count()
            == 1
    };
    let at = keys.iter().position(alone).unwrap();
    let gone = keys.remove(at);
    std::fs::remove_dir_all(rig.file(&gone).parent().unwrap()).unwrap();
    let fresh = |key: &String| {
        keys.iter()
            .chain([&gone])
            .all(|old| dir_of(old) != dir_of(key))
    };
    let new = (0..)
        .map(|n| format!("cas/b/fresh{n}"))
        .find(fresh)
        .unwrap();
    rig.put(&new, &pattern(30)).await;
    let _ = rig.cache.get(&new, None).await.unwrap();
    keys.push(new.clone());
    drop(holder);
    assert_eq!(reader.tick().unwrap(), Tick::Took);
    let taken = reader.last_take().unwrap();
    assert_eq!((taken.read_dirs, taken.read_objects), (1, 1));
    assert_eq!(reader.held(), (8 * 30, 8));
    hit(&rig, &reader, &new).await;
    let before = rig.calls_on(Op::Get, &gone);
    assert_eq!(reader.get(&gone, None).await.unwrap(), pattern(30));
    assert!(
        rig.calls_on(Op::Get, &gone) > before,
        "a miss, read from the upstream"
    );
}

/// Asserts that an entry of a key of the previous release's fills makes its directory one the
/// open does not note: the take reads it again and gives the entry the name of its digest, as the
/// take that read every directory did; and that where the digest's name is held already, by an
/// object in a directory the take does not read, the old entry is removed and not renamed over
/// it. It would catch a take that keeps the old name, which the file system's reads no longer
/// look under, and one that renames an old entry over an object it kept from the open.
#[tokio::test]
async fn a_directory_with_an_old_fill_entry_is_read_again_and_the_entry_renamed() {
    let keys = keys(3);
    let rig = filled("tscache-rescan-old-fill", &keys).await;
    let root = rig.config.path.clone();
    let holder = rig.locked();
    let body = pattern(40);
    let sha256 = digest(&body);
    let key = format!("_tiering/fill/{sha256}");
    let old = name_of(&key).hex;
    std::fs::create_dir_all(data_path(&root, &old).parent().unwrap()).unwrap();
    std::fs::write(data_path(&root, &old), &body).unwrap();
    let sidecar = Sidecar {
        key: key.clone(),
        size: 40,
        sha256: sha256.clone(),
        tag: "tag".to_owned(),
        modified: 0,
        origin: Origin::Object,
    };
    std::fs::write(
        meta_path(&root, &old),
        serde_json::to_vec(&sidecar).unwrap(),
    )
    .unwrap();
    settle(&rig);
    let reader = rig.locked();
    drop(holder);
    assert_eq!(reader.tick().unwrap(), Tick::Took);
    let taken = reader.last_take().unwrap();
    let changed: HashSet<[u8; 4]> = [digits_of(&old).unwrap()].into();
    assert_eq!(taken.read_dirs, 1);
    assert_eq!(taken.read_objects, 1 + in_dirs(&keys, &changed));
    assert!(!data_path(&root, &old).exists());
    assert_eq!(std::fs::read(data_path(&root, &sha256)).unwrap(), body);
    assert_eq!(reader.held(), (3 * 30 + 40, 4));

    // The digest's name held already, in a directory the take does not read: the old entry goes.
    let rig = filled("tscache-rescan-old-fill-held", &keys).await;
    let root = rig.config.path.clone();
    let whole = format!("cas/l/{sha256}");
    rig.put(&whole, &body).await;
    let _ = rig.cache.get(&whole, None).await.unwrap();
    let holder = rig.locked();
    std::fs::create_dir_all(data_path(&root, &old).parent().unwrap()).unwrap();
    std::fs::write(data_path(&root, &old), &body).unwrap();
    std::fs::write(
        meta_path(&root, &old),
        serde_json::to_vec(&sidecar).unwrap(),
    )
    .unwrap();
    settle(&rig);
    let reader = rig.locked();
    drop(holder);
    assert_eq!(reader.tick().unwrap(), Tick::Took);
    assert!(!data_path(&root, &old).exists());
    assert!(!meta_path(&root, &old).exists());
    assert_eq!(reader.held(), (3 * 30 + 40, 4));
    assert_eq!(reader.counters().discarded_at_start(), 1);
}

/// A clock the test moves: each reading moves it on by `step` milliseconds after it is read, and
/// `advance` moves it by hand.
struct Ticking {
    now: AtomicU64,
    step: AtomicU64,
}

impl Ticking {
    fn advance(&self, millis: u64) {
        let _ = self.now.fetch_add(millis, Ordering::SeqCst);
    }
}

impl Clock for Ticking {
    fn now(&self) -> u64 {
        let step = self.step.load(Ordering::SeqCst);
        self.now.fetch_add(step, Ordering::SeqCst)
    }
}

/// The lines the cache says on stderr, as the binary's subscriber writes them.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Lines {
    /// The lines that speak of the cache at `path`.
    fn of(&self, path: &Path) -> Vec<String> {
        let bytes = self.0.lock().unwrap().clone();
        let text = String::from_utf8(bytes).unwrap();
        let about = format!("local cache at {}:", path.display());
        text.lines()
            .filter(|line| line.contains(&about))
            .map(str::to_owned)
            .collect()
    }
}

impl Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Asserts the lines the read-only open and the take say on stderr, word for word, on a clock the
/// test moves: the open's count of objects, directories and directories noted, and the time its
/// reading took (the clock moves a second at each of its readings: before, at the listing, after);
/// the take's count of objects, of objects and directories read again, of directories and of
/// entries by extents, the whole time of the take (30 ms in its round, 7 ms in the store's call
/// before it said read-write) and the time of the store's call alone. It would catch a line that
/// says another count than the take read, a time measured from another point, and a line that is
/// not said.
#[tokio::test]
async fn the_open_and_the_take_say_what_they_read_and_how_long_it_took() {
    let keys = keys(3);
    let rig = filled("tscache-rescan-lines", &keys).await;
    let holder = rig.locked();
    age(&rig.config.path);
    let clock = Arc::new(Ticking {
        now: AtomicU64::new(LATER_MS),
        step: AtomicU64::new(1000),
    });
    let lines = Lines::default();
    let upstream: Arc<dyn Backend> = rig.upstream.clone();
    let (config, disk, ticking) = (rig.config.clone(), rig.disk.clone(), clock.clone());
    let reader = with_default(LineLog::new(lines.clone(), Level::INFO), || {
        LocalCache::open_locked(config, upstream, disk, ticking).unwrap()
    });
    let dirs = dirs(&rig);
    clock.step.store(0, Ordering::SeqCst);
    let (round, store) = (clock.clone(), clock.clone());
    reader.inner.set_trace(Trace {
        promote_round: Some(Arc::new(move || round.advance(30))),
        ..Trace::default()
    });
    reader.before_read_write(Box::new(move || {
        store.advance(7);
        true
    }));
    drop(holder);
    let took = with_default(LineLog::new(lines.clone(), Level::INFO), || reader.tick());
    assert_eq!(took.unwrap(), Tick::Took);
    let path = rig.config.path.display();
    assert_eq!(
        lines.of(&rig.config.path),
        [
            format!(
                "tierstore: local cache at {path}: read read-only: 3 objects in {dirs} \
                 directories in 2000 ms, {dirs} of them noted for the take of the write role"
            ),
            format!(
                "tierstore: local cache at {path}: took the write role in 37 ms: 3 objects, 0 of \
                 them read from 0 of {dirs} directories of objects (the rest as the open read \
                 them), 0 entries by extents; the stores beside it read the directory in 7 ms of \
                 that; the saved index was not loaded: there is none"
            ),
        ]
    );
}

/// Asserts the line the open of a cache that may write to its directory says on stderr, word for
/// word, on a clock the test moves a second at each of its readings: the parts of the open in
/// order, each with the time it took, then the whole time. With no saved index the open reads the
/// directory, and the line names the read of the saved index, the emptying of `.stage/`, the read
/// of `obj/`, that of `extents-v1/` and the making of the index; with a saved index that holds
/// what the directory does, it names the read of the saved index, `.stage/` and the index, and no
/// read of `obj/`. Catches a part left out or said in another order, a part timed from another
/// point, and a whole time that is not the sum of its parts.
#[tokio::test]
async fn the_writable_open_says_how_long_each_of_its_parts_took() {
    let keys = keys(3);
    let rig = filled("tscache-rescan-parts", &keys).await;
    let clock = Ticking {
        now: AtomicU64::new(LATER_MS),
        step: AtomicU64::new(1000),
    };
    let (root, counters) = (rig.config.path.clone(), Counters::default());
    let lines = Lines::default();
    let opened = with_default(LineLog::new(lines.clone(), Level::INFO), || {
        open_index(&rig.config, &counters, &clock, true).unwrap()
    });
    assert!(!opened.loaded);
    assert_eq!(opened.index.len(), 3);

    rig.cache.inner.save_index(true);
    let opened = with_default(LineLog::new(lines.clone(), Level::INFO), || {
        open_index(&rig.config, &counters, &clock, true).unwrap()
    });
    assert!(opened.loaded);
    assert_eq!(opened.index.len(), 3);
    let path = root.display();
    assert_eq!(
        lines.of(&root),
        [
            format!(
                "tierstore: local cache at {path}: read the directory: 3 objects and 0 entries by \
                 extents in 6000 ms (the saved index 1000 ms, .stage/ 1000 ms, obj/ 1000 ms, \
                 extents-v1/ 1000 ms, the index 1000 ms); the saved index was not loaded: there \
                 is none"
            ),
            format!(
                "tierstore: local cache at {path}: loaded the saved index: 3 objects and 0 \
                 entries by extents in 4000 ms (the saved index 1000 ms, .stage/ 1000 ms, the \
                 index 1000 ms); their files are checked at their first use and behind the serving"
            ),
        ]
    );
}
