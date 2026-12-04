//! The renaming of a call of the provider's first package name to the same call under
//! tierstore's, on the URI alone.

use hyper::http::uri::Uri;

use super::listener::renamed;

/// Asserts that a call of each method under `jobscheduler.provider.v1` is given the path of the
/// same method under `tierstore.mount.v1`, with its scheme, authority and any query kept.
#[test]
fn a_call_of_the_first_name_is_given_the_tierstore_name() {
    for method in ["Prepare", "Mount", "Release", "Sweep"] {
        let old: Uri = format!("http://provider/jobscheduler.provider.v1.MountProvider/{method}")
            .parse()
            .unwrap();
        assert_eq!(
            renamed(&old).map(|uri| uri.to_string()),
            Some(format!(
                "http://provider/tierstore.mount.v1.MountProvider/{method}"
            ))
        );
    }
    let queried =
        Uri::from_static("http://provider/jobscheduler.provider.v1.MountProvider/Mount?a=1");
    assert_eq!(
        renamed(&queried).map(|uri| uri.to_string()),
        Some("http://provider/tierstore.mount.v1.MountProvider/Mount?a=1".to_owned())
    );
    let relative = Uri::from_static("/jobscheduler.provider.v1.MountProvider/Mount");
    assert_eq!(
        renamed(&relative).map(|uri| uri.to_string()),
        Some("/tierstore.mount.v1.MountProvider/Mount".to_owned())
    );
}

/// Asserts that every other URI is left as it is: a call already under `tierstore.mount.v1`, a
/// service whose name only begins as the provider's does, another version or package, the old
/// name not at the start of the path, a path without the `/` after the service, and a URI with no
/// path at all.
#[test]
fn any_other_uri_is_not_renamed() {
    for uri in [
        "http://provider/tierstore.mount.v1.MountProvider/Mount",
        "http://provider/jobscheduler.provider.v1.MountProviders/Mount",
        "http://provider/jobscheduler.provider.v1.MountProviderMount",
        "http://provider/jobscheduler.provider.v2.MountProvider/Mount",
        "http://provider/other.v1.MountProvider/Mount",
        "http://provider/x/jobscheduler.provider.v1.MountProvider/Mount",
        "http://provider",
    ] {
        assert_eq!(renamed(&Uri::from_static(uri)), None, "{uri}");
    }
}
