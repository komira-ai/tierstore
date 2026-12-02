//! The check of the configuration that the Linux template runs before every start
//! (`ExecStartPre=`), word for word from the unit file, run by the built binary beside an instance
//! that serves.

use std::path::Path;

use rustix::process::Signal;

use crate::binary::{run, start};
use crate::files::Files;

/// The words of the template's start step that runs the copy with `--check-config`, continuation
/// lines joined: the one `ExecStartPre=` without a prefix.
fn check_step() -> Vec<String> {
    let unit = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packaging/hostkeeper/units/tierstore@.service");
    let text = std::fs::read_to_string(unit).unwrap().replace("\\\n", " ");
    let steps: Vec<Vec<String>> = text
        .lines()
        .filter_map(|line| line.strip_prefix("ExecStartPre=/"))
        .map(|rest| {
            format!("/{rest}")
                .split_whitespace()
                .map(str::to_owned)
                .collect()
        })
        .collect();
    assert_eq!(steps.len(), 1, "{steps:?}");
    steps.into_iter().next().unwrap()
}

/// Asserts that the template's check step, run with the unit's own flags on the file of an
/// instance that serves after that file was replaced by one the binary refuses, exits 2 with the
/// refusal on stderr alone, and that the serving instance still answers `/readyz` 200 (the start
/// the step belongs to never reaches the instance); and that once the file is mended the same step
/// exits 0 and says nothing, so the next start goes on. Catches a template whose start would take
/// the sockets of the serving instance with a file it refuses, or whose check names another file
/// or binary than the start.
#[tokio::test]
async fn the_units_check_step_refuses_a_bad_file_and_the_serving_instance_goes_on() {
    let step = check_step();
    assert_eq!(
        step,
        [
            "/usr/local/libexec/tierstore/tierstore",
            "--config",
            "/etc/tierstore/config.toml",
            "--check-config",
        ]
    );
    let files = Files::new("bin-unit-precheck");
    let flags = files.flags(&["--drain-lb-wait", "50ms"]);
    let file = flags[1].clone();
    let good = std::fs::read_to_string(&file).unwrap();
    let mut serving = start(&flags);
    let check: Vec<String> = step[1..]
        .iter()
        .map(|word| match word.as_str() {
            "/etc/tierstore/config.toml" => file.clone(),
            other => other.to_owned(),
        })
        .collect();

    files.secret("tierstore.toml", "[server\nproxy_id = ");
    let (code, out, err) = run(&check);
    assert_eq!((code, out.as_str()), (2, ""));
    assert!(err.starts_with("tierstore: "), "{err}");
    assert!(err.contains(&file), "{err}");
    let ready = format!("http://{}/readyz", serving.addr());
    let probe = tierstore_testkit::http::client().get(&ready).send().await;
    assert_eq!(probe.unwrap().status(), 200);

    files.secret("tierstore.toml", &good);
    assert_eq!(run(&check), (0, String::new(), String::new()));
    serving.signal(Signal::TERM);
    assert_eq!(serving.exit_code().await, Some(0));
}
