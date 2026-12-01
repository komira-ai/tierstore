//! The page of a `.proto` file: its services and calls, its messages and their fields, its enums
//! and their values, each with the comment before it in the file.

use std::collections::BTreeMap;

use prost_types::field_descriptor_proto::{Label, Type};
use prost_types::{
    DescriptorProto, EnumDescriptorProto, FieldDescriptorProto, FileDescriptorProto,
};

use crate::markdown::{one_line, text};
use crate::repo::Repo;
use crate::spec::Proto;
use crate::{Error, Page};

/// The numbers of the fields of a file's descriptor, and of a message's, by which a comment's
/// location names what it is before (`descriptor.proto`).
mod tag {
    /// `FileDescriptorProto.message_type`.
    pub(super) const MESSAGE: i32 = 4;
    /// `FileDescriptorProto.enum_type`.
    pub(super) const ENUM: i32 = 5;
    /// `FileDescriptorProto.service`.
    pub(super) const SERVICE: i32 = 6;
    /// `DescriptorProto.field`.
    pub(super) const FIELD: i32 = 2;
    /// `DescriptorProto.nested_type`.
    pub(super) const NESTED: i32 = 3;
    /// `DescriptorProto.enum_type`.
    pub(super) const NESTED_ENUM: i32 = 4;
    /// `ServiceDescriptorProto.method` and `EnumDescriptorProto.value`.
    pub(super) const MEMBER: i32 = 2;
}

/// The comments of a file, by the path of what each is before.
struct Comments {
    by_path: BTreeMap<Vec<i32>, String>,
    file: String,
}

impl Comments {
    /// The comments of `file`.
    fn of(file: &FileDescriptorProto, name: &str) -> Self {
        let by_path = file
            .source_code_info
            .iter()
            .flat_map(|info| &info.location)
            .filter_map(|location| {
                let comment = location.leading_comments.as_deref()?.trim();
                (!comment.is_empty()).then(|| (location.path.clone(), comment.to_owned()))
            })
            .collect();
        Self {
            by_path,
            file: name.to_owned(),
        }
    }

    /// The comment before `path`, as Markdown.
    ///
    /// # Errors
    /// [`Error::Undocumented`] naming `what` when it has none.
    fn at(&self, path: &[i32], what: &str) -> Result<String, Error> {
        Ok(text(&self.raw(path, what)?))
    }

    /// The comment before `path`, as the file has it less the space each line starts with.
    ///
    /// # Errors
    /// As [`Comments::at`].
    fn raw(&self, path: &[i32], what: &str) -> Result<String, Error> {
        let comment = self.by_path.get(path).ok_or_else(|| Error::Undocumented {
            what: format!("{what} in {}", self.file),
        })?;
        Ok(dedent_comment(comment))
    }
}

/// The page of `proto`, a file of `repo`.
///
/// # Errors
/// [`Error::Parse`] when the file does not compile; [`Error::Undocumented`] for a service, call,
/// message, field, enum or enum value without a comment before it.
pub(crate) fn page(repo: &Repo, proto: &Proto) -> Result<Page, Error> {
    let path = format!("{}/{}", proto.include, proto.file);
    let set = protox::compile([repo.path(&path)], [repo.path(proto.include)]).map_err(|why| {
        Error::Parse {
            path: path.clone(),
            why: why.to_string(),
        }
    })?;
    let mut out = super::header(proto.title, &format!("`{path}` and the comments in it"));
    // The file asked for; the others of the set are what it imports.
    for file in set.file.iter().filter(|file| file.name() == proto.file) {
        file_sections(&mut out, file, &path)?;
    }
    Ok(Page {
        name: format!("{}.md", proto.page),
        text: out,
    })
}

/// The sections of `file`, which is `path`: its services, its messages, its enums.
fn file_sections(out: &mut String, file: &FileDescriptorProto, path: &str) -> Result<(), Error> {
    let comments = Comments::of(file, path);
    let package = file.package();
    out.push_str(&format!("The package is `{package}`, in `{path}`.\n"));
    for (s, service) in file.service.iter().enumerate() {
        let at = [tag::SERVICE, index(s)];
        out.push_str(&format!(
            "\n## service {}\n\n{}\n",
            service.name(),
            comments.at(&at, &format!("service {}", service.name()))?
        ));
        for (m, method) in service.method.iter().enumerate() {
            let what = format!("rpc {}.{}", service.name(), method.name());
            let stream = |on: bool| if on { "stream " } else { "" };
            out.push_str(&format!(
                "\n### rpc {}({}{}) returns ({}{})\n\n{}\n",
                method.name(),
                stream(method.client_streaming()),
                short(method.input_type(), package),
                stream(method.server_streaming()),
                short(method.output_type(), package),
                comments.at(&[tag::SERVICE, index(s), tag::MEMBER, index(m)], &what)?
            ));
        }
    }
    for (m, message) in file.message_type.iter().enumerate() {
        message_section(
            out,
            message,
            "",
            &[tag::MESSAGE, index(m)],
            &comments,
            package,
        )?;
    }
    for (e, enumeration) in file.enum_type.iter().enumerate() {
        enum_section(out, enumeration, "", &[tag::ENUM, index(e)], &comments)?;
    }
    Ok(())
}

