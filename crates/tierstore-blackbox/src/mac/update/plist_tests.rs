//! The plist of a step's job.

use super::*;

/// Asserts the exact text of the plist of a cutover step of a program whose path has a space and
/// a prepare step's staged release: label, arguments each as its own element, `RunAtLoad`, the
/// process group not abandoned, and the two output files; and nothing of an account, an
/// environment or a working directory.
#[test]
fn a_step_plist_is_the_launchers() {
    let arguments = [
        "/Library/Application Support/tierstore/bin/tierstore".to_owned(),
        "update-hook".to_owned(),
        "cutover".to_owned(),
        "--params".to_owned(),
        "/var/lib/tierstore-mac-check/params.toml".to_owned(),
    ];
    let plist = step_plist(
        "tierstore-mac-check.step.cutover.1",
        &arguments,
        Path::new("/var/run/tierstore-mac-check/x/stdout"),
        Path::new("/var/run/tierstore-mac-check/x/stderr"),
    );
    assert_eq!(
        plist,
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>tierstore-mac-check.step.cutover.1</string>
  <key>ProgramArguments</key>
  <array>
    <string>/Library/Application Support/tierstore/bin/tierstore</string>
    <string>update-hook</string>
    <string>cutover</string>
    <string>--params</string>
    <string>/var/lib/tierstore-mac-check/params.toml</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>AbandonProcessGroup</key>
  <false/>
  <key>StandardOutPath</key>
  <string>/var/run/tierstore-mac-check/x/stdout</string>
  <key>StandardErrorPath</key>
  <string>/var/run/tierstore-mac-check/x/stderr</string>
</dict>
</plist>
"#
    );
    for absent in [
        "UserName",
        "EnvironmentVariables",
        "WorkingDirectory",
        "KeepAlive",
    ] {
        assert!(!plist.contains(absent), "{absent}");
    }
}

/// Asserts that each of the five characters XML reserves is written as its entity in a label, an
/// argument and a path, and that other text is left as it is.
#[test]
fn the_characters_xml_reserves_are_escaped() {
    assert_eq!(
        escape("a&b<c>d\"e'f \u{e9}"),
        "a&amp;b&lt;c&gt;d&quot;e&apos;f \u{e9}"
    );
    let plist = step_plist(
        "a&b",
        &["<x>".to_owned()],
        Path::new("/o&o"),
        Path::new("/e\"e"),
    );
    for escaped in [
        "<string>a&amp;b</string>",
        "<string>&lt;x&gt;</string>",
        "<string>/o&amp;o</string>",
        "<string>/e&quot;e</string>",
    ] {
        assert!(plist.contains(escaped), "{escaped}");
    }
}
