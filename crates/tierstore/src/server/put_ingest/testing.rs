//! The bench of the put ingest's tests: a cache that takes writes over a tamper upstream, a put
//! root in its scratch directory, the ingest serving them on a task of its own with a clock the
//! test sets, and the reports it makes; and the commit of an object in either protocol a job may
//! use: the three renames, and the marker that stays.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;

use super::{PutIngest, Report};
use crate::server::local_cache::LocalCache;
use crate::server::local_cache::testing::Rig;
use crate::server::treefs::PutDir;
use crate::{Backend as _, TestClock, TreeDigest};

/// A report, and what is done when the ingest tells it.
type At = (Report, Box<dyn FnOnce() + Send>);

/// A cache, a put root and the ingest of the root into the cache.
pub(super) struct Bench {
    pub(super) rig: Rig,
    pub(super) cache: LocalCache,
    pub(super) root: PathBuf,
    /// The prefixes of the put directories under the root: `cas/b/` unless the test sets others.
    pub(super) prefixes: Vec<String>,
    /// The clock of the ingest: the time of the grace and of abandoned directories.
    pub(super) clock: Arc<TestClock>,
    /// What is done at a report ([`Bench::at`]).
    at: Arc<Mutex<Option<At>>>,
    reports: Option<mpsc::UnboundedReceiver<Report>>,
    halt: Arc<Notify>,
    task: Option<JoinHandle<()>>,
}

impl Bench {
    /// A bench in a scratch directory called `name`, with the root made and nothing started.
    pub(super) fn new(name: &str) -> Self {
        let rig = Rig::writing(name);
        let cache = rig.locked();
        let root = rig.dir.path().join("put");
        std::fs::create_dir_all(&root).unwrap();
        Self {
            rig,
            cache,
            root,
            prefixes: cas_b(),
            clock: Arc::new(TestClock::new()),
            at: Arc::default(),
            reports: None,
            halt: Arc::new(Notify::new()),
            task: None,
        }
    }

