//! The tree and the put directory as the mount presents them to a job, on the farm's own node
//! file (`crate::farm`).
//!
//! Two sources of one tree, one naming no attempt and one naming its attempt 2, are each asked
//! for as the agent asks. Each Mount must answer the directory tierstore's documentation gives
//! (`super::documented`): the agent's path to a job's input is that shape, and a release that
//! changes it breaks every job. Then a stand-in job, a process of uid and gid 1000 as a farm
//! job's container runs it (`crate::job`), looks at its tree's directory (a directory of its own
//! ids, mode 0755), reads a file of the tree byte-exact, looks at its put directory
//! (`<mountpoint>/put/cas/b/<build>/<nonce>`: a directory of its own ids, mode 0700, so that only
//! it may write there) and commits a file there, which must reach the cold store as the key below
//! `put/`. A release that presents the tree or the put directory as another owner's, or with
//! another mode, fails it. At the end the node keeps no placement.

use tierstore_trees_api::provider::v1::Source;

use super::{Outcome, Params, documented, obtain, release_all, source_of};
use crate::job::{CONTAINER_IDS, Job, Seen, Stat};
use crate::rig::Rig;
use crate::tree::Tree;

/// The build of the put directories the jobs commit to, below the farm's prefix `cas/b/`.
const BUILD: &str = "cas/b/blackbox";

/// The name a job commits.
const NAME: &str = "out";

pub(super) async fn run<R: Rig>(rig: &mut R, p: &Params, out: &mut Outcome) -> Result<(), String> {
    let tree =
        Tree::new("presentation", p.cycle_files, p.cycle_file_bytes).map_err(|e| e.to_string())?;
    rig.put(&tree).await?;
    let mountpoint = rig.mountpoint();
    let mut sources = Vec::new();
    for (n, attempt) in [0, 2].into_iter().enumerate() {
        let source = Source {
            attempt,
            ..source_of("presentation", n)
        };
        sources.push(source.clone());
        let want = documented(&mountpoint, &source);
        let until = rig.now() + p.tree_wait;
        let at = match obtain(rig, &source, &tree, until, p.look).await {
            Ok(at) => at,
            Err(step) => {
                out.fail(format!("{} (attempt {attempt}): {step}", source.run));
                continue;
            }
        };
        if at != want {
            out.fail(format!(
                "the Mount of {} (attempt {attempt}) answered {}, not the documented {}",
                source.run,
                at.display(),
                want.display()
            ));
            continue;
        }
        let (file, sha256) = tree.first_file();
        let put = mountpoint.join("put").join(BUILD).join(format!("n{n}"));
        let job = Job {
            tree: at,
            file: file.to_owned(),
            sha256,
            put: put.clone(),
            name: NAME.to_owned(),
        };
        let seen = rig.job(&job).await?;
        let failed = judge(&seen);
        let key = format!("{BUILD}/n{n}/{NAME}");
        let committed = seen.commit.is_ok() && rig.requests_of(&key).await? == 0;
        for failure in &failed {
            out.fail(format!("{} (attempt {attempt}): {failure}", source.run));
        }
        if committed {
            out.fail(format!(
                "{} (attempt {attempt}): the job's commit of {} never reached the cold store as {key}",
                source.run,
                put.join(NAME).display()
            ));
        }
        if failed.is_empty() && !committed {
            out.note(format!(
                "attempt {attempt}: the documented path, and a job of {}:{} saw its tree and put directory as its own and committed {key}",
                seen.ids.0, seen.ids.1
            ));
        }
    }
    release_all(rig, &sources, p, out).await
}

/// What is wrong with what a job saw: one line for each (module docs).
pub(super) fn judge(seen: &Seen) -> Vec<String> {
    let mut wrong = Vec::new();
    if seen.ids != CONTAINER_IDS {
        wrong.push(format!(
            "the stand-in job ran as {}:{}, not as {}:{} of a farm job's container",
            seen.ids.0, seen.ids.1, CONTAINER_IDS.0, CONTAINER_IDS.1
        ));
    }
    let own = |what: &str, stat: &Result<Stat, String>, mode: u32| {
        let want = Stat {
            uid: seen.ids.0,
            gid: seen.ids.1,
            mode,
            dir: true,
        };
        match stat {
            Ok(stat) if *stat == want => None,
            Ok(stat) => Some(format!("the job saw its {what} as {stat}, not {want}")),
            Err(why) => Some(format!("the job could not look at its {what}: {why}")),
        }
    };
    wrong.extend(own("tree's directory", &seen.tree, 0o755));
    if let Err(why) = &seen.read {
        wrong.push(format!("the job's read of its tree: {why}"));
    }
    wrong.extend(own("put directory", &seen.put, 0o700));
    if let Err(why) = &seen.commit {
        wrong.push(format!("the job's commit: {why}"));
    }
    wrong
}
