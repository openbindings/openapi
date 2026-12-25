//! Values as texts, and the paths that hold them.
use openbindings::{JsonKind, JsonValue};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde_json::value::RawValue;
use std::collections::BTreeMap;

const UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// A type whose every value one text can hold, and be read back from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Scalar {
    String,
    Integer,
    Number,
    Boolean,
}

impl Scalar {
    pub fn named(name: &str) -> Option<Self> {
        let all = [Self::String, Self::Integer, Self::Number, Self::Boolean];
        all.into_iter().find(|scalar| scalar.name() == name)
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
        }
    }
    /// The JSON text of what a text says. A number keeps its digits.
    pub fn read(self, text: &str) -> Option<String> {
        let number = || {
            let value = JsonValue::parse(text).ok()?;
            Some(text.trim() == text && value.kind() == JsonKind::Number)
        };
        match self {
            Self::String => return serde_json::to_string(text).ok(),
            Self::Boolean => matches!(text, "true" | "false"),
            Self::Integer | Self::Number => number()?,
        }
        .then(|| text.to_owned())
    }
}

pub(crate) fn segment(key: &str) -> String {
    utf8_percent_encode(key, UNRESERVED).to_string()
}
/// Nothing where a percent sign has no two hex digits (RFC 3986 section 2.1), or where the
/// octets are not UTF-8.
pub(crate) fn decoded(raw: &str) -> Option<String> {
    let hex = |rest: &str| {
        let two = rest.as_bytes().get(..2);
        two.is_some_and(|two| two.iter().all(u8::is_ascii_hexdigit))
    };
    if !raw.split('%').skip(1).all(hex) {
        return None;
    }
    percent_decode_str(raw).decode_utf8().ok().map(Into::into)
}
/// An object whose members keep the texts they have.
pub(crate) fn object(members: &[(String, String)]) -> String {
    let members: BTreeMap<_, _> = (members.iter())
        .map(|(name, text)| {
            (
                name,
                RawValue::from_string(text.clone()).expect("a JSON text"),
            )
        })
        .collect();
    serde_json::to_string(&members).expect("JSON texts")
}

fn field(part: &str) -> Option<&str> {
    part.strip_prefix('{')?.strip_suffix('}')
}

/// The fields of a path, or why it is no path that this can serve.
pub(crate) fn fields(path: &str) -> Result<Vec<&str>, String> {
    let parts = path.strip_prefix('/').ok_or("a path starts with /")?;
    let mut found = Vec::new();
    for part in parts.split('/') {
        let text = field(part).unwrap_or(part);
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-._~%".contains(&byte);
        let whole = text.bytes().all(plain)
            && decoded(text).is_some_and(|it| !matches!(&*it, "" | "." | ".."));
        if !whole {
            return Err("each part of a path here is fixed text or one {name}".into());
        }
        found.extend(field(part));
    }
    Ok(found)
}

/// What the fields of `template` hold in `path`, still as they were sent.
pub(crate) fn fits<'a>(template: &str, path: &'a str) -> Option<Vec<&'a str>> {
    let (mut asked, mut given) = (template.split('/'), path.split('/'));
    let mut found = Vec::new();
    loop {
        match (asked.next(), given.next()) {
            (None, None) => return Some(found),
            (Some(asked), Some(given)) if field(asked).is_some() && !given.is_empty() => {
                found.push(given)
            }
            (Some(asked), Some(given)) if decoded(asked) == decoded(given) => {}
            _ => return None,
        }
    }
}

/// The fixed parts, which decide where a request fits several paths.
pub(crate) fn fixed(path: &str) -> Vec<bool> {
    path.split('/').map(|part| field(part).is_none()).collect()
}

/// What fields of one path hold where a request fits another path too.
pub(crate) type Pins = Vec<(String, String)>;

/// Whether some request fits both paths, and what the fields of each then hold.
pub(crate) fn common(one: &str, other: &str) -> Option<(Pins, Pins)> {
    let (a, b): (Vec<_>, Vec<_>) = (one.split('/').collect(), other.split('/').collect());
    let (mut of_a, mut of_b) = (vec![], vec![]);
    if a.len() != b.len() {
        return None;
    }
    for (a, b) in a.into_iter().zip(b) {
        match (field(a), field(b)) {
            (Some(_), Some(_)) => {}
            (Some(name), None) => of_a.push((name.to_owned(), decoded(b)?)),
            (None, Some(name)) => of_b.push((name.to_owned(), decoded(a)?)),
            (None, None) if decoded(a) == decoded(b) => {}
            (None, None) => return None,
        }
    }
    Some((of_a, of_b))
}

/// Whether two paths differ at most in the names of their fields.
pub(crate) fn one_path(one: &str, other: &str) -> bool {
    common(one, other).is_some_and(|(a, b)| a.is_empty() && b.is_empty())
}
