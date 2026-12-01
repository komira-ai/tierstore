//! The items, doc comments and calls that `syn` finds in a file.

use std::collections::BTreeSet;

use super::{Source, Sources};
use crate::testing::repo;

/// A file with every kind of function the lookup reads, and those it does not.
const FUNCTIONS: &str = r#"
/// A free function.
fn free() {}

#[cfg(feature = "x")]
/// Under a feature, which is not a test.
fn featured() {}

struct T;

impl T {
    const C: u8 = 1;
    /// A method.
    fn method(&self) {}
}

impl std::fmt::Display for T {
    /// A trait's method, implemented.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { Ok(()) }
}

impl<A> Tr for (A,) {
    fn tuple(&self) {}
}

trait Tr {
    /// A default method.
    fn dflt(&self) {}
    fn required(&self);
    const K: u8;
}

#[cfg(test)]
trait Tested {
    fn in_test(&self) {}
}

mod inner {
    /// In an inline module.
    fn nested() {}
}

mod outer;

#[cfg(test)]
mod tests {
    fn hidden() {}
}

#[cfg(test)]
fn tested() {}

#[cfg(test)]
impl T {
    fn in_tested_impl(&self) {}
}

impl T {
    #[cfg(test)]
    fn tested_method(&self) {}
}

fn dup() {}
mod again {
    fn dup() {}
}
"#;

/// The text of `Source::function(name)`, or of its error.
fn find(name: &str) -> String {
    let source = Source::parse("a.rs", FUNCTIONS).expect("parses");
    match source.function(name) {
        Ok(function) => format!("{}: {}", function.name, function.docs),
        Err(why) => why.to_string(),
    }
}

/// Asserts that a free function, a method, a trait's implemented and default methods, a function
/// of an inline module and one under a feature are found, each with its doc comment.
#[test]
fn functions_are_found_with_their_docs() {
    assert_eq!(find("free"), "free: A free function.");
    assert_eq!(
        find("featured"),
        "featured: Under a feature, which is not a test."
    );
    assert_eq!(find("T::method"), "T::method: A method.");
    assert_eq!(find("T::fmt"), "T::fmt: A trait's method, implemented.");
    assert_eq!(find("Tr::dflt"), "Tr::dflt: A default method.");
    assert_eq!(find("nested"), "nested: In an inline module.");
}

/// Asserts that what is under `#[cfg(test)]`, a trait's method without a body and a method of an
/// impl of a type that is no path are not found, and that a name found twice is refused.
#[test]
fn test_items_and_bodyless_methods_are_not_found() {
    for name in [
        "tested",
        "hidden",
        "T::in_tested_impl",
        "T::tested_method",
        "Tested::in_test",
        "Tr::required",
        "tuple",
    ] {
        assert_eq!(
            find(name),
            format!(
                "a.rs has no function {name}: the selection in \
                 crates/tierstore-docgen/src/spec.rs names it"
            )
        );
    }
    assert_eq!(find("dup"), "a.rs has more than one function dup");
}

/// Asserts that a file that is not Rust is refused with its path.
#[test]
fn a_file_that_is_not_rust_is_refused() {
    let why = Source::parse("b.rs", "fn (")
        .err()
        .expect("refused")
        .to_string();
    assert!(why.starts_with("b.rs does not parse: "), "{why}");
}

/// A function whose body calls in every way the walk reads.
const CALLS: &str = r#"
impl T {
    /// Walks.
    fn walk(&self) {
        self.m();
        other.n();
        path::f();
        g();
        let _ = v.map(h);
        tokio::select! { x = self.s(a) => {}, }
        join!(k(), (l));
        y!(1 + 2);
    }
}
"#;

