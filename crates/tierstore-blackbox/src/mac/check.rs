//! The steps of the check (the module docs of [`super`]), each printed `PASS <step>: ...` or
//! `FAIL <step>: ...`; the first failure ends the run.
//!
//! A wait is a bound on a state the check looks for once a second, never a pause whose length is
//! the test: the mount and `/readyz` are looked at until they are as asked or the bound has
//! passed. tierstore's watch looks at its mount every 5 seconds and mounts again with the mount's
//! own wait, so [`BACK_WITHIN`] and [`NOTICED_WITHIN`] are many looks.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::hook::{self, Step};
use super::listing::{self, At};
use super::node::{self, Layout};
use super::{Asked, Mac};
use crate::provider::source;
use crate::tree::Tree;
use tierstore_trees_api::provider::v1::Source;

/// Where the installer package puts the binary, which its launchd job runs and its manifest
/// names as the hook's program.
pub(crate) const INSTALLED: &str = "/Library/Application Support/tierstore/bin/tierstore";

/// The account the node runs as, which owns its key files and directories.
pub(crate) const ACCOUNT: &str = "_tierstore";

/// The agent of the check's sources: a name no agent of jobscheduler has.
pub(crate) const AGENT: &str = "tierstore-mac-check";

/// The version of the config package of the update.
pub(crate) const CONFIG_VERSION: &str = "mac-check-1";

/// The bound on the mount being made again and `/readyz` answering 200.
pub(crate) const BACK_WITHIN: Duration = Duration::from_secs(180);

/// The bound on `/readyz` answering 503 for another file system at the mount point.
pub(crate) const NOTICED_WITHIN: Duration = Duration::from_secs(60);

/// The bound on a tree's Prepare and Mount, asked again as the agent asks (its 120 s budget).
pub(crate) const TREE_WITHIN: Duration = Duration::from_secs(120);

/// The look of a state the check waits for.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// The times the check puts another file system on the mount point before it gives up on
/// finding tierstore's own mount gone under it.
const COVER_TRIES: u32 = 3;

/// The start of the body of `/readyz` while another file system is at the mount point.
pub(crate) const NOT_OURS: &str = "not tierstore's mount: ";

/// The files of the tree the check reads: few and small, the check is of the mount, not of load.
const TREE_FILES: usize = 16;
const TREE_FILE_BYTES: usize = 4096;

/// What the check is given.
pub(crate) struct Plan {
    /// The release's installer package.
    pub pkg: PathBuf,
    /// The release's version.
    pub version: String,
    /// The farm's node file.
    pub farm: String,
    /// The check's own directory.
    pub scratch: PathBuf,
}

/// The check: `Ok` when every step passed. Every line goes to `out`.
pub(crate) fn check(plan: &Plan, mac: &mut impl Mac, out: &mut impl Write) -> Result<(), ()> {
    let mut run = Run {
        mac,
        out,
        tree: None,
        layout: None,
        asked: 0,
    };
    run.all(plan)
}

/// One run of the check.
struct Run<'a, M: Mac, W: Write> {
    mac: &'a mut M,
    out: &'a mut W,
    tree: Option<Tree>,
    layout: Option<Layout>,
    /// The sources asked for so far: each read is of a source of its own.
    asked: u32,
}

