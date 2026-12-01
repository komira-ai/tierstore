//! The Rust source of the repository as `syn` parses it: a file's items, their doc comments, and
//! the names a function's body calls. Items under `#[cfg(test)]` are not read.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::visit::Visit;

use crate::Error;
use crate::repo::Repo;

/// The files read so far, each parsed once.
pub(crate) struct Sources<'r> {
    repo: &'r Repo,
    parsed: BTreeMap<String, Source>,
}

impl<'r> Sources<'r> {
    /// No file read yet, of `repo`.
    pub(crate) fn new(repo: &'r Repo) -> Self {
        Self {
            repo,
            parsed: BTreeMap::new(),
        }
    }

    /// The repository the files are read from.
    pub(crate) fn repo(&self) -> &'r Repo {
        self.repo
    }

    /// The file `path` (from the root of the repository), parsed.
    pub(crate) fn get(&mut self, path: &str) -> Result<&Source, Error> {
        match self.parsed.entry(path.to_owned()) {
            Entry::Occupied(parsed) => Ok(parsed.into_mut()),
            Entry::Vacant(slot) => {
                let source = Source::parse(path, &self.repo.read(path)?)?;
                Ok(slot.insert(source))
            }
        }
    }

    /// What a page needs of the function `name` (`Type::name` or `name`) of the file `path`.
    pub(crate) fn function(&mut self, path: &str, name: &str) -> Result<Facts, Error> {
        let function = self.get(path)?.function(name)?;
        Ok(Facts {
            docs: function.docs.clone(),
            calls: function.calls(),
            self_calls: function.self_calls(),
        })
    }
}

/// What a page needs of a function: its doc comment and the names its body calls.
pub(crate) struct Facts {
    /// The doc comment.
    pub(crate) docs: String,
    /// The names the body calls or names as a value ([`Function::calls`]).
    pub(crate) calls: BTreeSet<String>,
    /// The methods the body calls on `self`.
    pub(crate) self_calls: BTreeSet<String>,
}

/// One file of Rust.
pub(crate) struct Source {
    path: String,
    file: syn::File,
}

/// A function of a file: free, a method of an `impl`, or a trait's method with a body.
pub(crate) struct Function<'s> {
    /// `Type::name`, or `name` for a free function.
    name: String,
    /// The doc comment.
    docs: String,
    block: &'s syn::Block,
}

/// A public item of a module, for the reference of a crate's interface.
pub(crate) struct PubItem {
    /// `fn`, `struct`, `enum`, `trait`, `const`, `static`, `type` or `mod`.
    pub(crate) kind: &'static str,
    /// Its name.
    pub(crate) name: String,
    /// Its doc comment.
    pub(crate) docs: String,
    /// Its fields, variants or methods, each with its doc comment.
    pub(crate) members: Vec<(String, String)>,
    /// For a module declared without a body: that it is in a file of its own.
    pub(crate) outlined: bool,
    /// For a re-export (`use`): the path it names.
    pub(crate) target: Option<String>,
}

impl Source {
    /// `text`, the file `path`, parsed.
    pub(crate) fn parse(path: &str, text: &str) -> Result<Self, Error> {
        let file = syn::parse_file(text).map_err(|why| Error::Parse {
            path: path.to_owned(),
            why: why.to_string(),
        })?;
        Ok(Self {
            path: path.to_owned(),
            file,
        })
    }

    /// The file's own doc comment (`//!`).
    pub(crate) fn inner_docs(&self) -> String {
        docs(&self.file.attrs)
    }