/// Asserts that the calls of a body are the methods called, the paths called or named, and the
/// names followed by a parenthesis inside a macro, and that the calls on `self` are those made as
/// `self.name(..)`, inside a macro too.
#[test]
fn the_calls_of_a_body_are_read_inside_macros_too() {
    let (_dir, repo) = repo("docgen-calls", &[("src/t.rs", CALLS)]);
    let mut sources = Sources::new(&repo);
    let facts = sources.function("src/t.rs", "T::walk").expect("found");
    let names = |list: &[&str]| {
        list.iter()
            .map(|n| (*n).to_owned())
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(
        facts.calls,
        names(&[
            "f", "g", "h", "k", "m", "map", "n", "other", "s", "self", "v"
        ])
    );
    assert_eq!(facts.self_calls, names(&["m", "s"]));
    assert_eq!(facts.docs, "Walks.");
    // The second read is of the parsed file.
    assert!(sources.get("src/t.rs").is_ok());
    assert!(std::ptr::eq(sources.repo(), &repo));
}

/// Asserts that a file that cannot be read is refused with its path.
#[test]
fn a_missing_file_is_refused_with_its_path() {
    let (_dir, repo) = repo("docgen-missing", &[]);
    let mut sources = Sources::new(&repo);
    let why = sources
        .get("src/none.rs")
        .err()
        .expect("refused")
        .to_string();
    assert!(why.starts_with("reading src/none.rs: "), "{why}");
}

/// Asserts that a file's own doc comment is read, one space taken off each line and an empty line
/// kept, from `//!` and from `#![doc = "..."]`, and that other attributes, one of another name and
/// a doc that is no string literal, are passed over.
#[test]
fn the_inner_docs_are_read() {
    let text = "//! Line one.\n//!  indented two\n//!\n#![doc = \"Three\"]\n#![allow(dead_code)]\n#![doc(html_no_source)]\n#![crate_name = \"x\"]\n#![doc = concat!(\"y\")]\n";
    let source = Source::parse("c.rs", text).expect("parses");
    assert_eq!(source.inner_docs(), "Line one.\n indented two\n\nThree");
}

/// Asserts that the variants of an enum are read with their docs, and that an enum the file does
/// not have at its top level is refused.
#[test]
fn the_variants_of_an_enum_are_read() {
    let text = "struct Step;\n/// Steps.\nenum Phase {\n    /// One.\n    One,\n    Two,\n}\n";
    let source = Source::parse("d.rs", text).expect("parses");
    assert_eq!(
        source.variants("Phase").expect("found"),
        [
            ("One".to_owned(), "One.".to_owned()),
            ("Two".to_owned(), String::new())
        ]
    );
    assert_eq!(
        source.variants("Step").expect_err("refused").to_string(),
        "d.rs has no enum Step: the selection in crates/tierstore-docgen/src/spec.rs names it"
    );
}

/// Asserts that a constant array of strings is read with its doc, and that one the file does not
/// have, one that is no array and one that holds something other than strings are refused.
#[test]
fn a_constant_array_of_strings_is_read() {
    let text = "fn f() {}\n/// The words.\nconst WORDS: [&str; 2] = [\"a\", \"b\"];\nconst N: u8 = 1;\nconst MIXED: [u8; 1] = [1];\n";
    let source = Source::parse("e.rs", text).expect("parses");
    assert_eq!(
        source.strings("WORDS").expect("found"),
        (
            "The words.".to_owned(),
            vec!["a".to_owned(), "b".to_owned()]
        )
    );
    for name in ["NONE", "N", "MIXED"] {
        assert_eq!(
            source.strings(name).expect_err("refused").to_string(),
            format!(
                "e.rs has no constant {name} that is an array of strings: the selection in \
                 crates/tierstore-docgen/src/spec.rs names it"
            )
        );
    }
}

/// A module with every kind of public item, and items that are not listed.
const PUBLIC: &str = r#"
use std::fmt;
pub use std::fmt as shown;
/// Documented.
pub use a::{b, c::*};
#[doc(hidden)]
pub use x::y;
/// F.
pub fn f() {}
fn private() {}
pub(crate) fn crate_only() {}
#[doc(hidden)]
pub fn hidden() {}
#[doc = "Not hidden."]
#[doc(alias = "x")]
pub fn aliased() {}
/// S.
pub struct S {
    /// A.
    pub a: u8,
    b: u8,
}
/// Tuple.
pub struct Tuple(pub u8);
/// E.
pub enum E {
    /// V.
    V,
}
/// Tr.
pub trait Tr {
    /// M.
    fn m(&self);
    #[doc(hidden)]
    fn secret(&self);
    /// C.
    const C: u8;
}
/// K.
pub const K: u8 = 1;
/// St.
pub static ST: u8 = 1;
/// Ty.
pub type Ty = u8;
/// Out.
pub mod out;
/// In.
pub mod inline {
    /// G.
    pub fn g() {}
}
#[cfg(test)]
pub mod tests {}
"#;

/// Asserts that the public items are listed in order with their kind, doc and members (public
/// fields with a name, variants, trait methods that are not hidden), each name a `pub use` brings
/// in with its path (renamed, in a group, a glob), an inline module's items under its name, and
/// nothing private, restricted, hidden or under `#[cfg(test)]`.
#[test]
fn public_items_are_listed_in_order() {
    let source = Source::parse("f.rs", PUBLIC).expect("parses");
    let listed: Vec<String> = source
        .public_items()
        .iter()
        .map(|item| {
            let members: Vec<String> = item
                .members
                .iter()
                .map(|(name, docs)| format!("{name}={docs}"))
                .collect();
            format!(
                "{} {} [{}] {} {} {}",
                item.kind,
                item.name,
                item.docs,
                members.join(","),
                item.outlined,
                item.target.as_deref().unwrap_or("-")
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            "use shown []  false std::fmt",
            "use b [Documented.]  false a::b",
            "use * [Documented.]  false a::c::*",
            "fn f [F.]  false -",
            "fn aliased [Not hidden.]  false -",
            "struct S [S.] a=A. false -",
            "struct Tuple [Tuple.]  false -",
            "enum E [E.] V=V. false -",
            "trait Tr [Tr.] m=M. false -",
            "const K [K.]  false -",
            "static ST [St.]  false -",
            "type Ty [Ty.]  false -",
            "mod out [Out.]  true -",
            "mod inline [In.]  false -",
            "fn inline::g [G.]  false -",
        ]
    );
}
