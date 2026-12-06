//! The plist of a step's job, as hostkeeper's launcher writes it (`crates/hostkeeper-launchd`, its
//! golden `step.plist`): the label, the program and its arguments, `RunAtLoad`,
//! `AbandonProcessGroup` false, and the two files the job's output goes to. No `UserName`, no
//! `EnvironmentVariables`, no `WorkingDirectory`: the step runs as the system domain's root with
//! launchd's own environment, and with the privacy grants of a launchd job, which are not those
//! of a process started from a login.

use std::path::Path;

/// `text` as the text of an XML element.
pub(crate) fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for next in text.chars() {
        match next {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// The plist of the job `label` that runs `arguments`, its standard output and error in the
/// files `out` and `err`.
pub(crate) fn step_plist(label: &str, arguments: &[String], out: &Path, err: &Path) -> String {
    let mut plist = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n",
    );
    plist.push_str(&format!(
        "  <key>Label</key>\n  <string>{}</string>\n  <key>ProgramArguments</key>\n  <array>\n",
        escape(label)
    ));
    for argument in arguments {
        plist.push_str(&format!("    <string>{}</string>\n", escape(argument)));
    }
    plist.push_str(&format!(
        "  </array>\n  <key>RunAtLoad</key>\n  <true/>\n  <key>AbandonProcessGroup</key>\n  <false/>\n  <key>StandardOutPath</key>\n  <string>{}</string>\n  <key>StandardErrorPath</key>\n  <string>{}</string>\n</dict>\n</plist>\n",
        escape(&out.display().to_string()),
        escape(&err.display().to_string())
    ));
    plist
}

#[cfg(test)]
#[path = "plist_tests.rs"]
mod tests;