    /// The function `name` (`Type::name` or `name`) of this file, in its modules too.
    ///
    /// # Errors
    /// [`Error::Missing`] when the file has none, [`Error::Ambiguous`] when it has more than one.
    fn function(&self, name: &str) -> Result<Function<'_>, Error> {
        let mut found = Vec::new();
        functions(&self.file.items, &mut found);
        let mut matching = found.into_iter().filter(|function| function.name == name);
        let first = matching.next().ok_or_else(|| Error::Missing {
            what: format!("function {name}"),
            path: self.path.clone(),
        })?;
        if matching.next().is_some() {
            return Err(Error::Ambiguous {
                what: format!("function {name}"),
                path: self.path.clone(),
            });
        }
        Ok(first)
    }

    /// The variants of the enum `name`, each with its doc comment.
    ///
    /// # Errors
    /// [`Error::Missing`] when the file has no such enum at its top level.
    pub(crate) fn variants(&self, name: &str) -> Result<Vec<(String, String)>, Error> {
        self.file
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Enum(e) if e.ident == name => Some(variants(e)),
                _ => None,
            })
            .ok_or_else(|| Error::Missing {
                what: format!("enum {name}"),
                path: self.path.clone(),
            })
    }

    /// The doc comment and the strings of the constant `name`, an array of string literals at the
    /// top level of the file.
    ///
    /// # Errors
    /// [`Error::Missing`] when the file has no such constant, or it is not an array of strings.
    pub(crate) fn strings(&self, name: &str) -> Result<(String, Vec<String>), Error> {
        let missing = || Error::Missing {
            what: format!("constant {name} that is an array of strings"),
            path: self.path.clone(),
        };
        let item = self
            .file
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Const(c) if c.ident == name => Some(c),
                _ => None,
            })
            .ok_or_else(missing)?;
        let syn::Expr::Array(array) = &*item.expr else {
            return Err(missing());
        };
        let mut strings = Vec::new();
        for element in &array.elems {
            match element {
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(text),
                    ..
                }) => strings.push(text.value()),
                _ => return Err(missing()),
            }
        }
        Ok((docs(&item.attrs), strings))
    }

    /// The public items at the top level of the file, in their order, and of its inline modules.
    pub(crate) fn public_items(&self) -> Vec<PubItem> {
        public_items(&self.file.items)
    }
}

impl Function<'_> {
    /// The names this function's body calls or names as a value: the last segment of each path
    /// called or used, each method called, and each name followed by a parenthesis in the tokens
    /// of a macro (`tokio::select!`, `futures::join!`), whose insides `syn` does not parse.
    fn calls(&self) -> BTreeSet<String> {
        let mut calls = Calls::default();
        calls.visit_block(self.block);
        calls.names
    }

    /// The methods this function's body calls on `self`, by name.
    fn self_calls(&self) -> BTreeSet<String> {
        let mut calls = Calls::default();
        calls.visit_block(self.block);
        calls.on_self
    }
}

/// The names a body calls ([`Function::calls`]), and the methods it calls on `self` (in the
/// tokens of a macro too).
#[derive(Default)]
struct Calls {
    names: BTreeSet<String>,
    on_self: BTreeSet<String>,
}

impl<'ast> Visit<'ast> for Calls {
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let name = call.method.to_string();
        if matches!(&*call.receiver, syn::Expr::Path(path) if path.path.is_ident("self")) {
            self.on_self.insert(name.clone());
        }
        self.names.insert(name);
        syn::visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        // A path has at least one segment.
        let last = path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string());
        self.names.extend(last);
        syn::visit::visit_expr_path(self, path);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        tokens(mac.tokens.clone(), self);
        syn::visit::visit_macro(self, mac);
    }
}

/// Each name of `stream` followed by a parenthesised group, at every depth, into the names of
/// `calls`, and into its calls on `self` too when the name follows `self.`.
fn tokens(stream: TokenStream, calls: &mut Calls) {
    // The name just read, and whether `self.` came before it; and how much of `self.` was just read.
    let mut previous: Option<(String, bool)> = None;
    let mut seen = Seen::Nothing;
    for tree in stream {
        let next = match &tree {
            TokenTree::Ident(ident) if ident == "self" => Seen::SelfWord,
            TokenTree::Punct(punct) if punct.as_char() == '.' && seen == Seen::SelfWord => {
                Seen::SelfDot
            }
            _ => Seen::Nothing,
        };
        match tree {
            TokenTree::Group(group) => {
                if group.delimiter() == Delimiter::Parenthesis
                    && let Some((name, on_self)) = previous.take()
                {
                    if on_self {
                        calls.on_self.insert(name.clone());
                    }
                    calls.names.insert(name);
                }
                tokens(group.stream(), calls);
            }
            TokenTree::Ident(ident) => previous = Some((ident.to_string(), seen == Seen::SelfDot)),
            TokenTree::Punct(_) | TokenTree::Literal(_) => previous = None,
        }
        seen = next;
    }
}

