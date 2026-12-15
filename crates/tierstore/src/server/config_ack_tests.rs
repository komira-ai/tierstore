//! The keys of the levels of acknowledgement in the configuration file: `ack`, `writers` and
//! `order` of a `[[policy]]` (the table of legal combinations), `local_cache.upstream_level` and
//! `[local_cache.outbox]`, in each of the four shapes of the file.

use std::time::Duration;

use crate::server::config::settings_from_text;
use crate::server::config_testing::{DEFAULTS, MINIMAL};
use crate::server::config_unknown::unknown_key_warnings;
use crate::server::outbox::node::{Ordered, OutboxSettings};

/// A cache node's file that writes through, with a policy that keeps `cas/` (`policy[0]`).
const BUILD: &str = r#"
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:0"] }

[server]
proxy_id        = "c1"
bucket          = "tier-bucket"
access_key_file = "key"

[local_cache]
path          = "/c"
budget        = 1000
write_through = true

[cold_store]
kind = "memory"

[[policy]]
prefix = "cas/"
cache  = true
"#;

/// The four shapes, each with the index the policy appended to it gets: a cache node (A), a
/// storage node (B), a storage node with a cache (C) and a node over the cold tier alone (D).
fn shapes() -> [(&'static str, String, usize); 4] {
    let combined = format!(
        "{MINIMAL}\n[local_cache]\npath = \"/var/lib/c\"\nbudget = 1000\n\n\
         [[policy]]\nprefix = \"cas/\"\ncache = true\n"
    );
    let cold = MINIMAL.replacen("[hot_store]\nkind   = \"memory\"\nbudget = 1000\n", "", 1);
    assert_ne!(cold, MINIMAL);
    [
        ("cache node", BUILD.to_owned(), 1),
        ("storage node", MINIMAL.to_owned(), 0),
        ("storage node with a cache", combined, 1),
        ("cold tier alone", cold, 0),
    ]
}

/// `text` with a `[[policy]]` of the prefix `tables/` and the keys `keys` appended.
fn with_policy(text: &str, keys: &str) -> String {
    format!("{text}\n[[policy]]\nprefix = \"tables/\"\n{keys}\n")
}

/// `text` (a file with `[local_cache]`) with `keys` added to that table.
fn with_cache_keys(text: &str, keys: &str) -> String {
    assert!(text.contains("[local_cache]\n"), "{text}");
    text.replacen("[local_cache]\n", &format!("[local_cache]\n{keys}\n"), 1)
}

/// `text` with the table `[local_cache.outbox]` of `keys` appended.
fn with_outbox(text: &str, keys: &str) -> String {
    format!("{text}\n[local_cache.outbox]\n{keys}\n")
}

/// The message of the refusal of `text`.
fn refusal(text: &str) -> String {
    settings_from_text(text, DEFAULTS).unwrap_err().to_string()
}

/// Whether `text` loads.
fn loads(text: &str) -> Result<(), String> {
    settings_from_text(text, DEFAULTS)
        .map(drop)
        .map_err(|error| error.to_string())
}

/// The settings of the cache of a cache node's file, as their debug text: the fields a test reads.
fn cache_settings(text: &str) -> String {
    let settings = settings_from_text(text, DEFAULTS).unwrap();
    format!("{:?}", settings.into_cache().unwrap().cache)
}

/// Asserts the rows of the table of legal combinations that refuse a policy, in every shape:
/// `ack = "page"` or `"disk"` with no `writers` is refused naming the policy's `ack` (a write
/// answered before the upstream has it needs a prefix one node owns), and a `writers` of any value
/// but `"node"` (the removed `digest` and `interchangeable` among them) is refused naming the
/// policy's `writers`.
#[test]
fn a_write_behind_policy_without_writers_node_is_refused_at_load() {
    for (shape, text, at) in shapes() {
        for level in ["page", "disk"] {
            let why = refusal(&with_policy(&text, &format!("ack = \"{level}\"")));
            assert_eq!(
                why,
                format!(
                    "policy[{at}].ack: \"{level}\" is answered before the upstream has the write, which only a prefix one node owns may be: it needs writers = \"node\""
                ),
                "{shape}"
            );
        }
        for writers in ["digest", "interchangeable", "nodes", "Node", ""] {
            for ack in ["", "ack = \"page\"", "ack = \"hot\""] {
                let keys = format!("writers = \"{writers}\"\n{ack}");
                let why = refusal(&with_policy(&text, &keys));
                assert_eq!(
                    why,
                    format!(
                        "policy[{at}].writers: the one value is \"node\": the prefix is this node's alone"
                    ),
                    "{shape}: {writers:?} {ack:?}"
                );
            }
        }
        let why = refusal(&with_policy(&text, "writers = 1"));
        assert!(
            why.contains("writers: not a value this key takes"),
            "{shape}: {why}"
        );
    }
}

/// The refusal of a policy with `writers = "node"` on a node whose outbox cannot hold it.
const NEEDS_OUTBOX: &str = "needs [local_cache.outbox] with a state_prefix: a prefix is written behind into the node's outbox, whose claims and report are kept under the state_prefix";

/// The keys of an outbox that has what a prefix open to write-behind needs.
const OUTBOX_KEYS: &str = "path = \"/o\"\nbudget = 10\nstate_prefix = \"s/\"";

/// Asserts that `writers = "node"` loads on a cache node with an outbox that has a `state_prefix`,
/// at every `ack`, and opens the prefix with its order group and `claim_segments`; and that it
/// is refused, naming the key, without `claim_segments`, on a node with no outbox (in every shape),
/// and on an outbox with no `state_prefix`.
#[test]
fn writers_node_loads_with_claim_segments_and_a_state_prefix() {
    for ack in ["", "ack = \"page\"", "ack = \"disk\"", "ack = \"hot\""] {
        let keys = format!("writers = \"node\"\nclaim_segments = 2\norder = \"g\"\n{ack}");
        let text = with_outbox(&with_policy(BUILD, &keys), OUTBOX_KEYS);
        assert_eq!(loads(&text), Ok(()), "{ack:?}");
        let outbox = outbox_settings(&text);
        assert_eq!(outbox.open.len(), 1, "{ack:?}");
        assert_eq!(outbox.open[0].prefix, "tables/");
        assert_eq!(outbox.open[0].order.as_deref(), Some("g"));
        assert_eq!(outbox.open[0].claim_segments.map(|k| k.get()), Some(2));
    }
    let plain = outbox_settings(&with_outbox(BUILD, OUTBOX_KEYS));
    assert!(plain.open.is_empty(), "no policy writes behind");

    for (shape, text, at) in shapes() {
        let why = refusal(&with_policy(&text, "writers = \"node\""));
        assert_eq!(
            why,
            format!(
                "policy[{at}].claim_segments: required with writers = \"node\": a prefix is written behind only under a claimable prefix, the policy's prefix and this many more segments of a key"
            ),
            "{shape}"
        );
        for ack in ["", "ack = \"page\"", "ack = \"hot\""] {
            let keys = format!("writers = \"node\"\nclaim_segments = 1\n{ack}");
            let why = refusal(&with_policy(&text, &keys));
            assert_eq!(
                why,
                format!("policy[{at}].writers: {NEEDS_OUTBOX}"),
                "{shape}: {ack:?}"
            );
        }
    }
    let keys = "writers = \"node\"\nclaim_segments = 1";
    let bare = with_outbox(&with_policy(BUILD, keys), "path = \"/o\"\nbudget = 10");
    assert_eq!(
        refusal(&bare),
        "policy[1].writers: needs local_cache.outbox.state_prefix: the node's claims and report are kept under it"
    );
}

/// Asserts the rules of `claim_segments` at load: at least 1 (0 is refused naming the key), on a
/// policy of any shape with or without `writers`; and every policy of an order group that has a
/// `writers = "node"` policy gives the same value (none against a value is a difference), a
/// difference refused naming both policies, both values and the group; a group that writes
/// nothing behind may differ. A file whose group agrees loads when the node has the outbox a prefix
/// open to write-behind needs. A value that is not a count is a syntax error naming the key.
#[test]
fn claim_segments_rules_are_checked_at_load() {
    for (shape, text, at) in shapes() {
        assert_eq!(
            loads(&with_policy(&text, "claim_segments = 2")),
            Ok(()),
            "{shape}"
        );
        assert_eq!(
            refusal(&with_policy(&text, "claim_segments = 0")),
            format!(
                "policy[{at}].claim_segments: must be at least 1: a claimable prefix is the policy's prefix and that many more segments of a key"
            ),
            "{shape}"
        );
        let why = refusal(&with_policy(&text, "claim_segments = -1"));
        assert!(
            why.contains("claim_segments: not a value this key takes"),
            "{shape}: {why}"
        );
    }
    let group = |first: &str, second: &str, writers: bool| {
        let writers = if writers { "writers = \"node\"\n" } else { "" };
        let one = with_policy(BUILD, &format!("order = \"g\"\n{writers}{first}"));
        format!("{one}\n[[policy]]\nprefix = \"views/\"\norder = \"g\"\n{second}\n")
    };
    assert_eq!(
        refusal(&group("claim_segments = 1", "claim_segments = 2", true)),
        "policy[2].claim_segments: policy[1] and policy[2] are in the order group \"g\", which writes behind: they need the same claim_segments, and give 1 and 2"
    );
    assert_eq!(
        refusal(&group("claim_segments = 1", "", true)),
        "policy[2].claim_segments: policy[1] and policy[2] are in the order group \"g\", which writes behind: they need the same claim_segments, and give 1 and none"
    );
    assert_eq!(
        refusal(&group("", "claim_segments = 3", true)),
        "policy[2].claim_segments: policy[1] and policy[2] are in the order group \"g\", which writes behind: they need the same claim_segments, and give none and 3"
    );
    assert_eq!(
        loads(&group("claim_segments = 1", "claim_segments = 2", false)),
        Ok(())
    );
    let agreed = group("claim_segments = 1", "claim_segments = 1", true);
    assert_eq!(
        refusal(&agreed),
        format!("policy[1].writers: {NEEDS_OUTBOX}"),
        "a group that agrees is judged as any: it needs the outbox"
    );
    assert_eq!(loads(&with_outbox(&agreed, OUTBOX_KEYS)), Ok(()));
}

/// Asserts which `ack` of a policy each shape takes: `hot` everywhere; `cold` only on a cache node
/// whose `upstream_level` says its upstream is the final store, and elsewhere a refusal naming the
/// policy's `ack` and the level the node's writes reach; and a value that is not a level is a
/// syntax error naming the key.
#[test]
fn a_level_the_node_cannot_confirm_is_refused_at_load() {
    for (shape, text, at) in shapes() {
        assert_eq!(
            loads(&with_policy(&text, "ack = \"hot\"")),
            Ok(()),
            "{shape}"
        );
        let why = refusal(&with_policy(&text, "ack = \"warm\""));
        assert!(
            why.contains("ack: not a value this key takes"),
            "{shape}: {why}"
        );
        let cold = refusal(&with_policy(&text, "ack = \"cold\""));
        let reached = if shape.starts_with("storage node with") || shape == "cache node" {
            "\"cold\" is more than this node confirms: its writes are answered when its upstream has them, which counts as \"hot\""
        } else {
            "\"cold\" is more than a node without [local_cache] confirms: its writes are answered when its hot tier has them"
        };
        assert_eq!(cold, format!("policy[{at}].ack: {reached}"), "{shape}");
    }
    let final_store = with_cache_keys(BUILD, "upstream_level = \"cold\"");
    assert_eq!(loads(&with_policy(&final_store, "ack = \"cold\"")), Ok(()));
}

/// Asserts that the levels of a cache node's file reach the settings of its cache: the level of
/// the upstream (`Hot` when left out) and, for each policy in its order, its prefix and the level
/// it sets, if any; and that a file without the keys has the levels a node had before them.
#[test]
fn the_levels_of_a_cache_node_file_reach_its_cache() {
    let plain = cache_settings(BUILD);
    assert!(plain.contains("upstream_level: Hot"), "{plain}");
    assert!(plain.contains("acks: [(\"cas/\", None)]"), "{plain}");
    let text = with_policy(
        &with_cache_keys(BUILD, "upstream_level = \"cold\""),
        "ack = \"cold\"\norder = \"tables\"",
    );
    let text = format!("{text}\n[[policy]]\nprefix = \"\"\nack = \"hot\"\n");
    let set = cache_settings(&text);
    assert!(set.contains("upstream_level: Cold"), "{set}");
    let acks = "acks: [(\"cas/\", None), (\"tables/\", Some(Cold)), (\"\", Some(Hot))]";
    assert!(set.contains(acks), "{set}");
    let hot = cache_settings(&with_cache_keys(BUILD, "upstream_level = \"hot\""));
    assert_eq!(hot, plain);
}

/// Asserts that `local_cache.upstream_level` is `hot` or `cold`: `page` and `disk` are refused,
/// naming the key, and a value that is not a level is a syntax error naming it; and that a storage
/// node with a cache, whose upstream is its own proxy, refuses `cold` and takes `hot`.
#[test]
fn the_upstream_level_is_hot_or_cold() {
    for level in ["page", "disk"] {
        let why = refusal(&with_cache_keys(
            BUILD,
            &format!("upstream_level = \"{level}\""),
        ));
        assert_eq!(
            why,
            "local_cache.upstream_level: the upstream is a store: \"hot\" or \"cold\""
        );
    }
    let why = refusal(&with_cache_keys(BUILD, "upstream_level = \"warm\""));
    assert!(
        why.contains("upstream_level: not a value this key takes"),
        "{why}"
    );
    let (_, combined, _) = shapes()[2].clone();
    let why = refusal(&with_cache_keys(&combined, "upstream_level = \"cold\""));
    assert_eq!(
        why,
        "local_cache.upstream_level: the upstream of this cache is the node's own proxy, which answers when its hot tier has a write: leave it out or give \"hot\""
    );
    assert_eq!(
        loads(&with_cache_keys(&combined, "upstream_level = \"hot\"")),
        Ok(())
    );
}

/// Asserts that `order` names a group: alone (a policy with no level of its own) or beside an
/// `ack`, in every shape, and that an empty name is refused naming the policy's `order`.
#[test]
fn an_order_names_a_group_and_may_not_be_empty() {
    for (shape, text, at) in shapes() {
        for keys in ["order = \"lance\"", "order = \"lance\"\nack = \"hot\""] {
            assert_eq!(loads(&with_policy(&text, keys)), Ok(()), "{shape}: {keys}");
        }
        let why = refusal(&with_policy(&text, "order = \"\""));
        assert_eq!(
            why,
            format!("policy[{at}].order: it names an order group: give a name"),
            "{shape}"
        );
    }
}

/// Asserts what `[local_cache.outbox]` needs: `write_through = true` (a cache node that does not
/// take writes is refused naming the table; a storage node with a cache takes writes whether or
/// not it says so), a `path` and a `budget`, a budget above zero, and an absolute path that is not
/// the cache directory, inside it or around it; and that a table with all of them loads, as it
/// does beside a cache directory given relative to where the node starts, which it cannot be
/// compared with.
#[test]
fn an_outbox_needs_write_through_a_path_apart_from_the_cache_and_a_budget() {
    let good = "path = \"/o\"\nbudget = \"1GiB\"";
    assert_eq!(loads(&with_outbox(BUILD, good)), Ok(()));
    let reading = BUILD.replacen("write_through = true\n", "", 1);
    for text in [
        reading.clone(),
        reading.replacen(
            "[local_cache]\n",
            "[local_cache]\nwrite_through = false\n",
            1,
        ),
    ] {
        let why = refusal(&with_outbox(&text, good));
        assert_eq!(
            why,
            "local_cache.outbox: a node writes behind only the writes it takes: it needs write_through = true"
        );
    }
    let (_, combined, _) = shapes()[2].clone();
    assert_eq!(loads(&with_outbox(&combined, good)), Ok(()));
    let cases = [
        ("budget = 10", "local_cache.outbox.path: it is needed"),
        ("path = \"/o\"", "local_cache.outbox.budget: it is needed"),
        (
            "path = \"/o\"\nbudget = 0",
            "local_cache.outbox.budget: 0 is not between 1 and 18446744073709551615",
        ),
        (
            "path = \"outbox\"\nbudget = 10",
            "local_cache.outbox.path: must be an absolute path",
        ),
    ];
    for (keys, wanted) in cases {
        assert_eq!(refusal(&with_outbox(BUILD, keys)), wanted, "{keys}");
    }
    let overlap = "local_cache.outbox.path: must not be the cache directory, inside it or around it: the outbox has a directory of its own";
    for path in ["/c", "/c/outbox", "/c/./", "/", "/x/../c/o"] {
        let keys = format!("path = \"{path}\"\nbudget = 10");
        assert_eq!(refusal(&with_outbox(BUILD, &keys)), overlap, "{path}");
    }
    let beside = "path = \"/cache-outbox\"\nbudget = 10";
    assert_eq!(loads(&with_outbox(BUILD, beside)), Ok(()));
    // A cache node may name its cache directory relative to where it starts, which no absolute
    // outbox path can be compared with: the table is taken, even with the path the cache would
    // have from the root.
    let relative = BUILD.replacen("path          = \"/c\"", "path          = \"c\"", 1);
    assert_ne!(relative, BUILD);
    for outbox in [good, "path = \"/c\"\nbudget = 10"] {
        assert_eq!(loads(&with_outbox(&relative, outbox)), Ok(()), "{outbox}");
    }
}

/// Asserts the warnings of a file with the new keys: this release knows `ack`, `writers` and
/// `order` of a policy, `upstream_level` and the table `[local_cache.outbox]` with its `path`,
/// `budget`, `barrier_wait`, `state_prefix`, `report_interval`, `report_keys` and the keys of the peer
/// channel (`peer_listen`, `peer_advertise`, `peer_key_file`, `peer_read_wait`, `claim_cache`), and names a key
/// of that table it does not know by its table, once.
#[test]
fn a_key_of_the_outbox_this_release_does_not_know_is_named_by_its_table() {
    let text = with_policy(
        &with_outbox(
            &with_cache_keys(BUILD, "upstream_level = \"hot\""),
            "path = \"/o\"\nbudget = 10\nbarrier_wait = \"1s\"\nstate_prefix = \"s/\"\nreport_interval = \"5s\"\nreport_keys = 5\nlanes = 16",
        ),
        "ack = \"hot\"\norder = \"tables\"\nwriters = \"node\"",
    );
    let table: toml::Table = toml::from_str(&text).unwrap();
    assert_eq!(
        unknown_key_warnings(&table),
        [
            "tierstore: config key local_cache.outbox.lanes is not known to this release and is ignored"
        ]
    );
}

/// Asserts the keys of the peer channel of `[local_cache.outbox]`: left out, no channel and waits
/// of one second; given, the values written; `peer_key_file` alone loads (a node that asks and does not
/// serve); and each rule between the keys is a refusal that names the key.
#[test]
fn the_peer_channel_keys_are_read_and_refused_out_of_shape() {
    let peer = |keys: &str| {
        let text = with_outbox(BUILD, &format!("{OUTBOX_KEYS}\n{keys}"));
        settings_from_text(&text, DEFAULTS)
            .map(|settings| settings.into_cache().unwrap().cache.outbox.unwrap().peer)
            .map_err(|error| error.to_string())
    };
    let none = peer("").unwrap();
    assert_eq!(
        (none.listen, none.advertise, none.key_file),
        (None, None, None)
    );
    assert_eq!(
        (none.read_wait, none.claim_cache),
        (Duration::from_secs(1), Duration::from_secs(1))
    );

    let keyed = peer("peer_key_file = \"/k\"").unwrap();
    assert_eq!(keyed.key_file.as_deref(), Some(std::path::Path::new("/k")));
    assert_eq!(keyed.listen, None);

    let all = "peer_listen = \"127.0.0.1:7000\"\npeer_key_file = \"/k\"\npeer_advertise = \"node-a.example:7000\"\npeer_read_wait = \"250ms\"\nclaim_cache = \"2s\"";
    let given = peer(all).unwrap();
    assert_eq!(given.listen, Some("127.0.0.1:7000".parse().unwrap()));
    assert_eq!(given.advertise.as_deref(), Some("node-a.example:7000"));
    assert_eq!(given.read_wait, Duration::from_millis(250));
    assert_eq!(given.claim_cache, Duration::from_secs(2));
    assert!(
        peer("peer_listen = \"[::1]:7000\"\npeer_key_file = \"/k\"\npeer_advertise = \"h:1\"")
            .is_ok()
    );

    let refused = [
        (
            "peer_listen = \"nowhere\"\npeer_key_file = \"/k\"",
            "local_cache.outbox.peer_listen: must be a socket address, ip:port (port 0 lets the system pick one)",
        ),
        (
            "peer_listen = \"127.0.0.1:0\"",
            "local_cache.outbox.peer_listen: needs peer_key_file: the peer channel is signed with it",
        ),
        (
            "peer_advertise = \"h:1\"",
            "local_cache.outbox.peer_advertise: needs peer_listen: it is the address the node serves the peer channel at",
        ),
        (
            "peer_listen = \"127.0.0.1:7000\"\npeer_key_file = \"/k\"\npeer_advertise = \"no port\"",
            "local_cache.outbox.peer_advertise: must be host:port, the address other nodes reach the peer channel at",
        ),
        (
            "peer_listen = \"127.0.0.1:7000\"\npeer_key_file = \"/k\"\npeer_advertise = \":7000\"",
            "local_cache.outbox.peer_advertise: must be host:port, the address other nodes reach the peer channel at",
        ),
        (
            "peer_listen = \"127.0.0.1:7000\"\npeer_key_file = \"/k\"\npeer_advertise = \"node a:7000\"",
            "local_cache.outbox.peer_advertise: must be host:port, the address other nodes reach the peer channel at",
        ),
        (
            "peer_listen = \"127.0.0.1:7000\"\npeer_key_file = \"/k\"\npeer_advertise = \"node/a:7000\"",
            "local_cache.outbox.peer_advertise: must be host:port, the address other nodes reach the peer channel at",
        ),
        (
            "peer_listen = \"127.0.0.1:7000\"\npeer_key_file = \"/k\"\npeer_advertise = \"node-a:port\"",
            "local_cache.outbox.peer_advertise: must be host:port, the address other nodes reach the peer channel at",
        ),
        (
            "peer_listen = \"127.0.0.1:0\"\npeer_key_file = \"/k\"\npeer_advertise = \"h:7000\"",
            "local_cache.outbox.peer_advertise: cannot be given with port 0 in peer_listen: the port the system picks is known only once it is bound, and is the one written",
        ),
        (
            "peer_listen = \"0.0.0.0:7000\"\npeer_key_file = \"/k\"",
            "local_cache.outbox.peer_advertise: needed when peer_listen is an unspecified address (0.0.0.0 or ::): other nodes cannot connect to that",
        ),
        (
            "peer_read_wait = \"0s\"",
            "local_cache.outbox.peer_read_wait: must be above zero: a read waits this long for the nodes it asks",
        ),
        (
            "claim_cache = \"0s\"",
            "local_cache.outbox.claim_cache: must be above zero: a claim object is kept this long",
        ),
    ];
    for (keys, why) in refused {
        assert_eq!(peer(keys), Err(why.to_owned()), "{keys}");
    }
}

/// The bounds of an outbox: left out, a high water of 80 percent of the budget, 1,000,000 records
/// and 60 seconds; given, the values written; and a high water outside 1 to 100, no records, or
/// an age of zero refused naming the key.
#[test]
fn the_bounds_of_an_outbox_are_read_with_their_defaults_and_refused_out_of_range() {
    let bounds = |keys: &str| {
        let text = with_outbox(BUILD, &format!("path = \"/o\"\nbudget = 1000\n{keys}"));
        let settings = settings_from_text(&text, DEFAULTS).unwrap();
        let outbox = settings.into_cache().unwrap().cache.outbox.unwrap();
        let records = outbox.copier.max_records.get();
        (outbox.budget, outbox.high_water, records, outbox.max_age)
    };
    let default = (1000, 80, 1_000_000, Duration::from_secs(60));
    assert_eq!(bounds(""), default);
    let given = "high_water = 50\nmax_records = 7\nmax_age = \"2m\"";
    assert_eq!(bounds(given), (1000, 50, 7, Duration::from_secs(120)));
    assert_eq!(bounds("high_water = 100\nmax_records = 1").1, 100);
    for (keys, wanted) in [
        (
            "high_water = 0",
            "local_cache.outbox.high_water: 0 is not between 1 and 100",
        ),
        (
            "high_water = 101",
            "local_cache.outbox.high_water: 101 is not between 1 and 100",
        ),
        (
            "max_records = 0",
            "local_cache.outbox.max_records: 0 is not between 1 and 18446744073709551615",
        ),
        (
            "max_age = \"0s\"",
            "local_cache.outbox.max_age: must be above zero: a record not yet copied is never too old at once",
        ),
    ] {
        let text = with_outbox(BUILD, &format!("path = \"/o\"\nbudget = 1000\n{keys}"));
        assert_eq!(refusal(&text), wanted, "{keys}");
    }
}

/// The outbox settings of a cache node's file.
fn outbox_settings(text: &str) -> OutboxSettings {
    let settings = settings_from_text(text, DEFAULTS).unwrap();
    settings.into_cache().unwrap().cache.outbox.unwrap()
}

/// Asserts `barrier_wait` of `[local_cache.outbox]`: 30 s when it is left out, its value when it
/// is given, and zero refused naming it; and that the outbox's settings name the order group of
/// each policy of the file, in the file's order, so that a barrier of a key under a policy with no
/// level of its own (a commit prefix) waits for its group.
#[test]
fn an_outbox_takes_a_barrier_wait_above_zero_and_the_order_group_of_each_policy() {
    let good = "path = \"/o\"\nbudget = 10";
    let text = with_policy(&with_outbox(BUILD, good), "order = \"lance\"");
    let settings = outbox_settings(&text);
    assert_eq!(settings.barrier_wait, Duration::from_secs(30));
    let ordered = vec![
        Ordered {
            prefix: "cas/".to_owned(),
            order: None,
        },
        Ordered {
            prefix: "tables/".to_owned(),
            order: Some("lance".to_owned()),
        },
    ];
    assert_eq!(settings.ordered, ordered);
    let set = format!("{good}\nbarrier_wait = \"5s\"");
    let settings = outbox_settings(&with_outbox(BUILD, &set));
    assert_eq!(settings.barrier_wait, Duration::from_secs(5));
    let zero = format!("{good}\nbarrier_wait = \"0s\"");
    assert_eq!(
        refusal(&with_outbox(BUILD, &zero)),
        "local_cache.outbox.barrier_wait: must be above 0: a write at hot waits this long for its order group"
    );
}

/// Asserts the report's keys of `[local_cache.outbox]` left out: no state prefix (no report), a report every 10 seconds, naming 10,000 keys of each list.
#[test]
fn the_report_of_an_outbox_is_off_with_the_defaults_of_the_design_when_the_keys_are_left_out() {
    let settings = outbox_settings(&with_outbox(BUILD, "path = \"/o\"\nbudget = 10"));
    assert_eq!(settings.state_prefix, None);
    assert_eq!(settings.report_interval, Duration::from_secs(10));
    assert_eq!(settings.report_keys, 10_000);
}

/// Asserts the report's keys given: `state_prefix` is taken as written, `report_interval` and
/// `report_keys` as their values, and the largest `report_keys` is taken.
#[test]
fn the_keys_of_the_report_are_read_as_written() {
    let keys = "path = \"/o\"\nbudget = 10\nstate_prefix = \"state/nodes/\"\nreport_interval = \"2m\"\nreport_keys = 7";
    let settings = outbox_settings(&with_outbox(BUILD, keys));
    assert_eq!(settings.state_prefix.as_deref(), Some("state/nodes/"));
    assert_eq!(settings.report_interval, Duration::from_secs(120));
    assert_eq!(settings.report_keys, 7);
    let most = "path = \"/o\"\nbudget = 10\nreport_keys = 1000000";
    assert_eq!(
        outbox_settings(&with_outbox(BUILD, most)).report_keys,
        1_000_000
    );
    let least = "path = \"/o\"\nbudget = 10\nreport_keys = 1";
    assert_eq!(outbox_settings(&with_outbox(BUILD, least)).report_keys, 1);
}

/// Asserts what the report's keys refuse, by message: a `state_prefix` that is empty or does not
/// end in `/`, a `report_interval` of zero, and a `report_keys` of 0 or above 1,000,000.
#[test]
fn a_state_prefix_that_is_no_prefix_and_a_report_out_of_range_are_refused() {
    for (keys, wanted) in [
        (
            "state_prefix = \"\"",
            "local_cache.outbox.state_prefix: a prefix of keys of the upstream ending in /",
        ),
        (
            "state_prefix = \"state\"",
            "local_cache.outbox.state_prefix: a prefix of keys of the upstream ending in /",
        ),
        (
            "report_interval = \"0s\"",
            "local_cache.outbox.report_interval: must be above zero: the report is written at most once in this time",
        ),
        (
            "report_keys = 0",
            "local_cache.outbox.report_keys: 0 is not between 1 and 1000000",
        ),
        (
            "report_keys = 1000001",
            "local_cache.outbox.report_keys: 1000001 is not between 1 and 1000000",
        ),
    ] {
        let text = with_outbox(BUILD, &format!("path = \"/o\"\nbudget = 10\n{keys}"));
        assert_eq!(refusal(&text), wanted, "{keys}");
    }
}

/// Asserts `earlier_max` of `[local_cache.outbox]` (slice C2 of
/// `docs/design/write-behind-ownership.md`, 4.4): 8 when it is left out, its value from 1 to 64
/// when it is given, and 0 and 65 refused naming the key and the range.
#[test]
fn earlier_max_is_8_by_default_and_from_1_to_64() {
    let outbox = |keys: &str| with_outbox(BUILD, &format!("path = \"/o\"\nbudget = 10\n{keys}"));
    assert_eq!(outbox_settings(&outbox("")).earlier_max, 8);
    for given in [1, 3, 64] {
        let settings = outbox_settings(&outbox(&format!("earlier_max = {given}")));
        assert_eq!(settings.earlier_max, given);
    }
    for given in [0, 65] {
        assert_eq!(
            refusal(&outbox(&format!("earlier_max = {given}"))),
            format!("local_cache.outbox.earlier_max: {given} is not between 1 and 64")
        );
    }
}
