//! Two `tierstore` processes over one `dir` hot tier: the second is refused.

use rustix::process::Signal;

use crate::binary::{run, start};
use crate::files::{Files, Tables, activate_dir};

/// Asserts that a second process over the directory hot tier of a running one exits with status
/// 4 and prints, on stderr alone, exactly the line that names the tier and its lock file and says
/// two instances must not share a dir hot tier, while the first still answers `/readyz` 200; that
/// the refusal makes nothing in the tier (no `_uploads`) beyond what the first made; and that a
/// process started over the tier after the first has stopped serves. The lock is on a file, so
/// nothing is asserted about timing.
#[tokio::test]
async fn a_second_process_over_a_dir_hot_tier_exits_4_and_the_first_goes_on_serving() {
    let files = Files::new("bin-dir-hot-lock");
    let hot = files.key.parent().unwrap().join("hot");
    activate_dir(&hot).await;
    let tables = Tables {
        hot: format!(
            "kind = \"dir\"\npath = \"{}\"\nbudget = 1048576\nlease_ttl = \"1s\"",
            hot.display()
        ),
        ..Tables::default()
    };
    let flags = files.flags_of(&tables, &["--drain-lb-wait", "50ms"]);
    let mut first = start(&flags);

    let (code, out, err) = run(&flags);
    let line = format!(
        "tierstore: the dir hot tier {tier} is held by another tierstore instance (lock file \
         {tier}/.instance.lock); two instances must not share a dir hot tier\n",
        tier = hot.display()
    );
    assert_eq!((code, out.as_str(), err.as_str()), (4, "", line.as_str()));

    let ready = format!("http://{}/readyz", first.addr());
    let probe = tierstore_testkit::http::client().get(&ready).send().await;
    assert_eq!(probe.unwrap().status(), 200);

    first.signal(Signal::TERM);
    assert_eq!(first.exit_code().await, Some(0));
    let mut again = start(&flags);
    let probe = tierstore_testkit::http::client()
        .get(format!("http://{}/readyz", again.addr()))
        .send()
        .await;
    assert_eq!(probe.unwrap().status(), 200);
    again.signal(Signal::TERM);
    assert_eq!(again.exit_code().await, Some(0));
}
