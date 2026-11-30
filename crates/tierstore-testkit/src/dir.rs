//! [`TestDir`]: a scratch directory a test owns, removed when it is dropped.
//!
//! Tests used to make `<root>/<name>-<pid>` and never remove it, so every run left a
//! directory per test behind. A `TestDir` is unique per test (name, process id and a
//! counter), exists from [`TestDir::under`] on, and is removed on drop, except when the
//! thread is panicking and `TIERSTORE_KEEP_TMP` is set (a failed test's files are then left
//! for a person to read; the path is printed to stderr).
//!
//! Drop order matters when a test starts processes that write into the directory: a
//! `TestDir` drops after every local declared after it, so declare it first and the
//! processes (their guards reaped on drop) are gone before the directory is removed.
//!
//! A Unix socket's path has a short limit (107 bytes on Linux, 103 on macOS), and the scratch
//! root of a build in a deep checkout can pass it on its own. [`TestDir::for_socket`] makes the
//! directory under the first of several roots where the socket's path still binds.

use std::ops::Deref;
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// A root whose directories leave room for a Unix socket's path on every system the tests run on.
/// `TMPDIR` of a Mac is 48 bytes long before the name of a test, which leaves too little of the 103
/// bytes of a socket's path there for a socket whose path has a fixed tail (the tests that stand
/// for a host root). Such a test passes [`std::env::temp_dir`] and then this root to
/// [`TestDir::for_socket`], which takes the first where the path binds, so that this one is used
/// only where the first is too long.
pub const SHORT_ROOT: &str = "/tmp";

/// The variable that keeps the directory of a test that panicked.
pub const KEEP_ENV: &str = "TIERSTORE_KEEP_TMP";

/// A directory removed (with everything in it) on drop.
#[derive(Debug)]
pub struct TestDir {
    path: PathBuf,
}

impl TestDir {
    /// A new, empty directory `<root>/<name>-<pid>-<n>`, making `root` if needed.
    /// Integration tests pass `env!("CARGO_TARGET_TMPDIR")`; a unit test, which gets no
    /// such variable, passes [`std::env::temp_dir`].
    ///
    /// # Panics
    /// If the directory cannot be made (a test cannot go on without it).
    #[must_use]
    pub fn under(root: impl AsRef<Path>, name: &str) -> Self {
        Self::make(root.as_ref().join(unique(name)))
    }

    /// A new, empty directory `<root>/<name>-<pid>-<n>` for a Unix socket called `file`, and the
    /// socket's path in it, under the first of `roots` where that path is short enough to bind
    /// (the platform's own rule, as [`SocketAddr::from_pathname`] applies it). Tests pass
    /// [`std::env::temp_dir`] and then `env!("CARGO_TARGET_TMPDIR")` (a unit test, which has no
    /// such variable, [`SHORT_ROOT`]), so that a long value of either is passed over for the other.
    ///
    /// # Panics
    /// If under none of `roots` the path fits, naming each path it tried; or as [`Self::under`].
    #[must_use]
    pub fn for_socket(roots: &[&Path], name: &str, file: &str) -> (Self, PathBuf) {
        let dir = unique(name);
        let tried: Vec<(PathBuf, PathBuf)> = roots
            .iter()
            .map(|root| {
                let made = root.join(&dir);
                let socket = made.join(file);
                (made, socket)
            })
            .collect();
        let Some((made, socket)) = tried
            .iter()
            .find(|(_, socket)| SocketAddr::from_pathname(socket).is_ok())
        else {
            let sockets: Vec<&PathBuf> = tried.iter().map(|(_, socket)| socket).collect();
            panic!("no root gives a Unix socket path short enough to bind: tried {sockets:?}");
        };
        (Self::make(made.clone()), socket.clone())
    }

    /// Makes `path` an empty directory and owns it.
    fn make(path: PathBuf) -> Self {
        // Absent unless an earlier process of this pid left it.
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path)
            .unwrap_or_else(|e| panic!("make test dir {}: {e}", path.display()));
        Self { path }
    }

    /// The directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// `<name>-<pid>-<n>`, with `n` counting the directories this process named.
