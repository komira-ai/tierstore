//! The parts of the live rig that the cases of write-behind ownership add: a second node over the
//! first one's upstream (`owner-reads`), SeaweedFS as the upstream (`claims-upstream`), and the
//! calls the cases send to a node's S3 front or to the upstream, signed.
//!
//! SeaweedFS is started as the farm's job would start it, by `weed server -s3` on loopback ports
//! of its own, with a data directory and an identities file in the case's directory, and its S3
//! front the upstream's address. `weed` prints no start line the rig reads, so it is started at the
//! S3 address the rig chose for it ([`Process::start_at`]), and the rig asks it whether it serves.
//! The rig makes the bucket the node's cold store names with a signed `PUT`, and tries a write
//! and a delete of one object (the first write after a start waits for a volume), asking until
//! both are answered: the nodes then start over a store that takes writes.

use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::{Live, SOCKET_LOOK, START_WAIT};
use crate::clock::{Stopwatch, unix_seconds};
use crate::config::{BUCKET, FRONT_KEY, UPSTREAM};
use crate::os::Process;
use crate::port::Lent;
use crate::rig::{Call, Member, Reply, Target};

/// How long a SeaweedFS may take to take a bucket and a write after it is started.
pub(super) const WEED_WAIT: Duration = Duration::from_secs(120);

/// The offset of a SeaweedFS server's gRPC port from its HTTP port.
const GRPC_OFFSET: u16 = 10_000;

/// How many ports are tried for each of SeaweedFS's four.
const MOST_TRIES: usize = 64;

/// The object the rig writes and deletes to see that the store takes writes.
const READY_OBJECT: &str = "ready-check";

/// What the second node of a rig is, once started: its process and its S3 address.
pub(super) struct Second {
    pub(super) process: Process,
    pub(super) address: String,
}

/// The ports of a SeaweedFS ([`weed_ports`]): the numbers of its master, volume server, filer and
/// S3 front, in that order, and the holds of those numbers and of their gRPC ports, for as long as
/// the SeaweedFS runs.
#[derive(Debug)]
pub(super) struct WeedPorts {
    pub(super) numbers: [u16; 4],
    pub(super) held: Vec<Lent>,
}

/// A port of the loopback that a SeaweedFS server may take, from the held ports `next` gives: one
/// whose gRPC port, ten thousand above it, is a port too and can be held. Both are held.
fn weed_port(next: &mut impl FnMut() -> Result<Lent, String>) -> Result<[Lent; 2], String> {
    for _ in 0..MOST_TRIES {
        let port = next()?;
        let grpc = port
            .port()
            .checked_add(GRPC_OFFSET)
            .and_then(|grpc| Lent::at(grpc).ok());
        if let Some(grpc) = grpc {
            return Ok([port, grpc]);
        }
    }
    Err(format!(
        "no loopback port below {} whose gRPC port {GRPC_OFFSET} above is free, in {MOST_TRIES} tries",
        u16::MAX - GRPC_OFFSET
    ))
}

/// Four ports for the master, the volume server, the filer and the S3 front of a SeaweedFS, and
/// their gRPC ports, each held. They differ, as each is held while the next is picked.
pub(super) fn weed_ports() -> Result<WeedPorts, String> {
    weed_ports_from(&mut Lent::new)
}

/// Four ports, as [`weed_ports`], from the held ports `next` gives.
fn weed_ports_from(next: &mut impl FnMut() -> Result<Lent, String>) -> Result<WeedPorts, String> {
    let mut numbers = [0; 4];
    let mut held = Vec::new();
    for number in &mut numbers {
        let [port, grpc] = weed_port(next)?;
        *number = port.port();
        held.extend([port, grpc]);
    }
    Ok(WeedPorts { numbers, held })
}

/// The identities file of the SeaweedFS: one identity with the key the nodes' cold store and the
/// rig sign with, and the actions the conformance run of `docs/measurements` gave it.
pub(super) fn identities() -> String {
    format!(
        "{{\"identities\":[{{\"name\":\"blackbox\",\"credentials\":[{{\"accessKey\":\"{}\",\"secretKey\":\"{}\"}}],\"actions\":[\"Admin\",\"Read\",\"Write\",\"List\",\"Tagging\"]}}]}}\n",
        UPSTREAM.0, UPSTREAM.1
    )
}

/// The command that runs `weed` as a single-node server on `ports` (master, volume, filer, S3)
/// of the loopback, its data in `data` and its identities in `identities`.
pub(super) fn weed_command(
    weed: &Path,
    ports: [u16; 4],
    data: &Path,
    identities: &Path,
) -> Command {
    let mut command = Command::new(weed);
    command
        .args(["server", "-s3", "-ip=127.0.0.1", "-ip.bind=127.0.0.1"])
        .arg(format!("-dir={}", data.display()))
        .args(["-volume.max=4", "-master.volumeSizeLimitMB=256"])
        .arg(format!("-master.port={}", ports[0]))
        .arg(format!("-volume.port={}", ports[1]))
        .arg(format!("-filer.port={}", ports[2]))
        .arg(format!("-s3.port={}", ports[3]))
        .arg(format!("-s3.config={}", identities.display()));
    command
}

