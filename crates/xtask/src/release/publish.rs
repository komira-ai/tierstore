//! `release publish`: the GitHub release of a checked directory of assets.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use super::{BINARY, array, check};
use crate::Error;
use crate::build_commit::full_commit;
use crate::sums::{SUMS, files_in};

/// What the release verbs ask of GitHub, so that a test can answer in place of it.
pub trait Gh {
    /// `gh api <path>`: the JSON it printed, or `None` when GitHub answered 404.
    fn api(&self, path: &str) -> Result<Option<Value>, Error>;
    /// `gh <args>`: what it printed on stdout.
    fn run(&self, args: &[String]) -> Result<String, Error>;
}

/// The `gh` program.
pub struct RealGh(pub PathBuf);

impl Gh for RealGh {
    fn api(&self, path: &str) -> Result<Option<Value>, Error> {
        let out = Command::new(&self.0)
            .args(["api", path])
            .output()
            .map_err(Error::spawn(self.0.display().to_string()))?;
        let err = String::from_utf8_lossy(&out.stderr);
        if !out.status.success() {
            if err.contains("(HTTP 404)") {
                return Ok(None);
            }
            return Err(Error::Failed(format!("gh api {path}: {}", err.trim_end())));
        }
        serde_json::from_slice(&out.stdout)
            .map(Some)
            .map_err(|e| Error::Failed(format!("gh api {path}: not JSON: {e}")))
    }

    fn run(&self, args: &[String]) -> Result<String, Error> {
        let out = Command::new(&self.0)
            .args(args)
            .output()
            .map_err(Error::spawn(self.0.display().to_string()))?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        Err(Error::Failed(format!(
            "gh {}: {}",
            args.iter().take(2).cloned().collect::<Vec<_>>().join(" "),
            String::from_utf8_lossy(&out.stderr).trim_end()
        )))
    }
}

/// Whether `tag` is `v<major>.<minor>.<patch>`, each a decimal number without a leading zero.
pub fn is_release_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix('v') else {
        return false;
    };
    let parts: Vec<&str> = rest.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_digit())
                && (p.len() == 1 || !p.starts_with('0'))
        })
}

/// The notes of release `tag`: where the files came from and how to check them, then each
/// of `extra` as a paragraph.
pub fn notes(repo: &str, tag: &str, commit: &str, run_id: u64, extra: &[String]) -> String {
    let mut text = format!(
        "{BINARY} {tag}, built from commit {commit} by run {run_id} of \
         .github/workflows/artifacts.yml on `main`. The files are the ones that run built and \
         signed; this release rebuilt nothing.\n"
    );
    for paragraph in extra {
        text.push('\n');
        text.push_str(paragraph);
        text.push('\n');
    }
    text.push_str(&format!(
        "\nVerify a file before running it:\n\n```\n\
         gh attestation verify <file> --repo {repo} \\\n  \
         --signer-workflow {repo}/.github/workflows/artifacts.yml \\\n  \
         --source-ref refs/heads/main --source-digest {commit} \
         --deny-self-hosted-runners\n```\n\n\
         `{SUMS}` lists the SHA-256 of every file; each tarball (the commit-named ones and the \
         `tierstore-<version>-<target>.tar.gz` ones the Homebrew tap downloads), each hostkeeper \
         package (`tierstore-<version>-<platform>.tar.zst`) and each Debian package \
         (`tierstore_<version>_<arch>.deb`) and each RPM package \
         (`tierstore-<version>-1.<arch>.rpm`) also has its provenance bundle \
         (`<file>.sigstore.json`) for an offline check with `--bundle`, and `index.json` is the \
         release index of the hostkeeper packages.\n"
    ));
    text
}

/// How many times `release publish` asks GitHub to create the draft when GitHub answers
/// with a server error (HTTP 5xx).
const CREATE_ATTEMPTS: u32 = 3;

/// Whether `message`, what a failed `gh` printed, reports an HTTP status of 500 to 599: an
/// error of GitHub's, which the same request may not meet again. A 4xx is the request's own.
pub(super) fn server_error(message: &str) -> bool {
    message.match_indices("HTTP ").any(|(at, _)| {
        let code = message.as_bytes().get(at + 5..at + 8);
        let after = message.as_bytes().get(at + 8);
        code.is_some_and(|c| c[0] == b'5' && c.iter().all(u8::is_ascii_digit))
            && !after.is_some_and(u8::is_ascii_digit)
    })
}

/// The asset names of each draft release of `tag` the release list shows, each sorted.
fn drafts_of(gh: &dyn Gh, repo: &str, tag: &str) -> Result<Vec<Vec<String>>, Error> {
    let releases = gh.api(&format!("repos/{repo}/releases?per_page=100"))?;
    Ok(array(&releases)
        .iter()
        .filter(|r| r["tag_name"] == tag && r["draft"] == true)
        .map(|r| {
            let mut names: Vec<String> = array(&r.get("assets").cloned())
                .iter()
                .filter_map(|a| a["name"].as_str().map(str::to_owned))
                .collect();
            names.sort();
            names
        })
        .collect())
}

/// How many times `release publish` reads the release list for the draft it has just made, and
/// the pause before each read after the first. GitHub's list is eventually consistent: a draft
/// made a moment ago may not be in it yet. Twelve reads 10 s apart wait 110 s at most.
pub(super) const READBACK_READS: u32 = 12;
/// See [`READBACK_READS`].
const READBACK_PAUSE: Duration = Duration::from_secs(10);