/// How much of `self.` the tokens just read are.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Seen {
    /// Neither.
    Nothing,
    /// `self`.
    SelfWord,
    /// `self.`.
    SelfDot,
}

/// The text of the doc attributes of `attrs` (`///`, `//!` and `#[doc = "..."]`), a line for
/// each, with the one space after `///` taken off.
pub(crate) fn docs(attrs: &[syn::Attribute]) -> String {
    let mut lines = Vec::new();
    for attr in attrs {
        if let syn::Meta::NameValue(meta) = &attr.meta
            && meta.path.is_ident("doc")
            && let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(text),
                ..
            }) = &meta.value
        {
            // `split`, not `lines`: a `///` line with nothing after it is an empty line, which
            // ends a paragraph.
            let text = text.value();
            for line in text.split('\n') {
                lines.push(line.strip_prefix(' ').unwrap_or(line).to_owned());
            }
        }
    }
    lines.join("\n")
}

/// Whether `attrs` hold `#[cfg(test)]`.
fn is_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .parse_args::<syn::Ident>()
                .is_ok_and(|ident| ident == "test")
    })
}

/// The functions of `items` and of their inline modules, into `found`.
fn functions<'s>(items: &'s [syn::Item], found: &mut Vec<Function<'s>>) {
    for item in items {
        match item {
            syn::Item::Fn(f) if !is_test(&f.attrs) => found.push(Function {
                name: f.sig.ident.to_string(),
                docs: docs(&f.attrs),
                block: &f.block,
            }),
            syn::Item::Impl(imp) if !is_test(&imp.attrs) => {
                let Some(owner) = type_name(&imp.self_ty) else {
                    continue;
                };
                for member in &imp.items {
                    if let syn::ImplItem::Fn(f) = member
                        && !is_test(&f.attrs)
                    {
                        found.push(Function {
                            name: format!("{owner}::{}", f.sig.ident),
                            docs: docs(&f.attrs),
                            block: &f.block,
                        });
                    }
                }
            }
            syn::Item::Trait(t) if !is_test(&t.attrs) => {
                for member in &t.items {
                    if let syn::TraitItem::Fn(f) = member
                        && let Some(block) = &f.default
                    {
                        found.push(Function {
                            name: format!("{}::{}", t.ident, f.sig.ident),
                            docs: docs(&f.attrs),
                            block,
                        });
                    }
                }
            }
            syn::Item::Mod(m) if !is_test(&m.attrs) => {
                if let Some((_, items)) = &m.content {
                    functions(items, found);
                }
            }
            _ => {}
        }
    }
}

/// The name of the type an `impl` is of: the last segment of its path.
fn type_name(ty: &syn::Type) -> Option<String> {
    match ty {
        syn::Type::Path(path) => path.path.segments.last().map(|s| s.ident.to_string()),
        _ => None,
    }
}

/// The variants of `e`, each with its doc comment.
fn variants(e: &syn::ItemEnum) -> Vec<(String, String)> {
    e.variants
        .iter()
        .map(|v| (v.ident.to_string(), docs(&v.attrs)))
        .collect()
}

/// Whether `vis` is `pub`, with no restriction.
fn public(vis: &syn::Visibility) -> bool {
    matches!(vis, syn::Visibility::Public(_))
}

/// Whether `attrs` hide the item from the documentation (`#[doc(hidden)]`) or the build of
/// everything but tests.
fn hidden(attrs: &[syn::Attribute]) -> bool {
    is_test(attrs)
        || attrs.iter().any(|attr| {
            attr.path().is_ident("doc")
                && attr
                    .parse_args::<syn::Ident>()
                    .is_ok_and(|ident| ident == "hidden")
        })
}