/// The section of `message` (named under `outer`, its enclosing messages), at `path`, with its
/// fields, then those of its nested messages and enums. A map's entry message is its field's
/// type, not a section.
fn message_section(
    out: &mut String,
    message: &DescriptorProto,
    outer: &str,
    path: &[i32],
    comments: &Comments,
    package: &str,
) -> Result<(), Error> {
    let name = format!("{outer}{}", message.name());
    out.push_str(&format!(
        "\n## message {name}\n\n{}\n",
        comments.at(path, &format!("message {name}"))?
    ));
    if !message.field.is_empty() {
        out.push('\n');
    }
    for (f, field) in message.field.iter().enumerate() {
        let at = [path, &[tag::FIELD, index(f)]].concat();
        let what = format!("field {name}.{}", field.name());
        let comment = one_line(&what, &comments.raw(&at, &what)?)?;
        out.push_str(&format!(
            "- `{}` (`{}`, {}): {}\n",
            field.name(),
            field_type(field, message, package),
            field.number(),
            comment
        ));
    }
    let inner = format!("{name}.");
    for (n, nested) in message.nested_type.iter().enumerate() {
        if is_map_entry(nested) {
            continue;
        }
        let at = [path, &[tag::NESTED, index(n)]].concat();
        message_section(out, nested, &inner, &at, comments, package)?;
    }
    for (e, enumeration) in message.enum_type.iter().enumerate() {
        let at = [path, &[tag::NESTED_ENUM, index(e)]].concat();
        enum_section(out, enumeration, &inner, &at, comments)?;
    }
    Ok(())
}

/// The section of `enumeration` (named under `outer`), at `path`, with its values.
fn enum_section(
    out: &mut String,
    enumeration: &EnumDescriptorProto,
    outer: &str,
    path: &[i32],
    comments: &Comments,
) -> Result<(), Error> {
    let name = format!("{outer}{}", enumeration.name());
    out.push_str(&format!(
        "\n## enum {name}\n\n{}\n\n",
        comments.at(path, &format!("enum {name}"))?
    ));
    for (v, value) in enumeration.value.iter().enumerate() {
        let at = [path, &[tag::MEMBER, index(v)]].concat();
        let what = format!("value {name}.{}", value.name());
        let comment = one_line(&what, &comments.raw(&at, &what)?)?;
        out.push_str(&format!(
            "- `{}` = {}: {}\n",
            value.name(),
            value.number(),
            comment
        ));
    }
    Ok(())
}

/// The type of `field` of `message` as the `.proto` writes it: `repeated`, `optional` and `map`
/// included, a message or enum named without the package.
fn field_type(field: &FieldDescriptorProto, message: &DescriptorProto, package: &str) -> String {
    let named = || short(field.type_name(), package);
    let scalar = |ty: Type| {
        ty.as_str_name()
            .trim_start_matches("TYPE_")
            .to_ascii_lowercase()
    };
    let base = match field.r#type() {
        Type::Message | Type::Enum | Type::Group => named().to_owned(),
        other => scalar(other),
    };
    if field.label() == Label::Repeated {
        let entry = field.type_name().rsplit('.').next().unwrap_or_default();
        let map = message
            .nested_type
            .iter()
            .find(|nested| nested.name() == entry && is_map_entry(nested));
        if let Some(map) = map {
            let of = |number: i32| {
                map.field
                    .iter()
                    .find(|f| f.number() == number)
                    .map(|f| field_type(f, map, package))
                    .unwrap_or_default()
            };
            return format!("map<{}, {}>", of(1), of(2));
        }
        return format!("repeated {base}");
    }
    if field.proto3_optional() {
        return format!("optional {base}");
    }
    base
}

/// Whether `message` is the entry message protobuf makes for a map field.
fn is_map_entry(message: &DescriptorProto) -> bool {
    message
        .options
        .as_ref()
        .is_some_and(|options| options.map_entry())
}

/// `name` (`.package.Name`) without the leading dot and the package.
fn short<'a>(name: &'a str, package: &str) -> &'a str {
    let name = name.trim_start_matches('.');
    name.strip_prefix(package)
        .and_then(|rest| rest.strip_prefix('.'))
        .unwrap_or(name)
}

/// A comment of the file without the space each of its lines starts with.
fn dedent_comment(comment: &str) -> String {
    comment
        .lines()
        .map(|line| line.strip_prefix(' ').unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `i` as an index of a path.
fn index(i: usize) -> i32 {
    i32::try_from(i).unwrap_or(i32::MAX)
}

#[cfg(test)]
#[path = "proto_tests.rs"]
mod tests;