/// Reads the release list up to [`READBACK_READS`] times, [`READBACK_PAUSE`] apart, until it
/// shows a draft of `tag`: the drafts of the first read that shows any (none after the last
/// read), with that read's number.
fn read_back(
    gh: &dyn Gh,
    pause: &dyn Fn(Duration),
    repo: &str,
    tag: &str,
) -> Result<(Vec<Vec<String>>, u32), Error> {
    let mut read = 1;
    loop {
        let drafts = drafts_of(gh, repo, tag)?;
        if !drafts.is_empty() || read == READBACK_READS {
            return Ok((drafts, read));
        }
        pause(READBACK_PAUSE);
        read += 1;
    }
}

/// `gh release delete <tag>`: one draft of `tag`, as `gh` finds it by its tag.
fn delete(gh: &dyn Gh, repo: &str, tag: &str) -> Result<String, Error> {
    gh.run(&[
        "release".into(),
        "delete".into(),
        tag.into(),
        "--repo".into(),
        repo.into(),
        "--yes".into(),
    ])
}

/// The `release publish` verb: the lines to print. `pause` waits between two reads of the
/// release list (`std::thread::sleep`; a test's returns at once).
#[allow(clippy::too_many_arguments)]
pub fn publish(
    gh: &dyn Gh,
    pause: &dyn Fn(Duration),
    dir: &Path,
    repo: &str,
    tag: &str,
    commit: &str,
    run_id: u64,
    notes_file: &Path,
    extra: &[String],
) -> Result<Vec<String>, Error> {
    full_commit("--commit", commit)?;
    if !is_release_tag(tag) {
        return Err(Error::Usage(format!(
            "--tag {tag:?} is not v<major>.<minor>.<patch>"
        )));
    }
    let mut printed = check(dir, commit)?;
    let releases = gh.api(&format!("repos/{repo}/releases?per_page=100"))?;
    if array(&releases)
        .iter()
        .any(|r| r["tag_name"] == tag && r["draft"] == false)
    {
        return Err(Error::Failed(format!(
            "release {tag} exists: nothing is changed"
        )));
    }
    if gh
        .api(&format!("repos/{repo}/git/ref/tags/{tag}"))?
        .is_some()
    {
        return Err(Error::Failed(format!(
            "the tag {tag} exists already: pick another, or remove it by hand"
        )));
    }
    // A draft a failed run left holds no tag; it is replaced, never added to.
    if !drafts_of(gh, repo, tag)?.is_empty() {
        delete(gh, repo, tag)?;
        printed.push(format!("removed the draft {tag} an earlier run left"));
    }
    std::fs::write(notes_file, notes(repo, tag, commit, run_id, extra))
        .map_err(Error::spawn(format!("write {}", notes_file.display())))?;
    let files = files_in(dir)?;
    let mut create: Vec<String> = vec![
        "release".into(),
        "create".into(),
        tag.into(),
        "--repo".into(),
        repo.into(),
        "--target".into(),
        commit.into(),
        "--title".into(),
        tag.into(),
        "--notes-file".into(),
        notes_file.display().to_string(),
        "--draft".into(),
    ];
    create.extend(files.iter().map(|f| dir.join(f).display().to_string()));
    let mut attempt = 1;
    while let Err(e) = gh.run(&create) {
        if !server_error(&e.to_string()) {
            return Err(e);
        }
        if attempt == CREATE_ATTEMPTS {
            return Err(Error::Failed(format!(
                "{} (the last of {CREATE_ATTEMPTS} attempts, each a server error)",
                e.to_string().trim_end()
            )));
        }
        // GitHub may have made the draft, and some of its assets, before it failed: the next
        // attempt starts from no draft, as the first did.
        if !drafts_of(gh, repo, tag)?.is_empty() {
            delete(gh, repo, tag)?;
        }
        printed.push(format!(
            "creating the draft {tag} failed with a server error ({}): attempt {} of \
             {CREATE_ATTEMPTS}",
            e.to_string().trim_end(),
            attempt + 1
        ));
        attempt += 1;
    }
    // The create succeeded, so its draft exists: a list that shows no draft of the tag has not
    // caught up yet, and is read again. A draft it shows is judged at once.
    let (drafts, read) = read_back(gh, pause, repo, tag)?;
    match drafts.as_slice() {
        [held] if *held == files => {}
        [] => {
            delete(gh, repo, tag)?;
            return Err(Error::Failed(format!(
                "the release list showed no draft {tag} in {READBACK_READS} reads, {} s apart, \
                 after the create: it was deleted",
                READBACK_PAUSE.as_secs()
            )));
        }
        [held] => {
            delete(gh, repo, tag)?;
            return Err(Error::Failed(format!(
                "the draft {tag} holds {held:?}, not exactly {files:?}: it was deleted"
            )));
        }
        // An earlier draft a stale read before a create missed: `gh` finds a draft by its tag,
        // so which of them it would publish is not known.
        _ => {
            for _ in &drafts {
                delete(gh, repo, tag)?;
            }
            return Err(Error::Failed(format!(
                "the release list shows {} drafts {tag}: each was deleted, and nothing is \
                 published",
                drafts.len()
            )));
        }
    }
    if read > 1 {
        printed.push(format!(
            "the release list showed the draft {tag} at read {read} of {READBACK_READS}"
        ));
    }
    gh.run(&[
        "release".into(),
        "edit".into(),
        tag.into(),
        "--repo".into(),
        repo.into(),
        "--draft=false".into(),
    ])?;
    printed.push(format!(
        "published {tag} at {commit} with {} files",
        files.len()
    ));
    Ok(printed)
}
