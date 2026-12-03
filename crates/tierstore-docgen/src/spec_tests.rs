//! The constructors of the selection, which build its constants at compile time, run here too.

use super::{How, call, call_in, hook, op, server_file, then};

/// The words of `how`, and the participant a step reached otherwise is drawn from.
fn words(how: How) -> (Option<&'static str>, Option<&'static str>) {
    match how {
        How::Calls => (None, None),
        How::Then(words, from) => (Some(words), from),
    }
}

/// Asserts that each constructor builds the step or operation its name says: a call with no actor
/// of its own, a call in an actor, a step reached from the step before, a step of the hook run by
/// the host updater, an operation with its fields, and a file of the server's tree.
#[test]
fn the_constructors_build_what_they_say() {
    let plain = call("f.rs", "T::f");
    assert_eq!(
        (plain.file, plain.function, plain.actor),
        ("f.rs", "T::f", None)
    );
    assert_eq!(words(plain.how), (None, None));
    let inside = call_in("new instance", "g.rs", "g");
    assert_eq!(
        (inside.actor, words(inside.how)),
        (Some("new instance"), (None, None))
    );
    let next = then("old instance", "ready", "h.rs", "h");
    assert_eq!(
        (next.actor, words(next.how)),
        (Some("old instance"), (Some("ready"), None))
    );
    let step = hook("update-hook verify", "v.rs", "verify");
    assert_eq!(
        (step.actor, words(step.how)),
        (
            Some("update hook"),
            (Some("update-hook verify"), Some("host updater"))
        )
    );
    let get = op("GetObject", "GET /{bucket}/{key}", "get_object", "ops.rs");
    assert_eq!(
        (get.name, get.request, get.handler, get.file),
        ("GetObject", "GET /{bucket}/{key}", "get_object", "ops.rs")
    );
    assert_eq!(server_file("ops.rs"), "crates/tierstore/src/server/ops.rs");
}
