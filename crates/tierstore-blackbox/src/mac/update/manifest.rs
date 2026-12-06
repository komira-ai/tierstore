//! The hostkeeper manifest of the candidate's `.pkg`, in the proto3 JSON form
//! `cargo xtask release macos-pkg` writes it (`manifest_json` of `crates/xtask/src/release/
//! macos_pkg.rs`): the hook's command and the bounds of its steps, the deadline of the verify, the
//! retries of the cleanup, and the params the hook reads. What else the manifest holds (the health
//! URL, the run labels, the bounds of the installer) is not read: the update check plays the
//! daemon's steps, not its installer.

use std::collections::BTreeMap;

use super::json::Json;

/// A step of an update: the ones a package's hook has a bound for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Prepare,
    Cutover,
    Verify,
    Rollback,
    Cleanup,
}

impl Step {
    /// Its name, which is its argument on the hook's command line and a word of its label.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Prepare => "prepare",
            Self::Cutover => "cutover",
            Self::Verify => "verify",
            Self::Rollback => "rollback",
            Self::Cleanup => "cleanup",
        }
    }
}

/// The value of a param of the manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Param {
    Text(String),
    Integer(i64),
    Flag(bool),
}

impl Param {
    /// The value in the params file the hook reads.
    pub(crate) fn to_toml(&self) -> toml::Value {
        match self {
            Self::Text(text) => toml::Value::String(text.clone()),
            Self::Integer(whole) => toml::Value::Integer(*whole),
            Self::Flag(flag) => toml::Value::Boolean(*flag),
        }
    }
}

/// What the check reads of the manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Manifest {
    /// The hook: the program and its arguments before the step's name.
    pub command: Vec<String>,
    /// The bound of each step in seconds, in the order of [`Step`]; 0 is none.
    timeouts: [u64; 5],
    /// How long after the cutover a verify that defers may be asked again.
    pub verify_deadline_secs: u64,
    /// The most seconds a promotion may stay pending.
    pub promotion_ceiling_secs: u32,
    /// The times a cleanup that fails is run again.
    pub cleanup_retries: u32,
    /// The params the hook reads, by name.
    pub params: BTreeMap<String, Param>,
}

/// The cleanup retries of a manifest that does not say.
const CLEANUP_RETRIES: u32 = 3;

impl Manifest {
    /// The manifest `text` holds.
    ///
    /// # Errors
    /// A sentence naming the member that is not there or is not what it should be: `text` is
    /// not JSON, a required member is missing, or a param is neither text, an integer nor a flag.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let json = Json::parse(text)?;
        let whole = |path: &[&str]| -> Result<u64, String> {
            json.at(path)
                .and_then(Json::whole)
                .ok_or_else(|| format!("{} is missing or not a whole number", path.join(".")))
        };
        let command = json
            .at(&["hook", "command"])
            .and_then(Json::items)
            .map(|items| {
                items
                    .iter()
                    .map(|item| item.text().map(str::to_owned))
                    .collect::<Option<Vec<String>>>()
            })
            .ok_or("hook.command is missing")?
            .filter(|command| !command.is_empty())
            .ok_or("hook.command is empty or holds what is not text")?;
        let mut timeouts = [0; 5];
        for (step, bound) in [
            Step::Prepare,
            Step::Cutover,
            Step::Verify,
            Step::Rollback,
            Step::Cleanup,
        ]
        .into_iter()
        .zip(&mut timeouts)
        {
            *bound = whole(&["hook", "timeoutSecs", step.name()])?;
        }
        let cleanup_retries = match json.at(&["hook", "cleanupRetries"]) {
            None => CLEANUP_RETRIES,
            Some(retries) => retries
                .whole()
                .and_then(|retries| u32::try_from(retries).ok())
                .ok_or("hook.cleanupRetries is not a whole number")?,
        };
        let mut params = BTreeMap::new();
        for (name, value) in json
            .get("params")
            .and_then(Json::members)
            .into_iter()
            .flatten()
        {
            params.insert(name.clone(), param(name, value)?);
        }
        Ok(Self {
            command,
            timeouts,
            verify_deadline_secs: whole(&["hook", "verifyDeadlineSecs"])?,
            promotion_ceiling_secs: u32::try_from(whole(&["hook", "promotionCeilingSecs"])?)
                .map_err(|_| "hook.promotionCeilingSecs is too large")?,
            cleanup_retries,
            params,
        })
    }

    /// The bound of `step` in seconds; 0 is none.
    pub(crate) fn timeout_secs(&self, step: Step) -> u64 {
        self.timeouts[step as usize]
    }
}

/// The param `name` of the manifest, `{"text": ...}`, `{"integer": ...}` or `{"flag": ...}`.
fn param(name: &str, value: &Json) -> Result<Param, String> {
    if let Some(text) = value.get("text").and_then(Json::text) {
        return Ok(Param::Text(text.to_owned()));
    }
    if let Some(whole) = value
        .get("integer")
        .and_then(Json::whole)
        .and_then(|whole| i64::try_from(whole).ok())
    {
        return Ok(Param::Integer(whole));
    }
    if let Some(flag) = value.get("flag").and_then(Json::flag) {
        return Ok(Param::Flag(flag));
    }
    Err(format!(
        "params.{name} is not {{\"text\": ...}}, {{\"integer\": ...}} or {{\"flag\": ...}}"
    ))
}

#[cfg(test)]
#[path = "manifest_tests.rs"]
mod tests;
