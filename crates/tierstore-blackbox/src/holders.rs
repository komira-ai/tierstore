//! The holds of a node as its `fs` control socket lists them (`holders`, one line of JSON): the
//! runs of the sources its holders name, and the count of holders the answer left out for its
//! length. A case reads it to tell which trees the node keeps from its evictor, with no read of
//! the node's cache: the answer names each holder's sources by path, agent, run, index and
//! attempt.
//!
//! Read without a JSON parser: the case's runs are words of visible ASCII with no quote or
//! backslash (`js.<case>-<n>`), so each `"run":"..."` of the answer is the run as written, and
//! `"omitted":` (the top-level key, not a holder's `"sources_omitted":`) is followed by a number.

use std::collections::BTreeSet;

/// What a `holders` answer says ([module docs](self)).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Holds {
    /// The runs of the sources the listed holders name.
    pub runs: BTreeSet<String>,
    /// The holders the answer left out.
    pub omitted: u64,
}

/// What the answer `line` to `holders` says.
///
/// # Errors
/// The answer is a refusal or not the list (its text).
pub fn holds_of(line: &str) -> Result<Holds, String> {
    if !line.starts_with("{\"ok\":true,") {
        return Err(format!("the holders answer: {line}"));
    }
    let mut runs = BTreeSet::new();
    let mut rest = line;
    while let Some(at) = rest.find("\"run\":\"") {
        rest = &rest[at + "\"run\":\"".len()..];
        let end = rest
            .find('"')
            .ok_or_else(|| format!("the holders answer has a run with no end: {line}"))?;
        runs.insert(rest[..end].to_owned());
        rest = &rest[end..];
    }
    let omitted = line
        .find("\"omitted\":")
        .map(|at| &line[at + "\"omitted\":".len()..])
        .map(|rest| {
            rest.split(|c: char| !c.is_ascii_digit())
                .next()
                .unwrap_or("")
        })
        .ok_or_else(|| format!("the holders answer has no count of the omitted: {line}"))?
        .parse()
        .map_err(|_| format!("the holders answer's count of the omitted is no number: {line}"))?;
    Ok(Holds { runs, omitted })
}

#[cfg(test)]
#[path = "holders_tests.rs"]
mod tests;
