//! Opening the peer channel: the key file read, the socket bound, the address a node advertises,
//! and what a [`Peers`] keeps of them.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::time::Duration;

use tierstore_testkit::dir::TestDir;

use super::{Channel, Peers, Read, open};
use crate::server::outbox::LaneError;
use crate::server::outbox::node::PeerSettings;

/// A file in `dir` called `name` with `text`, mode 0600.
fn key_file(dir: &TestDir, name: &str, text: &str) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    path
}

fn words(error: LaneError) -> String {
    let LaneError::Peer(words) = error else {
        panic!("a peer error: {error}");
    };
    words
}

/// Asserts that a node with no peer settings opens no key and no socket, and that a node with a
/// key file and an address opens both, with the address it was bound to as its `advertise`
/// (port 0 gives a real port), and keeps the `advertise` it was given.
#[tokio::test]
async fn open_reads_the_key_binds_the_socket_and_names_the_address() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-peer-open");
    let mut none = PeerSettings::default();
    let channel = open(&mut none).await.unwrap();
    assert!(channel.key.is_none() && channel.listener.is_none());
    assert_eq!(none.advertise, None);

    let path = key_file(&dir, "peer.key", "AKIDPEER\npeer-secret\n");
    let mut settings = PeerSettings {
        listen: Some("127.0.0.1:0".parse().unwrap()),
        key_file: Some(path.clone()),
        ..PeerSettings::default()
    };
    let channel = open(&mut settings).await.unwrap();
    let bound = channel.listener.as_ref().unwrap().local_addr().unwrap();
    assert_eq!(settings.advertise, Some(bound.to_string()));
    let (id, secret) = channel.key.as_ref().unwrap();
    assert_eq!((id.as_str(), secret.as_str()), ("AKIDPEER", "peer-secret"));

    let mut named = PeerSettings {
        listen: Some("127.0.0.1:0".parse().unwrap()),
        advertise: Some("node.example:9".to_owned()),
        key_file: Some(path),
        ..PeerSettings::default()
    };
    open(&mut named).await.unwrap();
    assert_eq!(named.advertise.as_deref(), Some("node.example:9"));
}

/// Asserts that a key file that cannot be read and an address that cannot be bound fail the open,
/// naming the file and the address.
#[tokio::test]
async fn open_fails_for_an_unreadable_key_and_an_address_in_use() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-peer-open-fails");
    let missing = dir.path().join("absent.key");
    let mut settings = PeerSettings {
        key_file: Some(missing.clone()),
        ..PeerSettings::default()
    };
    let why = words(open(&mut settings).await.err().expect("an error"));
    assert!(why.contains("local_cache.outbox.peer_key_file"), "{why}");
    assert!(why.contains(missing.to_str().unwrap()), "{why}");

    let plain = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = plain.local_addr().unwrap();
    let mut settings = PeerSettings {
        listen: Some(taken),
        ..PeerSettings::default()
    };
    let why = words(open(&mut settings).await.err().expect("an error"));
    assert!(why.starts_with(&format!("binding {taken}: ")), "{why}");
}

/// Asserts that a [`Peers`] gives its socket once, keeps the first key it was given, counts its
/// reads by outcome and has the wait it was made with.
#[tokio::test]
async fn peers_keep_the_key_give_the_socket_once_and_count_reads() {
    let settings = PeerSettings {
        read_wait: Duration::from_millis(250),
        ..PeerSettings::default()
    };
    let peers = Peers::new(&settings);
    assert_eq!(peers.read_wait(), Duration::from_millis(250));
    assert!(peers.key().is_none() && peers.take_listener().is_none());
    let socket = super::listener::bind_shared("127.0.0.1:0".parse().unwrap(), 8);
    peers.install(Channel {
        key: Some(("one".to_owned(), "s1".to_owned())),
        listener: Some(socket.unwrap()),
    });
    peers.install(Channel {
        key: Some(("two".to_owned(), "s2".to_owned())),
        listener: None,
    });
    assert_eq!(peers.key().map(|key| key.0.as_str()), Some("one"));
    assert!(
        peers.take_listener().is_none(),
        "the second install took it away"
    );

    peers.install(Channel {
        key: None,
        listener: None,
    });
    assert_eq!(peers.reads(), [0; 4]);
    for read in [Read::Record, Read::Record, Read::Nothing, Read::Unreachable] {
        peers.count(read);
    }
    peers.count(Read::Tombstone);
    assert_eq!(peers.reads(), [2, 1, 1, 1]);
    let labels = Read::ALL.map(Read::label);
    assert_eq!(labels, ["record", "tombstone", "none", "unreachable"]);
}