/// The names a `use` tree brings in, each with the path it names, under `prefix`: `a::b` is `b`,
/// `a::b as c` is `c`, `a::*` is `*`, and a group is each of its trees.
fn leaves(tree: &syn::UseTree, prefix: &str) -> Vec<(String, String)> {
    match tree {
        syn::UseTree::Path(path) => leaves(&path.tree, &format!("{prefix}{}::", path.ident)),
        syn::UseTree::Name(name) => {
            vec![(name.ident.to_string(), format!("{prefix}{}", name.ident))]
        }
        syn::UseTree::Rename(rename) => vec![(
            rename.rename.to_string(),
            format!("{prefix}{}", rename.ident),
        )],
        syn::UseTree::Glob(_) => vec![("*".to_owned(), format!("{prefix}*"))],
        syn::UseTree::Group(group) => group
            .items
            .iter()
            .flat_map(|tree| leaves(tree, prefix))
            .collect(),
    }
}

/// The public items of `items`, in order.
fn public_items(items: &[syn::Item]) -> Vec<PubItem> {
    let mut out = Vec::new();
    for item in items {
        if let syn::Item::Use(reexport) = item {
            if public(&reexport.vis) && !hidden(&reexport.attrs) {
                for (name, target) in leaves(&reexport.tree, "") {
                    out.push(PubItem {
                        kind: "use",
                        name,
                        docs: docs(&reexport.attrs),
                        members: Vec::new(),
                        outlined: false,
                        target: Some(target),
                    });
                }
            }
            continue;
        }
        let (kind, vis, attrs, name, members, outlined): (_, _, _, String, _, _) = match item {
            syn::Item::Fn(f) => (
                "fn",
                &f.vis,
                &f.attrs,
                f.sig.ident.to_string(),
                vec![],
                false,
            ),
            syn::Item::Struct(s) => {
                let fields = s
                    .fields
                    .iter()
                    .filter(|field| public(&field.vis))
                    .filter_map(|field| {
                        let name = field.ident.as_ref()?.to_string();
                        Some((name, docs(&field.attrs)))
                    })
                    .collect();
                (
                    "struct",
                    &s.vis,
                    &s.attrs,
                    s.ident.to_string(),
                    fields,
                    false,
                )
            }
            syn::Item::Enum(e) => (
                "enum",
                &e.vis,
                &e.attrs,
                e.ident.to_string(),
                variants(e),
                false,
            ),
            syn::Item::Trait(t) => {
                let methods = t
                    .items
                    .iter()
                    .filter_map(|member| match member {
                        syn::TraitItem::Fn(f) if !hidden(&f.attrs) => {
                            Some((f.sig.ident.to_string(), docs(&f.attrs)))
                        }
                        _ => None,
                    })
                    .collect();
                (
                    "trait",
                    &t.vis,
                    &t.attrs,
                    t.ident.to_string(),
                    methods,
                    false,
                )
            }
            syn::Item::Const(c) => (
                "const",
                &c.vis,
                &c.attrs,
                c.ident.to_string(),
                vec![],
                false,
            ),
            syn::Item::Static(s) => (
                "static",
                &s.vis,
                &s.attrs,
                s.ident.to_string(),
                vec![],
                false,
            ),
            syn::Item::Type(t) => ("type", &t.vis, &t.attrs, t.ident.to_string(), vec![], false),
            syn::Item::Mod(m) => {
                let outlined = m.content.is_none();
                (
                    "mod",
                    &m.vis,
                    &m.attrs,
                    m.ident.to_string(),
                    vec![],
                    outlined,
                )
            }
            _ => continue,
        };
        if !public(vis) || hidden(attrs) {
            continue;
        }
        out.push(PubItem {
            kind,
            name,
            docs: docs(attrs),
            members,
            outlined,
            target: None,
        });
        if let syn::Item::Mod(syn::ItemMod {
            content: Some((_, inner)),
            ident,
            ..
        }) = item
        {
            for mut nested in public_items(inner) {
                nested.name = format!("{ident}::{}", nested.name);
                out.push(nested);
            }
        }
    }
    out
}

#[cfg(test)]
#[path = "source_tests.rs"]
mod tests;