    /// The job's directory `cas/b/<build>/<nonce>`, made with its parents.
    pub(super) fn job(&self, build: &str, job_name: &str) -> PathBuf {
        let dir = self.root.join("cas/b").join(build).join(job_name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Has the file committed as `key` removed when its put is told to start, once: after the
    /// ingest found it, by an event or by a scan, and before the put opens it.
    pub(super) fn gone_at_its_put(&self, key: &str) {
        let (path, key) = (self.root.join(key), key.to_owned());
        self.at(Report::Putting { key }, move || {
            std::fs::remove_file(path).unwrap();
        });
    }

    /// Has `act` done when the ingest next tells `report`, once and before the ingest goes on: no
    /// event and no scan is taken between what the report says and `act`.
    pub(super) fn at(&self, report: Report, act: impl FnOnce() + Send + 'static) {
        *self.at.lock().unwrap_or_else(PoisonError::into_inner) = Some((report, Box::new(act)));
    }

    /// Starts the ingest of the root into `cache`, and does not wait.
    pub(super) fn spawn_on(&mut self, cache: LocalCache) {
        let (to_bench, reports) = mpsc::unbounded_channel();
        let at = Arc::clone(&self.at);
        let tell = move |report: Report| {
            let mut at = at.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((_, act)) = at.take_if(|(of, _)| *of == report) {
                act();
            }
            let _ = to_bench.send(report);
        };
        let ingest = PutIngest::new(cache, self.root.clone(), &self.prefixes)
            .telling(self.clock.clone(), tell);
        let halt = Arc::clone(&self.halt);
        self.task = Some(tokio::spawn(ingest.serve(halt)));
        self.reports = Some(reports);
    }

    /// Starts the ingest of the root into `cache`, and waits until it has taken the root.
    pub(super) async fn start_on(&mut self, cache: LocalCache) {
        self.spawn_on(cache);
        self.wait(|report| *report == Report::Watching).await;
    }

    /// Whether the ingest has reported nothing, since the reports taken, but scans: no put, store,
    /// refusal or removal. (A watcher may tell one directory in more than one batch, and each is a
    /// scan.) The reports are taken.
    pub(super) fn quiet(&mut self) -> bool {
        let reports = self.reports.as_mut().expect("a started ingest");
        std::iter::from_fn(|| reports.try_recv().ok())
            .all(|report| matches!(report, Report::Scanned | Report::Watching))
    }

    /// Starts the ingest of the root into the bench's cache.
    pub(super) async fn start(&mut self) {
        let cache = self.cache.clone();
        self.start_on(cache).await;
    }

    /// The next report.
    pub(super) async fn next(&mut self) -> Report {
        let reports = self.reports.as_mut().expect("a started ingest");
        reports.recv().await.expect("the ingest to report")
    }

    /// Waits for the first report that `want` takes, and gives it.
    pub(super) async fn wait(&mut self, want: impl Fn(&Report) -> bool) -> Report {
        loop {
            let report = self.next().await;
            if want(&report) {
                return report;
            }
        }
    }

    /// Waits for the next report that is not of a scan or of the start: what was done to a file.
    pub(super) async fn outcome(&mut self) -> Report {
        self.wait(|report| {
            !matches!(
                report,
                Report::Scanned | Report::Watching | Report::Putting { .. }
            )
        })
        .await
    }

    /// Waits for the put of `key` to start.
    pub(super) async fn putting(&mut self, key: &str) {
        let want = Report::Putting {
            key: key.to_owned(),
        };
        self.wait(|report| *report == want).await;
    }

    /// Makes a whole scan run that starts after this is called, and waits for its end: the
    /// directory `marker` appears under `cas/b`, which the watcher says, and then
    /// `<marker>-again`. The end of a scan after the first may be that of one that was running
    /// already (on macOS an event of what was made before the start can come after it, and each
    /// is a scan); the scans run one after another, so the next to end started after the first
    /// directory was made. The reports made before are taken.
    pub(super) async fn scan(&mut self, marker: &str) {
        let reports = self.reports.as_mut().expect("a started ingest");
        let _ = std::iter::from_fn(|| reports.try_recv().ok()).count();
        for name in [marker.to_owned(), format!("{marker}-again")] {
            std::fs::create_dir_all(self.root.join("cas/b").join(name)).unwrap();
            self.wait(|report| *report == Report::Scanned).await;
        }
    }

    /// The bytes of the object `key` in the upstream, or none.
    pub(super) async fn object(&self, key: &str) -> Option<Vec<u8>> {
        let got = self.rig.tamper.get(key, None).await.ok()?;
        Some(got.to_vec())
    }

    /// Tells the ingest to halt, and does not wait.
    pub(super) fn halt(&self) {
        self.halt.notify_one();
    }

    /// Whether the ingest has ended.
    pub(super) fn ended(&self) -> bool {
        self.task.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Halts the ingest and waits for it to end.
    pub(super) async fn stop(&mut self) {
        self.halt.notify_one();
        let task = self.task.take().expect("a started ingest");
        task.await.unwrap();
    }
}

/// The prefixes of the farm's Macs, and of a file that names none: `cas/b/`.
pub(super) fn cas_b() -> Vec<String> {
    vec!["cas/b/".to_owned()]
}

/// The put directory `path` under the prefixes [`cas_b`].
pub(super) fn put_dir(path: &str) -> PutDir {
    PutDir::new(path, &cas_b()).unwrap()
}

/// The digest of `bytes`.
pub(super) fn sha(bytes: &[u8]) -> TreeDigest {
    TreeDigest::of(bytes)
}

/// Writes `bytes` into `dir` and commits it as `name`, as the job's task program commits its
/// object: created as `<name>.part`, renamed to `<name>.sha256-<hex of declared>.part`, and that
/// renamed to `name`.
pub(super) fn commit(dir: &Path, name: &str, bytes: &[u8], declared: TreeDigest) {
    let part = dir.join(format!("{name}.part"));
    std::fs::write(&part, bytes).unwrap();
    let staged = dir.join(format!("{name}.sha256-{declared}.part"));
    std::fs::rename(&part, &staged).unwrap();
    std::fs::rename(&staged, dir.join(name)).unwrap();
}

/// Makes the marker that declares the digest of `name` in `dir`, as the job's agent makes it: an
/// empty `<name>.sha256-<hex of declared>.part`, made with a plain create and left there; and its
/// path.
pub(super) fn mark(dir: &Path, name: &str, declared: TreeDigest) -> PathBuf {
    let marker = dir.join(format!("{name}.sha256-{declared}.part"));
    let _ = std::fs::File::create_new(&marker).unwrap();
    marker
}

/// Writes `bytes` into `dir` as `<name>.part`, unrenamed; and its path.
pub(super) fn stage(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let part = dir.join(format!("{name}.part"));
    std::fs::write(&part, bytes).unwrap();
    part
}

/// Commits `bytes` into `dir` as `name` with the marker that stays: the marker of `declared` is
/// made ([`mark`]), the bytes are written as `<name>.part`, and that is renamed to `name`. The
/// marker's path.
pub(super) fn commit_marked(dir: &Path, name: &str, bytes: &[u8], declared: TreeDigest) -> PathBuf {
    let marker = mark(dir, name, declared);
    let part = stage(dir, name, bytes);
    std::fs::rename(&part, dir.join(name)).unwrap();
    marker
}