/// Writes `text` to a new file at `path` that only its owner reads.
fn private_file(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write as _;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|why| format!("{}: {why}", path.display()))
}

/// Starts the SeaweedFS `weed` in the case's directory `dir`, its logs in `logs`: its process, its
/// S3 address and the holds of its ports, which the caller keeps for as long as it runs, once the
/// bucket of the nodes' cold store is made and a write and a delete of an object are answered.
///
/// # Errors
/// A file or a port the SeaweedFS needs, the program that cannot be started or ends, or a store that
/// does not take the bucket and a write within [`WEED_WAIT`].
pub(super) async fn start_weed(
    weed: &Path,
    dir: &Path,
    logs: &Path,
) -> Result<(Process, String, Vec<Lent>), String> {
    let data = dir.join("weed");
    std::fs::create_dir_all(&data).map_err(|why| format!("{}: {why}", data.display()))?;
    let file = dir.join("weed-identities.json");
    private_file(&file, &identities())?;
    let ports = weed_ports()?;
    let address = format!("127.0.0.1:{}", ports.numbers[3]);
    let command = weed_command(weed, ports.numbers, &data, &file);
    let mut process =
        Process::start_at(command, "weed", logs, &address).map_err(|why| why.to_string())?;
    prepare_bucket(&address, &mut process, Stopwatch::start(), WEED_WAIT).await?;
    Ok((process, address, ports.held))
}

/// Makes the bucket at the S3 address `address` of the SeaweedFS `process`, then writes and
/// deletes [`READY_OBJECT`] in it, each asked again every [`SOCKET_LOOK`] until it is answered
/// well, at most `wait` on `clock`.
///
/// # Errors
/// The process ended, or `wait` passed: the last answer of the step that did not succeed.
pub(super) async fn prepare_bucket(
    address: &str,
    process: &mut Process,
    clock: Stopwatch,
    wait: Duration,
) -> Result<(), String> {
    let object = format!("/{BUCKET}/{READY_OBJECT}");
    let steps = [
        (Call::new("PUT", &format!("/{BUCKET}")), [200, 409]),
        (Call::put(&object, b"ready".to_vec()), [200, 200]),
        (Call::delete(&object), [200, 204]),
    ];
    for (call, good) in steps {
        loop {
            let said =
                match crate::http::request(address, &call, Some(UPSTREAM), unix_seconds()).await {
                    Ok(reply) if good.contains(&reply.status) => break,
                    Ok(reply) => format!("answered {}: {}", reply.status, reply.text()),
                    Err(why) => why,
                };
            if let Some(status) = process.ended() {
                return Err(format!(
                    "weed ended {status} before it took {}: {said}",
                    call.path
                ));
            }
            if clock.elapsed() >= wait {
                return Err(format!(
                    "weed did not take {} {} within {wait:?}: {said}",
                    call.method, call.path
                ));
            }
            tokio::time::sleep(SOCKET_LOOK).await;
        }
    }
    Ok(())
}

impl Live {
    /// Sends `call` to `target`: a node's S3 front, signed with the node's full key, or the
    /// upstream, signed with the key its identity has.
    pub(super) async fn send(&self, target: Target, call: &Call) -> Result<Reply, String> {
        let (address, key) = match target {
            Target::Node(Member::A) => (self.metrics.as_str(), FRONT_KEY),
            Target::Node(Member::B) => {
                let second = self.second_address();
                (second.ok_or("this rig has no second node")?, FRONT_KEY)
            }
            Target::Upstream => (self.upstream_address.as_str(), UPSTREAM),
        };
        crate::http::request(address, call, Some(key), unix_seconds()).await
    }

    /// Starts the second node, on `file`, by the rig's command, its logs beside the first's.
    pub(super) fn start_second(&mut self, file: &Path) -> Result<(), String> {
        let command = (self.command)(file);
        let process = Process::start(command, "tierstore-b", &self.paths.logs, START_WAIT)
            .map_err(|why| why.to_string())?;
        let address = process.listen().to_owned();
        self.second = Some(Second { process, address });
        Ok(())
    }

    /// The second node's address, when the rig has one.
    pub(super) fn second_address(&self) -> Option<&str> {
        self.second.as_ref().map(|second| second.address.as_str())
    }
}

/// The directory of the second node of a rig whose case's directory is `dir`.
pub(super) fn second_dir(dir: &Path) -> PathBuf {
    dir.join("b")
}

#[cfg(test)]
#[path = "live_owner_tests.rs"]
mod tests;
