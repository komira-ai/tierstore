//! The folder of the objects named by their hash: the keys it gives, the keys it takes as named by
//! their hash, and the folders and hashes it refuses.

use crate::{
    ContentAddressed, ContentHash, ContentPrefixError, DEFAULT_CONTENT_PREFIX, TREE_LIST_PREFIX,
    TreeDigest, tree_list_digest, tree_list_key,
};

/// The hex of a SHA-256.
const HEX: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

/// The folder `objs/`.
fn objs() -> ContentAddressed {
    ContentAddressed::new("objs/", ContentHash::Sha256).expect("a folder")
}

/// Asserts that a file without the table means the folder `cas/` and SHA-256, and that the
/// default gives the keys the public constants and functions of the default folder give.
/// Catches a default that moves the keys of every tree a deployed client wrote.
#[test]
fn the_default_is_cas_and_sha256_and_gives_the_keys_of_the_default_functions() {
    let default = ContentAddressed::default();
    assert_eq!(default.prefix(), "cas/");
    assert_eq!(default.prefix(), DEFAULT_CONTENT_PREFIX);
    assert_eq!(default.objects(), "cas/l/");
    assert_eq!(default.objects(), TREE_LIST_PREFIX);
    assert_eq!(default.hash(), ContentHash::Sha256);
    assert_eq!(default.manifest_key(b"test"), tree_list_key(b"test"));
    assert_eq!(default.manifest_key(b"test"), format!("cas/l/{HEX}"));
    let digest = TreeDigest::of(b"test");
    assert_eq!(default.digest_of(&format!("cas/l/{HEX}")), Some(digest));
    assert_eq!(
        default.digest_of(&format!("cas/l/{HEX}")),
        tree_list_digest(&format!("cas/l/{HEX}"))
    );
    assert_eq!(
        default.cell_index_key(&digest),
        tierstore_list::sidecar_key(digest.as_bytes())
    );
    assert_eq!(default.cell_index_key(&digest), format!("cas/l2/{HEX}"));
}

/// Asserts the keys under the folder `objs/`: an object at `objs/l/<hex>`, its cell index at
/// `objs/l2/<hex>`, and that only `objs/l/` and 64 lowercase hex digits is named by its hash.
#[test]
fn a_folder_gives_its_keys_and_takes_only_its_own_as_named_by_their_hash() {
    let objs = objs();
    assert_eq!(objs.prefix(), "objs/");
    assert_eq!(objs.objects(), "objs/l/");
    assert_eq!(objs.object_key(HEX), format!("objs/l/{HEX}"));
    assert_eq!(objs.manifest_key(b"test"), format!("objs/l/{HEX}"));
    let digest = TreeDigest::of(b"test");
    assert_eq!(objs.cell_index_key(&digest), format!("objs/l2/{HEX}"));
    assert_eq!(objs.named_hash(&format!("objs/l/{HEX}")), Some(HEX));
    assert_eq!(objs.digest_of(&format!("objs/l/{HEX}")), Some(digest));
    for key in [
        format!("cas/l/{HEX}"),
        format!("objs/l2/{HEX}"),
        format!("objs/l/{}", HEX.to_uppercase()),
        format!("objs/l/{}", &HEX[1..]),
        format!("objs/l/{HEX}0"),
        format!("objs/l/x/{HEX}"),
        format!("x/objs/l/{HEX}"),
        "objs/l/".to_owned(),
        HEX.to_owned(),
    ] {
        assert_eq!(objs.named_hash(&key), None, "{key}");
        assert_eq!(objs.digest_of(&key), None, "{key}");
    }
}

/// Asserts that a folder of several names is taken, and keys below it.
#[test]
fn a_folder_of_several_names_is_taken() {
    let deep = ContentAddressed::new("a/b/", ContentHash::Sha256).expect("a folder");
    assert_eq!(deep.objects(), "a/b/l/");
    assert_eq!(deep.named_hash(&format!("a/b/l/{HEX}")), Some(HEX));
    assert_eq!(deep.named_hash(&format!("a/l/{HEX}")), None);
}

/// Asserts each folder refused, with the full message: empty, without the ending `/`, with an
/// empty name, and under a prefix tierstore keeps for itself.
#[test]
fn a_folder_that_is_empty_unended_has_an_empty_name_or_is_reserved_is_refused() {
    let refused = |prefix: &str| {
        ContentAddressed::new(prefix, ContentHash::Sha256).expect_err("a refused folder")
    };
    assert_eq!(refused(""), ContentPrefixError::Empty);
    assert_eq!(
        refused("").to_string(),
        "the prefix is empty; give a folder such as \"cas/\""
    );
    assert_eq!(
        refused("cas").to_string(),
        "the prefix \"cas\" does not end in \"/\""
    );
    assert_eq!(
        refused("/cas/").to_string(),
        "the prefix \"/cas/\" has an empty name: it starts with \"/\" or has \"//\""
    );
    assert_eq!(
        refused("a//b/").to_string(),
        "the prefix \"a//b/\" has an empty name: it starts with \"/\" or has \"//\""
    );
    assert_eq!(
        refused("/").to_string(),
        "the prefix \"/\" has an empty name: it starts with \"/\" or has \"//\""
    );
    for (prefix, reserved) in [
        ("_journal/", "_journal/"),
        ("_tiering/cas/", "_tiering/"),
        ("_entries/x/", "_entries/"),
    ] {
        assert_eq!(
            refused(prefix),
            ContentPrefixError::Reserved {
                prefix: prefix.to_owned(),
                reserved,
            }
        );
        assert_eq!(
            refused(prefix).to_string(),
            format!(
                "the prefix {prefix:?} is under {reserved:?}, which tierstore keeps for itself"
            )
        );
    }
    assert!(ContentAddressed::new("_other/", ContentHash::Sha256).is_ok());
}

/// Asserts that `sha256` is the one hash name taken, spelled exactly, and its name and display.
#[test]
fn sha256_is_the_only_hash_name_taken() {
    assert_eq!(ContentHash::from_name("sha256"), Some(ContentHash::Sha256));
    for name in ["md5", "SHA256", "sha-256", "sha512", "blake3", ""] {
        assert_eq!(ContentHash::from_name(name), None, "{name}");
    }
    assert_eq!(ContentHash::Sha256.name(), "sha256");
    assert_eq!(ContentHash::Sha256.to_string(), "sha256");
    assert_eq!(ContentHash::default(), ContentHash::Sha256);
}
