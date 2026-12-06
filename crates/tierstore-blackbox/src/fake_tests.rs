//! The commands of `fake-s3`'s control socket, as the program reads them.

use super::*;

fn stalled(prefix: &str) -> Command {
    Command::Serve(Serving::Stalled {
        prefix: prefix.to_owned(),
    })
}

fn failing(status: u16, prefix: &str) -> Command {
    Command::Serve(Serving::Failing {
        prefix: prefix.to_owned(),
        status,
    })
}

/// Asserts that each command is read with its words, a prefix left out meaning every key, and
/// whitespace around the words ignored.
#[test]
fn every_command_is_read_with_its_words() {
    assert_eq!(parse("serve"), Ok(Command::Serve(Serving::All)));
    assert_eq!(parse("stall"), Ok(stalled("")));
    assert_eq!(parse("  stall cas/p/  "), Ok(stalled("cas/p/")));
    assert_eq!(parse("fail 503"), Ok(failing(503, "")));
    assert_eq!(parse("fail 500 cas/"), Ok(failing(500, "cas/")));
    assert_eq!(parse("fail 400"), Ok(failing(400, "")));
    assert_eq!(parse("fail 599"), Ok(failing(599, "")));
    assert_eq!(parse("stats"), Ok(Command::Stats));
    assert_eq!(
        parse("seen cas/l/ab"),
        Ok(Command::Seen("cas/l/ab".to_owned()))
    );
    assert_eq!(parse("stop"), Ok(Command::Stop));
}

/// Asserts that a line that is no command is refused with its reason: an empty line, an unknown
/// word, a `fail` with no status or with one that is not an error status, and a word after a
/// whole command.
#[test]
fn a_line_that_is_no_command_is_refused_with_its_reason() {
    assert_eq!(parse(""), Err("an empty line".to_owned()));
    assert_eq!(parse("   "), Err("an empty line".to_owned()));
    assert_eq!(parse("halt"), Err("unknown command \"halt\"".to_owned()));
    assert_eq!(parse("fail"), Err("fail needs a status".to_owned()));
    for word in ["399", "600", "slow", "-1"] {
        assert_eq!(
            parse(&format!("fail {word}")),
            Err(format!("{word:?} is not a status of 400 to 599"))
        );
    }
    assert_eq!(
        parse("serve now"),
        Err("\"now\" after the command".to_owned())
    );
    assert_eq!(
        parse("stall a b"),
        Err("\"b\" after the command".to_owned())
    );
    assert_eq!(
        parse("fail 503 a b"),
        Err("\"b\" after the command".to_owned())
    );
    assert_eq!(parse("stats x"), Err("\"x\" after the command".to_owned()));
    assert_eq!(parse("seen"), Err("seen needs a key".to_owned()));
    assert_eq!(parse("seen a b"), Err("\"b\" after the command".to_owned()));
}

/// Asserts that the counts of `stats` are by the method of each request line, a method of none of
/// the five counted as other, and that none make zeros.
#[test]
fn the_requests_are_counted_by_method() {
    let lines: Vec<String> = [
        "GET /cas/a?",
        "GET /cas/b?",
        "HEAD /cas/a?",
        "PUT /cas/c?",
        "POST /cas/d?uploads=",
        "DELETE /cas/c?",
        "OPTIONS /cas/c?",
    ]
    .map(str::to_owned)
    .to_vec();
    assert_eq!(
        counts(&lines),
        " requests_get=2 requests_head=1 requests_put=1 requests_post=1 requests_delete=1 requests_other=1"
    );
    assert_eq!(
        counts(&[]),
        " requests_get=0 requests_head=0 requests_put=0 requests_post=0 requests_delete=0 requests_other=0"
    );
}

/// Asserts that `seen` counts the requests of any method and any bucket whose path is the key's,
/// with or without a query, and none whose path is another key's, a key the asked one begins
/// with, a listing of the bucket, or a line that names no path.
#[test]
fn the_requests_of_a_key_are_those_that_name_it() {
    let lines: Vec<String> = [
        "GET /cas/cas/l/ab?",
        "HEAD /build-cas/cas/l/ab",
        "GET /build-cas/cas/l/abc?",
        "GET /build-cas/cas/l?",
        "GET /build-cas?list-type=2&prefix=cas/l/ab",
        "GET",
    ]
    .map(str::to_owned)
    .to_vec();
    assert_eq!(seen(&lines, "cas/l/ab"), 2);
    assert_eq!(seen(&lines, "cas/l/abc"), 1);
    assert_eq!(seen(&lines, "cas/l/none"), 0);
    assert_eq!(seen(&[], "cas/l/ab"), 0);
}
