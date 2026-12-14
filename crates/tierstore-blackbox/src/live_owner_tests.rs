//! The parts of the live rig of the cases of write-behind ownership that start no SeaweedFS: its
//! ports, its identities and its command, the bucket made over a loopback S3 service of
//! `objstore_s3::s3::fake`, and the calls of the rig (the SeaweedFS itself runs only in the farm job
//! of the case `claims-upstream`).

use std::os::unix::fs::PermissionsExt as _;

use objstore_s3::s3::fake::FakeS3;
use tierstore_testkit::dir::TestDir;
use tierstore_testkit::port::dead_addr;

use super::*;

/// A process that prints a start line naming `address` and then waits to be killed.
fn waiting(address: &str, dir: &Path) -> Process {
    let mut command = Command::new("sh");
    command.args([
        "-c",
        &format!("echo \"stand-in listen={address}\"; exec sleep 600"),
    ]);
    Process::start(command, "stand-in", dir, Duration::from_secs(30)).unwrap()
}

/// Asserts that the four ports are different, each with its gRPC port ten thousand above it, and
/// that a port whose gRPC port is out of the range is not taken.
#[test]
fn the_four_ports_of_a_seaweedfs_are_different_and_have_their_grpc_ports() {
    let ports = weed_ports().unwrap();
    for (n, port) in ports.iter().enumerate() {
        assert!(*port > 0 && *port <= u16::MAX - GRPC_OFFSET, "{ports:?}");
        assert!(!ports[..n].contains(port), "{ports:?}");
    }
}

/// Asserts that the identities file names the upstream's key and the five actions of the
/// conformance run, and is a JSON object with one identity.
#[test]
fn the_identities_are_the_upstream_key_with_the_five_actions() {
    let text = identities();
    assert!(text.ends_with("}\n"), "{text}");
    for part in [
        "\"accessKey\":\"blackbox-upstream\"",
        "\"secretKey\":\"blackbox-upstream-secret-of-the-test\"",
        "\"actions\":[\"Admin\",\"Read\",\"Write\",\"List\",\"Tagging\"]",
    ] {
        assert!(text.contains(part), "{part} not in {text}");
    }
    assert_eq!(text.matches("\"name\"").count(), 1);
}

/// Asserts the command that starts the SeaweedFS: a shell that prints the start line naming the S3
/// address and runs the program in its place, with the arguments of the conformance run on the
/// loopback, its data and identities where it was told, and the four ports in their flags.
#[test]
fn the_weed_command_prints_its_start_line_and_runs_weed_on_the_loopback() {
    let command = weed_command(
        Path::new("/w/weed"),
        [11, 12, 13, 14],
        Path::new("/d/weed"),
        Path::new("/d/ids.json"),
    );
    assert_eq!(command.get_program(), "sh");
    let args: Vec<String> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args,
        [
            "-c",
            START,
            "weed-start",
            "127.0.0.1:14",
            "/w/weed",
            "server",
            "-s3",
            "-ip=127.0.0.1",
            "-ip.bind=127.0.0.1",
            "-dir=/d/weed",
            "-volume.max=4",
            "-master.volumeSizeLimitMB=256",
            "-master.port=11",
            "-volume.port=12",
            "-filer.port=13",
            "-s3.port=14",
            "-s3.config=/d/ids.json",
        ]
    );
}

/// Asserts that the start script prints the line a rig reads and runs the rest of its arguments:
/// the process comes up with the address it printed, and what it ran is a program that waits.
#[test]
fn the_start_script_names_the_address_and_runs_the_program() {
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-weed-start");
    let logs = dir.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", START, "weed-start", "127.0.0.1:9", "sleep", "600"]);
    let process = Process::start(command, "stand-in", &logs, Duration::from_secs(30)).unwrap();
    assert_eq!(process.listen(), "127.0.0.1:9");
    drop(process.kill());
}

/// Asserts that a private file is made with the text, readable by its owner alone, and is not
/// overwritten.
#[test]
fn a_private_file_is_new_and_the_owners_alone() {
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-private");
    let file = dir.path().join("ids.json");
    private_file(&file, "text\n").unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "text\n");
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let again = private_file(&file, "other").unwrap_err();
    assert!(
        again.starts_with(&format!("{}: ", file.display())),
        "{again}"
    );
}

/// Asserts that the bucket is prepared over a store that takes it, a write and a delete, and that
/// the write of the check is gone after.
#[tokio::test]
async fn the_bucket_is_made_and_a_write_and_a_delete_are_answered() {
    let s3 = FakeS3::start().await;
    let address = s3.endpoint().trim_start_matches("http://").to_owned();
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-bucket");
    let mut process = waiting(&address, dir.path());
    let made = prepare_bucket(&address, &mut process, Stopwatch::start(), WEED_WAIT).await;
    assert_eq!(made, Ok(()));
    // The fake records each request with its query, empty here.
    let seen = s3.requests();
    assert!(
        seen.contains(&"PUT /cas/ready-check?".to_owned()),
        "{seen:?}"
    );
    assert!(
        seen.contains(&"DELETE /cas/ready-check?".to_owned()),
        "{seen:?}"
    );
    drop(process.kill());
}

/// Asserts the failures of the bucket's preparation: a store that is not there, when the wait is
/// over (the request and the reason named), and one that is not there when the program ended
/// (its status named).
#[tokio::test]
async fn a_store_that_does_not_take_the_bucket_is_named() {
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-bucket-failed");
    let dead = dead_addr().to_string();
    let mut process = waiting(&dead, dir.path());
    let waited = prepare_bucket(&dead, &mut process, Stopwatch::start(), Duration::ZERO)
        .await
        .unwrap_err();
    assert!(
        waited.starts_with("weed did not take PUT /cas within 0ns: PUT http://"),
        "{waited}"
    );
    drop(process.kill());

    let mut command = Command::new("sh");
    command.args(["-c", &format!("echo \"gone listen={dead}\"; exit 3")]);
    let mut gone = Process::start(command, "gone", dir.path(), Duration::from_secs(30)).unwrap();
    let ended = loop {
        if let Some(status) = gone.ended() {
            break status;
        }
        tokio::task::yield_now().await;
    };
    let said = prepare_bucket(&dead, &mut gone, Stopwatch::start(), WEED_WAIT)
        .await
        .unwrap_err();
    assert!(
        said.starts_with(&format!(
            "weed ended {ended} before it took /cas: PUT http://"
        )),
        "{said}"
    );
}

/// Asserts that the second node's directory is the `b` of the case's.
#[test]
fn the_second_node_lives_in_b() {
    assert_eq!(second_dir(Path::new("/c")), PathBuf::from("/c/b"));
}
