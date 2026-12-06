//! The JSON reader of the update check.

use super::*;

fn object(members: &[(&str, Json)]) -> Json {
    Json::Object(
        members
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect(),
    )
}

fn string(text: &str) -> Json {
    Json::String(text.to_owned())
}

fn number(text: &str) -> Json {
    Json::Number(text.to_owned())
}

/// Asserts that a value of every kind is read, with white space of every kind between its parts,
/// in an object that holds an array, an empty object, an empty array and a nested object.
#[test]
fn a_value_of_every_kind_is_read() {
    let text = " {\n\t\"a\" : [ 1 , -2.5e3 , \"x\" , true , false , null , { } , [ ] ] ,\r\n \"b\" : { \"c\" : \"d\" } } ";
    assert_eq!(
        Json::parse(text).unwrap(),
        object(&[
            (
                "a",
                Json::Array(vec![
                    number("1"),
                    number("-2.5e3"),
                    string("x"),
                    Json::Bool(true),
                    Json::Bool(false),
                    Json::Null,
                    object(&[]),
                    Json::Array(Vec::new()),
                ])
            ),
            ("b", object(&[("c", string("d"))])),
        ])
    );
}

/// Asserts that a string takes each of the escapes of JSON, a character of two bytes, and a pair
/// of surrogates written as two `\u` escapes.
#[test]
fn a_string_takes_every_escape() {
    let text = "\"\\\" \\\\ \\/ \\b \\f \\n \\r \\t \\u0041 \\u00e9 \\ud83d\\ude00 \u{e9}\"";
    assert_eq!(
        Json::parse(text).unwrap(),
        string("\" \\ / \u{8} \u{c} \n \r \t A \u{e9} \u{1f600} \u{e9}")
    );
}

/// Asserts that a text that is not JSON is refused with a sentence that names what is wrong and
/// the byte it was found at, for each way the reader can be stopped.
#[test]
fn a_text_that_is_not_json_is_refused_naming_the_byte() {
    for (text, said) in [
        ("", "the text ends before a value at byte 0"),
        ("x", "not a JSON value at byte 0"),
        ("tru", "expected true at byte 0"),
        ("[1 2]", "expected ',' or ']' at byte 4"),
        ("[1", "expected ',' or ']' at byte 2"),
        ("[", "the text ends before a value at byte 1"),
        ("{\"a\" 1}", "expected ':' at byte 5"),
        ("{a:1}", "expected '\"' at byte 1"),
        ("{", "expected '\"' at byte 1"),
        ("{\"a\":1 \"b\":2}", "expected ',' or '}' at byte 8"),
        ("{\"a\":1", "expected ',' or '}' at byte 6"),
        ("\"abc", "the text ends inside a string at byte 4"),
        ("\"\\q\"", "not an escape at byte 3"),
        ("\"\\u12\"", "the text ends inside a \\u escape at byte 3"),
        ("\"\\u12g4\"", "not four hex digits at byte 3"),
        ("\"\\u+123\"", "not four hex digits at byte 3"),
        ("\"\\ud83d\"", "expected '\\\\' at byte 7"),
        ("\"\\ude00\"", "not a character at byte 7"),
        ("\"\\ud83d\\u0041\"", "not a character at byte 13"),
        ("1 2", "text after the value at byte 2"),
        ("-", "\"-\" is not a number at byte 1"),
    ] {
        assert_eq!(Json::parse(text).unwrap_err(), said, "{text}");
    }
}

/// Asserts that each accessor answers for its own kind of value and nothing for another, that a
/// path is followed member by member and stops at a member that is not there or a value that
/// has none, and that a whole number is a number or a string of digits and no other text.
#[test]
fn each_accessor_answers_for_its_own_kind() {
    let json = Json::parse(
        "{\"a\": {\"b\": [\"x\", true]}, \"n\": 7, \"s\": \"8\", \"f\": 1.5, \"t\": \"no\"}",
    )
    .unwrap();
    assert_eq!(json.at(&["a", "b"]).unwrap().items().unwrap().len(), 2);
    assert_eq!(
        json.at(&["a", "b"]).unwrap().items().unwrap()[0].text(),
        Some("x")
    );
    assert_eq!(
        json.at(&["a", "b"]).unwrap().items().unwrap()[1].flag(),
        Some(true)
    );
    assert_eq!(json.at(&["a"]).unwrap().members().unwrap().len(), 1);
    assert_eq!(json.at(&["n"]).unwrap().whole(), Some(7));
    assert_eq!(json.at(&["s"]).unwrap().whole(), Some(8));
    assert_eq!(json.at(&["f"]).unwrap().whole(), None);
    assert_eq!(json.at(&["t"]).unwrap().whole(), None);
    assert_eq!(json.at(&["a", "none"]), None);
    assert_eq!(json.at(&["n", "none"]), None);
    assert_eq!(json.at(&[]), Some(&json));
    let other = Json::Null;
    assert_eq!(other.get("a"), None);
    assert_eq!(other.text(), None);
    assert_eq!(other.flag(), None);
    assert_eq!(other.items(), None);
    assert_eq!(other.members(), None);
    assert_eq!(other.whole(), None);
}