impl<M: Mac, W: Write> Run<'_, M, W> {
    fn all(&mut self, plan: &Plan) -> Result<(), ()> {
        self.step("upstream", |run| run.upstream())?;
        self.step("install", |run| run.install(plan))?;
        self.step("serves after the install", |run| run.serves())?;
        self.step("config update", |run| run.config_update(plan))?;
        self.step("serves after the config update", |run| run.serves())?;
        self.step("mount taken away", |run| run.taken_away())?;
        self.step("serves after the mount came back", |run| run.serves())?;
        self.step("another file system at the mount point", |run| {
            run.covered(plan)
        })?;
        self.step("serves after the other file system left", |run| {
            run.serves()
        })
    }

    /// Runs `what`, printing its line.
    fn step(
        &mut self,
        name: &str,
        what: impl FnOnce(&mut Self) -> Result<String, String>,
    ) -> Result<(), ()> {
        match what(self) {
            Ok(said) => {
                let _ = writeln!(self.out, "PASS {name}: {said}");
                Ok(())
            }
            Err(why) => {
                let _ = writeln!(self.out, "FAIL {name}: {why}");
                Err(())
            }
        }
    }

    fn layout(&self) -> Result<&Layout, String> {
        self.layout
            .as_ref()
            .ok_or_else(|| "no node file was installed".to_owned())
    }

    /// Runs `program` with `args`; its standard output, or why it failed.
    fn must(&mut self, program: &str, args: &[&str]) -> Result<String, String> {
        let ran = self.mac.run(program, args)?;
        if ran.ok() {
            Ok(ran.stdout)
        } else {
            Err(format!(
                "{program} {} exited {:?}: {}",
                args.join(" "),
                ran.code,
                ran.stderr.trim_end()
            ))
        }
    }

    /// 1: the tree in the upstream.
    fn upstream(&mut self) -> Result<String, String> {
        let tree =
            Tree::new("mac-check", TREE_FILES, TREE_FILE_BYTES).map_err(|why| why.to_string())?;
        let address = self.mac.upstream();
        let tree_key = tree.key().to_owned();
        self.tree = Some(tree);
        Ok(format!("{address}, the tree {tree_key}"))
    }

    /// 2: the package staged and installed, the node file, the update hook's first install.
    fn install(&mut self, plan: &Plan) -> Result<String, String> {
        let (text, layout) = node::derive(&plan.farm, &self.mac.upstream(), node::BUDGET)?;
        let tree = self.tree.clone().ok_or("no tree")?;
        for (key, bytes) in tree.objects() {
            self.mac.put(&layout.bucket, key, bytes)?;
        }
        let staged = plan.scratch.join("release");
        let expanded = plan.scratch.join("expanded");
        let pkg = plan.pkg.display().to_string();
        // root's alone, as hostkeeper's version directories are; pkgutil makes only its last part.
        self.must(
            "/bin/mkdir",
            &["-p", "-m", "0700", &plan.scratch.display().to_string()],
        )?;
        self.must(
            "/usr/sbin/pkgutil",
            &["--expand-full", &pkg, &expanded.display().to_string()],
        )?;
        let components: Vec<String> = self
            .mac
            .list(&expanded)?
            .into_iter()
            .filter(|name| name.ends_with(".pkg"))
            .collect();
        let [component] = components.as_slice() else {
            return Err(format!(
                "{pkg} expanded to {} components, not one: {}",
                components.len(),
                components.join(", ")
            ));
        };
        let payload = expanded.join(component).join("Payload");
        self.must(
            "/usr/bin/ditto",
            &[
                &payload.display().to_string(),
                &staged.join("tree").display().to_string(),
            ],
        )?;
        self.must(
            "/usr/sbin/installer",
            &["-allowUntrusted", "-pkg", &pkg, "-target", "/"],
        )?;
        self.must(
            "/bin/launchctl",
            &["enable", &format!("system/{}", hook::LABEL)],
        )?;
        self.install_file(&layout, &text)?;
        let owner = format!("{ACCOUNT}:{ACCOUNT}");
        for dir in &layout.dirs {
            let dir = dir.display().to_string();
            self.must("/bin/mkdir", &["-p", &dir])?;
            self.must("/usr/sbin/chown", &[&owner, &dir])?;
        }
        let params = plan.scratch.join("release.params");
        self.mac.write(
            &params,
            hook::params(&staged, &plan.version).as_bytes(),
            0o600,
        )?;
        let program = staged
            .join("tree")
            .join(INSTALLED.trim_start_matches('/'))
            .display()
            .to_string();
        let mut said = Vec::new();
        for step in ["prepare", "cutover", "verify", "cleanup"] {
            let report = hook::run(
                self.mac,
                &Step {
                    program: &program,
                    verb: "update-hook",
                    step,
                    staged: (step == "prepare").then_some(staged.as_path()),
                    params: &params,
                },
            )?;
            said.push(format!("{step}: {report}"));
        }
        self.layout = Some(layout);
        Ok(said.join("; "))
    }

    /// The node file `text` installed as a config package installs it, and the keys it names.
    fn install_file(&mut self, layout: &Layout, text: &str) -> Result<(), String> {
        let owner = format!("{ACCOUNT}:{ACCOUNT}");
        for (n, key) in layout.keys.iter().chain([&layout.upstream_key]).enumerate() {
            let bytes = format!("mac-check-{n}\nmac-check-secret-of-key-{n}\n");
            self.mac.write(key, bytes.as_bytes(), 0o600)?;
            self.must("/usr/sbin/chown", &[&owner, &key.display().to_string()])?;
        }
        self.write_config(text)
    }

    /// The node file `text` at its place, the account's to read and root's to write.
    fn write_config(&mut self, text: &str) -> Result<(), String> {
        self.mac
            .write(Path::new(hook::CONFIG_FILE), text.as_bytes(), 0o640)?;
        self.must(
            "/usr/sbin/chown",
            &[&format!("root:{ACCOUNT}"), hook::CONFIG_FILE],
        )
        .map(drop)
    }

    /// 3: the node serves: its mount, `trees`, `/readyz`, and a tree read through the mount.
    fn serves(&mut self) -> Result<String, String> {
        let layout = self.layout()?.clone();
        let at = self.at(&layout.mountpoint)?;
        if at != At::Ours {
            return Err(format!(
                "{} is not tierstore's mount: {at}",
                layout.mountpoint.display()
            ));
        }
        let trees = layout.mountpoint.join("trees");
        if !self.mac.is_dir(&trees) {
            return Err(format!(
                "{} is not a directory: the mount does not answer as tierstore's",
                trees.display()
            ));
        }
        let (status, body) = self.mac.get(&layout.front, "/readyz")?;
        if status != 200 {
            return Err(format!(
                "/readyz answered {status} {} with the mount in place",
                body.trim_end()
            ));
        }
        let dir = self.read(&layout)?;
        Ok(format!(
            "{} mounted, /readyz 200, the tree read at {}",
            layout.mountpoint.display(),
            dir.display()
        ))
    }

    /// What is mounted at `point`.
    fn at(&mut self, point: &Path) -> Result<At, String> {
        let resolved = self.mac.resolve(point);
        let listing = self.must("/sbin/mount", &[])?;
        Ok(listing::at(&listing, point, &resolved))
    }

    /// A source of its own prepared and mounted with the tree, which is listed and read through
    /// the mount, then released: the directory it was read at.
    fn read(&mut self, layout: &Layout) -> Result<PathBuf, String> {
        let tree = self.tree.clone().ok_or("no tree")?;
        self.asked += 1;
        let source = source(AGENT, &format!("js.{AGENT}-{}", self.asked), 0);
        let dir = self.placed(layout, &source, &tree);
        let read = dir.and_then(|dir| {
            if !dir.starts_with(&layout.mountpoint) {
                return Err(format!(
                    "the Mount answered {}, which is not below the mount point {}",
                    dir.display(),
                    layout.mountpoint.display()
                ));
            }
            self.mac.read_tree(&tree, &dir).map(|()| dir)
        });
        let released = self.mac.release(&layout.socket, &source);
        let dir = read?;
        released.map_err(|why| format!("the Release of {}: {why}", source.run))?;
        Ok(dir)
    }

    /// Prepare and Mount of `source`, asked again a second later as the agent asks while the
    /// answer is not now, within [`TREE_WITHIN`]: the directory of its tree.
    fn placed(&mut self, layout: &Layout, source: &Source, tree: &Tree) -> Result<PathBuf, String> {
        let began = self.mac.now();
        loop {
            let asked = self
                .mac
                .prepare(&layout.socket, source, tree.key())
                .and_then(|()| self.mac.mount(&layout.socket, source));
            match asked {
                Ok(dir) => return Ok(dir),
                Err(Asked::Refused(why)) => {
                    return Err(format!("the provider refused {}: {why}", source.run));
                }
                Err(Asked::Again(why)) if self.mac.now() >= began + TREE_WITHIN => {
                    return Err(format!(
                        "no tree for {} within {}s: {why}",
                        source.run,
                        TREE_WITHIN.as_secs()
                    ));
                }
                Err(Asked::Again(_)) => self.mac.pause(LOOK_EVERY),
            }
        }
    }

    /// 4: the config update, as hostkeeper applies a config package.
    fn config_update(&mut self, plan: &Plan) -> Result<String, String> {
        let (text, _) = node::derive(&plan.farm, &self.mac.upstream(), node::UPDATED_BUDGET)?;
        let staged = plan.scratch.join("config");
        let copy = staged
            .join("tree")
            .join(hook::CONFIG_FILE.trim_start_matches('/'));
        self.mac.write(&copy, text.as_bytes(), 0o640)?;
        let params = plan.scratch.join("config.params");
        self.mac.write(
            &params,
            hook::params(&staged, CONFIG_VERSION).as_bytes(),
            0o600,
        )?;
        let mut said = Vec::new();
        for step in ["prepare", "cutover", "verify", "cleanup"] {
            if step == "cutover" {
                // hostkeeper's activate: the package's file in place.
                self.write_config(&text)?;
            }
            let report = hook::run(
                self.mac,
                &Step {
                    program: INSTALLED,
                    verb: "config-hook",
                    step,
                    staged: (step == "prepare").then_some(staged.as_path()),
                    params: &params,
                },
            )?;
            said.push(format!("{step}: {report}"));
        }
        let front = self.layout()?.front.clone();
        let digest = tierstore::TreeDigest::of(text.as_bytes()).to_string();
        let (status, metrics) = self.mac.get(&front, "/metricz")?;
        let named = format!("tierstore_config_info{{sha256=\"{digest}\"}} 1");
        if status != 200 || !metrics.lines().any(|line| line == named) {
            return Err(format!(
                "/metricz ({status}) does not name the installed file: no line {named}"
            ));
        }
        said.push(format!("/metricz names the file {digest}"));
        Ok(said.join("; "))
    }

    /// 5: the mount taken away; it must come back.
    fn taken_away(&mut self) -> Result<String, String> {
        let point = self.layout()?.mountpoint.clone();
        self.must("/sbin/umount", &["-f", &point.display().to_string()])?;
        self.back(&point)
    }

    /// Waits for tierstore's mount at `point` and `/readyz` 200, within [`BACK_WITHIN`].
    fn back(&mut self, point: &Path) -> Result<String, String> {
        let front = self.layout()?.front.clone();
        let began = self.mac.now();
        let mut ready_without = false;
        loop {
            let at = self.at(point)?;
            let (status, body) = self.mac.get(&front, "/readyz")?;
            if at == At::Ours && status == 200 {
                return Ok(format!(
                    "mounted again and /readyz 200 after {}s",
                    (self.mac.now() - began).as_secs()
                ));
            }
            ready_without |= at != At::Ours && status == 200;
            if self.mac.now() >= began + BACK_WITHIN {
                let also = if ready_without {
                    "; /readyz answered 200 while it was not"
                } else {
                    ""
                };
                return Err(format!(
                    "tierstore's mount was not at {} with /readyz 200 within {}s: {at}, /readyz {status} {}{also}",
                    point.display(),
                    BACK_WITHIN.as_secs(),
                    body.trim_end()
                ));
            }
            self.mac.pause(LOOK_EVERY);
        }
    }

    /// 6: another file system at the mount point: `/readyz` must say so, and the mount must
    /// come back once it is gone.
    fn covered(&mut self, plan: &Plan) -> Result<String, String> {
        let layout = self.layout()?.clone();
        let point = layout.mountpoint.display().to_string();
        let image = plan.scratch.join("other.dmg").display().to_string();
        self.must(
            "/usr/bin/hdiutil",
            &[
                "create",
                "-size",
                "8m",
                "-fs",
                "HFS+",
                "-volname",
                "mac-check",
                "-ov",
                &image,
            ],
        )?;
        let mut tries = 0;
        let line = loop {
            tries += 1;
            if self.at(&layout.mountpoint)? == At::Ours {
                self.must("/sbin/umount", &["-f", &point])?;
            }
            self.must(
                "/usr/bin/hdiutil",
                &[
                    "attach",
                    "-nobrowse",
                    "-noverify",
                    "-mountpoint",
                    &point,
                    &image,
                ],
            )?;
            match self.at(&layout.mountpoint)? {
                At::Other(line) => break line,
                _ if tries < COVER_TRIES => {
                    // tierstore mounted again before the image was attached: start over.
                    self.must("/usr/bin/hdiutil", &["detach", "-force", &point])?;
                }
                at => {
                    return Err(format!(
                        "the image never covered {point} alone in {COVER_TRIES} tries: {at}"
                    ));
                }
            }
        };
        let began = self.mac.now();
        let noticed = loop {
            let (status, body) = self.mac.get(&layout.front, "/readyz")?;
            if let (503, Some(_)) = (status, body.strip_prefix(NOT_OURS)) {
                break body.trim_end().to_owned();
            }
            if self.mac.now() >= began + NOTICED_WITHIN {
                let _ = self.must("/usr/bin/hdiutil", &["detach", "-force", &point]);
                return Err(format!(
                    "/readyz answered {status} {} for {}s while {point} held another file system ({line})",
                    body.trim_end(),
                    NOTICED_WITHIN.as_secs()
                ));
            }
            self.mac.pause(LOOK_EVERY);
        };
        self.must("/usr/bin/hdiutil", &["detach", "-force", &point])?;
        let back = self.back(&layout.mountpoint)?;
        Ok(format!("/readyz 503 {noticed}; then {back}"))
    }
}

#[cfg(test)]
#[path = "check_tests.rs"]
mod tests;
