//! The page of the workspace's crates: the graph of the dependencies between them (normal and
//! build dependencies, every target's and every feature's), then each crate with the first
//! paragraph of its crate-root doc comment, what it depends on and what depends on it (dev
//! dependencies listed apart).

use std::collections::{BTreeMap, BTreeSet};

use crate::markdown::first_paragraph;
use crate::repo::Repo;
use crate::source::Sources;
use crate::{Error, Page};

/// One member, as its manifest and its crate root say.
struct Member {
    /// The package name.
    name: String,
    /// The directory, from the root of the repository.
    dir: String,
    /// What it builds: `library`, `binary`, or both.
    builds: &'static str,
    /// The first paragraph of the crate root's doc comment.
    summary: String,
    /// The members it depends on to build (normal and build dependencies).
    uses: BTreeSet<String>,
    /// The members only its tests, examples and benchmarks depend on.
    tests_use: BTreeSet<String>,
}

/// The page of the members of `repo`.
///
/// # Errors
/// A manifest that cannot be read or parsed, or has no package name; a crate root without a doc
/// comment.
pub(crate) fn page(repo: &Repo, sources: &mut Sources<'_>) -> Result<Page, Error> {
    let workspace = manifest(repo, "Cargo.toml")?;
    let shared = workspace
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(toml::Value::as_table)
        .cloned()
        .unwrap_or_default();
    let mut by_dir = BTreeMap::new();
    let mut members = Vec::new();
    for dir in repo.members()? {
        let path = format!("crates/{dir}/Cargo.toml");
        let toml = manifest(repo, &path)?;
        let name = toml
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(toml::Value::as_str)
            .ok_or_else(|| Error::Parse {
                path: path.clone(),
                why: "no package.name".to_owned(),
            })?
            .to_owned();
        by_dir.insert(dir.clone(), name.clone());
        members.push((dir, name, toml));
    }
    let mut read = Vec::new();
    for (dir, name, toml) in members {
        let lib = format!("crates/{dir}/src/lib.rs");
        let bin = format!("crates/{dir}/src/main.rs");
        let (root, builds) = match (repo.has(&lib), repo.has(&bin)) {
            (true, true) => (lib, "library and binary"),
            (true, false) => (lib, "library"),
            (false, _) => (bin, "binary"),
        };
        let summary = first_paragraph(&sources.get(&root)?.inner_docs());
        if summary.is_empty() {
            return Err(Error::Undocumented {
                what: format!("the crate {name} ({root})"),
            });
        }
        let mut uses = BTreeSet::new();
        let mut tests_use = BTreeSet::new();
        for (table, deps) in dependency_tables(&toml) {
            let into = if table == "dev-dependencies" {
                &mut tests_use
            } else {
                &mut uses
            };
            for (key, spec) in deps {
                if let Some(member) = member_of(key, spec, &shared, &by_dir)
                    && member != name
                {
                    into.insert(member);
                }
            }
        }
        tests_use.retain(|member| !uses.contains(member));
        read.push(Member {
            name,
            dir: format!("crates/{dir}"),
            builds,
            summary,
            uses,
            tests_use,
        });
    }
    Ok(Page {
        name: "crates.md".to_owned(),
        text: render(&read),
    })
}

/// The manifest `path`, parsed.
fn manifest(repo: &Repo, path: &str) -> Result<toml::Table, Error> {
    repo.read(path)?
        .parse::<toml::Table>()
        .map_err(|why| Error::Parse {
            path: path.to_owned(),
            why: why.to_string(),
        })
}

/// The dependency tables of `toml`, each with its kind (`dependencies`, `build-dependencies` or
/// `dev-dependencies`): its own and those of each `[target.'cfg(..)']`.
fn dependency_tables(toml: &toml::Table) -> Vec<(&'static str, &toml::Table)> {
    let kinds = ["dependencies", "build-dependencies", "dev-dependencies"];
    let mut tables = Vec::new();
    let targets = toml
        .get("target")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flat_map(|targets| targets.values().filter_map(toml::Value::as_table));
    for owner in std::iter::once(toml).chain(targets) {
        for kind in kinds {
            if let Some(table) = owner.get(kind).and_then(toml::Value::as_table) {
                tables.push((kind, table));
            }
        }
    }
    tables
}

/// The member a dependency `key = spec` names, if it is one: by its own `path`, or by the `path`
/// of the workspace's declaration when it is `workspace = true`.
fn member_of(
    key: &str,
    spec: &toml::Value,
    shared: &toml::Table,
    by_dir: &BTreeMap<String, String>,
) -> Option<String> {
    let declared = if spec.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
        shared.get(key)?
    } else {
        spec
    };
    let path = declared.get("path")?.as_str()?;
    let dir = path.trim_end_matches('/').rsplit('/').next()?;
    by_dir.get(dir).cloned()
}

/// The Mermaid identifier of the crate `name`.
fn node(name: &str) -> String {
    name.replace('-', "_")
}

/// The page's text.
fn render(members: &[Member]) -> String {
    let mut out = super::header(
        "The crates",
        "the members' `Cargo.toml` files and the doc comments of their crate roots",
    );
    out.push_str(
        "The members of the Cargo workspace and the dependencies between them. An arrow goes from \
         a crate to a member it depends on to build (a normal or build dependency, of any target \
         or feature); dependencies of tests alone are listed under each crate, not drawn.\n\n",
    );
    out.push_str("```mermaid\nflowchart LR\n");
    for member in members {
        out.push_str(&format!("{}[\"{}\"]\n", node(&member.name), member.name));
    }
    for member in members {
        for dep in &member.uses {
            out.push_str(&format!("{} --> {}\n", node(&member.name), node(dep)));
        }
    }
    out.push_str("```\n");
    for member in members {
        let used_by: Vec<&str> = members
            .iter()
            .filter(|other| other.uses.contains(&member.name))
            .map(|other| other.name.as_str())
            .collect();
        out.push_str(&format!(
            "\n## {}\n\n{}\n\nA {} in `{}`.\n\n",
            member.name, member.summary, member.builds, member.dir
        ));
        out.push_str(&format!("- Depends on: {}\n", listed(member.uses.iter())));
        out.push_str(&format!(
            "- Its tests also depend on: {}\n",
            listed(member.tests_use.iter())
        ));
        out.push_str(&format!("- Used by: {}\n", listed(used_by.iter())));
    }
    out
}

/// `names` as a list of code spans, or `none`.
fn listed<T: AsRef<str>>(names: impl Iterator<Item = T>) -> String {
    let names: Vec<String> = names.map(|n| format!("`{}`", n.as_ref())).collect();
    if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(", ")
    }
}

#[cfg(test)]
#[path = "crates_tests.rs"]
mod tests;