fn unique(name: &str) -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    format!("{name}-{}-{n}", std::process::id())
}

impl Deref for TestDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    #[expect(
        clippy::disallowed_methods,
        clippy::disallowed_macros,
        reason = "the keep-on-failure variable is set by a person reading a failed test, not \
                  configuration of the code under test; a drop has no flags to read, and it \
                  tells that person on standard error"
    )]
    fn drop(&mut self) {
        if std::thread::panicking() && std::env::var_os(KEEP_ENV).is_some() {
            eprintln!("{KEEP_ENV} set: keeping {}", self.path.display());
            return;
        }
        match std::fs::remove_dir_all(&self.path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("could not remove test dir {}: {e}", self.path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The root of the directories these tests make.
    fn root() -> PathBuf {
        std::env::temp_dir()
    }

    /// Catches a directory that is not made by `under`, or that the `Deref` and `AsRef` views
    /// do not name: all three are the one path, and it exists.
    #[test]
    fn a_new_dir_exists_and_every_view_names_it() {
        let dir = TestDir::under(root(), "testkit-views");
        assert!(dir.path().is_dir());
        assert_eq!(&*dir, dir.path());
        assert_eq!(dir.as_ref(), dir.path());
    }

    /// Catches a drop that leaves the directory, or one that fails on a directory that is
    /// already gone: the first is removed, the second drops quietly.
    #[test]
    fn a_dropped_dir_is_removed_and_a_missing_one_drops_quietly() {
        let dir = TestDir::under(root(), "testkit-drop");
        let path = dir.path().to_owned();
        drop(dir);
        assert!(!path.exists());

        let gone = TestDir::under(root(), "testkit-gone");
        std::fs::remove_dir_all(gone.path()).unwrap();
        drop(gone);
    }

    /// Catches a drop that panics when the path cannot be removed as a directory: a file put
    /// in its place makes the removal fail, and the drop only reports it.
    #[test]
    fn a_dir_that_cannot_be_removed_is_reported_not_panicked_on() {
        let dir = TestDir::under(root(), "testkit-file");
        let path = dir.path().to_owned();
        std::fs::remove_dir_all(&path).unwrap();
        std::fs::write(&path, b"not a directory").unwrap();
        drop(dir);
        assert!(path.is_file());
        std::fs::remove_file(&path).unwrap();
    }

    /// Catches an `under` that goes on without its directory: under a root that is a file the
    /// directory cannot be made, and `under` panics naming it.
    #[test]
    #[should_panic(expected = "make test dir")]
    fn a_dir_that_cannot_be_made_panics() {
        let file = TestDir::under(root(), "testkit-root");
        let not_a_dir = file.path().join("plain");
        std::fs::write(&not_a_dir, b"").unwrap();
        let _ = TestDir::under(&not_a_dir, "inside");
    }

    /// A root under which no socket path binds: longer than any platform's limit on its own.
    fn too_long() -> PathBuf {
        root().join("r".repeat(200))
    }

    /// Catches a socket directory made under a root where the socket cannot bind, or a socket
    /// path that is not in the directory: with a too-long root first, the directory is made
    /// under the second, the long root is never made, the socket binds there, and the drop
    /// removes the directory with the socket in it.
    #[test]
    fn a_socket_dir_is_made_under_the_first_root_where_its_socket_binds() {
        let base = TestDir::under(root(), "tk-sock");
        let long = too_long();
        let (dir, socket) = TestDir::for_socket(&[&long, base.path()], "tk-s", "c.sock");
        assert_eq!(dir.path().parent(), Some(base.path()));
        assert_eq!(socket, dir.path().join("c.sock"));
        assert!(dir.path().is_dir());
        assert!(!long.exists());
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        drop(listener);
        let made = dir.path().to_owned();
        drop(dir);
        assert!(!made.exists());
    }

    /// Catches a choice that skips a root where the socket binds: of two that fit, the first is
    /// taken and nothing is made under the second.
    #[test]
    fn of_two_roots_that_fit_the_first_is_taken() {
        let first = TestDir::under(root(), "tk-first");
        let second = TestDir::under(root(), "tk-second");
        let (dir, socket) = TestDir::for_socket(&[first.path(), second.path()], "tk-s", "c.sock");
        assert_eq!(dir.path().parent(), Some(first.path()));
        assert_eq!(socket.parent(), Some(dir.path()));
        assert_eq!(std::fs::read_dir(second.path()).unwrap().count(), 0);
    }

    /// Catches a short root that is not a directory, or that leaves no room for a socket: it
    /// exists, and the socket path of a test directory named with sixty bytes binds under it.
    #[test]
    fn the_short_root_is_a_directory_with_room_for_a_socket_path() {
        let root = Path::new(SHORT_ROOT);
        assert!(root.is_dir());
        let socket = root.join("x".repeat(60)).join("c.sock");
        assert!(SocketAddr::from_pathname(&socket).is_ok());
    }

    /// The message `for_socket` panics with under these roots.
    fn panic_of(roots: &[&Path]) -> String {
        let panicked = std::panic::catch_unwind(|| TestDir::for_socket(roots, "tk-none", "c.sock"))
            .expect_err("a panic");
        panicked
            .downcast_ref::<String>()
            .expect("a formatted message")
            .clone()
    }

    /// Catches a `for_socket` that goes on with a path that cannot bind, or one whose panic
    /// does not say which paths it tried: under two too-long roots it panics naming the socket
    /// path under each, in order, and makes neither; under no root at all it panics naming none.
    #[test]
    fn with_no_root_that_fits_it_panics_naming_each_path_tried() {
        let long = too_long();
        let longer = root().join("s".repeat(300));
        let message = panic_of(&[&long, &longer]);
        let prefix = "no root gives a Unix socket path short enough to bind: tried [";
        assert!(message.starts_with(prefix), "{message}");
        let tried: Vec<&str> = message[prefix.len()..message.len() - 1]
            .split(", ")
            .collect();
        assert_eq!(tried.len(), 2, "{message}");
        for (named, under) in tried.iter().zip([&long, &longer]) {
            let named = PathBuf::from(named.trim_matches('"'));
            assert_eq!(named.parent().and_then(Path::parent), Some(under.as_path()));
            assert_eq!(named.file_name(), Some("c.sock".as_ref()));
        }
        assert!(!long.exists());
        assert!(!longer.exists());

        assert_eq!(
            panic_of(&[]),
            "no root gives a Unix socket path short enough to bind: tried []"
        );
    }

    /// Catches a drop during a panic that keeps the directory without the variable, or
    /// removes it with the variable set: a thread that panics while it holds a directory
    /// leaves it only when `KEEP_ENV` is set.
    #[test]
    #[expect(
        unsafe_code,
        clippy::disallowed_methods,
        reason = "the test sets and clears the variable `drop` reads, which is unsafe in edition \
                  2024; each call has a SAFETY comment"
    )]
    fn a_panic_keeps_the_dir_only_when_asked() {
        let in_panic = |name: &'static str| {
            let (sender, receiver) = std::sync::mpsc::channel();
            let joined = std::thread::spawn(move || {
                let dir = TestDir::under(root(), name);
                sender.send(dir.path().to_owned()).unwrap();
                panic!("the test panics while it holds {name}");
            })
            .join();
            assert!(joined.is_err());
            receiver.recv().unwrap()
        };
        let removed = in_panic("testkit-panic-removed");
        assert!(!removed.exists());

        // SAFETY: the tests run under nextest (`ci.yml`), each in a process of its own, so no
        // other thread reads or writes the environment while this test changes it.
        unsafe { std::env::set_var(KEEP_ENV, "1") };
        let kept = in_panic("testkit-panic-kept");
        // SAFETY: as above.
        unsafe { std::env::remove_var(KEEP_ENV) };
        assert!(kept.is_dir());
        std::fs::remove_dir_all(&kept).unwrap();
    }
}
