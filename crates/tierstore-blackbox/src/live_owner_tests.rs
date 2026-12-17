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

/// Catches the old pick of a SeaweedFS's ports, which let each number go before `weed` bound it,
/// so that another program's bind could take it: the four ports differ, each has its gRPC port
/// ten thousand above it, and all eight are still held once they are picked (none can be held
/// again).
#[test]
fn the_four_ports_of_a_seaweedfs_differ_have_their_grpc_ports_and_are_held() {
    let ports = weed_ports().unwrap();
    let numbers = ports.numbers;
    for (n, port) in numbers.iter().enumerate() {
        assert!(*port > 0 && *port <= u16::MAX - GRPC_OFFSET, "{numbers:?}");
        assert!(!numbers[..n].contains(port), "{numbers:?}");
    }
    let held: Vec<u16> = ports.held.iter().map(Lent::port).collect();
    let both = |port: u16| [port, port + GRPC_OFFSET];
    assert_eq!(held, numbers.into_iter().flat_map(both).collect::<Vec<_>>());
    for port in held {
        assert!(Lent::at(port).is_err(), "port {port} is not held");
    }
}

/// Asserts that a port whose gRPC port would be out of the range is never taken, and that the
/// tries end, named, when no port the source gives will do; and that a source that fails is named
/// as it said.
#[test]
fn a_port_whose_grpc_port_is_out_of_range_is_never_taken() {
    let above = u16::MAX - GRPC_OFFSET + 1;
    let mut high = || {
        (above..=u16::MAX)
            .find_map(|port| Lent::at(port).ok())
            .ok_or_else(|| "no high port".to_owned())
    };
    let tried = weed_ports_from(&mut high).unwrap_err();
    assert_eq!(
        tried,
        "no loopback port below 55535 whose gRPC port 10000 above is free, in 64 tries"
    );
    let failed = weed_ports_from(&mut || Err("no port".to_owned())).unwrap_err();
    assert_eq!(failed, "no port");
}

/// Asserts that a port whose gRPC port another holds is not taken, the next one the source gives
/// in its place. The pair is found by holding numbers in turn until both of a pair can be held:
/// a number another program has is skipped, and nothing listens on any of them.
#[test]
fn a_port_whose_grpc_port_is_held_is_not_taken() {
    let (port, grpc) = (1024..=u16::MAX - GRPC_OFFSET)
        .find_map(|port| {
            let grpc = Lent::at(port + GRPC_OFFSET).ok()?;
            Some((Lent::at(port).ok()?, grpc))
        })
        .unwrap();
    let blocked = port.port();
    let mut first = Some(port);
    let mut next = || first.take().map_or_else(Lent::new, Ok);
    let ports = weed_ports_from(&mut next).unwrap();
    assert!(!ports.numbers.contains(&blocked), "{:?}", ports.numbers);
    drop(grpc);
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

/// Asserts the command that starts the SeaweedFS: the program itself, with the arguments of the
/// conformance run on the loopback, its data and identities where it was told, and the four ports
/// in their flags.
#[test]
fn the_weed_command_runs_weed_on_the_loopback() {
    let command = weed_command(
        Path::new("/w/weed"),
        [11, 12, 13, 14],
        Path::new("/d/weed"),
        Path::new("/d/ids.json"),
    );
    assert_eq!(command.get_program(), "/w/weed");
    let args: Vec<String> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args,
        [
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

/// Asserts that the bucket's preparation asks again after a store that answers but does not take
/// the call: the first answer (`503`) is not taken, and the store that takes the next three is
/// ready.
#[tokio::test]
async fn a_store_that_answers_badly_is_asked_again() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let served = tokio::spawn(async move {
        let mut said = Vec::new();
        for n in 0..4 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            // The request's head, then as much of its body as its content length says.
            let length = loop {
                let read = stream.read(&mut chunk).await.unwrap();
                request.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&request).to_lowercase();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length: "))
                        .map_or(0, |n| n.trim().parse::<usize>().unwrap());
                    break end + 4 + length;
                }
            };
            while request.len() < length {
                let read = stream.read(&mut chunk).await.unwrap();
                request.extend_from_slice(&chunk[..read]);
            }
            let line = String::from_utf8_lossy(&request);
            said.push(line.lines().next().unwrap().to_owned());
            let status = if n == 0 { "503 Busy" } else { "200 OK" };
            let answer =
                format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
            stream.write_all(answer.as_bytes()).await.unwrap();
        }
        said
    });
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-bucket-again");
    let mut process = waiting(&address, dir.path());
    let made = prepare_bucket(&address, &mut process, Stopwatch::start(), WEED_WAIT).await;
    assert_eq!(made, Ok(()));
    let said = served.await.unwrap();
    let methods: Vec<&str> = said
        .iter()
        .map(|line| line.split(' ').next().unwrap())
        .collect();
    assert_eq!(methods, ["PUT", "PUT", "PUT", "DELETE"], "{said:?}");
    drop(process.kill());
}

/// Asserts that a SeaweedFS that ends before it takes the bucket is named, with what it was given
/// in the case's directory: its data directory and its identities file; and that one that cannot
/// be started is named.
#[tokio::test]
async fn a_weed_that_ends_or_cannot_start_is_named() {
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-weed-ends");
    let logs = dir.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    let ended = start_weed(Path::new("false"), dir.path(), &logs)
        .await
        .unwrap_err();
    assert!(ended.starts_with("weed ended "), "{ended}");
    assert!(dir.path().join("weed").is_dir());
    let file = dir.path().join("weed-identities.json");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), identities());

    std::fs::remove_file(&file).unwrap();
    let absent = dir.path().join("absent");
    let refused = start_weed(&absent, dir.path(), &logs).await.unwrap_err();
    assert!(
        refused.starts_with("weed could not be started: "),
        "{refused}"
    );
}

/// Asserts that the second node's directory is the `b` of the case's.
#[test]
fn the_second_node_lives_in_b() {
    assert_eq!(second_dir(Path::new("/c")), PathBuf::from("/c/b"));
}
